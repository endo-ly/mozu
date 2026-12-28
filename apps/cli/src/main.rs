//! `mozu` — speech.cpp を使う道具のコマンド。スクリプトや Claude Code のフックから呼ぶ。

mod doctor;

use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use clap::{Parser, Subcommand, ValueEnum};
use mozu_audio::{Player, Recorder};
use mozu_config::Config;
use mozu_server::{Engine, ManagedEngine, UsageGuard};
use mozu_speak::{SpeakOptions, Speaker};
use mozu_transcribe::{PostprocessOptions, Postprocessor, Vocabulary};
use speechcpp_client::{Client, TranscribeOptions};

#[derive(Parser)]
#[command(
    name = "mozu",
    version,
    about = "speech.cpp を使う音声の道具（読み上げ・文字起こし）"
)]
struct Cli {
    /// 途中経過もログに出す
    #[arg(short, long, global = true)]
    verbose: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 設定ファイルを開く（壊れた設定も編集できる）
    Config {
        /// 開かずに設定ファイルの場所を表示する
        #[arg(long)]
        path: bool,
    },
    /// セットアップで選んだモデルを保存する
    #[command(hide = true)]
    ConfigureModels {
        #[arg(long, required = true, num_args = 1..)]
        models: Vec<String>,
        #[arg(long)]
        managed: bool,
        #[arg(long)]
        model_dir: Option<PathBuf>,
        #[arg(long)]
        exe: PathBuf,
        #[arg(long, num_args = 1..)]
        languages: Vec<String>,
    },
    /// 文章を読み上げる（-o でファイルに保存）
    Say {
        /// 読み上げる文章。省略するか "-" なら標準入力から読む
        text: Vec<String>,
        /// 声（既定は設定ファイルの speech.voice）
        #[arg(long)]
        voice: Option<String>,
        /// 速さ（既定は設定ファイルの speech.speed）
        #[arg(long)]
        speed: Option<f32>,
        /// 同じ値なら同じ読み方になる
        #[arg(long)]
        seed: Option<u64>,
        /// 話し方の指示を上書きする（既定は設定ファイルの speech.instructions。空文字で一時的に無効化）
        #[arg(long)]
        instructions: Option<String>,
        /// 設定ファイルの speech.instructions に追加する話し方の指示
        #[arg(long)]
        add_instructions: Option<String>,
        /// 再生せず、WAV に保存する
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// 合成せず、読み上げる文（カタカナにした結果）と、辞書にない語を表示する
        #[arg(long)]
        show: bool,
    },
    /// 音声ファイルを文字にする（WAV 以外は FFmpeg で変換してから送る）
    Transcribe {
        file: PathBuf,
        /// 言語（既定は設定ファイルの dictation.language）
        #[arg(long)]
        language: Option<String>,
        /// 固有名詞や表記のヒント
        #[arg(long)]
        prompt: Option<String>,
        /// 後処理（辞書置換・LLM 校正）を飛ばして生の文字起こし結果を出力する
        #[arg(long)]
        no_postprocess: bool,
    },
    /// マイクで聞いて、話し終わったら文字を出力する
    Listen {
        /// 話し終わったとみなす無音の長さ（ミリ秒）
        #[arg(long, default_value_t = 1200)]
        silence_ms: u64,
        /// 録音の上限（秒）
        #[arg(long, default_value_t = 60)]
        max_secs: u32,
        /// 後処理（辞書置換・LLM 校正）を飛ばして生の文字起こし結果を出力する
        #[arg(long)]
        no_postprocess: bool,
    },
    /// 文章に文字起こし後処理（vocabulary.toml・LLM 校正）を試す
    Postprocess {
        /// 校正する文章。省略するか "-" なら標準入力から読む
        text: Vec<String>,
    },
    /// 使える声の一覧
    Voices,
    /// 入力・出力デバイスの一覧
    Devices,
    /// speech.cpp が動いているか確かめる
    Health,
    /// エンジン（speech.cpp と LLM サーバー）を起動する・止める（managed のとき）
    Server {
        #[command(subcommand)]
        action: ServerAction,
    },
    /// 動かすのに必要なものがそろっているか調べ、足りないものの直し方を示す
    Doctor,
    /// 最新リリースに更新する
    Update {
        /// 確認だけして更新しない
        #[arg(long)]
        check: bool,
        /// 同じバージョンでも入れ直す
        #[arg(long)]
        force: bool,
    },
}

