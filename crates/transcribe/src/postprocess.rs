//! 音声認識結果の 2 層後処理（Fail-Open 設計）。
//!
//! 1. 決定的辞書置換（`vocabulary.toml` の `[replace]`）— 0ms で確実に直す語を置換
//! 2. OpenAI 互換 Chat Completions API（`POST /v1/chat/completions`）— 文脈依存の誤変換・固有名詞を補正
//!
//! 通信失敗・タイムアウト・出力の異常膨張や欠落が起きた場合は、
//! 音声入力を止めずにステージ 1 適用後のテキストへフォールバックする。

use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};

use crate::vocabulary::{Vocabulary, apply_replacements};

/// 既定の音声認識後処理システムプロンプト（用語リストなし）。
const DEFAULT_SYSTEM_PROMPT: &str = "\
これは音声認識の出力です。発音が似ている別の漢字や単語への誤認識だけを文脈から修正してください。\
元の口調や表現は変えず、修正後のテキストのみを出力してください。";

/// 既定の音声認識後処理システムプロンプト（用語リストあり）。
const DEFAULT_SYSTEM_PROMPT_WITH_TERMS: &str = "\
これは音声認識の出力です。発音が似ている別の漢字や単語への誤認識だけを、文脈と下の用語リストから修正してください。\
元の口調や表現は変えず、修正後のテキストのみを出力してください。";

/// 後処理器の動作オプション（`mozu-config` に依存しない独立した設定値）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostprocessOptions {
    /// 後処理全体を有効にするか。
    pub enabled: bool,
    /// OpenAI 互換 `/v1/chat/completions` のエンドポイント URL。`None` なら LLM を呼ばず辞書置換のみ行う。
    pub endpoint: Option<String>,
    /// リクエストに送るモデル名。空なら `"default"`。
    pub model: String,
    /// `Authorization: Bearer` に載せる API キーを読む環境変数名。空なら送らない。
    pub api_key_env: String,
    /// HTTP 応答のタイムアウト。
    pub timeout: Duration,
    /// ローカルサーバー（llama.cpp / vLLM 等）向けの `chat_template_kwargs.enable_thinking`。
    /// `None` のときはフィールド自体を送信せず、OpenAI 標準スキーマのまま送る。
    pub enable_thinking: Option<bool>,
    /// この文字数未満の短い発話は LLM を呼ばずそのまま返す（0 は常に呼ぶ）。
    pub min_chars: usize,
    /// システムプロンプトの上書き。空なら既定の日本語 STT 校正プロンプトを使う。
    pub system_prompt: String,
}

impl Default for PostprocessOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            endpoint: Some("http://127.0.0.1:8013/v1/chat/completions".into()),
            model: String::new(),
            api_key_env: String::new(),
            timeout: Duration::from_millis(3000),
            enable_thinking: None,
            min_chars: 6,
            system_prompt: String::new(),
        }
    }
}

/// 後処理の結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostprocessResult {
    /// 最終的に採用されたテキスト（失敗時はフォールバック後のテキスト）。
    pub text: String,
    /// `[replace]` によって 1 箇所以上書き換わったか。
    pub replaced: bool,
    /// LLM の出力が採用されたか。
    pub llm_used: bool,
    /// LLM が失敗またはガードレールで弾かれた理由（正常時・未実行時は `None`）。
    pub fallback_reason: Option<String>,
    /// 後処理全体にかかった時間。
    pub elapsed: Duration,
}

/// 音声認識結果の後処理器。
#[derive(Debug, Clone)]
pub struct Postprocessor {
    options: PostprocessOptions,
    agent: ureq::Agent,
}

impl Postprocessor {
    pub fn new(options: PostprocessOptions) -> Self {
        let timeout = options.timeout.max(Duration::from_millis(100));
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            .http_status_as_error(false)
            .build()
            .into();
        Self { options, agent }
    }

    /// LLM を呼ばず、辞書置換だけを行う後処理器。LLM が使えないと分かっているときに使う。
    pub fn without_llm(mut self) -> Self {
        self.options.endpoint = None;
        self
    }

    pub fn is_enabled(&self) -> bool {
        self.options.enabled
    }

    /// 設定で `enabled = true` のときだけ後処理を行う。
    pub fn process(&self, text: &str, vocab: &Vocabulary) -> PostprocessResult {
        if !self.options.enabled {
            return PostprocessResult {
                text: text.to_owned(),
                replaced: false,
                llm_used: false,
                fallback_reason: None,
                elapsed: Duration::ZERO,
            };
        }
        self.run(text, vocab)
    }

