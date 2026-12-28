//! `mozu doctor` — 動かすのに必要なものがそろっているかを確かめ、足りないものの直し方を示す。

use std::process::{Command, Stdio};

use mozu_config::Config;
use mozu_server::{Engine, ManagedEngine, speech};
use speechcpp_client::Client;

enum Level {
    Ok,
    /// なくても動くが、一部の機能が使えない。
    Warn,
    Fail,
}

struct Check {
    level: Level,
    label: &'static str,
    detail: String,
    /// 直し方。
    hint: Option<String>,
}

impl Check {
    fn ok(label: &'static str, detail: impl Into<String>) -> Self {
        Self {
            level: Level::Ok,
            label,
            detail: detail.into(),
            hint: None,
        }
    }

    fn warn(label: &'static str, detail: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            level: Level::Warn,
            label,
            detail: detail.into(),
            hint: Some(hint.into()),
        }
    }

    fn fail(label: &'static str, detail: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            level: Level::Fail,
            label,
            detail: detail.into(),
            hint: Some(hint.into()),
        }
    }
}

/// 確かめた結果を表示する。直すべきものがあれば `false`。
pub fn run() -> bool {
    let mut checks = Vec::new();

    let config = match mozu_config::load() {
        Ok(config) => {
            let path = mozu_config::config_path().map(|p| p.display().to_string());
            checks.push(Check::ok("設定", path.unwrap_or_default()));
            config
        }
        Err(e) => {
            checks.push(Check::fail(
                "設定",
                format!("{e:#}"),
                "設定ファイルを直すか、消して作り直させてください",
            ));
            Config::default()
        }
    };

    let url = match config.server.base_url() {
        Ok(url) => url,
        Err(e) => {
            checks.push(Check::fail(
                "接続先",
                format!("{e:#}"),
                "`mozu config` で server.url を直してください",
            ));
            return print(&checks);
        }
    };
    let client = Client::new(url, config.request_timeout());
    let server_up = client.health().is_ok();
    checks.extend(check_server(&config, &client, server_up));
    if server_up {
        checks.extend(check_models(&config, &client));
    }
    checks.push(check_llm(&config));
    checks.push(check_device(
        "マイク",
        mozu_audio::list_inputs(),
        &config.dictation.input_device,
        "Windows の設定でマイクを有効にし、`mozu devices` で名前を確かめる",
    ));
    checks.push(check_device(
        "スピーカー",
        mozu_audio::list_outputs(),
        &config.speech.output_device,
        "Windows の設定で出力デバイスを確かめる",
    ));
    checks.push(check_ffmpeg());

    print(&checks)
}

fn print(checks: &[Check]) -> bool {
    let mut healthy = true;
    for check in checks {
        let mark = match check.level {
            Level::Ok => "[OK]  ",
            Level::Warn => "[注意]",
            Level::Fail => {
                healthy = false;
                "[NG]  "
            }
        };
        println!("{mark} {}: {}", check.label, check.detail);
        if let Some(hint) = &check.hint {
            println!("       → {hint}");
        }
    }
    println!();
    if healthy {
        println!("問題ありません");
    } else {
        println!("[NG] の項目を直してください");
    }
    healthy
}

fn check_server(config: &Config, client: &Client, server_up: bool) -> Vec<Check> {
    let exe = speech::find_exe(&config.server.exe);
    let mut checks = Vec::new();

    if server_up {
        checks.push(Check::ok(
            "speech.cpp のサーバー",
            format!("応答あり ({})", client.base_url()),
        ));
    } else {
        let detail = format!("応答がありません ({})", client.base_url());
        checks.push(match (&exe, config.server.managed) {
            (None, _) => Check::fail(
                "speech.cpp のサーバー",
                detail,
                "speech.cpp が見つかりません。mozu のフォルダで `pwsh scripts\\setup-speech.ps1` を実行してください",
            ),
            (Some(_), true) => Check::fail(
                "speech.cpp のサーバー",
                detail,
                "`mozu server start` で起動してください。起動しなければ、設定ファイルと同じ場所の logs\\speech.log と logs\\server.log を確かめてください",
            ),
            (Some(_), false) => Check::fail(
                "speech.cpp のサーバー",
                detail,
                "設定の [server] managed を true にして `mozu server start` を実行するか、自分で `speech serve` を起動してください",
            ),
        });
    }

    if config.server.managed || !server_up {
        checks.push(match &exe {
            Some(path) => {
                let version = speech::version(path).unwrap_or_else(|e| format!("({e:#})"));
                Check::ok("speech.exe", format!("{} — {version}", path.display()))
            }
            None => Check::warn(
                "speech.exe",
                "見つかりません",
                "`pwsh scripts\\setup-speech.ps1` で入れられます",
            ),
        });
    } else {
        checks.push(Check::ok(
            "speech.exe",
            "外部サーバーに接続中（mozu からは起動しません）",
        ));
    }
    if config.server.managed && !server_up {
        match speech::spec(&config.server, client.base_url()) {
            Ok(spec) => checks.push(Check::ok("起動のしかた", spec.command_line())),
            Err(e) => checks.push(Check::fail(
                "起動のしかた",
                format!("{e:#}"),
                "`mozu config` で [server] の設定を確かめてください",
            )),
        }
    }
    checks
}

