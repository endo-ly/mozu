//! mozu の設定。`mozu-tray` と `mozu` コマンドで共有する。
//!
//! 置き場は [`data_dir`] が決める（配布版は `%APPDATA%\mozu`、リポジトリでは `data\`）。
//!
//! - `config.toml` — 使い方の好み（声、速さ、マイク、言語など）
//! - `readings.toml` — 読み方の辞書（英単語 → カタカナ）
//! - `vocabulary.toml` — 音声入力の後処理辞書（決定的置換・固有名詞ヒント）
//!
//! `config.toml` は、なければ説明付きのひな形を書き出す（辞書の読み込みは `mozu-speak` / `mozu-transcribe`）。

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, ensure};
use serde::Deserialize;

/// 既定の合成モデル。ひな形の `concat!` でも使うためマクロにする。
macro_rules! default_synthesis_model {
    () => {
        "irodori-tts-v5-pdd4"
    };
}

/// 既定の認識モデル。ひな形の `concat!` でも使うためマクロにする。
macro_rules! default_recognition_model {
    () => {
        "cohere-transcribe-2.0"
    };
}

/// 既定の合成モデル（speech.cpp のカタログ名）。
pub const DEFAULT_SYNTHESIS_MODEL: &str = default_synthesis_model!();

/// 既定の認識モデル（speech.cpp のカタログ名）。
pub const DEFAULT_RECOGNITION_MODEL: &str = default_recognition_model!();