    /// `enabled = false` でも強制的に後処理を実行する（CLI の `mozu postprocess` 用）。
    pub fn process_force(&self, text: &str, vocab: &Vocabulary) -> PostprocessResult {
        self.run(text, vocab)
    }

    fn run(&self, text: &str, vocab: &Vocabulary) -> PostprocessResult {
        let started = Instant::now();
        let stage1 = apply_replacements(text, &vocab.replace);
        let replaced = stage1 != text;
        let trimmed = stage1.trim();

        if trimmed.is_empty()
            || (self.options.min_chars > 0 && trimmed.chars().count() < self.options.min_chars)
        {
            return PostprocessResult {
                text: stage1,
                replaced,
                llm_used: false,
                fallback_reason: None,
                elapsed: started.elapsed(),
            };
        }

        let Some(endpoint) = self
            .options
            .endpoint
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return PostprocessResult {
                text: stage1,
                replaced,
                llm_used: false,
                fallback_reason: None,
                elapsed: started.elapsed(),
            };
        };

        match self.call_llm(endpoint, trimmed, vocab) {
            Ok(raw) => {
                let cleaned = clean_output(&raw, trimmed);
                match validate_output(trimmed, &cleaned) {
                    Ok(()) => PostprocessResult {
                        text: cleaned,
                        replaced,
                        llm_used: true,
                        fallback_reason: None,
                        elapsed: started.elapsed(),
                    },
                    Err(reason) => {
                        tracing::warn!("後処理の出力を棄却しました ({reason})");
                        PostprocessResult {
                            text: stage1,
                            replaced,
                            llm_used: false,
                            fallback_reason: Some(reason.to_owned()),
                            elapsed: started.elapsed(),
                        }
                    }
                }
            }
            Err(e) => {
                let reason = format!("{e:#}");
                tracing::warn!("後処理に失敗したため元の結果を使います: {reason}");
                PostprocessResult {
                    text: stage1,
                    replaced,
                    llm_used: false,
                    fallback_reason: Some(reason),
                    elapsed: started.elapsed(),
                }
            }
        }
    }

    fn call_llm(&self, endpoint: &str, input: &str, vocab: &Vocabulary) -> anyhow::Result<String> {
        let model = {
            let trimmed = self.options.model.trim();
            if trimmed.is_empty() {
                "default"
            } else {
                trimmed
            }
        };
        let messages = build_messages(&self.options.system_prompt, vocab, input);
        let max_tokens = (input.chars().count().saturating_mul(3) + 64).clamp(64, 2048);
        let chat_template_kwargs = self
            .options
            .enable_thinking
            .map(|enable_thinking| ChatTemplateKwargs { enable_thinking });
        let body = ChatRequest {
            model,
            messages,
            temperature: 0.0,
            max_tokens,
            chat_template_kwargs,
        };
        let payload = serde_json::to_vec(&body).context("要求の組み立てに失敗しました")?;

        let mut req = self
            .agent
            .post(endpoint)
            .header("Content-Type", "application/json");
        if let Some(key) = resolve_api_key(&self.options.api_key_env) {
            req = req.header("Authorization", &format!("Bearer {key}"));
        }

        let mut res = req
            .send(&payload[..])
            .context("後処理サーバーに接続できません")?;
        let status = res.status().as_u16();
        let text = res
            .body_mut()
            .read_to_string()
            .context("後処理サーバーの応答を読めません")?;
        if !(200..300).contains(&status) {
            bail!("HTTP {status}: {}", truncate_for_log(&text, 200));
        }

        let parsed: ChatResponse =
            serde_json::from_str(&text).context("後処理サーバーの JSON を解釈できません")?;
        let content = parsed
            .choices
            .into_iter()
            .next()
            .and_then(|c| c.message.content)
            .unwrap_or_default();
        Ok(content)
    }
}

