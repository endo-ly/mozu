//! 音声認識の後処理で使う語彙辞書（`vocabulary.toml`）。
//!
//! - `terms`: LLM に文脈ヒントとして渡す固有名詞・技術用語リスト
//! - `replace`: LLM を使わず決定的に置き換える語（長い見出しから順に一致箇所を置換）

use std::collections::BTreeMap;

use anyhow::Context;
use serde::Deserialize;

/// `vocabulary.toml` の内容。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Vocabulary {
    /// LLM に文脈ヒントとして渡す固有名詞・技術用語。
    pub terms: Vec<String>,
    /// LLM を使わず決定的に置き換える語（元文字列 → 置換後）。
    pub replace: BTreeMap<String, String>,
}

impl Vocabulary {
    /// 自動学習辞書（`learned`）の上に、利用者手書き辞書（`self`）を優先して重ねる。
    pub fn overlay_on(&self, learned: &Vocabulary) -> Vocabulary {
        let mut terms = self.terms.clone();
        for term in &learned.terms {
            if !terms.iter().any(|existing| existing == term) {
                terms.push(term.clone());
            }
        }
        let mut replace = learned.replace.clone();
        for (k, v) in &self.replace {
            replace.insert(k.clone(), v.clone());
        }
        Vocabulary { terms, replace }
    }
}

/// `vocabulary.toml` の文字列を解釈する。
pub fn parse_vocabulary(text: &str) -> anyhow::Result<Vocabulary> {
    toml::from_str(text).context("vocabulary.toml の書き方が違います")
}

/// `[replace]` を単一パスで適用する（長いキーを優先し、置換後の文字列を再置換しない）。
pub fn apply_replacements(text: &str, replace: &BTreeMap<String, String>) -> String {
    if replace.is_empty() || text.is_empty() {
        return text.to_owned();
    }
    let mut entries: Vec<(&str, &str)> = replace
        .iter()
        .filter(|(k, _)| !k.is_empty())
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    if entries.is_empty() {
        return text.to_owned();
    }
    // 長い見出しを先に判定して部分一致の衝突を防ぐ
    entries.sort_by(|(a, _), (b, _)| b.len().cmp(&a.len()).then(a.cmp(b)));

    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        if let Some((from, to)) = entries.iter().find(|(from, _)| rest.starts_with(from)) {
            out.push_str(to);
            rest = &rest[from.len()..];
        } else if let Some(ch) = rest.chars().next() {
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacements_prefer_longer_keys() {
        let mut map = BTreeMap::new();
        map.insert("スピーチ".into(), "speech".into());
        map.insert("スピーチCPP".into(), "speech.cpp".into());
        map.insert("キースリコード".into(), "T3 Code".into());
        map.insert(String::new(), "ignored".into());

        let result = apply_replacements("キースリコードとスピーチCPPを繋ぐ", &map);
        assert_eq!(result, "T3 Codeとspeech.cppを繋ぐ");
    }

    #[test]
    fn replacements_do_not_chain_recursively() {
        let mut map = BTreeMap::new();
        map.insert("スピーチ".into(), "speech.cpp".into());
        map.insert("cpp".into(), "C++".into());

        // 置換結果の "speech.cpp" が "cpp" ルールで壊れないこと
        assert_eq!(
            apply_replacements("スピーチを使う", &map),
            "speech.cppを使う"
        );
        assert_eq!(apply_replacements("cppとスピーチ", &map), "C++とspeech.cpp");
    }

    #[test]
    fn parses_example_vocabulary() {
        let vocab = parse_vocabulary(include_str!("../../../vocabulary.example.toml")).unwrap();
        assert!(!vocab.terms.is_empty());
        assert!(vocab.terms.iter().any(|t| t == "mozu"));
    }
}
