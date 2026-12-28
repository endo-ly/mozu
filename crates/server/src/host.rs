//! エンジンの管理役（`mozu server run`）。エンジンごとに 1 つ、画面のないプロセスとして動き、どのアプリにも属さない。
//!
//! 設定されたポート（既定 `127.0.0.1:8012`）で HTTP ゲートウェイを常駐させ、裏のエンジンを
//! 管理する。未使用が続いたらエンジンだけを止めて VRAM を解放し、管理役とゲートウェイは
//! 待機を続ける。次にローカルアプリ（`UsageSession`）または HTTP リクエストが来たら、自動で
//! エンジンを起動して応答する。手動停止の印（`paused`）が付いたときだけ管理役ごと終了する。

use std::net::TcpListener;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};

use crate::gateway::{self, SharedState, WorkerPhase};
use crate::{IdleTimer, Managed, Spec, UsageSession, host_port};

/// これより短い時間で終わったら「起動に失敗した」と数える。
const QUICK_DEATH: Duration = Duration::from_secs(60);
/// 起動に失敗したときの、次の起動までの待ち時間。使い切ったらあきらめて、理由を残して終わる。
const RETRY_DELAYS: [Duration; 2] = [Duration::from_secs(5), Duration::from_secs(15)];
/// 手動停止の印と、エンジンの終了・起床要求を確かめる間隔。
const POLL: Duration = Duration::from_millis(100);
/// 利用中の印を確かめる間隔。
const INSPECT_INTERVAL: Duration = Duration::from_secs(1);

/// 管理役の本体。手動停止されるか起動に失敗するまで戻らない。すでに管理役がいるか、
/// 外部のサーバーが応答していれば何もしない。
/// `spec` は起動のたびに呼ぶ（声やモデルの増減を反映するため）。
pub fn run(
    session: &UsageSession,
    listen_url: &str,
    spec: impl Fn() -> anyhow::Result<Spec>,
    healthy: impl Fn() -> bool,
    idle_timeout: Duration,
) -> anyhow::Result<()> {
    let name = session.engine().name();
    let Some(_lock) = session.acquire_host()? else {
        tracing::info!("{name} の管理役はすでに動いています");
        return Ok(());
    };
    if healthy() {
        tracing::info!("ほかで起動した {name} が応答しているので、起動しません");
        return Ok(());
    }
    session.clear_failure();

    let result = (|| -> anyhow::Result<()> {
        let (host, port) = host_port(listen_url)?;
        let listener = TcpListener::bind((host.as_str(), port))
            .with_context(|| format!("{host}:{port} で待ち受けを開始できません"))?;
        tracing::info!("{name} のゲートウェイを待ち受け開始しました ({host}:{port})");

        let state = SharedState::new(WorkerPhase::Starting);
        let gateway_handle = gateway::spawn(listener, state.clone(), session.clone());

        let inner = supervise(
            session,
            &state,
            spec,
            gateway::probe_backend_health,
            idle_timeout,
            &RETRY_DELAYS,
        );

        if let Err(e) = &inner {
            state.set_phase(WorkerPhase::Failed(format!("{e:#}")));
        }
        state.set_phase(WorkerPhase::Stopped);
        let _ = gateway_handle.join();
        inner
    })();

    if let Err(e) = &result {
        session.record_failure(&format!("{e:#}"))?;
    }
    result
}

