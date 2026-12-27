//! speech.cpp（`speech serve`）の起動・管理。設定の `[server] managed = true` のときだけ使う。
//!
//! speech.cpp はどのアプリにも属さない。持つのは画面のない管理役（`host`、`mozu server run`）で、
//! 各アプリは `UsageSession` で利用中の印を付け、応答がなければ管理役を起動して待つ。
//! 管理役が終わると（異常終了でも）speech.cpp も止まる。すでに応答があれば何もしない。

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};

use anyhow::{Context, anyhow, bail};
use mozu_config::ServerConfig;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::core::PCWSTR;

mod gateway;
pub mod host;
mod usage;
use usage::IdleTimer;
pub use usage::{UsageGuard, UsageSession};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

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

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|p| p.is_file())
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

/// 起動のしかた。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    pub exe: PathBuf,
    pub args: Vec<OsString>,
    /// `SPEECH_MODEL_DIR`。なければ speech.cpp の既定に任せる。
    pub model_dir: Option<PathBuf>,
    /// 標準出力・標準エラーの出力先。
    pub log: PathBuf,
}

impl Spec {
    /// 設定と接続先（`server.url`）から、起動のしかたを決める。
    pub fn new(config: &ServerConfig, base_url: &str) -> anyhow::Result<Self> {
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
        Self::build(config, base_url, exe, &voices_dir, model_dir, log)
    }

    /// 起動するコマンドの全体（ログと診断用）。
    pub fn command_line(&self) -> String {
        std::iter::once(self.exe.as_os_str())
            .chain(self.args.iter().map(OsString::as_os_str))
            .map(OsStr::to_string_lossy)
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// `--port` の値だけを差し替えた複製を返す（管理役が内部ポートで起動するときに使う）。
    pub(crate) fn with_port(&self, port: u16) -> Self {
        let mut cloned = self.clone();
        if let Some(pos) = cloned.args.iter().position(|a| a == "--port")
            && let Some(slot) = cloned.args.get_mut(pos + 1)
        {
            *slot = port.to_string().into();
        }
        cloned
    }

    fn build(
        config: &ServerConfig,
        base_url: &str,
        exe: PathBuf,
        voices_dir: &Path,
        model_dir: Option<PathBuf>,
        log: PathBuf,
    ) -> anyhow::Result<Self> {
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
        Ok(Self {
            exe,
            args,
            model_dir,
            log,
        })
    }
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

/// 接続先の URL から、起動するときの host と port を取り出す。自分の PC のアドレスだけ許す
/// （他の PC のサーバーを、こちらから起動することはできない）。
pub(crate) fn host_port(base_url: &str) -> anyhow::Result<(String, u16)> {
    let rest = base_url
        .strip_prefix("http://")
        .ok_or_else(|| anyhow!("[server] managed は http:// の接続先にだけ使えます: {base_url}"))?;
    let authority = rest.split('/').next().unwrap_or(rest);
    let (host, port) = authority
        .rsplit_once(':')
        .ok_or_else(|| anyhow!("接続先にポートがありません: {base_url}"))?;
    if !matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        bail!("[server] managed は自分の PC（127.0.0.1）の接続先にだけ使えます: {base_url}");
    }
    let port = port
        .parse()
        .with_context(|| format!("ポートが数字ではありません: {base_url}"))?;
    Ok((host.trim_matches(['[', ']']).to_owned(), port))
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

/// 起動した speech.cpp。捨てる（または管理役が終わる）と止まる。
pub struct Managed {
    child: Child,
    _job: Job,
}

impl Managed {
    pub fn start(spec: &Spec) -> anyhow::Result<Self> {
        let log = File::create(&spec.log)
            .with_context(|| format!("{} を作れません", spec.log.display()))?;
        let mut command = Command::new(&spec.exe);
        command
            .args(&spec.args)
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log)
            .creation_flags(CREATE_NO_WINDOW);
        // 相対パスの exe は親が空になるので、その場合は作業フォルダを変えない
        if let Some(dir) = spec.exe.parent().filter(|d| !d.as_os_str().is_empty()) {
            command.current_dir(dir);
        }
        if let Some(dir) = &spec.model_dir {
            command.env("SPEECH_MODEL_DIR", dir);
        }
        let mut child = command
            .spawn()
            .with_context(|| format!("{} を起動できません", spec.exe.display()))?;
        // 管理役が落ちても、speech.cpp だけが残らないようにする
        let job = match Job::new().and_then(|job| job.assign(&child).map(|()| job)) {
            Ok(job) => job,
            Err(e) => {
                let _ = child.kill();
                return Err(e.context("speech.cpp を管理役に結び付けられません"));
            }
        };
        tracing::info!("speech.cpp を起動しました: {}", spec.command_line());

        Ok(Self { child, _job: job })
    }

    /// 終わっていれば、その終わり方。
    pub fn exited(&mut self) -> Option<ExitStatus> {
        self.child.try_wait().ok().flatten()
    }
}

impl Drop for Managed {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        tracing::info!("speech.cpp を止めました");
    }
}

/// 持ち主が閉じると、中のプロセスをすべて終わらせるジョブオブジェクト。
struct Job(HANDLE);

// ハンドルは、閉じるまで持ち主のスレッドだけが使う
unsafe impl Send for Job {}

impl Job {
    fn new() -> anyhow::Result<Self> {
        unsafe {
            let handle = CreateJobObjectW(None, PCWSTR::null())?;
            let job = Self(handle);
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                handle,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )?;
            Ok(job)
        }
    }

    fn assign(&self, child: &Child) -> anyhow::Result<()> {
        unsafe { AssignProcessToJobObject(self.0, HANDLE(child.as_raw_handle()))? };
        Ok(())
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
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

    /// 本物の speech.cpp ではなく ping で、起動して捨てると止まることを確かめる。
    #[test]
    fn managed_process_stops_on_drop() {
        let spec = Spec {
            exe: PathBuf::from("ping.exe"),
            args: vec!["-t".into(), "127.0.0.1".into()],
            model_dir: None,
            log: std::env::temp_dir().join(format!("mozu-server-test-{}.log", std::process::id())),
        };
        let mut managed = Managed::start(&spec).unwrap();
        let pid = managed.child.id();
        assert!(managed.exited().is_none());
        assert!(is_running(pid));
        drop(managed);
        let _ = std::fs::remove_file(&spec.log);
        assert!(!is_running(pid));
    }

    /// 本物の speech.exe を、小さな検出モデルだけ・CPU・別ポートで起動して、`/health` が返ることを確かめる。
    /// （既存のサービスには触らない。speech.exe が PATH などにあるときだけ動かす）
    #[test]
    #[ignore = "speech.exe を起動する"]
    fn real_speech_serves_health() {
        use std::io::{Read, Write};
        let exe = find_exe("").expect("speech.exe が見つかりません");
        let spec = Spec {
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
            model_dir: None,
            log: std::env::temp_dir().join("mozu-server-real-test.log"),
        };
        let mut managed = Managed::start(&spec).unwrap();
        let pid = managed.child.id();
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

    fn is_running(pid: u32) -> bool {
        let output = Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).contains(&pid.to_string())
    }

    #[test]
    fn args_follow_config() {
        let config = ServerConfig::default();
        let spec = Spec::build(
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