/// 初回に書き出す設定ファイル。値は `Config::default()` と一致させる（テストで確認）。
const CONFIG_TEMPLATE: &str = concat!(
    r#"# mozu の設定（mozu-tray と mozu コマンドで共有）。変更したら mozu-tray を起動し直す。
# [server] と [dictation.postprocess.server] を変えたときは `mozu server restart` も行う。
# 設定を開くには `mozu config`
# 診断は `mozu doctor`

# speech.cpp の応答を待つ上限（秒）
request_timeout_secs = 120

# 開始・終了・失敗の効果音
sounds = true

[speech]
# 読み上げの声。一覧は `mozu voices`。"none" は声の指定なし。
# 声を足すには、このファイルと同じ場所の voices\ に参照音声（.wav）か声のファイル（.voice.gguf）を置く（[server] managed のとき）
voice = "none"

# 話す速さ。Irodori-TTS v5 は 1.0 が基本（1.0 より上げると文末が切れやすい）。速さを変えるなら下の instructions を使う
speed = 1.0

# 話し方の指示（例: "落ち着いた自然な話し方"）。Irodori-TTS v5 などで効く。空なら送らない
instructions = ""

# 出力デバイス名の一部（大文字小文字は区別しない）。空なら Windows の既定。一覧は `mozu devices`
output_device = ""

[server]
# speech.cpp の接続先
url = "http://127.0.0.1:8012"

# true にすると、mozu が speech.cpp（speech serve）を起動・管理する。`mozu server start` / `stop` / `restart` で操作できる。
# すでに応答があれば起動しない（Windows サービスなどで動かしているなら false のままでよい）。
# `pwsh scripts\setup-speech.ps1 -EnableManaged` で有効にできる
managed = false

# 未使用で自動停止するまでの秒数。1800 = 30 分。0 は自動停止しない（managed のときだけ）
idle_timeout_secs = 1800

# speech.exe の場所。空なら、このファイルと同じ場所の speech\bin\ → PATH の順に探す
exe = ""

# モデルの置き場所（SPEECH_MODEL_DIR）。空なら、mozu が入れた speech.cpp は speech\models、それ以外は speech.cpp の既定
model_dir = ""

# 起動するモデル（合成・認識・検出を 1 つずつ）。初めて使うときに自動で取得される
models = [""#,
    default_synthesis_model!(),
    r#"", ""#,
    default_recognition_model!(),
    r#"", "silero-vad"]

# 動かす先。auto（最初の GPU、なければ CPU）/ gpu / cpu / speech devices に出る名前
device = "auto"

# 声の置き場。空なら、このファイルと同じ場所の voices\
voices_dir = ""

[dictation]
# 認識する言語。"auto" でサーバー側の自動判定
language = "ja"

# 固有名詞や表記のヒント（例: "OpenAI, GitHub"）。空なら送らない
prompt = ""

# 入力デバイス名の一部（大文字小文字は区別しない）。空なら Windows の既定。一覧は `mozu devices`
input_device = ""

# これより短い押し方は誤操作として捨てる（ミリ秒）
min_hold_ms = 300

# 1回の録音の上限（秒）。超えた分は捨てる
max_record_secs = 300

# 貼り付けてから元のクリップボードに戻すまでの待ち時間（ミリ秒）
paste_restore_delay_ms = 300

# 直前の録音を、このファイルと同じ場所の dictation-last.wav に残す（調べもの用）
keep_last_wav = false

[dictation.postprocess]
# 音声認識のあとに、辞書置換や OpenAI 互換 LLM で誤変換・固有名詞を補正する
enabled = false

# OpenAI 互換サーバーの URL（例: llama-server や LM Studio）。空なら vocabulary.toml の [replace] だけ適用する
url = "http://127.0.0.1:8013"

# モデル名。空なら "default" を送る（llama-server など単一モデルサーバーでは空のままでよい）
model = ""

# 認証キーを読む環境変数名（例: "OPENAI_API_KEY"）。ローカルサーバーでは空のままでよい
api_key_env = ""

# 応答を待つ上限（ミリ秒）。超えたら元の文字起こし結果をそのまま使う
timeout_ms = 3000

# 思考モード対応ローカルサーバー（llama.cpp 等）で思考トークンを切り替える拡張指定。
# 未指定なら送信しない（OpenAI 標準 API 互換）。思考を切る場合は false を指定する
# enable_thinking = false

# この文字数未満の短い発話は LLM を呼ばずそのまま使う（0 は常に呼ぶ）
min_chars = 6

# LLM へのシステム指示。空なら既定の日本語 STT 校正プロンプトを使う
system_prompt = ""

# 貼り付け直後の手直しを自動検出して corrections.jsonl / learned.toml へ学習するか（mozu-tray）
auto_learn = true

[dictation.postprocess.server]
# true にすると、上の url の LLM サーバー（llama.cpp の llama-server）を mozu が起動・管理する。
# すでに応答があれば起動しない（自分で動かしているサーバーや LM Studio を使うなら false のままでよい）
managed = false

# 未使用で自動停止するまでの秒数。1800 = 30 分。0 は自動停止しない（managed のときだけ）
idle_timeout_secs = 1800

# llama-server.exe の場所。空なら、このファイルと同じ場所の llama\bin\ → PATH の順に探す
exe = ""

# 使うモデル（.gguf）の絶対パス。managed のときは必須。例: 'C:\models\model.gguf'
model_path = ""

# llama-server に追加で渡す引数。例: ["--gpu-layers", "all"]
args = []
"#
);

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub request_timeout_secs: u64,
    pub sounds: bool,
    pub speech: SpeechConfig,
    pub server: ServerConfig,
    pub dictation: DictationConfig,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SpeechConfig {
    pub voice: String,
    pub speed: f32,
    pub instructions: String,
    pub output_device: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    pub url: String,
    pub managed: bool,
    pub idle_timeout_secs: u64,
    pub exe: String,
    pub model_dir: String,
    pub models: Vec<String>,
    pub device: String,
    pub voices_dir: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DictationConfig {
    pub language: String,
    pub prompt: String,
    pub input_device: String,
    pub min_hold_ms: u64,
    pub max_record_secs: u32,
    pub paste_restore_delay_ms: u64,
    pub keep_last_wav: bool,
    pub postprocess: PostprocessConfig,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PostprocessConfig {
    pub enabled: bool,
    pub url: String,
    pub model: String,
    pub api_key_env: String,
    pub timeout_ms: u64,
    pub enable_thinking: Option<bool>,
    pub min_chars: usize,
    pub system_prompt: String,
    pub auto_learn: bool,
    pub server: LlmServerConfig,
}

/// 後処理の LLM サーバーを mozu が動かすときの設定。
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LlmServerConfig {
    pub managed: bool,
    pub idle_timeout_secs: u64,
    pub exe: String,
    pub model_path: String,
    pub args: Vec<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            request_timeout_secs: 120,
            sounds: true,
            speech: SpeechConfig::default(),
            server: ServerConfig::default(),
            dictation: DictationConfig::default(),
        }
    }
}

impl Default for SpeechConfig {
    fn default() -> Self {
        Self {
            voice: "none".into(),
            speed: 1.0,
            instructions: String::new(),
            output_device: String::new(),
        }
    }
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            url: "http://127.0.0.1:8012".into(),
            managed: false,
            idle_timeout_secs: 1800,
            exe: String::new(),
            model_dir: String::new(),
            models: [
                DEFAULT_SYNTHESIS_MODEL,
                DEFAULT_RECOGNITION_MODEL,
                "silero-vad",
            ]
            .map(String::from)
            .to_vec(),
            device: "auto".into(),
            voices_dir: String::new(),
        }
    }
}

