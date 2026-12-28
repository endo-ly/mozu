//! 音声入力の後処理に使う LLM サーバー（llama.cpp の `llama-server`）の起動のしかた。
//! 設定は `[dictation.postprocess.server]`。

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, ensure};
use mozu_config::LlmServerConfig;

use crate::{Engine, Spec, find_in_path, host_port};

/// 文脈の長さ。発話 1 回分の校正に足りる大きさにして、VRAM を抑える
/// （指定しないと、モデルの上限まで確保される）。設定の `args` で上書きできる。
const CONTEXT_SIZE: &str = "4096";

/// llama-server.exe を探す。設定の `exe` → 置き場の `llama\bin` → PATH の順。
fn find_exe(configured: &str) -> Option<PathBuf> {
    if !configured.is_empty() {
        let path = PathBuf::from(configured);
        return path.is_file().then_some(path);
    }
    mozu_config::data_dir()
        .ok()
        .map(|dir| dir.join("llama").join("bin").join("llama-server.exe"))
        .filter(|p| p.is_file())
        .or_else(|| find_in_path("llama-server.exe"))
}

/// 設定と接続先から、起動のしかたを決める。
pub fn spec(config: &LlmServerConfig, base_url: &str) -> anyhow::Result<Spec> {
    let exe = find_exe(&config.exe).ok_or_else(|| {
        anyhow!(
            "llama-server.exe が見つかりません。設定の [dictation.postprocess.server] exe に場所を書いてください"
        )
    })?;
    let model = Path::new(&config.model_path);
    ensure!(
        model.is_file(),
        "LLM のモデルがありません: {}（設定の [dictation.postprocess.server] model_path を確かめてください）",
        model.display()
    );
    let log = mozu_config::data_dir()?.join("logs").join("llm.log");
    build(config, base_url, exe, log)
}

fn build(
    config: &LlmServerConfig,
    base_url: &str,
    exe: PathBuf,
    log: PathBuf,
) -> anyhow::Result<Spec> {
    let (host, port) = host_port(base_url)?;
    let mut args: Vec<OsString> = vec![
        "--model".into(),
        config.model_path.clone().into(),
        "--host".into(),
        host.into(),
        "--port".into(),
        port.to_string().into(),
        "--ctx-size".into(),
        CONTEXT_SIZE.into(),
        "--parallel".into(),
        "1".into(),
    ];
    // 同じ指定は後ろが優先されるので、設定の args で上書きできる
    args.extend(config.args.iter().map(OsString::from));
    Ok(Spec {
        engine: Engine::Llm,
        exe,
        args,
        envs: Vec::new(),
        log,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_follow_config_and_backend_address_is_replaced() {
        let config = LlmServerConfig {
            model_path: r"C:\models\a b.gguf".into(),
            args: vec!["--ctx-size".into(), "8192".into()],
            ..Default::default()
        };
        let spec = build(
            &config,
            "http://[::1]:8013",
            PathBuf::from("llama-server.exe"),
            PathBuf::from("llm.log"),
        )
        .unwrap()
        .for_backend(50000);
        assert_eq!(
            spec.args,
            [
                "--model",
                r"C:\models\a b.gguf",
                "--host",
                "127.0.0.1",
                "--port",
                "50000",
                "--ctx-size",
                "4096",
                "--parallel",
                "1",
                "--ctx-size",
                "8192"
            ]
        );
    }

    #[test]
    fn missing_model_is_reported_before_start() {
        let config = LlmServerConfig {
            exe: std::env::current_exe().unwrap().display().to_string(),
            model_path: "no-such-model.gguf".into(),
            ..Default::default()
        };
        let error = spec(&config, "http://127.0.0.1:8013").unwrap_err();
        assert!(error.to_string().contains("no-such-model.gguf"), "{error}");
    }
}
