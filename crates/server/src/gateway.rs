//! オンデマンド起動ゲートウェイ。
//!
//! 管理役（`mozu server run`）が設定ポート（例: `127.0.0.1:8012`）を保持し続け、
//! アイドル時は裏のエンジン（`speech.exe` など）だけを終了させて VRAM を解放する。
//! `GET /health` ではエンジンを起こさず状態を返し、実処理リクエストが来たときだけ
//! エンジンを自動起動して透過的に転送する。

use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::{UsageSession, host_port};

/// HTTP リクエストヘッダーの読み込み上限。
const MAX_HEADER_BYTES: usize = 64 * 1024;
/// ゲートウェイがエンジンの起動を待つ上限。
const WAKE_TIMEOUT: Duration = Duration::from_secs(120);
/// ヘッダー読み込みのタイムアウト。
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// 裏のエンジンの状態。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorkerPhase {
    /// オフロード中（VRAM 解放済み・HTTP 受付のみ待機）。
    Sleeping,
    /// エンジンを起動して応答待ち中。
    Starting,
    /// エンジンが稼働中で応答可能。
    Running { port: u16 },
    /// 起動に失敗した。
    Failed(String),
    /// 手動停止・終了中。
    Stopped,
}

#[derive(Debug)]
struct Inner {
    phase: WorkerPhase,
    wake_requested: bool,
}

/// スーパーバイザと HTTP 受付スレッド群で共有する状態。
#[derive(Clone)]
pub(crate) struct SharedState {
    inner: Arc<(Mutex<Inner>, Condvar)>,
}

impl SharedState {
    pub fn new(initial: WorkerPhase) -> Self {
        Self {
            inner: Arc::new((
                Mutex::new(Inner {
                    phase: initial,
                    wake_requested: false,
                }),
                Condvar::new(),
            )),
        }
    }

    pub fn phase(&self) -> WorkerPhase {
        self.inner
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .phase
            .clone()
    }

    pub fn set_phase(&self, phase: WorkerPhase) {
        let mut guard = self.inner.0.lock().unwrap_or_else(|e| e.into_inner());
        guard.phase = phase;
        self.inner.1.notify_all();
    }

    pub fn take_wake_request(&self) -> bool {
        let mut guard = self.inner.0.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut guard.wake_requested)
    }

    /// 裏のエンジンが稼働中になるまで待つ。スリープ中なら起動を要求する。
    fn ensure_running(&self, name: &str, timeout: Duration) -> Result<u16, String> {
        let deadline = Instant::now() + timeout;
        let mut guard = self.inner.0.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            match &guard.phase {
                WorkerPhase::Running { port } => return Ok(*port),
                WorkerPhase::Sleeping => {
                    guard.wake_requested = true;
                    self.inner.1.notify_all();
                }
                WorkerPhase::Starting => {}
                WorkerPhase::Failed(reason) => return Err(reason.clone()),
                WorkerPhase::Stopped => return Err(format!("{name} は停止中です")),
            }
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(format!("{name} の起動を待ちきれませんでした"));
            };
            let (next, _) = self
                .inner
                .1
                .wait_timeout(guard, remaining.min(Duration::from_millis(200)))
                .unwrap_or_else(|e| e.into_inner());
            guard = next;
        }
    }
}