impl Default for DictationConfig {
    fn default() -> Self {
        Self {
            language: "ja".into(),
            prompt: String::new(),
            input_device: String::new(),
            min_hold_ms: 300,
            max_record_secs: 300,
            paste_restore_delay_ms: 300,
            keep_last_wav: false,
            postprocess: PostprocessConfig::default(),
        }
    }
}

impl Default for PostprocessConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: "http://127.0.0.1:8013".into(),
            model: String::new(),
            api_key_env: String::new(),
            timeout_ms: 3000,
            enable_thinking: None,
            min_chars: 6,
            system_prompt: String::new(),
            auto_learn: true,
            server: LlmServerConfig::default(),
        }
    }
}

impl Default for LlmServerConfig {
    fn default() -> Self {
        Self {
            managed: false,
            idle_timeout_secs: 1800,
            exe: String::new(),
            model_path: String::new(),
            args: Vec::new(),
        }
    }
}

impl Config {
    pub fn request_timeout(&self) -> Duration {
        Duration::from_secs(self.request_timeout_secs)
    }
}

/// 設定・辞書・声・speech.cpp・ログの置き場。次の順に決める。
///
/// 1. 環境変数 `MOZU_HOME`（別の場所を使いたいときの上書き）
/// 2. exe が入っている `bin\`（開発中は `target\`）の隣の `data\`。フォルダがあるときだけ
/// 3. `%APPDATA%\mozu`
pub fn data_dir() -> anyhow::Result<PathBuf> {
    let dir = resolve_data_dir(
        std::env::var_os("MOZU_HOME"),
        std::env::current_exe().ok().as_deref(),
        std::env::var_os("APPDATA"),
    )?;
    std::fs::create_dir_all(&dir).with_context(|| format!("{} を作れません", dir.display()))?;
    Ok(dir)
}

fn resolve_data_dir(
    home: Option<OsString>,
    exe: Option<&Path>,
    appdata: Option<OsString>,
) -> anyhow::Result<PathBuf> {
    if let Some(home) = home.filter(|h| !h.is_empty()) {
        let dir = PathBuf::from(home);
        // 相対パスだと、起動した場所ごとに別の設定を読んでしまう
        ensure!(
            dir.is_absolute(),
            "環境変数 MOZU_HOME は絶対パスにしてください: {}",
            dir.display()
        );
        return Ok(dir);
    }
    if let Some(dir) = exe.and_then(adjacent_data_dir).filter(|d| d.is_dir()) {
        return Ok(dir);
    }
    let appdata = appdata.context("環境変数 APPDATA がありません")?;
    Ok(PathBuf::from(appdata).join("mozu"))
}

/// `…\bin\mozu.exe` と `…\target\release\mozu.exe`（テストは `target\debug\deps\`）に対する `…\data`。
/// ほかの配置では、たまたま隣にある無関係な `data\` を拾わないよう `None`。
fn adjacent_data_dir(exe: &Path) -> Option<PathBuf> {
    let named = |dir: &&Path, name: &str| {
        dir.file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case(name))
    };
    let mut parents = exe.ancestors().skip(1).take(3);
    let first = parents.next()?;
    let base = if named(&first, "bin") {
        first
    } else {
        parents.find(|dir| named(dir, "target"))?
    };
    Some(base.parent()?.join("data"))
}

