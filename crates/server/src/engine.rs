//! mozu が管理するエンジンの種類と、設定との対応。

use std::sync::atomic::AtomicBool;
use std::time::Duration;

use mozu_config::Config;

use crate::{Spec, UsageSession, gateway, host, llm, speech};

/// mozu が管理するエンジン。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    /// 音声認識・音声合成（speech.cpp）。
    Speech,
    /// 音声入力の後処理に使う LLM（llama-server）。
    Llm,
}

impl Engine {
    pub const ALL: [Self; 2] = [Self::Speech, Self::Llm];

    /// 画面やログに出す名前。
    pub fn name(self) -> &'static str {
        match self {
            Self::Speech => "speech.cpp",
            Self::Llm => "llama-server",
        }
    }

    /// 管理役を起動するときの `mozu.exe` の引数。
    pub(crate) fn host_args(self) -> &'static str {
        match self {
            Self::Speech => "server run",
            Self::Llm => "server run llm",
        }
    }
}

/// `managed = true` のエンジン。設定の読み方の違いを吸収し、起動・待機・停止を同じ操作にする。
#[derive(Clone)]
pub struct ManagedEngine {
    engine: Engine,
    base_url: String,
    session: UsageSession,
}

impl ManagedEngine {
    /// 設定で mozu に任されていなければ `None`。
    pub fn from_config(engine: Engine, config: &Config) -> anyhow::Result<Option<Self>> {
        let base_url = match engine {
            Engine::Speech if config.server.managed => Some(config.server.base_url()?),
            Engine::Speech => None,
            Engine::Llm => config.dictation.postprocess.managed_base_url()?,
        };
        base_url
            .map(|base_url| {
                let session = UsageSession::new(engine, &base_url, config.request_timeout())?;
                Ok(Self {
                    engine,
                    base_url,
                    session,
                })
            })
            .transpose()
    }

    /// 設定で mozu に任されている、すべてのエンジン。
    pub fn all(config: &Config) -> anyhow::Result<Vec<Self>> {
        Engine::ALL
            .into_iter()
            .filter_map(|engine| Self::from_config(engine, config).transpose())
            .collect()
    }

    pub fn engine(&self) -> Engine {
        self.engine
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn session(&self) -> &UsageSession {
        &self.session
    }

    /// すぐに使える状態か。待機中・起動中は `false`（確かめても起こさない）。
    pub fn healthy(&self) -> bool {
        gateway::healthy(&self.base_url)
    }

    /// 利用中の印を保持したまま、使えるようになるまで待つ。
    pub fn wait_ready(&self, stop: &AtomicBool) -> anyhow::Result<bool> {
        self.session.wait_ready(stop, || self.healthy())
    }

    /// 起動のしかた。設定に足りないものがあればエラー。
    pub fn spec(&self, config: &Config) -> anyhow::Result<Spec> {
        match self.engine {
            Engine::Speech => speech::spec(&config.server, &self.base_url),
            Engine::Llm => llm::spec(&config.dictation.postprocess.server, &self.base_url),
        }
    }

    /// 管理役になる（`mozu server run`）。止められるまで戻らない。
    pub fn run_host(&self, config: &Config) -> anyhow::Result<()> {
        let idle_timeout_secs = match self.engine {
            Engine::Speech => config.server.idle_timeout_secs,
            Engine::Llm => config.dictation.postprocess.server.idle_timeout_secs,
        };
        host::run(
            &self.session,
            &self.base_url,
            || self.spec(config),
            || self.healthy(),
            Duration::from_secs(idle_timeout_secs),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_managed_engines_are_listed() {
        let engines = |config: &Config| -> Vec<Engine> {
            let all = ManagedEngine::all(config).unwrap();
            all.iter().map(ManagedEngine::engine).collect()
        };
        let mut config = Config::default();
        assert!(engines(&config).is_empty());
        config.dictation.postprocess.enabled = true;
        config.dictation.postprocess.server.managed = true;
        assert_eq!(engines(&config), [Engine::Llm]);
        config.server.managed = true;
        assert_eq!(engines(&config), Engine::ALL);
    }
}