fn supervise(
    session: &UsageSession,
    state: &SharedState,
    spec: impl Fn() -> anyhow::Result<Spec>,
    backend_ready: impl Fn(u16) -> bool,
    idle_timeout: Duration,
    retry_delays: &[Duration],
) -> anyhow::Result<()> {
    let name = session.engine().name();
    let mut want_worker = true;
    let mut failures = 0;

    loop {
        if session.paused() {
            tracing::info!("{name} は手動で止められました");
            return Ok(());
        }

        if !want_worker {
            state.set_phase(WorkerPhase::Sleeping);
            let mut next_inspect = Instant::now();
            loop {
                if session.paused() {
                    tracing::info!("{name} は手動で止められました");
                    return Ok(());
                }
                if state.take_wake_request() {
                    tracing::info!("HTTP リクエストを受けて {name} を再起動します");
                    want_worker = true;
                    break;
                }
                if Instant::now() >= next_inspect {
                    next_inspect = Instant::now() + INSPECT_INTERVAL;
                    match session.inspect(|active, completed| active || completed) {
                        Ok(true) => {
                            tracing::info!("利用開始を受けて {name} を再起動します");
                            want_worker = true;
                            break;
                        }
                        Ok(false) => {}
                        Err(e) => tracing::warn!("{e:#}"),
                    }
                }
                std::thread::sleep(POLL);
            }
            continue;
        }

        let backend_port = gateway::pick_free_port().context("内部ポートを確保できません")?;
        // 設定や exe の場所の問題は、待っても直らないのでここで終わる
        let spec = spec()?.for_backend(backend_port);
        state.set_phase(WorkerPhase::Starting);
        let mut managed = Some(Managed::start(&spec)?);
        let started = Instant::now();
        let mut ready = false;
        let mut timer = IdleTimer::new(idle_timeout);
        let mut next_inspect = started;

        let mut slept = false;
        let status = loop {
            if session.paused() {
                tracing::info!("{name} は手動で止められました");
                return Ok(());
            }
            if let Some(status) = managed.as_mut().and_then(Managed::exited) {
                break Some(status);
            }
            if !ready && backend_ready(backend_port) {
                ready = true;
                state.set_phase(WorkerPhase::Running { port: backend_port });
                tracing::info!("{name} が応答可能になりました (内部ポート {backend_port})");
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
                    tracing::info!(
                        "未使用が {} 秒続いたので {name} をオフロードしました（ゲートウェイは待機を続けます）",
                        idle_timeout.as_secs()
                    );
                    slept = true;
                    break None;
                }
            }
            std::thread::sleep(POLL);
        };

        if slept {
            state.set_phase(WorkerPhase::Sleeping);
            want_worker = false;
            failures = 0;
            continue;
        }

        let status = status.expect("slept でなければ終了ステータスがある");
        state.set_phase(WorkerPhase::Starting);
        tracing::warn!("{name} が終了しました ({status})");
        if started.elapsed() >= QUICK_DEATH {
            failures = 0;
            continue;
        }
        let Some(delay) = retry_delays.get(failures) else {
            bail!(
                "{name} がすぐに終了します ({status})。{} を確かめてください",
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
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};

    use super::*;
    use crate::Engine;

    /// 本物の speech.cpp の代わりに使うコマンド。
    fn spec(exe: &str, args: &[&str]) -> Spec {
        Spec {
            engine: Engine::Speech,
            exe: PathBuf::from(exe),
            args: args.iter().map(Into::into).collect(),
            envs: Vec::new(),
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
            let host = scope.spawn(|| {
                run(
                    &session,
                    "http://127.0.0.1:0",
                    || Ok(endless()),
                    || false,
                    Duration::ZERO,
                )
            });
            let deadline = Instant::now() + Duration::from_secs(10);
            while !session.host_running() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(20));
            }
            // 2 つ目は、何も起動せずに終わる
            run(
                &session,
                "http://127.0.0.1:0",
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
    fn idle_offloads_worker_and_keeps_host_until_woken() {
        let session = UsageSession::for_test("host-idle-offload");
        let state = SharedState::new(WorkerPhase::Starting);
        let starts = AtomicU32::new(0);
        std::thread::scope(|scope| {
            let s = &session;
            let st = &state;
            let starts_ref = &starts;
            let host = scope.spawn(move || {
                supervise(
                    s,
                    st,
                    || {
                        starts_ref.fetch_add(1, Ordering::Relaxed);
                        Ok(endless())
                    },
                    |_| true,
                    Duration::from_millis(500),
                    &[Duration::ZERO],
                )
            });
            // 初回起動 → Running になるのを待つ
            let deadline = Instant::now() + Duration::from_secs(5);
            while !matches!(state.phase(), WorkerPhase::Running { .. }) {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(20));
            }
            assert_eq!(starts.load(Ordering::Relaxed), 1);

            // アイドル経過でワーカーだけ止まり Sleeping になる（管理役自体は終了しない）
            let deadline = Instant::now() + Duration::from_secs(5);
            while state.phase() != WorkerPhase::Sleeping {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(50));
            }
            assert!(!host.is_finished());

            // 利用開始で自動再起動する
            let guard = session.begin().unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !matches!(state.phase(), WorkerPhase::Running { .. }) {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(50));
            }
            assert_eq!(starts.load(Ordering::Relaxed), 2);

            drop(guard);
            session.set_paused(true).unwrap();
            host.join().unwrap().unwrap();
        });
        session.remove_for_test();
    }

    #[test]
    fn gateway_health_does_not_wake_sleeping_worker() {
        let session = UsageSession::for_test("gw-health");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let state = SharedState::new(WorkerPhase::Sleeping);
        let gw = gateway::spawn(listener, state.clone(), session.clone());

        let mut stream = TcpStream::connect(addr).unwrap();
        stream
            .write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut resp = String::new();
        stream.read_to_string(&mut resp).unwrap();

        assert!(resp.starts_with("HTTP/1.1 503"), "{resp}");
        assert!(resp.contains("X-Mozu-State: sleeping"), "{resp}");
        assert!(!state.take_wake_request());

        state.set_phase(WorkerPhase::Stopped);
        gw.join().unwrap();
        session.remove_for_test();
    }

    #[test]
    fn gateway_wakes_sleeping_worker_and_proxies_request() {
        let session = UsageSession::for_test("gw-wake");
        let gw_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let gw_addr = gw_listener.local_addr().unwrap();
        let backend_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let backend_port = backend_listener.local_addr().unwrap().port();

        let state = SharedState::new(WorkerPhase::Sleeping);
        let gw = gateway::spawn(gw_listener, state.clone(), session.clone());

        // スリープ状態から起床要求を検知したらモックバックエンドを起動する役
        let state_waker = state.clone();
        let waker = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !state_waker.take_wake_request() {
                assert!(Instant::now() < deadline);
                std::thread::sleep(Duration::from_millis(10));
            }
            state_waker.set_phase(WorkerPhase::Running { port: backend_port });
            let (mut sock, _) = backend_listener.accept().unwrap();
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf);
            sock.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 19\r\nConnection: close\r\n\r\n{\"text\":\"ok-woken\"}",
            )
            .unwrap();
        });

        let mut client = TcpStream::connect(gw_addr).unwrap();
        client
            .write_all(
                b"POST /v1/audio/transcriptions HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\n\r\n",
            )
            .unwrap();
        let mut resp = String::new();
        client.read_to_string(&mut resp).unwrap();

        assert!(resp.starts_with("HTTP/1.1 200"), "{resp}");
        assert!(resp.contains("{\"text\":\"ok-woken\"}"), "{resp}");

        drop(client);
        waker.join().unwrap();
        // 応答完了後に UsageGuard が確実に解放されることも検証する
        let deadline = Instant::now() + Duration::from_secs(5);
        while session.inspect(|active, _| active).unwrap() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        state.set_phase(WorkerPhase::Stopped);
        gw.join().unwrap();
        session.remove_for_test();
    }

    #[test]
    fn repeated_quick_exits_leave_a_reason() {
        let session = UsageSession::for_test("host-fail");
        let state = SharedState::new(WorkerPhase::Starting);
        let starts = AtomicU32::new(0);
        let failing = || {
            starts.fetch_add(1, Ordering::Relaxed);
            Ok(spec("cmd.exe", &["/c", "exit 3"]))
        };
        let result = supervise(
            &session,
            &state,
            failing,
            |_| false,
            Duration::ZERO,
            &[Duration::ZERO; 2],
        );
        assert!(result.is_err());
        assert_eq!(starts.load(Ordering::Relaxed), 3);

        assert!(
            run(
                &session,
                "http://127.0.0.1:0",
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
            "http://127.0.0.1:0",
            || panic!("起動してはいけない"),
            || true,
            Duration::ZERO,
        )
        .unwrap();
        session.remove_for_test();
    }
}
