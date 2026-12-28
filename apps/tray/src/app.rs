//! ホットキーを受けて、録音から貼り付けまで（音声入力）と、読み上げを動かす。
//!
//! 音声入力の状態は `Idle → Recording → Busy（認識と貼り付け）→ Idle`。
//! Busy の間にホットキーが押されても無視して、二重に録音・送信しない。
//! 読み上げ（`Reader`）は音声入力とは別に動く。

use std::path::PathBuf;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use mozu_audio::{Recorder, Recording};
use mozu_config::DictationConfig;
use mozu_server::{UsageGuard, UsageSession};
use mozu_transcribe::{PostprocessOptions, Postprocessor, Vocabulary};
use speechcpp_client::{Client, TranscribeOptions};

use crate::insert::{self, Target};
use crate::reader::Reader;
use crate::sound::{self, Cue};
use crate::tray::Activity;
use crate::ui::UiHandle;
use crate::watch_edit;

/// 録音開始の音を鳴らすまでの待ち。Ctrl+Win に続けて Alt を押した（読み上げの合図）ときに、
/// 録音開始の音が一瞬鳴ってしまわないようにする。
const START_CUE_DELAY: Duration = Duration::from_millis(150);

pub enum Event {
    HotkeyPressed,
    HotkeyReleased,
    HotkeyCancelled,
    /// Ctrl+Win+Alt。
    ReadPressed,
    /// 認識と貼り付けが終わった（成否はログと効果音で知らせ済み）。
    Done,
}

/// 録音から貼り付けまでの間の、エンジンの利用中の印。
struct Usage {
    _speech: Option<UsageGuard>,
    llm: Option<UsageGuard>,
}

enum State {
    Idle,
    Recording {
        usage: Usage,
        recorder: Box<Recorder>,
        started: Instant,
        target: Target,
        cue_played: bool,
    },
    Busy,
}

impl State {
    fn activity(&self) -> Activity {
        match self {
            State::Idle => Activity::Idle,
            State::Recording { .. } => Activity::Recording,
            State::Busy => Activity::Busy,
        }
    }
}

pub struct App {
    config: DictationConfig,
    client: Client,
    postprocessor: Postprocessor,
    options: TranscribeOptions,
    last_wav: Option<PathBuf>,
    events: Sender<Event>,
    ui: UiHandle,
    reader: Reader,
    speech: Option<UsageSession>,
    llm: Option<UsageSession>,
}

impl App {
    pub fn new(
        config: DictationConfig,
        client: Client,
        last_wav: PathBuf,
        events: Sender<Event>,
        ui: UiHandle,
        reader: Reader,
    ) -> Self {
        let postprocess = &config.postprocess;
        let endpoint = match postprocess.chat_completions_url() {
            Ok(url) => url,
            Err(e) => {
                tracing::warn!("後処理 URL が不正なため LLM 校正を無効にします: {e:#}");
                None
            }
        };
        let postprocessor = Postprocessor::new(PostprocessOptions {
            enabled: postprocess.enabled,
            endpoint,
            model: postprocess.model.clone(),
            api_key_env: postprocess.api_key_env.clone(),
            timeout: Duration::from_millis(postprocess.timeout_ms),
            enable_thinking: postprocess.enable_thinking,
            min_chars: postprocess.min_chars,
            system_prompt: postprocess.system_prompt.clone(),
        });
        let options = TranscribeOptions {
            language: Some(config.language.clone()),
            prompt: Some(config.prompt.clone()),
        };
        let last_wav = config.keep_last_wav.then_some(last_wav);
        Self {
            config,
            client,
            postprocessor,
            options,
            last_wav,
            events,
            ui,
            reader,
            speech: None,
            llm: None,
        }
    }

    /// mozu が管理するエンジンの利用の窓口（管理しないものは `None`）。
    pub fn with_engines(mut self, speech: Option<UsageSession>, llm: Option<UsageSession>) -> Self {
        self.speech = speech;
        self.llm = llm;
        self
    }

