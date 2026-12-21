//! speech.cpp の管理役（`mozu server run`）。画面のないプロセスとして動き、どのアプリにも属さない。
//!
//! speech.cpp を起動し、落ちたら起動し直す。手動停止の印が付くか、未使用が続いたら、
//! speech.cpp を止めて自分も終わる。次に使うアプリが、また起動する（`UsageSession::wait_ready`）。

use std::time::{Duration, Instant};

use anyhow::bail;

use crate::{IdleTimer, Managed, Spec, UsageSession};

/// これより短い時間で終わったら「起動に失敗した」と数える。
const QUICK_DEATH: Duration = Duration::from_secs(60);
/// 起動に失敗したときの、次の起動までの待ち時間。使い切ったらあきらめて、理由を残して終わる。
const RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(5), Duration::from_secs(15)];
/// 手動停止の印と、speech.cpp の終了を確かめる間隔。
const POLL: Duration = Duration::from_millis(200);
/// 利用中の印を確かめる間隔。
const INSPECT_INTERVAL: Duration = Duration::from_secs(1);

/// 管理役の本体。止める理由ができるまで戻らない。すでに管理役がいるか、応答があれば何もしない。
/// `spec` は起動のたびに呼ぶ（声やモデルの増減を反映するため）。
pub fn run(
    session: &UsageSession,
    spec: impl Fn() -> anyhow::Result<Spec>,
    healthy: impl Fn() -> bool,
    idle_timeout: Duration,
) -> anyhow::Result<()> {
    let Some(_lock) = session.acquire_host()? else {
        tracing::info!("管理役はすでに動いています");
        return Ok(());
    };
    if healthy() {
        tracing::info!("ほかで起動した speech.cpp が応答しているので、起動しません");
        return Ok(());
    }
    session.clear_failure();
    let result = supervise(session, spec, idle_timeout, &RETRY_DELAYS);
    if let Err(e) = &result {
        session.record_failure(&format!("{e:#}"))?;
    }
    result
}

fn supervise(
    session: &UsageSession,
    spec: impl Fn() -> anyhow::Result<Spec>,
    idle_timeout: Duration,
    retry_delays: &[Duration],
) -> anyhow::Result<()> {
    let mut timer = IdleTimer::new(idle_timeout);
    let mut failures = 0;
    loop {
        if session.paused() {
            return Ok(());
        }
        // 設定や speech.exe の場所の問題は、待っても直らないのでここで終わる
        let spec = spec()?;
        let mut managed = Some(Managed::start(&spec)?);
        let started = Instant::now();
        let mut next_inspect = started;
        let status = loop {
            if session.paused() {
                tracing::info!("手動で止められました");
                return Ok(());
            }
            if let Some(status) = managed.as_mut().and_then(Managed::exited) {
                break status;
            }
            if Instant::now() >= next_inspect {
                next_inspect = Instant::now() + INSPECT_INTERVAL;
                // 印の確認と停止を同じロックの中で行い、新しい利用開始と競合させない
                let inspected = session.inspect(|active, completed| {
                    if timer.expired(active, completed, Instant::now()) {
                        managed = None;
                    }
                });
                if let Err(e) = inspected {
                    tracing::warn!("{e:#}");
                }
                if managed.is_none() {
                    tracing::info!("未使用が {} 秒続いたので止めました", idle_timeout.as_secs());
                    return Ok(());
                }
            }
            std::thread::sleep(POLL);
        };
        tracing::warn!("speech.cpp が終了しました ({status})");
        if started.elapsed() >= QUICK_DEATH {
            failures = 0;
            continue;
        }
        let Some(delay) = retry_delays.get(failures) else {
            bail!(
                "speech.cpp がすぐに終了します ({status})。{} を確かめてください",
                spec.log.display()
            );
        };
        failures += 1;
        let retry_at = Instant::now() + *delay;
        while Instant::now() < retry_at && !session.paused() {
            std::thread::sleep(POLL);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;

    /// 本物の speech.cpp の代わりに使うコマンド。
    fn spec(exe: &str, args: &[&str]) -> Spec {
        Spec {
            exe: PathBuf::from(exe),
            args: args.iter().map(Into::into).collect(),
            model_dir: None,
            log: PathBuf::from("NUL"),
        }
    }

    fn endless() -> Spec {
        spec("ping.exe", &["-t", "127.0.0.1"])
    }

    #[test]
    fn pause_ends_the_host_and_releases_the_lock() {
        let session = UsageSession::for_test("host-pause");
        std::thread::scope(|scope| {
            let host = scope.spawn(|| run(&session, || Ok(endless()), || false, Duration::ZERO));
            let deadline = Instant::now() + Duration::from_secs(10);
            while !session.host_running() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(20));
            }
            // 2 つ目は、何も起動せずに終わる
            run(
                &session,
                || panic!("起動してはいけない"),
                || false,
                Duration::ZERO,
            )
            .unwrap();
            session.set_paused(true).unwrap();
            host.join().unwrap().unwrap();
        });
        assert!(!session.host_running());
        assert!(session.failure().is_none());
        session.remove_for_test();
    }

    #[test]
    fn idle_ends_the_host_but_active_use_keeps_it() {
        let session = UsageSession::for_test("host-idle");
        let guard = session.begin().unwrap();
        std::thread::scope(|scope| {
            let host = scope.spawn(|| {
                run(
                    &session,
                    || Ok(endless()),
                    || false,
                    Duration::from_millis(500),
                )
            });
            std::thread::sleep(Duration::from_millis(2500));
            assert!(!host.is_finished());
            drop(guard);
            host.join().unwrap().unwrap();
        });
        session.remove_for_test();
    }

    #[test]
    fn repeated_quick_exits_leave_a_reason() {
        let session = UsageSession::for_test("host-fail");
        let starts = AtomicU32::new(0);
        let failing = || {
            starts.fetch_add(1, Ordering::Relaxed);
            Ok(spec("cmd.exe", &["/c", "exit 3"]))
        };
        let result = supervise(&session, failing, Duration::ZERO, &[Duration::ZERO; 2]);
        assert!(result.is_err());
        assert_eq!(starts.load(Ordering::Relaxed), 3);

        assert!(
            run(
                &session,
                || bail!("設定が違います"),
                || false,
                Duration::ZERO
            )
            .is_err()
        );
        assert_eq!(session.failure().as_deref(), Some("設定が違います"));
        session.clear_failure();
        assert!(session.failure().is_none());
        session.remove_for_test();
    }

    #[test]
    fn external_server_is_left_alone() {
        let session = UsageSession::for_test("host-external");
        run(
            &session,
            || panic!("起動してはいけない"),
            || true,
            Duration::ZERO,
        )
        .unwrap();
        session.remove_for_test();
    }
}