/// 受付スレッドを起動する。`state` が `Stopped` になると自動で抜ける。
pub(crate) fn spawn(
    listener: TcpListener,
    state: SharedState,
    session: UsageSession,
) -> std::thread::JoinHandle<()> {
    let _ = listener.set_nonblocking(true);
    std::thread::spawn(move || {
        loop {
            if matches!(state.phase(), WorkerPhase::Stopped) {
                break;
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    let state = state.clone();
                    let session = session.clone();
                    std::thread::spawn(move || handle_client(stream, &state, &session));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => {
                    tracing::warn!("ゲートウェイの接続受付に失敗しました: {e}");
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        }
    })
}

/// 内部ポートの `/health` が 200 を返すか軽く確かめる。
pub(crate) fn probe_backend_health(port: u16) -> bool {
    probe_health(SocketAddr::from(([127, 0, 0, 1], port)))
}

fn probe_health(address: SocketAddr) -> bool {
    let Ok(mut stream) = TcpStream::connect_timeout(&address, Duration::from_millis(500)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    if stream
        .write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut buf = [0u8; 64];
    let Ok(n) = stream.read(&mut buf) else {
        return false;
    };
    let head = String::from_utf8_lossy(&buf[..n]);
    head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.0 200")
}

/// 接続先（自分の PC）のエンジンが使える状態か。待機中・起動中は `false`。
pub(crate) fn healthy(base_url: &str) -> bool {
    host_port(base_url).is_ok_and(|address| {
        address
            .to_socket_addrs()
            .is_ok_and(|mut addresses| addresses.any(probe_health))
    })
}

/// 空いているローカルポートを 1 つ確保して返す。
pub(crate) fn pick_free_port() -> io::Result<u16> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    Ok(listener.local_addr()?.port())
}

fn handle_client(mut client: TcpStream, state: &SharedState, session: &UsageSession) {
    let _ = client.set_nonblocking(false);
    let _ = client.set_read_timeout(Some(HEADER_READ_TIMEOUT));

    let Ok((head_bytes, body_prefix)) = read_http_head(&mut client) else {
        return;
    };
    let _ = client.set_read_timeout(None);

    let head_str = String::from_utf8_lossy(&head_bytes);
    let Some((method, target)) = parse_request_line(&head_str) else {
        let _ = send_simple_response(
            &mut client,
            400,
            "Bad Request",
            None,
            "不正なリクエストです",
            false,
        );
        return;
    };

    let name = session.engine().name();
    let head_only = method == "HEAD";
    // `/health` では裏のエンジンを起こさない（トレイの定期監視でオフロードを妨げないため）
    if matches!(method, "GET" | "HEAD") && (target == "/health" || target.starts_with("/health?")) {
        match state.phase() {
            WorkerPhase::Running { port } => {
                if let Ok(backend) = connect_backend(port) {
                    let rewritten = rewrite_connection_close(&head_bytes);
                    relay(client, backend, &rewritten, &body_prefix);
                } else {
                    let _ = send_simple_response(
                        &mut client,
                        503,
                        "Service Unavailable",
                        Some("starting"),
                        &format!("{name} に接続できません"),
                        head_only,
                    );
                }
            }
            WorkerPhase::Sleeping => {
                let _ = send_simple_response(
                    &mut client,
                    503,
                    "Service Unavailable",
                    Some("sleeping"),
                    &format!("{name} は待機中（オフロード中）です"),
                    head_only,
                );
            }
            WorkerPhase::Starting => {
                let _ = send_simple_response(
                    &mut client,
                    503,
                    "Service Unavailable",
                    Some("starting"),
                    &format!("{name} を起動しています"),
                    head_only,
                );
            }
            WorkerPhase::Failed(reason) => {
                let _ = send_simple_response(
                    &mut client,
                    503,
                    "Service Unavailable",
                    Some("failed"),
                    &reason,
                    head_only,
                );
            }
            WorkerPhase::Stopped => {
                let _ = send_simple_response(
                    &mut client,
                    503,
                    "Service Unavailable",
                    Some("stopped"),
                    &format!("{name} は停止中です"),
                    head_only,
                );
            }
        }
        return;
    }

    // 実処理リクエスト：利用中ガードを取得し、スリープ中なら裏のエンジンを起動して待つ
    let _guard = match session.begin() {
        Ok(guard) => guard,
        Err(e) => {
            let _ = send_simple_response(
                &mut client,
                503,
                "Service Unavailable",
                Some("stopped"),
                &format!("{e:#}"),
                head_only,
            );
            return;
        }
    };

    let port = match state.ensure_running(name, WAKE_TIMEOUT) {
        Ok(port) => port,
        Err(reason) => {
            let _ = send_simple_response(
                &mut client,
                503,
                "Service Unavailable",
                Some("failed"),
                &reason,
                head_only,
            );
            return;
        }
    };

    let Ok(backend) = connect_backend(port) else {
        let _ = send_simple_response(
            &mut client,
            502,
            "Bad Gateway",
            None,
            &format!("{name} に接続できません"),
            head_only,
        );
        return;
    };

    let rewritten = rewrite_connection_close(&head_bytes);
    relay(client, backend, &rewritten, &body_prefix);
}

fn connect_backend(port: u16) -> io::Result<TcpStream> {
    let stream = TcpStream::connect_timeout(
        &SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_secs(5),
    )?;
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

/// `\r\n\r\n` までを読み込み、`(ヘッダー部, 同時に読まれたボディ先頭)` を返す。
fn read_http_head(stream: &mut TcpStream) -> io::Result<(Vec<u8>, Vec<u8>)> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 2048];
    loop {
        if let Some(pos) = find_header_end(&buf) {
            let body = buf.split_off(pos);
            return Ok((buf, body));
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP ヘッダーが大きすぎます",
            ));
        }
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "接続が閉じました",
            ));
        }
        buf.extend_from_slice(&chunk[..n]);
    }
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n").map(|i| i + 4)
}