pub fn config_path() -> anyhow::Result<PathBuf> {
    Ok(data_dir()?.join("config.toml"))
}

pub fn readings_path() -> anyhow::Result<PathBuf> {
    Ok(data_dir()?.join("readings.toml"))
}

pub fn vocabulary_path() -> anyhow::Result<PathBuf> {
    Ok(data_dir()?.join("vocabulary.toml"))
}

pub fn learned_vocabulary_path() -> anyhow::Result<PathBuf> {
    Ok(data_dir()?.join("learned.toml"))
}

pub fn corrections_path() -> anyhow::Result<PathBuf> {
    Ok(data_dir()?.join("corrections.jsonl"))
}

/// 設定を読む。なければひな形を書き出して既定値を返す。
pub fn load() -> anyhow::Result<Config> {
    let path = config_path()?;
    let text = read_or_create(&path, CONFIG_TEMPLATE)?;
    let config: Config = toml::from_str(&text)
        .with_context(|| format!("設定ファイルの書き方が違います: {}", path.display()))?;
    config.validate()?;
    Ok(config)
}

/// ファイルを読む。なければ `template` を書き出し、その中身を返す（あるファイルは書き換えない）。
pub fn read_or_create(path: &Path, template: &str) -> anyhow::Result<String> {
    use std::io::Write;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
    {
        Ok(mut file) => {
            file.write_all(template.as_bytes())?;
            Ok(template.to_owned())
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => std::fs::read_to_string(path)
            .with_context(|| format!("{} を読めません", path.display())),
        Err(e) => Err(e).with_context(|| format!("{} を作れません", path.display())),
    }
}

/// 設定が壊れていても編集できるよう、解析せずに初期ファイルを用意する。
pub fn ensure_config() -> anyhow::Result<PathBuf> {
    let path = config_path()?;
    read_or_create(&path, CONFIG_TEMPLATE)?;
    Ok(path)
}

impl ServerConfig {
    /// 接続先の検証。値は config.toml だけから読む。
    pub fn base_url(&self) -> anyhow::Result<String> {
        let value = self.url.trim();
        let parsed = url::Url::parse(value).context("server.url が URL ではありません")?;
        ensure!(
            parsed.scheme() == "http" && parsed.host_str().is_some(),
            "接続先は http:// の URL にしてください"
        );
        ensure!(
            parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.query().is_none()
                && parsed.fragment().is_none()
                && parsed.path() == "/",
            "接続先には認証情報・パス・クエリ・フラグメントを指定できません"
        );
        ensure!(parsed.port() != Some(0), "ポート 0 は使えません");
        if self.managed {
            ensure!(
                matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")),
                "managed はループバックの接続先だけで使えます"
            );
            ensure!(
                parsed.port().is_some(),
                "managed の接続先にはポートを指定してください"
            );
        }
        Ok(value.trim_end_matches('/').to_owned())
    }
}

impl PostprocessConfig {
    /// OpenAI 互換の `/v1/chat/completions` エンドポイント URL を返す。
    /// `url` が空なら `Ok(None)`（LLM を使わず辞書置換だけ行う）。
    pub fn chat_completions_url(&self) -> anyhow::Result<Option<String>> {
        let Some(parsed) = self.parsed_url()? else {
            return Ok(None);
        };
        let trimmed = parsed.as_str().trim_end_matches('/');
        let endpoint = if trimmed.ends_with("/chat/completions") {
            trimmed.to_owned()
        } else if trimmed.ends_with("/v1") {
            format!("{trimmed}/chat/completions")
        } else {
            format!("{trimmed}/v1/chat/completions")
        };
        Ok(Some(endpoint))
    }

    /// LLM サーバーを mozu が管理するときの接続先（`http://127.0.0.1:8013` の形）。管理しないなら `None`。
    pub fn managed_base_url(&self) -> anyhow::Result<Option<String>> {
        if !self.enabled || !self.server.managed {
            return Ok(None);
        }
        let Some(parsed) = self.parsed_url()? else {
            return Ok(None);
        };
        let host = parsed.host_str().unwrap_or_default();
        ensure!(
            matches!(host, "127.0.0.1" | "localhost" | "[::1]"),
            "dictation.postprocess.server.managed はループバックの接続先だけで使えます"
        );
        let port = parsed
            .port()
            .context("dictation.postprocess.server.managed の接続先にはポートを指定してください")?;
        Ok(Some(format!("http://{host}:{port}")))
    }

    /// 接続先の `ホスト:ポート`。応答の有無だけを確かめるときに使う。
    pub fn socket_address(&self) -> anyhow::Result<Option<String>> {
        Ok(self.parsed_url()?.map(|url| {
            format!(
                "{}:{}",
                url.host_str().unwrap_or_default(),
                url.port_or_known_default().unwrap_or(80)
            )
        }))
    }

    /// `url` を検証して返す。空なら `None`。
    fn parsed_url(&self) -> anyhow::Result<Option<url::Url>> {
        let value = self.url.trim();
        if value.is_empty() {
            return Ok(None);
        }
        let parsed =
            url::Url::parse(value).context("dictation.postprocess.url が URL ではありません")?;
        ensure!(
            parsed.scheme() == "http" && parsed.host_str().is_some(),
            "dictation.postprocess.url は http:// の URL にしてください"
        );
        ensure!(
            parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.query().is_none()
                && parsed.fragment().is_none(),
            "dictation.postprocess.url に認証情報・クエリ・フラグメントは指定できません"
        );
        ensure!(parsed.port() != Some(0), "ポート 0 は使えません");
        Ok(Some(parsed))
    }
}

pub fn validate_speed(speed: f32) -> anyhow::Result<()> {
    ensure!(
        speed.is_finite() && (0.25..=4.0).contains(&speed),
        "speech.speed は 0.25〜4.0 の有限の数にしてください"
    );
    Ok(())
}

impl Config {
    pub fn validate(&self) -> anyhow::Result<()> {
        self.server.base_url()?;
        validate_speed(self.speech.speed)?;
        ensure!(
            (1..=3600).contains(&self.request_timeout_secs),
            "request_timeout_secs は 1〜3600 にしてください"
        );
        ensure!(
            (1..=1800).contains(&self.dictation.max_record_secs),
            "dictation.max_record_secs は 1〜1800 にしてください"
        );
        ensure!(
            self.dictation.min_hold_ms < u64::from(self.dictation.max_record_secs) * 1000,
            "dictation.min_hold_ms は録音上限より短くしてください"
        );
        ensure!(
            self.dictation.paste_restore_delay_ms <= 10000,
            "dictation.paste_restore_delay_ms は 10000 以下にしてください"
        );
        ensure!(
            !self.speech.voice.trim().is_empty(),
            "speech.voice を指定してください（指定なしは none）"
        );
        ensure!(
            !self.dictation.language.trim().is_empty(),
            "dictation.language を指定してください（自動判定は auto）"
        );
        ensure!(
            !self.server.device.trim().is_empty()
                && !self.server.device.chars().any(char::is_control),
            "server.device は auto / gpu / cpu または speech devices の名前にしてください"
        );
        ensure!(
            self.server
                .models
                .iter()
                .all(|m| !m.trim().is_empty() && !m.starts_with('-')),
            "server.models に空文字やオプションは指定できません"
        );
        if self.server.managed {
            ensure!(
                !self.server.models.is_empty(),
                "managed ではモデルを 1 つ以上選んでください"
            );
        }
        self.dictation.postprocess.chat_completions_url()?;
        self.validate_llm_server()?;
        ensure!(
            (100..=60000).contains(&self.dictation.postprocess.timeout_ms),
            "dictation.postprocess.timeout_ms は 100〜60000 にしてください"
        );
        ensure!(
            !self
                .dictation
                .postprocess
                .api_key_env
                .chars()
                .any(|c| c.is_control() || c.is_whitespace()),
            "dictation.postprocess.api_key_env は環境変数名にしてください"
        );
        Ok(())
    }
}

impl Config {
    fn validate_llm_server(&self) -> anyhow::Result<()> {
        let postprocess = &self.dictation.postprocess;
        if postprocess.managed_base_url()?.is_none() {
            return Ok(());
        }
        let server = &postprocess.server;
        ensure!(
            Path::new(&server.model_path).is_absolute(),
            "dictation.postprocess.server.managed では model_path にモデル（.gguf）の絶対パスを指定してください"
        );
        // mozu が決める引数を変えられると、管理役から見えなくなる
        ensure!(
            !server.args.iter().any(|arg| {
                let name = arg.split('=').next().unwrap_or(arg);
                matches!(name, "--host" | "--port" | "-m" | "--model")
            }),
            "dictation.postprocess.server.args に --host・--port・--model は指定できません"
        );
        let speech = url::Url::parse(self.server.url.trim())?;
        ensure!(
            postprocess.parsed_url()?.and_then(|url| url.port()) != speech.port_or_known_default()
                || !matches!(speech.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")),
            "dictation.postprocess.url と server.url には別のポートを指定してください"
        );
        Ok(())
    }
}

/// セットアップで明示的に選んだモデルを保存。他の項目とコメントを残す。
pub fn save_models(
    models: &[String],
    managed: bool,
    model_dir: Option<&Path>,
    exe: &Path,
    languages: &[String],
) -> anyhow::Result<()> {
    let path = config_path()?;
    let text = read_or_create(&path, CONFIG_TEMPLATE)?;
    let mut doc = text
        .parse::<toml_edit::DocumentMut>()
        .context("設定ファイルを読めません")?;
    let mut values = toml_edit::Array::new();
    for model in models {
        values.push(model.as_str());
    }
    doc["server"]["models"] = toml_edit::value(values);
    let model_dir_value = model_dir
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    doc["server"]["model_dir"] = toml_edit::value(model_dir_value);
    doc["server"]["exe"] = toml_edit::value(exe.to_string_lossy().as_ref());
    let current: Config = toml::from_str(&text)?;
    let language = current
        .dictation
        .language
        .split('-')
        .next()
        .unwrap_or("auto");
    if !languages.is_empty() && language != "auto" && !languages.iter().any(|v| v == language) {
        doc["dictation"]["language"] = toml_edit::value("auto");
    }
    if managed {
        doc["server"]["managed"] = toml_edit::value(true);
    }
    let output = doc.to_string();
    let config: Config = toml::from_str(&output)?;
    config.validate()?;
    std::fs::write(path.with_extension("toml.bak"), text)?;
    std::fs::write(&path, output).with_context(|| format!("{} を更新できません", path.display()))
}

/// 辞書の初期作成と読み込み。既存の辞書は変更しない。
pub fn readings_text() -> anyhow::Result<String> {
    read_or_create(
        &readings_path()?,
        include_str!("../../../readings.example.toml"),
    )
}

/// 音声入力の後処理辞書の初期作成と読み込み。既存の辞書は変更しない。
pub fn vocabulary_text() -> anyhow::Result<String> {
    read_or_create(
        &vocabulary_path()?,
        include_str!("../../../vocabulary.example.toml"),
    )
}

/// 自動学習辞書（`learned.toml`）があれば読む。なければ `None`。
pub fn learned_vocabulary_text() -> anyhow::Result<Option<String>> {
    let path = learned_vocabulary_path()?;
    match std::fs::read_to_string(&path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("{} を読めません", path.display())),
    }
}

/// トレイのメニューから開けるよう、なければ初期ファイルを作る。
pub fn ensure_vocabulary() -> anyhow::Result<PathBuf> {
    let path = vocabulary_path()?;
    read_or_create(&path, include_str!("../../../vocabulary.example.toml"))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_dir_is_home_then_adjacent_data_then_appdata() {
        let root = std::env::temp_dir().join(format!("mozu-data-test-{}", std::process::id()));
        let exe = root.join("bin").join("mozu.exe");
        let resolve = |home: Option<&str>| {
            resolve_data_dir(home.map(Into::into), Some(&exe), Some(r"C:\Roaming".into()))
        };
        // data\ がなければ作らずに %APPDATA% を使う
        assert_eq!(resolve(None).unwrap(), PathBuf::from(r"C:\Roaming\mozu"));
        std::fs::create_dir_all(root.join("data")).unwrap();
        assert_eq!(resolve(None).unwrap(), root.join("data"));
        assert_eq!(resolve(Some("")).unwrap(), root.join("data"));
        assert_eq!(
            resolve(Some(r"D:\mozu")).unwrap(),
            PathBuf::from(r"D:\mozu")
        );
        assert!(resolve(Some("data")).is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn adjacent_data_dir_only_for_known_layouts() {
        let adjacent = |exe: &str| adjacent_data_dir(Path::new(exe));
        let data = Some(PathBuf::from(r"C:\mozu\data"));
        assert_eq!(adjacent(r"C:\mozu\bin\mozu.exe"), data);
        assert_eq!(adjacent(r"C:\mozu\target\release\mozu.exe"), data);
        assert_eq!(adjacent(r"C:\mozu\target\debug\deps\mozu-1.exe"), data);
        assert_eq!(adjacent(r"C:\Programs\mozu\mozu.exe"), None);
    }

    #[test]
    fn template_matches_default() {
        let parsed: Config = toml::from_str(CONFIG_TEMPLATE).unwrap();
        assert_eq!(parsed, Config::default());
    }

    #[test]
    fn missing_keys_use_default() {
        let parsed: Config = toml::from_str("[speech]\nvoice = \"sample\"").unwrap();
        assert_eq!(parsed.speech.voice, "sample");
        assert_eq!(parsed.speech.speed, SpeechConfig::default().speed);
        assert_eq!(parsed.dictation, DictationConfig::default());
    }

    #[test]
    fn postprocess_url_normalization() {
        let mut cfg = PostprocessConfig::default();
        assert_eq!(
            cfg.chat_completions_url().unwrap().as_deref(),
            Some("http://127.0.0.1:8013/v1/chat/completions")
        );
        cfg.url = "http://127.0.0.1:8013/v1/".into();
        assert_eq!(
            cfg.chat_completions_url().unwrap().as_deref(),
            Some("http://127.0.0.1:8013/v1/chat/completions")
        );
        cfg.url = "http://127.0.0.1:8013/v1/chat/completions".into();
        assert_eq!(
            cfg.chat_completions_url().unwrap().as_deref(),
            Some("http://127.0.0.1:8013/v1/chat/completions")
        );
        cfg.url = "  ".into();
        assert_eq!(cfg.chat_completions_url().unwrap(), None);
        cfg.url = "https://example.com".into();
        assert!(cfg.chat_completions_url().is_err());
    }

    #[test]
    fn managed_llm_server_needs_model_and_own_loopback_port() {
        let managed = |extra: &str| -> anyhow::Result<Config> {
            let config: Config =
                toml::from_str(&format!("[dictation.postprocess]\nenabled = true\n{extra}"))?;
            config.validate()?;
            Ok(config)
        };
        let server = "[dictation.postprocess.server]\nmanaged = true\n";
        let model = "model_path = 'C:\\a.gguf'\n";
        let config = managed(&format!(
            "url = 'http://127.0.0.1:8013/v1'\n{server}{model}"
        ))
        .unwrap();
        assert_eq!(
            config.dictation.postprocess.managed_base_url().unwrap(),
            Some("http://127.0.0.1:8013".into())
        );
        assert!(managed(server).is_err());
        assert!(managed(&format!("{server}model_path = 'a.gguf'\n")).is_err());
        assert!(managed(&format!("{server}{model}args = ['--port=1']")).is_err());
        for url in [
            "http://192.168.0.5:8013",
            "http://127.0.0.1",
            "http://127.0.0.1:8012",
        ] {
            assert!(
                managed(&format!("url = '{url}'\n{server}{model}")).is_err(),
                "{url}"
            );
        }
        // 後処理が無効なら、LLM サーバーも動かさない
        let mut off = config;
        off.dictation.postprocess.enabled = false;
        assert_eq!(off.dictation.postprocess.managed_base_url().unwrap(), None);
    }
}
