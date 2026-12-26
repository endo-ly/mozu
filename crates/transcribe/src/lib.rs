//! 音声認識（STT）の後処理と自動学習。
//!
//! - `vocabulary`: 語彙辞書（`vocabulary.toml` / `learned.toml`）の解析・合成・決定的置換
//! - `postprocess`: OpenAI 互換 LLM 校正（Fail-Open 設計）
//! - `learn`: ユーザーの手直し差分からの決定的学習（`corrections.jsonl` → `learned.toml`）
//!
//! 読み上げ側の `mozu-speak`（`clean` / `readings`）と対になる、文字起こしテキスト側の処理を担う。
//! 辞書のファイル配置や設定の読み込みは呼び出し元（`apps/tray`・`apps/cli`）で解決し、
//! このクレート自体は `mozu-config` に依存しない。

mod learn;
mod postprocess;
mod vocabulary;

pub use learn::{
    Correction, DEFAULT_PROMOTE_THRESHOLD, append_correction, build_learned_vocabulary,
    extract_correction, format_learned_toml, load_corrections, record_and_update_learned,
};
pub use postprocess::{
    PostprocessOptions, PostprocessResult, Postprocessor, clean_output, validate_output,
};
pub use vocabulary::{Vocabulary, apply_replacements, parse_vocabulary};
