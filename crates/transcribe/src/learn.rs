//! ユーザーの手直し差分から決定的（モデル不要）に語彙を学習する。
//!
//! 1. 貼り付け直後のテキストと、ユーザーが手で修正したテキストの差分 `(from, to)` を抽出
//! 2. `corrections.jsonl` に 1 行 1 件で記録（将来の LoRA 学習データとしてもそのまま使える）
//! 3. 同じ修正がしきい値回数（既定 2 回）以上現れたら、安全な語だけを `learned.toml` へ昇格

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;
use serde::{Deserialize, Serialize};

use crate::vocabulary::Vocabulary;

/// 同じ修正が何回記録されたら自動学習辞書（`learned.toml`）へ昇格するか。
pub const DEFAULT_PROMOTE_THRESHOLD: usize = 2;

/// 1 回の手直し記録（`corrections.jsonl` の 1 行）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Correction {
    /// 修正前の誤認識部分。
    pub from: String,
    /// ユーザーが直した正解部分。
    pub to: String,
    /// 貼り付けた元の全文。
    pub raw: String,
    /// 修正を反映した全文。
    pub fixed: String,
    /// 前面アプリのウィンドウタイトル（空可）。
    #[serde(default)]
    pub app: String,
    /// 記録時刻（UNIX 秒）。
    #[serde(default)]
    pub ts: u64,
}

impl Correction {
    pub fn new(from: String, to: String, raw: String, fixed: String, app: String) -> Self {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        Self {
            from,
            to,
            raw,
            fixed,
            app,
            ts,
        }
    }
}

/// 貼り付け直後の入力欄（`after_paste`）と編集後の入力欄（`edited`）の差分から、
/// 貼り付け文（`pasted`）に対する単一の誤認識修正 `(from, to)` を安全に抽出する。
///
/// 追記・削除のみ、別箇所の編集、文章全体の書き直しは `None` を返す。
pub fn extract_correction(
    pasted: &str,
    after_paste: &str,
    edited: &str,
) -> Option<(String, String)> {
    let pasted = pasted.trim();
    if pasted.is_empty() || after_paste == edited {
        return None;
    }

    let before_chars: Vec<char> = after_paste.chars().collect();
    let after_chars: Vec<char> = edited.chars().collect();

    let mut prefix = 0;
    while prefix < before_chars.len()
        && prefix < after_chars.len()
        && before_chars[prefix] == after_chars[prefix]
    {
        prefix += 1;
    }

    let mut before_end = before_chars.len();
    let mut after_end = after_chars.len();
    while before_end > prefix
        && after_end > prefix
        && before_chars[before_end - 1] == after_chars[after_end - 1]
    {
        before_end -= 1;
        after_end -= 1;
    }

    // 編集位置が貼り付け文（after_paste 内の末尾側一致）の範囲内に収まっているか検証する
    let pasted_byte_start = after_paste.rfind(pasted)?;
    let pasted_char_start = after_paste[..pasted_byte_start].chars().count();
    let pasted_char_end = pasted_char_start + pasted.chars().count();
    if prefix < pasted_char_start || before_end > pasted_char_end {
        return None;
    }

    let from: String = before_chars[prefix..before_end].iter().collect();
    let to: String = after_chars[prefix..after_end].iter().collect();
    let from = from.trim();
    let to = to.trim();

    if from.is_empty() || to.is_empty() || from == to {
        return None;
    }
    if from.contains(['\n', '\r']) || to.contains(['\n', '\r']) {
        return None;
    }

    let from_len = from.chars().count();
    let to_len = to.chars().count();
    let pasted_len = pasted.chars().count();
    if from_len > 20 || to_len > 24 {
        return None;
    }
    // 長い文の半分以上を書き換えた場合は誤認識修正ではなく文章の書き直しとみなす
    if pasted_len > 12 && from_len * 10 > pasted_len * 6 {
        return None;
    }

    Some((from.to_owned(), to.to_owned()))
}

/// `corrections.jsonl` に 1 件追記する。
pub fn append_correction(path: &Path, entry: &Correction) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("{} を作れません", parent.display()))?;
    }
    let mut line = serde_json::to_string(entry).context("修正記録の JSON 化に失敗しました")?;
    line.push('\n');
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("{} を開けません", path.display()))?;
    file.write_all(line.as_bytes())
        .with_context(|| format!("{} に書けません", path.display()))?;
    Ok(())
}

