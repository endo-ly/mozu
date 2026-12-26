//! speech.cpp の見張り。状態を定期的に確かめて、トレイのアイコンに反映する。
//!
//! speech.cpp を持つのは `mozu-server` の管理役で、トレイは利用者の 1 つ。
//! `[server] managed = true` のときは、トレイの起動時に管理役を起動し（ログオン時の自動起動）、
//! メニューからの停止・起動を管理役に伝える。トレイが終わっても speech.cpp は止めない。

use std::sync::mpsc;
use std::time::{Duration, Instant};

use mozu_server::UsageSession;
use speechcpp_client::Client;

use crate::tray::ServerState;
use crate::ui::UiHandle;

/// つながっているときに `/health` を確かめる間隔。
const HEALTH_INTERVAL: Duration = Duration::from_secs(30);
/// managed のとき、管理役の状態を確かめる間隔。
const POLL: Duration = Duration::from_secs(1);

/// トレイのメニューからの、speech.cpp の停止・起動の合図。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Stop,
    Start,
}

/// 見張りのスレッドを起動する。`session` は managed のときだけある。
/// `always_on` は、未使用でも止めない設定（`idle_timeout_secs = 0`）か。
pub fn spawn(
    client: Client,
    ui: UiHandle,
    session: Option<UsageSession>,
    always_on: bool,
    control: mpsc::Receiver<Control>,
) {
    std::thread::spawn(move || {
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
                let health = client.health();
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
                            tracing::info!("speech.cpp に接続しました ({})", client.base_url());
                        }
                        Err(e) => tracing::info!("speech.cpp: {state:?} ({e})"),
                    }
                    last = Some(state);
                    ui.server(state);
                }
                match failure {
                    Some(reason) if !notified => {
                        tracing::error!("speech.cpp を起動できません: {reason}");
                        ui.notify();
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
                        // 管理役がオフロード待機中なら利用開始の印で裏の speech.cpp を起こす
                        let _ = session.begin();
                    } else {
                        launch(session);
                    }
                }
            }
            next_health = Instant::now();
        }
    });
}

fn launch(session: &UsageSession) {
    if let Err(e) = session.launch() {
        tracing::error!("{e:#}");
    }
}