#[derive(Clone, Copy, Subcommand)]
enum ServerAction {
    /// 起動し、使えるようになるまで待つ
    Start {
        /// 省略すると、mozu が管理するすべて
        engine: Option<EngineName>,
    },
    /// 止めて VRAM を空ける。start するまで、使っても起動しない
    Stop {
        /// 省略すると、mozu が管理するすべて
        engine: Option<EngineName>,
    },
    /// 起動し直す（声やモデルを変えたとき）
    Restart {
        /// 省略すると、mozu が管理するすべて
        engine: Option<EngineName>,
    },
    /// エンジンの管理役になる。各アプリが裏で起動する
    #[command(hide = true)]
    Run {
        #[arg(default_value = "speech")]
        engine: EngineName,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum EngineName {
    /// 音声認識・音声合成（speech.cpp）
    Speech,
    /// 音声入力の後処理の LLM（llama-server）
    Llm,
}

impl From<EngineName> for Engine {
    fn from(name: EngineName) -> Self {
        match name {
            EngineName::Speech => Self::Speech,
            EngineName::Llm => Self::Llm,
        }
    }
}

fn main() -> ExitCode {
    cleanup_stale_executables();
    let cli = Cli::parse();
    let is_host = matches!(
        cli.command,
        Command::Server {
            action: ServerAction::Run { .. }
        }
    );
    let default_filter = if cli.verbose || is_host {
        "info"
    } else {
        "warn,mozu_speak=info"
    };
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new(default_filter));
    let log = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_target(false);
    match is_host.then(host_log) {
        Some(Ok(file)) => log.with_ansi(false).with_writer(file).init(),
        _ => log.with_writer(std::io::stderr).without_time().init(),
    }

    match run(cli.command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if is_host {
                tracing::error!("{e:#}");
            }
            eprintln!("エラー: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// 管理役は画面がないので、置き場の `logs\server.log` に書く。
fn host_log() -> anyhow::Result<std::fs::File> {
    let logs = mozu_config::data_dir()?.join("logs");
    std::fs::create_dir_all(&logs)?;
    Ok(std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(logs.join("server.log"))?)
}

fn run(command: Command) -> anyhow::Result<()> {
    if let Command::Config { path } = command {
        let file = mozu_config::ensure_config()?;
        if path {
            println!("{}", file.display());
        } else {
            std::process::Command::new("notepad.exe")
                .arg(&file)
                .spawn()
                .context("設定ファイルを開けません")?;
        }
        return Ok(());
    }
    if let Command::Update { check, force } = command {
        return update(check, force);
    }
    // 診断は、設定が壊れていても動く（壊れていること自体を知らせる）
    if matches!(command, Command::Doctor) {
        return if doctor::run() {
            Ok(())
        } else {
            Err(anyhow::anyhow!("直すべき項目があります"))
        };
    }
    if let Command::ConfigureModels {
        models,
        managed,
        model_dir,
        exe,
        languages,
    } = command
    {
        return mozu_config::save_models(&models, managed, model_dir.as_deref(), &exe, &languages);
    }
    let config = mozu_config::load()?;
    let client = Client::new(config.server.base_url()?, config.request_timeout());
    // 診断や --show は利用に数えず、実際にエンジンを使うコマンドだけ起動を待つ。
    let uses_engine = matches!(
        &command,
        Command::Say { show: false, .. }
            | Command::Transcribe { .. }
            | Command::Listen { .. }
            | Command::Voices
    );
    let speech = if uses_engine {
        ManagedEngine::from_config(Engine::Speech, &config)?
    } else {
        None
    };
    let _speech_guard = speech
        .as_ref()
        .map(|engine| engine.session().begin())
        .transpose()?;
    // LLM は、文字起こしの間に準備が終わるよう先に起こしておく
    let uses_llm = matches!(
        &command,
        Command::Transcribe {
            no_postprocess: false,
            ..
        } | Command::Listen {
            no_postprocess: false,
            ..
        } | Command::Postprocess { .. }
    );
    let llm = if uses_llm {
        wake_llm(&config)
    } else {
        Ok(None)
    };
    if let Some(engine) = &speech {
        engine.wait_ready(&AtomicBool::new(false))?;
    }

    match command {
        Command::Say {
            text,
            voice,
            speed,
            seed,
            instructions,
            add_instructions,
            output,
            show,
        } => {
            let text = text_or_stdin(&text)?;
            let options = SpeakOptions {
                voice: voice.unwrap_or_else(|| config.speech.voice.clone()),
                speed: speed.unwrap_or(config.speech.speed),
                seed,
                instructions: resolve_instructions(
                    &config.speech.instructions,
                    instructions.as_deref(),
                    add_instructions.as_deref(),
                ),
            };
            mozu_config::validate_speed(options.speed)?;
            anyhow::ensure!(
                !options.voice.trim().is_empty(),
                "--voice を指定してください（指定なしは none）"
            );
            anyhow::ensure!(
                options.seed.is_none_or(|seed| seed <= 9007199254740991),
                "--seed は 0〜9007199254740991 にしてください"
            );
            let speaker = Speaker::new(
                client,
                mozu_speak::parse_readings(&mozu_config::readings_text()?)?,
                options,
            );
            if show {
                return show_prepared(&speaker, &text);
            }
            match output {
                Some(path) => {
                    let wav = speaker.render(&text)?;
                    std::fs::write(&path, wav)
                        .with_context(|| format!("{} に書けません", path.display()))?;
                    eprintln!("保存しました: {}", path.display());
                }
                None => {
                    let player = Player::open(&config.speech.output_device)?;
                    speaker.speak(&text, &player, &AtomicBool::new(false))?;
                }
            }
        }
        Command::Transcribe {
            file,
            language,
            prompt,
            no_postprocess,
        } => {
            let wav = read_as_wav(&file)?;
            let options = transcribe_options(&config, language, prompt);
            let raw = client.transcribe(&wav, &options)?;
            let out = apply_postprocess(&config, raw.trim(), no_postprocess, &llm);
            println!("{out}");
        }
        Command::Listen {
            silence_ms,
            max_secs,
            no_postprocess,
        } => {
            anyhow::ensure!(
                (1..=1800).contains(&max_secs),
                "--max-secs は 1〜1800 にしてください"
            );
            anyhow::ensure!(
                (1..=60000).contains(&silence_ms),
                "--silence-ms は 1〜60000 にしてください"
            );
            let wav = listen(&config, Duration::from_millis(silence_ms), max_secs)?;
            let options = transcribe_options(&config, None, None);
            let raw = client.transcribe(&wav, &options)?;
            let out = apply_postprocess(&config, raw.trim(), no_postprocess, &llm);
            println!("{out}");
        }
        Command::Postprocess { text } => {
            let text = text_or_stdin(&text)?;
            let vocab = load_merged_vocabulary()?;
            let pp = postprocessor(&config, &llm)?;
            let res = pp.process_force(text.trim(), &vocab);
            tracing::info!(
                "後処理しました ({} ms, 辞書: {}, LLM: {})",
                res.elapsed.as_millis(),
                if res.replaced { "あり" } else { "なし" },
                if res.llm_used { "あり" } else { "なし" },
            );
            println!("{}", res.text);
        }
        Command::Voices => {
            for model in client.models()?.iter().filter(|m| m.task == "synthesis") {
                for voice in model.voices.iter().filter(|v| v.name != "none") {
                    let description = voice.description.trim();
                    if description.is_empty() {
                        println!("{}", voice.name);
                    } else {
                        println!("{}\t{description}", voice.name);
                    }
                }
            }
        }
        Command::Devices => {
            println!("入力:");
            mozu_audio::list_inputs()?
                .iter()
                .for_each(|n| println!("  {n}"));
            println!("出力:");
            mozu_audio::list_outputs()?
                .iter()
                .for_each(|n| println!("  {n}"));
        }
        Command::Health => {
            client.health()?;
            println!("OK ({})", client.base_url());
        }
        Command::Server { action } => server(&config, action)?,
        Command::Doctor => unreachable!("上で処理済み"),
        Command::Config { .. } => unreachable!("上で処理済み"),
        Command::ConfigureModels { .. } => unreachable!("上で処理済み"),
        Command::Update { .. } => unreachable!("上で処理済み"),
    }
    Ok(())
}

/// 先の自己更新で残った旧 exe を、次に起動したときに片付ける。
fn cleanup_stale_executables() {
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(dir) = exe.parent() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if (name.starts_with("mozu.exe.old.") || name.starts_with("mozu-tray.exe.old."))
            && entry.path().is_file()
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// リリースに付属する install.ps1 に、ダウンロード・検証・入れ替えを任せる。
fn update(check: bool, force: bool) -> anyhow::Result<()> {
    let exe = std::env::current_exe().context("実行ファイルの場所を確認できません")?;
    let dir = exe
        .parent()
        .context("実行ファイルのフォルダを確認できません")?;
    let script = dir.join("scripts").join("install.ps1");
    anyhow::ensure!(
        script.is_file(),
        "更新用スクリプトが見つかりません: {}\nリリース版の install.ps1 を実行して、付属スクリプトを入れ直してください",
        script.display()
    );
    let mut cmd = std::process::Command::new("pwsh");
    cmd.arg("-NoProfile")
        .arg("-File")
        .arg(&script)
        .arg("-Dir")
        .arg(dir);
    if check {
        cmd.arg("-CheckUpdate");
    } else {
        cmd.arg("-Update");
    }
    if force {
        cmd.arg("-Force");
    }
    let status = cmd
        .status()
        .context("pwsh を起動できません（PowerShell 7 が必要です）")?;
    anyhow::ensure!(
        status.success(),
        "更新に失敗しました（終了コード {}）",
        status.code().unwrap_or(1)
    );
    Ok(())
}

fn server(config: &Config, action: ServerAction) -> anyhow::Result<()> {
    match action {
        ServerAction::Start { engine } => for_each_engine(config, engine, start_engine),
        ServerAction::Stop { engine } => for_each_engine(config, engine, stop_engine),
        ServerAction::Restart { engine } => for_each_engine(config, engine, |engine| {
            stop_engine(engine)?;
            start_engine(engine)
        }),
        ServerAction::Run { engine } => managed_engine(config, engine.into())?.run_host(config),
    }
}

fn managed_engine(config: &Config, engine: Engine) -> anyhow::Result<ManagedEngine> {
    ManagedEngine::from_config(engine, config)?.with_context(|| {
        let setting = match engine {
            Engine::Speech => "[server] managed",
            Engine::Llm => {
                "[dictation.postprocess] enabled と [dictation.postprocess.server] managed"
            }
        };
        format!(
            "{} の起動を mozu に任せていません（設定の {setting} を true にしてください）",
            engine.name()
        )
    })
}

/// 指定したエンジン（省略時は管理しているすべて）に行う。1 つが失敗しても、残りは続ける。
fn for_each_engine(
    config: &Config,
    engine: Option<EngineName>,
    action: impl Fn(&ManagedEngine) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let engines = match engine {
        Some(engine) => vec![managed_engine(config, engine.into())?],
        None => ManagedEngine::all(config)?,
    };
    anyhow::ensure!(
        !engines.is_empty(),
        "エンジンの起動を mozu に任せていません（[server] managed = false）"
    );
    let errors: Vec<_> = engines
        .iter()
        .filter_map(|engine| action(engine).err())
        .map(|e| format!("{e:#}"))
        .collect();
    anyhow::ensure!(errors.is_empty(), "{}", errors.join(" / "));
    Ok(())
}

fn start_engine(engine: &ManagedEngine) -> anyhow::Result<()> {
    let session = engine.session();
    session.set_paused(false)?;
    let _guard = session.begin()?;
    engine.wait_ready(&AtomicBool::new(false))?;
    println!(
        "{} を起動しました ({})",
        engine.engine().name(),
        engine.base_url()
    );
    Ok(())
}

fn stop_engine(engine: &ManagedEngine) -> anyhow::Result<()> {
    const LIMIT: Duration = Duration::from_secs(30);
    let (name, session) = (engine.engine().name(), engine.session());
    anyhow::ensure!(
        session.host_running() || !engine.healthy(),
        "応答している {name} は、mozu が起動したものではありません ({})",
        engine.base_url()
    );
    session.set_paused(true)?;
    let started = Instant::now();
    while session.host_running() {
        anyhow::ensure!(started.elapsed() < LIMIT, "{name} が止まりません");
        std::thread::sleep(Duration::from_millis(100));
    }
    println!("{name} を止めました");
    Ok(())
}

/// 引数の文章。省略または "-" なら標準入力。
fn text_or_stdin(args: &[String]) -> anyhow::Result<String> {
    if !args.is_empty() && args != ["-"] {
        return Ok(args.join(" "));
    }
    if std::io::stdin().is_terminal() {
        bail!("文章を引数か標準入力で渡してください");
    }
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .context("標準入力を読めません")?;
    Ok(text)
}

fn show_prepared(speaker: &Speaker, text: &str) -> anyhow::Result<()> {
    let prepared = speaker.prepare(text);
    let mut out = std::io::stdout().lock();
    writeln!(out, "{}", prepared.text)?;
    if !prepared.unknown.is_empty() {
        writeln!(out, "\n辞書にない語: {}", prepared.unknown.join(", "))?;
        writeln!(
            out,
            "（{} に足すと読めるようになります）",
            mozu_config::readings_path()?.display()
        )?;
    }
    Ok(())
}

/// 設定の `instructions` に対し、上書き（`override_text`）と追加（`append`）を解決する。
fn resolve_instructions(
    default: &str,
    override_text: Option<&str>,
    append: Option<&str>,
) -> Option<String> {
    let base = override_text.unwrap_or(default).trim();
    let extra = append.map(str::trim).unwrap_or_default();
    match (base.is_empty(), extra.is_empty()) {
        (true, true) => None,
        (false, true) => Some(base.to_owned()),
        (true, false) => Some(extra.to_owned()),
        (false, false) => {
            let sep = if base.ends_with(['。', '！', '？', '.', '!', '?']) {
                ""
            } else {
                "。"
            };
            Some(format!("{base}{sep}{extra}"))
        }
    }
}

fn postprocess_options(cfg: &mozu_config::PostprocessConfig) -> anyhow::Result<PostprocessOptions> {
    Ok(PostprocessOptions {
        enabled: cfg.enabled,
        endpoint: cfg.chat_completions_url()?,
        model: cfg.model.clone(),
        api_key_env: cfg.api_key_env.clone(),
        timeout: Duration::from_millis(cfg.timeout_ms),
        enable_thinking: cfg.enable_thinking,
        min_chars: cfg.min_chars,
        system_prompt: cfg.system_prompt.clone(),
    })
}

/// 使っている間の、管理している LLM サーバー。管理していなければ `Ok(None)`。
type LlmUse = anyhow::Result<Option<(ManagedEngine, UsageGuard)>>;

/// 管理している LLM サーバーに利用中の印を付け、起動を始める。使えるようになるのは待たない。
fn wake_llm(config: &Config) -> LlmUse {
    let Some(engine) = ManagedEngine::from_config(Engine::Llm, config)? else {
        return Ok(None);
    };
    let guard = engine.session().begin()?;
    engine.session().launch()?;
    Ok(Some((engine, guard)))
}

/// 後処理器を用意する。管理している LLM サーバーは使えるまで待ち、だめなら辞書置換だけにする。
fn postprocessor(config: &Config, llm: &LlmUse) -> anyhow::Result<Postprocessor> {
    let postprocessor = Postprocessor::new(postprocess_options(&config.dictation.postprocess)?);
    let error = match llm {
        Ok(None) => return Ok(postprocessor),
        Ok(Some((engine, _guard))) => match engine.wait_ready(&AtomicBool::new(false)) {
            Ok(_) => return Ok(postprocessor),
            Err(e) => format!("{e:#}"),
        },
        Err(e) => format!("{e:#}"),
    };
    tracing::warn!("LLM 校正なしで続けます: {error}");
    Ok(postprocessor.without_llm())
}

fn load_merged_vocabulary() -> anyhow::Result<Vocabulary> {
    let user = mozu_transcribe::parse_vocabulary(&mozu_config::vocabulary_text()?)?;
    match mozu_config::learned_vocabulary_text()? {
        Some(text) => match mozu_transcribe::parse_vocabulary(&text) {
            Ok(learned) => Ok(user.overlay_on(&learned)),
            Err(e) => {
                tracing::warn!("自動学習辞書を読めません: {e:#}");
                Ok(user)
            }
        },
        None => Ok(user),
    }
}

fn apply_postprocess(config: &Config, text: &str, disabled_by_flag: bool, llm: &LlmUse) -> String {
    if disabled_by_flag || !config.dictation.postprocess.enabled || text.is_empty() {
        return text.to_owned();
    }
    let vocab = match load_merged_vocabulary() {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("{e:#}。辞書なしで後処理を行います");
            Vocabulary::default()
        }
    };
    let pp = match postprocessor(config, llm) {
        Ok(pp) => pp,
        Err(e) => {
            tracing::warn!("後処理の設定が不正なため元の結果を使います: {e:#}");
            return text.to_owned();
        }
    };
    let res = pp.process(text, &vocab);
    if res.llm_used || res.replaced {
        tracing::info!(
            "後処理しました ({} ms, 辞書: {}, LLM: {})",
            res.elapsed.as_millis(),
            if res.replaced { "あり" } else { "なし" },
            if res.llm_used { "あり" } else { "なし" },
        );
    }
    res.text
}

fn transcribe_options(
    config: &Config,
    language: Option<String>,
    prompt: Option<String>,
) -> TranscribeOptions {
    TranscribeOptions {
        language: Some(language.unwrap_or_else(|| config.dictation.language.clone())),
        prompt: Some(prompt.unwrap_or_else(|| config.dictation.prompt.clone())),
    }
}

/// WAV はそのまま、それ以外は FFmpeg で 16kHz モノラルの WAV にする（speech.cpp は WAV しか読めない）。
fn read_as_wav(path: &Path) -> anyhow::Result<Vec<u8>> {
    let is_wav = path
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("wav"));
    if is_wav {
        return std::fs::read(path).with_context(|| format!("{} を読めません", path.display()));
    }
    let output = std::process::Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-ac", "1", "-ar", "16000", "-f", "wav", "-"])
        .output()
        .context("FFmpeg を起動できません（PATH にありますか？）")?;
    if !output.status.success() {
        bail!(
            "FFmpeg で変換できません: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

/// 話し始めを待ち、話し終わり（`silence` だけ静かになる）まで録る。
fn listen(config: &Config, silence: Duration, max_secs: u32) -> anyhow::Result<Vec<u8>> {
    const STEP: Duration = Duration::from_millis(50);
    const CALIBRATE: Duration = Duration::from_millis(300);
    const WAIT_FOR_SPEECH: Duration = Duration::from_secs(10);

    let recorder = Recorder::start(&config.dictation.input_device, max_secs)?;
    let rate = recorder.sample_rate() as usize;
    let window = rate * STEP.as_millis() as usize / 1000;
    eprintln!("聞いています…（話し終わると止まります）");

    // 最初の 0.3 秒で周りの雑音の大きさを測り、その 3 倍を声の目安にする
    std::thread::sleep(CALIBRATE);
    let noise = mozu_audio::rms(&recorder.peek(0));
    let threshold = (noise * 3.0).max(0.01);

    let started = Instant::now();
    let mut read = 0;
    let mut speech_started = false;
    let mut quiet = Duration::ZERO;
    loop {
        std::thread::sleep(STEP);
        let new = recorder.peek(read);
        for chunk in new.chunks(window.max(1)) {
            if chunk.len() < window {
                break;
            }
            read += chunk.len();
            if mozu_audio::rms(chunk) > threshold {
                speech_started = true;
                quiet = Duration::ZERO;
            } else if speech_started {
                quiet += STEP;
            }
        }
        if speech_started && quiet >= silence {
            break;
        }
        if !speech_started && started.elapsed() > WAIT_FOR_SPEECH {
            bail!("声が聞こえませんでした");
        }
        if started.elapsed() > Duration::from_secs(max_secs.into()) {
            break;
        }
    }
    recorder.stop().to_wav()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_instructions_handles_default_override_and_append() {
        assert_eq!(resolve_instructions("", None, None), None);
        assert_eq!(
            resolve_instructions("少し早口で話す", None, None).as_deref(),
            Some("少し早口で話す")
        );
        assert_eq!(
            resolve_instructions("少し早口で話す", None, Some("明るく")).as_deref(),
            Some("少し早口で話す。明るく")
        );
        assert_eq!(
            resolve_instructions("少し早口で話す。", None, Some("明るく")).as_deref(),
            Some("少し早口で話す。明るく")
        );
        assert_eq!(
            resolve_instructions("少し早口で話す", Some("ゆっくり"), None).as_deref(),
            Some("ゆっくり")
        );
        assert_eq!(resolve_instructions("少し早口で話す", Some(""), None), None);
    }
}