/// `corrections.jsonl` を読み込む（ファイルがない・壊れた行がある場合は無視して継続）。
pub fn load_corrections(path: &Path) -> Vec<Correction> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .filter_map(|line| serde_json::from_str::<Correction>(line).ok())
        .collect()
}

/// 修正履歴から自動学習辞書（`learned.toml` 相当）を組み立てる。
///
/// - `terms`: 誤認識側（`from`）の揺れを合算し、同じ `to` が `promote_threshold` 回以上記録され、
///   一般語フィルタ（`is_useful_term`）を通った語を追加
/// - `replace`: 同じ `(from, to)` が `promote_threshold` 回以上記録され、
///   文脈非依存で誤爆しにくい語（`is_safe_replace`）かつ衝突がない場合のみ追加
pub fn build_learned_vocabulary(
    corrections: &[Correction],
    promote_threshold: usize,
) -> Vocabulary {
    let threshold = promote_threshold.max(1);
    let mut pair_counts: BTreeMap<(&str, &str), usize> = BTreeMap::new();
    let mut to_counts: BTreeMap<&str, usize> = BTreeMap::new();
    let mut from_targets: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();

    for c in corrections {
        let from = c.from.trim();
        let to = c.to.trim();
        if from.is_empty() || to.is_empty() || from == to {
            continue;
        }
        *pair_counts.entry((from, to)).or_insert(0) += 1;
        *to_counts.entry(to).or_insert(0) += 1;
        from_targets.entry(from).or_default().insert(to);
    }

    let mut terms_set: BTreeSet<String> = BTreeSet::new();
    for (to, count) in to_counts {
        if count >= threshold && is_useful_term(to) {
            terms_set.insert(to.to_owned());
        }
    }

    let mut replace: BTreeMap<String, String> = BTreeMap::new();
    for ((from, to), count) in pair_counts {
        if count < threshold {
            continue;
        }
        let ambiguous = from_targets
            .get(from)
            .is_some_and(|targets| targets.len() > 1);
        if !ambiguous && is_safe_replace(from, to) {
            replace.insert(from.to_owned(), to.to_owned());
        }
    }

    Vocabulary {
        terms: terms_set.into_iter().collect(),
        replace,
    }
}

fn is_hiragana(c: char) -> bool {
    ('\u{3040}'..='\u{309F}').contains(&c)
}

/// `terms`（LLM ヒント）に昇格させる価値がある語かの決定的な判定。
/// 1 文字の語と、ひらがな・記号だけの語のみを除外する。
fn is_useful_term(to: &str) -> bool {
    let len = to.chars().count();
    if !(2..=24).contains(&len) {
        return false;
    }
    !to.chars()
        .all(|c| is_hiragana(c) || c.is_ascii_punctuation() || c.is_whitespace())
}

/// `[replace]` に自動昇格しても逆誤爆しにくいかの決定的な安全判定。
fn is_safe_replace(from: &str, to: &str) -> bool {
    let from_len = from.chars().count();
    let to_len = to.chars().count();
    if from_len < 3 || to_len == 0 || from_len > 20 || to_len > 24 {
        return false;
    }
    // ひらがな・記号だけの語は一般語や助詞と衝突しやすいので自動置換しない
    let all_hiragana_or_punct = from
        .chars()
        .all(|c| is_hiragana(c) || c.is_ascii_punctuation() || c.is_whitespace());
    if all_hiragana_or_punct {
        return false;
    }
    true
}

/// `learned.toml` 用の読みやすい TOML テキストを生成する。
pub fn format_learned_toml(vocab: &Vocabulary) -> String {
    let mut out = String::from(
        "# mozu が手直し履歴（corrections.jsonl）から自動学習した辞書。\n\
         # 不要な行は自由に削除してよい。vocabulary.toml（手書き）の設定が常に優先される。\n\n",
    );
    out.push_str("terms = [\n");
    for term in &vocab.terms {
        out.push_str("  ");
        out.push_str(&toml::Value::String(term.clone()).to_string());
        out.push_str(",\n");
    }
    out.push_str("]\n\n[replace]\n");
    for (from, to) in &vocab.replace {
        out.push_str(&toml::Value::String(from.clone()).to_string());
        out.push_str(" = ");
        out.push_str(&toml::Value::String(to.clone()).to_string());
        out.push('\n');
    }
    out
}