fn parse_request_line(head: &str) -> Option<(&str, &str)> {
    let first = head.lines().next()?;
    let mut parts = first.split_whitespace();
    let method = parts.next()?;
    let target = parts.next()?;
    Some((method, target))
}

/// WebSocket 以外の HTTP リクエストに `Connection: close` を付与し、
/// 応答完了と同時に接続を閉じて `UsageGuard` が確実に解放されるようにする。
fn rewrite_connection_close(head: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(head);
    let trimmed = text.trim_end_matches("\r\n");
    let lines: Vec<&str> = trimmed.split("\r\n").collect();
    let is_upgrade = lines.iter().skip(1).any(|line| {
        line.split_once(':')
            .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case("upgrade"))
    });
    if is_upgrade {
        return head.to_vec();
    }
    let mut out = String::with_capacity(head.len() + 24);
    if let Some((first, rest)) = lines.split_first() {
        out.push_str(first);
        out.push_str("\r\n");
        for line in rest {
            if line
                .split_once(':')
                .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case("connection"))
            {
                continue;
            }
            out.push_str(line);
            out.push_str("\r\n");
        }
        out.push_str("Connection: close\r\n\r\n");
    }
    out.into_bytes()
}

fn send_simple_response(
    stream: &mut TcpStream,
    status: u16,
    reason: &str,
    mozu_state: Option<&str>,
    message: &str,
    head_only: bool,
) -> io::Result<()> {
    let body = serde_json::json!({ "error": { "message": message } }).to_string();
    let state_header = mozu_state
        .map(|s| format!("X-Mozu-State: {s}\r\n"))
        .unwrap_or_default();
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\n\
         Content-Type: application/json\r\n\
         {state_header}\
         Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(response.as_bytes())?;
    if !head_only {
        stream.write_all(body.as_bytes())?;
    }
    stream.flush()
}

fn relay(client: TcpStream, mut backend: TcpStream, head: &[u8], body_prefix: &[u8]) {
    if backend.write_all(head).is_err() || backend.write_all(body_prefix).is_err() {
        let _ = client.shutdown(Shutdown::Both);
        let _ = backend.shutdown(Shutdown::Both);
        return;
    }

    let Ok(mut client_read) = client.try_clone() else {
        return;
    };
    let Ok(mut client_write) = client.try_clone() else {
        return;
    };
    let Ok(mut backend_read) = backend.try_clone() else {
        return;
    };
    let mut backend_write = backend;

    std::thread::scope(|scope| {
        let c2b = scope.spawn(move || {
            let res = io::copy(&mut client_read, &mut backend_write);
            match res {
                Ok(_) => {
                    let _ = backend_write.shutdown(Shutdown::Write);
                }
                Err(_) => {
                    let _ = backend_write.shutdown(Shutdown::Both);
                }
            }
        });
        let b2c = scope.spawn(move || {
            let _ = io::copy(&mut backend_read, &mut client_write);
            let _ = client_write.shutdown(Shutdown::Both);
            let _ = backend_read.shutdown(Shutdown::Both);
        });
        let _ = b2c.join();
        let _ = c2b.join();
    });
}