    pub fn run(mut self, events: Receiver<Event>) {
        let mut state = State::Idle;
        loop {
            // 録音開始の音がまだなら、その時刻までだけ待つ
            let cue_due = match &state {
                State::Recording {
                    started,
                    cue_played: false,
                    ..
                } => Some(*started + START_CUE_DELAY),
                _ => None,
            };
            let event = match cue_due {
                Some(due) => {
                    match events.recv_timeout(due.saturating_duration_since(Instant::now())) {
                        Ok(event) => event,
                        Err(RecvTimeoutError::Timeout) => {
                            if let State::Recording {
                                cue_played, usage, ..
                            } = &mut state
                            {
                                sound::play(Cue::Start);
                                *cue_played = true;
                                // 話している間に準備が終わるよう、LLM をここで起こす。録音の開始を
                                // 遅らせず、読み上げの合図（Ctrl+Win+Alt）では起こさない
                                usage.llm = self.llm.as_ref().and_then(wake_llm);
                            }
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                None => match events.recv() {
                    Ok(event) => event,
                    Err(_) => return,
                },
            };

            let before = state.activity();
            state = self.step(state, event);
            if state.activity() != before {
                self.ui.activity(state.activity());
            }
        }
    }

    fn step(&mut self, state: State, event: Event) -> State {
        match (state, event) {
            (State::Idle, Event::HotkeyPressed) => {
                let speech = match self.speech.as_ref().map(UsageSession::begin).transpose() {
                    Ok(speech) => speech,
                    Err(e) => {
                        sound::play(Cue::Error);
                        tracing::error!("{e:#}");
                        return State::Idle;
                    }
                };
                let target = Target::foreground();
                match Recorder::start(&self.config.input_device, self.config.max_record_secs) {
                    Ok(recorder) => {
                        tracing::info!("録音開始");
                        State::Recording {
                            usage: Usage {
                                _speech: speech,
                                llm: None,
                            },
                            recorder: Box::new(recorder),
                            started: Instant::now(),
                            target,
                            cue_played: false,
                        }
                    }
                    Err(e) => {
                        sound::play(Cue::Error);
                        tracing::error!("録音を開始できません: {e:#}");
                        State::Idle
                    }
                }
            }
            (
                State::Recording {
                    usage,
                    recorder,
                    started,
                    target,
                    ..
                },
                Event::HotkeyReleased,
            ) => {
                let recording = recorder.stop();
                let held = started.elapsed();
                if held < Duration::from_millis(self.config.min_hold_ms) {
                    tracing::info!("短すぎるので捨てました ({} ms)", held.as_millis());
                    return State::Idle;
                }
                sound::play(Cue::Stop);
                tracing::info!("録音終了 ({:.1} 秒)", recording.seconds());
                if recording.truncated {
                    tracing::warn!(
                        "録音が上限 {} 秒を超えたので、超えた分は捨てました",
                        self.config.max_record_secs
                    );
                }
                self.spawn_transcription(recording, target, usage);
                State::Busy
            }
            (State::Recording { recorder, .. }, Event::HotkeyCancelled) => {
                drop(recorder.stop());
                tracing::info!("ほかのキーが押されたので録音を取り消しました");
                State::Idle
            }
            (state, Event::ReadPressed) => {
                let state = match state {
                    State::Recording { recorder, .. } => {
                        drop(recorder.stop());
                        State::Idle
                    }
                    other => other,
                };
                self.reader.toggle();
                state
            }
            (State::Busy, Event::Done) => State::Idle,
            (State::Busy, Event::HotkeyPressed) => {
                tracing::info!("認識中なので無視しました");
                State::Busy
            }
            (state, _) => state,
        }
    }

    /// 認識と貼り付けは別スレッドで行い、終わったら `Event::Done` を送る。
    fn spawn_transcription(&self, recording: Recording, target: Target, usage_guard: Usage) {
        let speech = self.speech.clone();
        let llm = self.llm.clone();
        let client = self.client.clone();
        let postprocessor = self.postprocessor.clone();
        let auto_learn = self.config.postprocess.enabled && self.config.postprocess.auto_learn;
        let options = self.options.clone();
        let last_wav = self.last_wav.clone();
        let restore_delay = Duration::from_millis(self.config.paste_restore_delay_ms);
        let events = self.events.clone();
        std::thread::spawn(move || {
            let _usage_guard = usage_guard;
            let result = (|| -> anyhow::Result<()> {
                if let Some(speech) = speech {
                    speech.wait_ready(&std::sync::atomic::AtomicBool::new(false), || {
                        client.health().is_ok()
                    })?;
                }
                let wav = recording.to_wav()?;
                drop(recording);
                if let Some(path) = &last_wav
                    && let Err(e) = std::fs::write(path, &wav)
                {
                    tracing::warn!("{} に保存できません: {e}", path.display());
                }

                let started = Instant::now();
                let text = client.transcribe(&wav, &options)?;
                let text = text.trim();
                tracing::info!(
                    "認識しました ({} 文字, {} ms)",
                    text.chars().count(),
                    started.elapsed().as_millis()
                );
                tracing::debug!("認識結果: {text}");
                if text.is_empty() {
                    anyhow::bail!("何も認識されませんでした");
                }

                let final_text = if postprocessor.is_enabled() {
                    let vocab = load_merged_vocabulary();
                    let postprocessor = match llm.as_ref().and_then(UsageSession::unavailable) {
                        Some(reason) => {
                            tracing::warn!("LLM 校正なしで続けます: {reason}");
                            postprocessor.without_llm()
                        }
                        None => postprocessor,
                    };
                    let res = postprocessor.process(text, &vocab);
                    if res.llm_used || res.replaced {
                        tracing::info!(
                            "後処理しました ({} 文字, {} ms, 辞書: {}, LLM: {})",
                            res.text.chars().count(),
                            res.elapsed.as_millis(),
                            if res.replaced { "あり" } else { "なし" },
                            if res.llm_used { "あり" } else { "なし" },
                        );
                        tracing::debug!("後処理結果: {}", res.text);
                    }
                    res.text
                } else {
                    text.to_owned()
                };

                insert::insert(&final_text, target, restore_delay)?;
                if auto_learn {
                    watch_edit::spawn(final_text, target);
                }
                Ok(())
            })();
            if let Err(e) = result {
                sound::play(Cue::Error);
                tracing::error!("{e:#}");
            }
            let _ = events.send(Event::Done);
        });
    }
}

/// LLM サーバーを使う準備を始める。校正はなくても音声入力はできるので、失敗しても止めない。
/// 起動に失敗しているときは、発話のたびに試し直さない（`mozu server start` かトレイから起動し直す）。
fn wake_llm(llm: &UsageSession) -> Option<UsageGuard> {
    if llm.unavailable().is_some() {
        return None;
    }
    let started = llm.begin().and_then(|guard| {
        llm.launch()?;
        Ok(guard)
    });
    started
        .inspect_err(|e| tracing::warn!("LLM 校正の準備に失敗しました: {e:#}"))
        .ok()
}

fn load_merged_vocabulary() -> Vocabulary {
    let user =
        match mozu_config::vocabulary_text().and_then(|s| mozu_transcribe::parse_vocabulary(&s)) {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("{e:#}。辞書なしで後処理を行います");
                Vocabulary::default()
            }
        };
    let learned = match mozu_config::learned_vocabulary_text().and_then(|opt| {
        opt.map(|s| mozu_transcribe::parse_vocabulary(&s))
            .transpose()
    }) {
        Ok(Some(v)) => v,
        Ok(None) => return user,
        Err(e) => {
            tracing::warn!("自動学習辞書を読めません: {e:#}");
            return user;
        }
    };
    user.overlay_on(&learned)
}