/// 修正を `corrections.jsonl` に追記し、`learned.toml` を再生成して保存する。
/// 戻り値は再生成後の自動学習辞書。
pub fn record_and_update_learned(
    corrections_path: &Path,
    learned_path: &Path,
    entry: &Correction,
    promote_threshold: usize,
) -> anyhow::Result<Vocabulary> {
    append_correction(corrections_path, entry)?;
    let all = load_corrections(corrections_path);
    let vocab = build_learned_vocabulary(&all, promote_threshold);
    if !vocab.terms.is_empty() || !vocab.replace.is_empty() || learned_path.exists() {
        let content = format_learned_toml(&vocab);
        std::fs::write(learned_path, content)
            .with_context(|| format!("{} に書けません", learned_path.display()))?;
    }
    Ok(vocab)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vocabulary::parse_vocabulary;

    #[test]
    fn extract_correction_finds_single_span() {
        let pasted = "関西エージェントにレビューを依頼してください。";
        let after_paste = "前の文。関西エージェントにレビューを依頼してください。";
        let edited = "前の文。監査エージェントにレビューを依頼してください。";
        assert_eq!(
            extract_correction(pasted, after_paste, edited),
            Some(("関西".into(), "監査".into()))
        );
    }

    #[test]
    fn extract_correction_ignores_append_delete_or_unrelated_edit() {
        let pasted = "テストです。";
        assert_eq!(
            extract_correction(pasted, "テストです。", "テストです。追記しました。"),
            None
        );
        assert_eq!(
            extract_correction(pasted, "前の文。テストです。", "直した文。テストです。"),
            None
        );
        // 前の文に同じ単語があっても、貼り付け範囲外の編集は無視する
        assert_eq!(
            extract_correction(
                "今回のテストです。",
                "前の文のテスト。今回のテストです。",
                "前の文の確認。今回のテストです。"
            ),
            None
        );
        assert_eq!(
            extract_correction(
                "これは長い文章なので全部書き換えたら無視してほしい。",
                "これは長い文章なので全部書き換えたら無視してほしい。",
                "まったく別の内容に差し替えました。"
            ),
            None
        );
    }

    #[test]
    fn build_learned_promotes_repeated_safe_pairs_and_skips_ambiguous() {
        let make = |from: &str, to: &str| Correction {
            from: from.into(),
            to: to.into(),
            raw: from.into(),
            fixed: to.into(),
            app: String::new(),
            ts: 0,
        };
        let list = vec![
            make("スコア破る", "score.yaml"),
            make("スコア破る", "score.yaml"),
            make("関西", "監査"), // 2文字なので terms のみ、replace には昇格しない
            make("関西", "監査"),
            // from が揺れても to が合算 2 回なら terms に昇格（replace には入らない）
            make("ビフラ", "Riffra"),
            make("リフラ", "Riffra"),
            // 1文字・ひらがなのみは terms から除外される
            make("ショー", "章"),
            make("ショー", "章"),
            make("あいう", "えおか"),
            make("あいう", "えおか"),
            // 曖昧な衝突（同じ from に別の to）は replace に昇格しない
            make("テスト語", "候補A"),
            make("テスト語", "候補A"),
            make("テスト語", "候補B"),
        ];

        let vocab = build_learned_vocabulary(&list, 2);
        assert_eq!(
            vocab.replace.get("スコア破る").map(String::as_str),
            Some("score.yaml")
        );
        assert!(!vocab.replace.contains_key("関西"));
        assert!(!vocab.replace.contains_key("ビフラ"));
        assert!(!vocab.replace.contains_key("リフラ"));
        assert!(!vocab.replace.contains_key("テスト語"));
        assert!(vocab.terms.contains(&"score.yaml".to_owned()));
        assert!(vocab.terms.contains(&"監査".to_owned()));
        assert!(vocab.terms.contains(&"Riffra".to_owned()));
        assert!(!vocab.terms.contains(&"章".to_owned()));
        assert!(!vocab.terms.contains(&"えおか".to_owned()));

        let toml_text = format_learned_toml(&vocab);
        let reparsed = parse_vocabulary(&toml_text).unwrap();
        assert_eq!(reparsed, vocab);
    }
}
