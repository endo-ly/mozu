//! speech.cpp（`speech serve`）の起動のしかた。設定は `[server]`。

use std::ffi::OsString;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, anyhow};
use mozu_config::ServerConfig;

use crate::{CREATE_NO_WINDOW, Engine, Spec, find_in_path, host_port};

/// mozu が speech.cpp を入れる場所（`scripts\setup-speech.ps1` と同じ）。置き場の `speech`
fn install_dir() -> anyhow::Result<PathBuf> {
    Ok(mozu_config::data_dir()?.join("speech"))
}

/// 声の既定の置き場。置き場の `voices`
fn default_voices_dir() -> anyhow::Result<PathBuf> {
    Ok(mozu_config::data_dir()?.join("voices"))
}

/// speech.exe を探す。設定の `exe` → mozu が入れたもの → PATH の順。
pub fn find_exe(configured: &str) -> Option<PathBuf> {
    if !configured.is_empty() {
        let path = PathBuf::from(configured);
        return path.is_file().then_some(path);
    }
    let installed = install_dir().ok().map(|d| d.join("bin").join("speech.exe"));
    installed
        .filter(|p| p.is_file())
        .or_else(|| find_in_path("speech.exe"))
}

/// `speech --version` の 1 行目（例: "speech.cpp 0.8.3, C API 3.1"）。
pub fn version(exe: &Path) -> anyhow::Result<String> {
    let output = Command::new(exe)
        .arg("--version")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .with_context(|| format!("{} を実行できません", exe.display()))?;
    let text = String::from_utf8_lossy(&output.stdout);
    Ok(text.lines().next().unwrap_or_default().trim().to_owned())
}

/// 設定と接続先（`server.url`）から、起動のしかたを決める。
pub fn spec(config: &ServerConfig, base_url: &str) -> anyhow::Result<Spec> {
    let exe = find_exe(&config.exe).ok_or_else(|| {
        anyhow!(
            "speech.exe が見つかりません。`pwsh scripts\\setup-speech.ps1` で入れるか、\
             設定の [server] exe に場所を書いてください"
        )
    })?;
    validate_device(&exe, &config.device)?;
    validate_models(&exe, &config.models)?;
    let voices_dir = if config.voices_dir.is_empty() {
        default_voices_dir()?
    } else {
        PathBuf::from(&config.voices_dir)
    };
    let model_dir = if !config.model_dir.is_empty() {
        Some(PathBuf::from(&config.model_dir))
    } else if exe.starts_with(install_dir()?) {
        Some(install_dir()?.join("models"))
    } else {
        None
    };
    let log = mozu_config::data_dir()?.join("logs").join("speech.log");
    build(config, base_url, exe, &voices_dir, model_dir, log)
}

/// `model_dir` がなければ、モデルの置き場所は speech.cpp の既定に任せる。
fn build(
    config: &ServerConfig,
    base_url: &str,
    exe: PathBuf,
    voices_dir: &Path,
    model_dir: Option<PathBuf>,
    log: PathBuf,
) -> anyhow::Result<Spec> {
    let (host, port) = host_port(base_url)?;
    let mut args: Vec<OsString> = vec!["serve".into()];
    args.extend(config.models.iter().map(OsString::from));
    for (name, file) in voices(voices_dir) {
        let mut arg = OsString::from(format!("{name}="));
        arg.push(file);
        args.extend(["--add-voice".into(), arg]);
    }
    args.extend([
        "--host".into(),
        host.into(),
        "--port".into(),
        port.to_string().into(),
        "--device".into(),
        config.device.clone().into(),
    ]);
    Ok(Spec {
        engine: Engine::Speech,
        exe,
        args,
        envs: model_dir
            .map(|dir| ("SPEECH_MODEL_DIR", dir.into_os_string()))
            .into_iter()
            .collect(),
        log,
    })
}