/// 音声入力の後処理の LLM が使えるか。
fn check_llm(config: &Config) -> Check {
    const LABEL: &str = "LLM 校正";
    const SETTING: &str =
        "`mozu config` で [dictation.postprocess.server] の設定を確かめてください";
    let postprocess = &config.dictation.postprocess;
    let address = match postprocess.socket_address() {
        Ok(Some(address)) if postprocess.enabled => address,
        Ok(_) => return Check::ok(LABEL, "使わない設定です"),
        Err(e) => return Check::fail(LABEL, format!("{e:#}"), SETTING),
    };
    let engine = match ManagedEngine::from_config(Engine::Llm, config) {
        Ok(Some(engine)) => engine,
        Ok(None) => {
            return match mozu_server::reachable(&address) {
                Ok(()) => Check::ok(LABEL, format!("外部サーバーに接続できます ({address})")),
                Err(_) => Check::fail(
                    LABEL,
                    format!("LLM サーバーにつながりません ({address})"),
                    "設定の [dictation.postprocess.server] managed を true にして mozu に任せるか、自分で LLM サーバーを起動してください",
                ),
            };
        }
        Err(e) => return Check::fail(LABEL, format!("{e:#}"), SETTING),
    };
    let session = engine.session();
    if engine.healthy() {
        return Check::ok(LABEL, format!("応答あり ({})", engine.base_url()));
    }
    if session.paused() {
        return Check::warn(
            LABEL,
            "手動で止めています",
            "`mozu server start` で起動できます",
        );
    }
    let spec = match engine.spec(config) {
        Ok(spec) => spec,
        Err(e) => return Check::fail(LABEL, format!("{e:#}"), SETTING),
    };
    match session.failure() {
        Some(reason) => Check::fail(
            LABEL,
            reason,
            "logs\\llm.log と logs\\server.log を確かめ、`mozu server start llm` で起動し直してください",
        ),
        None => Check::ok(
            LABEL,
            format!("待機中（使うと起動します）: {}", spec.command_line()),
        ),
    }
}

/// 合成・認識のモデルがあるか、設定の声が使えるか。
fn check_models(config: &Config, client: &Client) -> Vec<Check> {
    let models = match client.models() {
        Ok(models) => models,
        Err(e) => {
            return vec![Check::fail(
                "モデル",
                format!("一覧を取れません: {e}"),
                "speech.cpp のバージョンを確かめてください",
            )];
        }
    };
    let mut checks = Vec::new();
    if let Some(version) = models
        .iter()
        .map(|m| m.version.trim())
        .find(|v| !v.is_empty())
    {
        checks.push(Check::ok(
            "サーバーのバージョン",
            format!("speech.cpp {version}"),
        ));
    }
    for (task, label, example) in [
        (
            "recognition",
            "認識モデル",
            mozu_config::DEFAULT_RECOGNITION_MODEL,
        ),
        (
            "synthesis",
            "合成モデル",
            mozu_config::DEFAULT_SYNTHESIS_MODEL,
        ),
    ] {
        let names: Vec<_> = models
            .iter()
            .filter(|m| m.task == task)
            .map(|m| m.id.as_str())
            .collect();
        checks.push(if names.is_empty() {
            Check::warn(
                label,
                "載っていないため、この機能は使えません",
                format!("`speech serve` に {example} を足してください（設定の [server] models）"),
            )
        } else {
            Check::ok(label, names.join(", "))
        });
    }

    let voices: Vec<_> = models
        .iter()
        .filter(|m| m.task == "synthesis")
        .flat_map(|m| m.voices.iter().map(|v| v.name.as_str()))
        .collect();
    let voice = config.speech.voice.as_str();
    if !voices.is_empty() {
        checks.push(if voices.contains(&voice) {
            Check::ok("声", format!("{voice}（使える声: {}）", voices.join(", ")))
        } else {
            Check::fail(
                "声",
                format!("設定の声「{voice}」がありません（使える声: {}）", voices.join(", ")),
                "設定の speech.voice を直すか、声のファイルを設定ファイルと同じ場所の voices\\ に置いて speech.cpp を起動し直してください",
            )
        });
    }
    checks
}

fn check_device(
    label: &'static str,
    list: anyhow::Result<Vec<String>>,
    configured: &str,
    hint: &str,
) -> Check {
    match list {
        Ok(names) if !names.is_empty() => {
            let shown = names.iter().find(|name| {
                if configured.is_empty() {
                    name.contains("(既定)")
                } else {
                    name.to_lowercase().contains(&configured.to_lowercase())
                }
            });
            match shown {
                Some(name) => Check::ok(label, name.clone()),
                None => Check::fail(
                    label,
                    format!("指定したデバイスがありません（空は既定）: {configured}"),
                    hint,
                ),
            }
        }
        Ok(_) => Check::fail(label, "見つかりません", hint),
        Err(e) => Check::fail(label, format!("{e:#}"), hint),
    }
}

fn check_ffmpeg() -> Check {
    let found = Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if found {
        Check::ok("FFmpeg", "見つかりました")
    } else {
        Check::warn(
            "FFmpeg",
            "見つかりません",
            "`mozu transcribe` で WAV 以外のファイルを使うときに必要です（`winget install Gyan.FFmpeg`）",
        )
    }
}
