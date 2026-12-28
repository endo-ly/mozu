//! 裏で動かすエンジン（speech.cpp と、音声入力の後処理に使う LLM サーバー）の起動・管理。
//! それぞれの設定で `managed = true` のときだけ使う。
//!
//! エンジンはどのアプリにも属さない。持つのは画面のない管理役（`host`、`mozu server run`）で、
//! エンジンごとに 1 つずつ動く。片方が起動できなくても、もう片方には影響しない。
//! 各アプリは `UsageSession` で利用中の印を付け、応答がなければ管理役を起動して待つ。
//! 管理役が終わると（異常終了でも）エンジンも止まる。すでに応答があれば何もしない。
//!
//! 管理の仕組み（`host`・`gateway`・`usage`・`process`）は全エンジンで共通。
//! エンジンごとに違う「起動のしかた」だけを `speech` と `llm` が決め、設定との対応は
//! `ManagedEngine` が受け持つ。

use std::net::{TcpStream, ToSocketAddrs};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, anyhow, bail};

mod engine;
mod gateway;
mod host;
mod llm;
mod process;
pub mod speech;
mod usage;
pub use engine::{Engine, ManagedEngine};
pub use process::{Managed, Spec};
use usage::IdleTimer;
pub use usage::{UsageGuard, UsageSession};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// 利用者が用意したサーバー（`ホスト:ポート`）が接続を受け付けるか。要求は送らない。
pub fn reachable(address: &str) -> anyhow::Result<()> {
    let mut last = None;
    for address in address.to_socket_addrs()? {
        match TcpStream::connect_timeout(&address, Duration::from_secs(1)) {
            Ok(_) => return Ok(()),
            Err(e) => last = Some(e),
        }
    }
    Err(last.map_or_else(|| anyhow!("接続先が見つかりません"), Into::into))
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
}

/// 接続先の URL から、起動するときの host と port を取り出す。自分の PC のアドレスだけ許す
/// （他の PC のサーバーを、こちらから起動することはできない）。
pub(crate) fn host_port(base_url: &str) -> anyhow::Result<(String, u16)> {
    let rest = base_url
        .strip_prefix("http://")
        .ok_or_else(|| anyhow!("managed は http:// の接続先にだけ使えます: {base_url}"))?;
    let authority = rest.split('/').next().unwrap_or(rest);
    let (host, port) = authority
        .rsplit_once(':')
        .ok_or_else(|| anyhow!("接続先にポートがありません: {base_url}"))?;
    if !matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        bail!("managed は自分の PC（127.0.0.1）の接続先にだけ使えます: {base_url}");
    }
    let port = port
        .parse()
        .with_context(|| format!("ポートが数字ではありません: {base_url}"))?;
    Ok((host.trim_matches(['[', ']']).to_owned(), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_port_accepts_loopback_only() {
        assert_eq!(
            host_port("http://127.0.0.1:8012").unwrap(),
            ("127.0.0.1".into(), 8012)
        );
        assert_eq!(
            host_port("http://localhost:9000/").unwrap(),
            ("localhost".into(), 9000)
        );
        assert!(host_port("http://192.168.0.5:8012").is_err());
        assert!(host_port("https://127.0.0.1:8012").is_err());
        assert!(host_port("http://127.0.0.1").is_err());
    }
}