/// 固定の別名か、実機の devices に出る名前だけを受け付ける。サーバーは起動しない。
fn validate_device(exe: &Path, device: &str) -> anyhow::Result<()> {
    if matches!(device, "auto" | "gpu" | "cpu") {
        return Ok(());
    }
    let output = Command::new(exe)
        .args(["devices", "--json"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()?;
    let value: serde_json::Value = serde_json::from_slice(&output.stdout)
        .context("speech devices --json の結果を読めません")?;
    anyhow::ensure!(
        output.status.success()
            && value["devices"].as_array().is_some_and(|items| items
                .iter()
                .any(|item| item["name"].as_str() == Some(device))),
        "server.device に対応するデバイスがありません: {device}"
    );
    Ok(())
}

/// `config.models` が `speech.exe` のカタログに存在するかを確かめる。
/// カタログを取得できない場合は判定を飛ばして起動側へ委ねる。
fn validate_models(exe: &Path, models: &[String]) -> anyhow::Result<()> {
    if models.is_empty() {
        return Ok(());
    }
    let Ok(output) = Command::new(exe)
        .args(["models", "--json"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return Ok(());
    };
    if !output.status.success() {
        return Ok(());
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&output.stdout) else {
        return Ok(());
    };
    let Some(supported) = collect_catalog_models(&value) else {
        return Ok(());
    };
    let unknown: Vec<&str> = models
        .iter()
        .map(String::as_str)
        .filter(|m| !supported.contains(*m))
        .collect();
    anyhow::ensure!(
        unknown.is_empty(),
        "server.models に speech.exe が対応していないモデルがあります: {}（`pwsh scripts\\setup-speech.ps1` で選び直すか、speech.cpp を更新してください）",
        unknown.join(", ")
    );
    Ok(())
}

fn collect_catalog_models(
    catalog: &serde_json::Value,
) -> Option<std::collections::HashSet<String>> {
    let items = catalog.get("models")?.as_array()?;
    if items.is_empty() {
        return None;
    }
    let mut names = std::collections::HashSet::new();
    for item in items {
        let Some(name) = item.get("name").and_then(serde_json::Value::as_str) else {
            continue;
        };
        names.insert(name.to_owned());
        if let Some(files) = item.get("files").and_then(serde_json::Value::as_array) {
            for file in files {
                if let Some(ty) = file.get("type").and_then(serde_json::Value::as_str) {
                    names.insert(format!("{name}:{ty}"));
                }
            }
        }
    }
    Some(names)
}

/// 声の置き場にあるファイルを、（声の名前, ファイル）にする。
/// `alice.voice.gguf` も `alice.wav` も、名前は `alice`。両方あるときは `.voice.gguf` を優先する。
fn voices(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: std::collections::BTreeMap<String, (bool, PathBuf)> =
        std::collections::BTreeMap::new();
    for path in entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.is_file())
    {
        let Some(file) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let lower = file.to_lowercase();
        let (name, is_gguf) = if lower.ends_with(".voice.gguf") {
            (&file[..file.len() - ".voice.gguf".len()], true)
        } else if lower.ends_with(".wav") {
            (&file[..file.len() - ".wav".len()], false)
        } else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        match found.get(name) {
            Some((existing_gguf, _)) if *existing_gguf && !is_gguf => {}
            _ => {
                found.insert(name.to_owned(), (is_gguf, path));
            }
        }
    }
    found.into_iter().map(|(n, (_, p))| (n, p)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Managed;
    use crate::process::tests::is_running;

    #[test]
    fn voices_are_named_after_files() {
        let dir = std::env::temp_dir().join(format!("mozu-voices-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for name in [
            "alice.voice.gguf",
            "alice.wav",
            "bob.WAV",
            "memo.txt",
            ".wav",
        ] {
            std::fs::write(dir.join(name), b"").unwrap();
        }
        let found = voices(&dir);
        std::fs::remove_dir_all(&dir).unwrap();
        let names: Vec<_> = found.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["alice", "bob"]);
        assert!(
            found[0]
                .1
                .file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with(".voice.gguf")
        );
    }

    /// 本物の speech.exe を、小さな検出モデルだけ・CPU・別ポートで起動して、`/health` が返ることを確かめる。
    /// （既存のサービスには触らない。speech.exe が PATH などにあるときだけ動かす）
    #[test]
    #[ignore = "speech.exe を起動する"]
    fn real_speech_serves_health() {
        use std::io::{Read, Write};
        let exe = find_exe("").expect("speech.exe が見つかりません");
        let spec = Spec {
            engine: Engine::Speech,
            exe,
            args: [
                "serve",
                "silero-vad",
                "--host",
                "127.0.0.1",
                "--port",
                "8099",
                "--device",
                "cpu",
            ]
            .map(OsString::from)
            .to_vec(),
            envs: Vec::new(),
            log: std::env::temp_dir().join("mozu-server-real-test.log"),
        };
        let mut managed = Managed::start(&spec).unwrap();
        let pid = managed.pid();
        let mut answer = String::new();
        for _ in 0..60 {
            assert!(managed.exited().is_none(), "speech.exe が終了しました");
            if let Ok(mut stream) = std::net::TcpStream::connect("127.0.0.1:8099") {
                stream
                    .write_all(b"GET /health HTTP/1.0\r\nHost: localhost\r\n\r\n")
                    .unwrap();
                stream.read_to_string(&mut answer).unwrap();
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        drop(managed);
        assert!(
            answer.starts_with("HTTP/1.0 200") || answer.starts_with("HTTP/1.1 200"),
            "{answer}"
        );
        assert!(!is_running(pid));
    }

    #[test]
    fn args_follow_config() {
        let config = ServerConfig::default();
        let spec = build(
            &config,
            "http://127.0.0.1:8012",
            PathBuf::from("speech.exe"),
            Path::new("no-such-dir"),
            None,
            PathBuf::from("speech.log"),
        )
        .unwrap();
        let args: Vec<_> = spec
            .args
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            [
                "serve",
                mozu_config::DEFAULT_SYNTHESIS_MODEL,
                mozu_config::DEFAULT_RECOGNITION_MODEL,
                "silero-vad",
                "--host",
                "127.0.0.1",
                "--port",
                "8012",
                "--device",
                "auto"
            ]
        );
    }

    #[test]
    fn collect_catalog_models_accepts_base_and_quant_names() {
        let json = serde_json::json!({
            "models": [
                {
                    "name": "cohere-transcribe-2.0",
                    "files": [{ "type": "q8_0" }, { "type": "f16" }]
                },
                {
                    "name": "silero-vad",
                    "files": [{ "type": "f32" }]
                }
            ]
        });
        let names = collect_catalog_models(&json).unwrap();
        assert!(names.contains("cohere-transcribe-2.0"));
        assert!(names.contains("cohere-transcribe-2.0:q8_0"));
        assert!(names.contains("cohere-transcribe-2.0:f16"));
        assert!(names.contains("silero-vad"));
        assert!(!names.contains("unknown-model"));
    }
}
