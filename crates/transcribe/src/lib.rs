//! 音声認識（STT）の後処理。決定的辞書置換（`vocabulary`）→ OpenAI 互換 LLM 校正（`postprocess`）。
//!
//! 読み上げ側の `mozu-speak`（`clean` / `readings`）と対になる、文字起こしテキスト側の処理を担う。
//! 辞書のファイル配置や設定の読み込みは呼び出し元（`apps/tray`・`apps/cli`）で解決し、
//! このクレート自体は `mozu-config` に依存しない。

mod postprocess;
mod vocabulary;

pub use postprocess::{
    PostprocessOptions, PostprocessResult, Postprocessor, clean_output, validate_output,
};
pub use vocabulary::{Vocabulary, apply_replacements, parse_vocabulary};
