//! エンジン（speech.cpp と LLM サーバー）の見張り。状態を定期的に確かめて、トレイのアイコンに反映する。
//!
//! エンジンを持つのは `mozu-server` の管理役で、トレイは利用者の 1 つ。
//! `managed = true` のときは、トレイの起動時に管理役を起動し（ログオン時の自動起動）、
//! メニューからの停止・起動を管理役に伝える。トレイが終わってもエンジンは止めない。

use std::sync::mpsc;
use std::time::{Duration, Instant};

use mozu_server::{Engine, UsageSession};

use crate::tray::ServerState;
use crate::ui::UiHandle;

/// つながっているときに `/health` を確かめる間隔。
const HEALTH_INTERVAL: Duration = Duration::from_secs(30);
/// managed のとき、管理役の状態を確かめる間隔。
const POLL: Duration = Duration::from_secs(1);

/// トレイのメニューからの、エンジンの停止・起動の合図。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Stop,
    Start,
}

/// 見張る相手。
pub struct Target {
    pub engine: Engine,
    /// 接続先（ログ用）。
    pub address: String,
    /// 今つながるかを確かめる。待機中のエンジンを起こしてはいけない。
    pub probe: Box<dyn Fn() -> anyhow::Result<()> + Send>,
    /// managed のときだけある。
    pub session: Option<UsageSession>,
    /// 未使用でも止めない設定（`idle_timeout_secs = 0`）か。
    pub always_on: bool,
}

/// エンジン 1 つ分の見張りのスレッドを起動し、停止・起動の合図の送り先を返す。
pub fn spawn(target: Target, ui: UiHandle) -> mpsc::Sender<Control> {
    let (control_tx, control) = mpsc::channel();
    std::thread::spawn(move || {
        let Target {
            engine,
            address,
            probe,
            session,
            always_on,
        } = target;
        let name = engine.name();
        if let Some(session) = &session {
            launch(session);
        }
        let mut last: Option<ServerState> = None;
        let mut notified = false;
        let mut next_health = Instant::now();
        let mut next_launch = Instant::now() + HEALTH_INTERVAL;
        loop {
            let host = session.as_ref().map(UsageSession::host_running);
            // つながっていて管理役も変わりなければ、毎回は確かめない
            if last != Some(ServerState::Up) || host == Some(false) || Instant::now() >= next_health
            {
                next_health = Instant::now() + HEALTH_INTERVAL;
                let health = probe();
                let failure = session.as_ref().and_then(UsageSession::failure);
                let state = match (&health, &session) {
                    (Ok(()), _) => ServerState::Up,
                    (Err(_), Some(session)) if session.paused() => ServerState::Stopped,
                    (Err(_), Some(_)) if failure.is_none() => ServerState::Sleeping,
                    (Err(_), _) => ServerState::Down,
                };
                if last != Some(state) {
                    match &health {
                        Ok(()) => {
                            tracing::info!("{name} に接続しました ({address})");
                        }
                        Err(e) => tracing::info!("{name}: {state:?} ({e:#})"),
                    }
                    last = Some(state);
                    ui.server(engine, state);
                }
                match failure {
                    Some(reason) if !notified => {
                        tracing::error!("{name} を起動できません: {reason}");
                        ui.notify(engine);
                        notified = true;
                    }
                    None => notified = false,
                    Some(_) => {}
                }
                // 止めない設定なのに管理役がいなければ、落ちたということなので起動し直す
                if always_on
                    && host == Some(false)
                    && state == ServerState::Sleeping
                    && Instant::now() >= next_launch
                    && let Some(session) = &session
                {
                    next_launch = Instant::now() + HEALTH_INTERVAL;
                    launch(session);
                }
            }

            let wait = if session.is_some() {
                POLL
            } else {
                HEALTH_INTERVAL
            };
            let signal = match control.recv_timeout(wait) {
                Ok(signal) => signal,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            };
            if let Some(session) = &session {
                if let Err(e) = session.set_paused(signal == Control::Stop) {
                    tracing::error!("{e:#}");
                }
                if signal == Control::Start {
                    if session.host_running() {
                        // 管理役がオフロード待機中なら利用開始の印で裏のエンジンを起こす
                        let _ = session.begin();
                    } else {
                        launch(session);
                    }
                }
            }
            next_health = Instant::now();
        }
    });
    control_tx
}

fn launch(session: &UsageSession) {
    if let Err(e) = session.launch() {
        tracing::error!("{e:#}");
    }
}