fn build_messages(custom_prompt: &str, vocab: &Vocabulary, input: &str) -> Vec<ChatMessage> {
    let custom = custom_prompt.trim();
    let terms: Vec<&str> = vocab
        .terms
        .iter()
        .map(String::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let mut system = if !custom.is_empty() {
        custom.to_owned()
    } else if terms.is_empty() {
        DEFAULT_SYSTEM_PROMPT.to_owned()
    } else {
        DEFAULT_SYSTEM_PROMPT_WITH_TERMS.to_owned()
    };

    if !terms.is_empty() {
        system.push_str("\n\nよく使う固有名詞・技術用語:\n");
        for term in terms {
            system.push_str("- ");
            system.push_str(term);
            system.push('\n');
        }
    }

    vec![
        ChatMessage {
            role: "system",
            content: system,
        },
        ChatMessage {
            role: "user",
            content: input.to_owned(),
        },
    ]
}

fn resolve_api_key(env_name: &str) -> Option<String> {
    let name = env_name.trim();
    if name.is_empty() {
        return None;
    }
    std::env::var(name)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

/// `<think>...</think>` の除去と、LLM が勝手に付けた外側の引用符を剥がす。
pub fn clean_output(raw: &str, input: &str) -> String {
    let stripped = strip_think_blocks(raw);
    let mut out = stripped.trim().to_owned();
    for (open, close) in [('"', '"'), ('\'', '\''), ('`', '`'), ('「', '」')] {
        let input_wrapped = input.starts_with(open) && input.ends_with(close);
        if !input_wrapped
            && let Some(inner) = out
                .strip_prefix(open)
                .and_then(|s| s.strip_suffix(close))
                .map(str::trim)
            && !inner.is_empty()
        {
            out = inner.to_owned();
            break;
        }
    }
    out
}

fn strip_think_blocks(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(start) = rest.find("<think>") {
        out.push_str(&rest[..start]);
        let after = &rest[start + "<think>".len()..];
        if let Some(end) = after.find("</think>") {
            rest = &after[end + "</think>".len()..];
        } else {
            // 閉じタグがないまま上限で切れた場合は以降を捨てる
            return out;
        }
    }
    out.push_str(rest);
    out
}

/// Fail-Open ガードレール。異常な膨張・欠落・空出力を弾く。
pub fn validate_output(input: &str, output: &str) -> Result<(), &'static str> {
    let out_chars = output.chars().count();
    if out_chars == 0 {
        return Err("出力が空です");
    }
    let in_chars = input.chars().count();
    let max_chars = in_chars.saturating_add(in_chars / 2).saturating_add(8);
    if out_chars > max_chars {
        return Err("出力が元テキストより極端に長すぎます");
    }
    if in_chars >= 12 && out_chars.saturating_mul(2) < in_chars {
        return Err("出力が元テキストより極端に短すぎます");
    }
    Ok(())
}

fn truncate_for_log(s: &str, max_chars: usize) -> String {
    let mut out: String = s.chars().take(max_chars).collect();
    if s.chars().count() > max_chars {
        out.push('…');
    }
    out
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: Vec<ChatMessage>,
    temperature: f32,
    max_tokens: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    chat_template_kwargs: Option<ChatTemplateKwargs>,
}

#[derive(Serialize)]
struct ChatTemplateKwargs {
    enable_thinking: bool,
}

#[derive(Serialize)]
struct ChatMessage {
    role: &'static str,
    content: String,
}

#[derive(Deserialize)]
struct ChatResponse {
    #[serde(default)]
    choices: Vec<ChatChoice>,
}

#[derive(Deserialize)]
struct ChatChoice {
    message: ChatChoiceMessage,
}

#[derive(Deserialize)]
struct ChatChoiceMessage {
    content: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn clean_output_strips_think_and_quotes() {
        assert_eq!(
            clean_output(
                "<think>考え中</think>\n「明日の資料を確認します」",
                "明日の飼料を確認します"
            ),
            "明日の資料を確認します"
        );
        // 元から引用符で囲まれている場合は剥がさない
        assert_eq!(clean_output("「テスト」", "「テスト」"), "「テスト」");
        // 閉じタグ欠落時は空になりガードレールで弾かれる
        assert_eq!(clean_output("<think>途中で終了", "入力テキスト"), "");
    }

    #[test]
    fn validate_output_rejects_anomalies() {
        assert!(validate_output("明日の飼料を確認する", "明日の資料を確認する").is_ok());
        assert!(validate_output("持つを使う", "mozuを使う").is_ok());
        assert!(validate_output("明日の飼料を確認する", "").is_err());
        assert!(
            validate_output(
                "資料を確認します",
                "承知しました。以下が修正後の文章です。資料を確認します。"
            )
            .is_err()
        );
        assert!(
            validate_output(
                "明日の飼料を確認する",
                "はい、承知しました！以下に修正後の文章を示します。修正点としては飼料を資料に変更しました。明日の資料を確認する。"
            )
            .is_err()
        );
        assert!(validate_output("これは十二文字以上の文章です。", "短い").is_err());
    }

    fn spawn_mock_server(
        status_line: &'static str,
        body: String,
    ) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut raw = Vec::new();
            while !raw.ends_with(b"\r\n\r\n") {
                let mut byte = [0];
                socket.read_exact(&mut byte).unwrap();
                raw.push(byte[0]);
            }
            let headers = String::from_utf8_lossy(&raw).into_owned();
            let length: usize = headers
                .lines()
                .find_map(|line| {
                    line.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|s| s.trim().parse().ok())
                })
                .unwrap_or(0);
            let mut req_body = vec![0u8; length];
            socket.read_exact(&mut req_body).unwrap();
            let response = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).unwrap();
            format!("{headers}{}", String::from_utf8_lossy(&req_body))
        });
        (format!("http://{addr}/v1/chat/completions"), handle)
    }

    #[test]
    fn openai_standard_request_omits_chat_template_kwargs_by_default() {
        let response_json = serde_json::json!({
            "choices": [{
                "message": { "content": "明日の資料を確認してください。" }
            }]
        })
        .to_string();
        let (endpoint, server) = spawn_mock_server("200 OK", response_json);

        let opts = PostprocessOptions {
            enabled: true,
            endpoint: Some(endpoint),
            model: "gpt-4o-mini".into(),
            enable_thinking: None,
            ..Default::default()
        };
        let pp = Postprocessor::new(opts);
        let res = pp.process("明日の飼料を確認してください。", &Vocabulary::default());
        let captured = server.join().unwrap();

        assert_eq!(res.text, "明日の資料を確認してください。");
        assert!(res.llm_used);
        assert!(!captured.contains("chat_template_kwargs"));
    }

    #[test]
    fn llm_success_applies_replace_then_llm_with_thinking_option() {
        let response_json = serde_json::json!({
            "choices": [{
                "message": { "content": "T3 Codeの資料を確認してください。" }
            }]
        })
        .to_string();
        let (endpoint, server) = spawn_mock_server("200 OK", response_json);

        let opts = PostprocessOptions {
            enabled: true,
            endpoint: Some(endpoint),
            model: "nemotron-bolt".into(),
            enable_thinking: Some(false),
            ..Default::default()
        };
        let mut vocab = Vocabulary::default();
        vocab
            .replace
            .insert("キースリコード".into(), "T3 Code".into());
        vocab.terms.push("mozu".into());

        let pp = Postprocessor::new(opts);
        let res = pp.process("キースリコードの飼料を確認してください。", &vocab);
        let captured = server.join().unwrap();

        assert_eq!(res.text, "T3 Codeの資料を確認してください。");
        assert!(res.replaced);
        assert!(res.llm_used);
        assert!(res.fallback_reason.is_none());
        assert!(captured.contains("/v1/chat/completions"));
        assert!(captured.contains("\"enable_thinking\":false"));
        assert!(captured.contains("T3 Codeの飼料を確認してください。"));
    }

    #[test]
    fn llm_failure_falls_back_to_stage1_text() {
        let (endpoint, server) = spawn_mock_server("500 Internal Server Error", "boom".into());
        let opts = PostprocessOptions {
            enabled: true,
            endpoint: Some(endpoint),
            ..Default::default()
        };
        let mut vocab = Vocabulary::default();
        vocab.replace.insert("ブイラム".into(), "VRAM".into());

        let pp = Postprocessor::new(opts);
        let res = pp.process("ブイラムを節約したいです。", &vocab);
        let _ = server.join().unwrap();

        assert_eq!(res.text, "VRAMを節約したいです。");
        assert!(res.replaced);
        assert!(!res.llm_used);
        assert!(res.fallback_reason.is_some());
    }

    #[test]
    fn skips_llm_when_short_or_disabled() {
        let opts = PostprocessOptions {
            enabled: true,
            endpoint: Some("http://127.0.0.1:1/v1/chat/completions".into()),
            min_chars: 6,
            ..Default::default()
        };
        let pp = Postprocessor::new(opts);
        let res = pp.process("はい。", &Vocabulary::default());
        assert_eq!(res.text, "はい。");
        assert!(!res.llm_used);
        assert!(res.fallback_reason.is_none());
    }
}
