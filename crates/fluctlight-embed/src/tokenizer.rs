//! BERT-style WordPiece tokenizer (uncased), compatible with Hugging Face
//! `tokenizer.json` files whose model type is `WordPiece` and with plain `vocab.txt`.

use crate::{err, EmbedError, Result};
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct WordPiece {
    vocab: HashMap<String, u32>,
    unk: u32,
    cls: Option<u32>,
    sep: Option<u32>,
    lowercase: bool,
    prefix: String,
    max_chars: usize,
}

fn is_cjk(c: char) -> bool {
    matches!(c as u32,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x20000..=0x2A6DF | 0x2A700..=0x2B73F |
        0x2B740..=0x2B81F | 0x2B820..=0x2CEAF | 0xF900..=0xFAFF | 0x2F800..=0x2FA1F)
}

fn is_punct(c: char) -> bool {
    if c.is_ascii() {
        return c.is_ascii_punctuation();
    }
    if c.is_alphanumeric() || c.is_whitespace() {
        return false;
    }
    matches!(c as u32, 0x2000..=0x206F | 0x2E00..=0x2E7F | 0x3000..=0x303F | 0xFE30..=0xFE4F | 0xFF00..=0xFF65 | 0x00A1..=0x00BF)
}

/// Fold common Latin accented letters (already lowercased) to their base letter, matching
/// what NFD + mark removal does for those characters. Combining marks are dropped.
fn fold_accent(c: char) -> Option<char> {
    const TABLE: &[(&str, char)] = &[
        ("àáâãäåāăą", 'a'),
        ("çćĉċč", 'c'),
        ("ď", 'd'),
        ("èéêëēĕėęě", 'e'),
        ("ĝğġģ", 'g'),
        ("ĥ", 'h'),
        ("ìíîïĩīĭį", 'i'),
        ("ĵ", 'j'),
        ("ķ", 'k'),
        ("ĺļľ", 'l'),
        ("ñńņň", 'n'),
        ("òóôõöōŏő", 'o'),
        ("ŕŗř", 'r'),
        ("śŝşš", 's'),
        ("ţť", 't'),
        ("ùúûüũūŭůűų", 'u'),
        ("ŵ", 'w'),
        ("ýÿŷ", 'y'),
        ("źżž", 'z'),
    ];
    if (0x300..=0x36F).contains(&(c as u32)) {
        return None;
    }
    if (c as u32) < 0xC0 {
        return Some(c);
    }
    for (set, base) in TABLE {
        if set.contains(c) {
            return Some(*base);
        }
    }
    Some(c)
}

impl WordPiece {
    /// Build from an ordered token list (index = id).
    pub fn from_tokens(tokens: &[String], lowercase: bool) -> Result<Self> {
        let vocab: HashMap<String, u32> = tokens
            .iter()
            .enumerate()
            .map(|(i, t)| (t.clone(), i as u32))
            .collect();
        Self::from_vocab(vocab, "[UNK]", "##", 100, lowercase)
    }

    fn from_vocab(
        vocab: HashMap<String, u32>,
        unk_token: &str,
        prefix: &str,
        max_chars: usize,
        lowercase: bool,
    ) -> Result<Self> {
        let unk = *vocab
            .get(unk_token)
            .ok_or_else(|| EmbedError(format!("tokenizer: unk token {unk_token} not in vocab")))?;
        Ok(WordPiece {
            cls: vocab.get("[CLS]").copied(),
            sep: vocab.get("[SEP]").copied(),
            vocab,
            unk,
            lowercase,
            prefix: prefix.to_string(),
            max_chars,
        })
    }

    pub fn from_tokenizer_json(path: &Path) -> Result<Self> {
        let raw =
            std::fs::read(path).map_err(|e| EmbedError(format!("read {}: {e}", path.display())))?;
        let v: serde_json::Value = serde_json::from_slice(&raw)?;
        let model = &v["model"];
        if model["type"].as_str() != Some("WordPiece") {
            return err(format!(
                "tokenizer: only WordPiece tokenizer.json is supported (got {:?})",
                model["type"]
            ));
        }
        let vocab_obj = model["vocab"]
            .as_object()
            .ok_or_else(|| EmbedError("tokenizer: missing model.vocab".into()))?;
        let mut vocab = HashMap::with_capacity(vocab_obj.len());
        for (k, id) in vocab_obj {
            let id = id
                .as_u64()
                .ok_or_else(|| EmbedError("tokenizer: non-integer id".into()))?;
            vocab.insert(k.clone(), id as u32);
        }
        let lowercase = v["normalizer"]["lowercase"].as_bool().unwrap_or(true);
        Self::from_vocab(
            vocab,
            model["unk_token"].as_str().unwrap_or("[UNK]"),
            model["continuing_subword_prefix"].as_str().unwrap_or("##"),
            model["max_input_chars_per_word"].as_u64().unwrap_or(100) as usize,
            lowercase,
        )
    }

    pub fn from_vocab_txt(path: &Path, lowercase: bool) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let tokens: Vec<String> = text.lines().map(|l| l.to_string()).collect();
        Self::from_tokens(&tokens, lowercase)
    }

    /// Load `tokenizer.json`, falling back to `vocab.txt`, from a model directory.
    pub fn from_dir(dir: &Path) -> Result<Self> {
        let tj = dir.join("tokenizer.json");
        if tj.exists() {
            return Self::from_tokenizer_json(&tj);
        }
        let vt = dir.join("vocab.txt");
        if vt.exists() {
            return Self::from_vocab_txt(&vt, true);
        }
        err(format!(
            "no tokenizer.json or vocab.txt in {}",
            dir.display()
        ))
    }

    pub fn vocab_size(&self) -> usize {
        self.vocab.len()
    }

    pub fn unk_id(&self) -> u32 {
        self.unk
    }

    /// BERT basic tokenization: clean, split CJK, lowercase + strip accents, split punctuation.
    pub fn basic_tokenize(&self, text: &str) -> Vec<String> {
        let mut words = Vec::new();
        let mut cur = String::new();
        let flush = |cur: &mut String, words: &mut Vec<String>| {
            if !cur.is_empty() {
                words.push(std::mem::take(cur));
            }
        };
        for c in text.chars() {
            let cp = c as u32;
            if cp == 0 || cp == 0xFFFD || (c.is_control() && !c.is_whitespace()) {
                continue;
            }
            if c.is_whitespace() {
                flush(&mut cur, &mut words);
                continue;
            }
            let lowered: Vec<char> = if self.lowercase {
                c.to_lowercase().filter_map(fold_accent).collect()
            } else {
                vec![c]
            };
            for lc in lowered {
                if is_cjk(lc) || is_punct(lc) {
                    flush(&mut cur, &mut words);
                    words.push(lc.to_string());
                } else {
                    cur.push(lc);
                }
            }
        }
        flush(&mut cur, &mut words);
        words
    }

    fn wordpiece(&self, word: &str, out: &mut Vec<u32>) {
        let chars: Vec<char> = word.chars().collect();
        if chars.len() > self.max_chars {
            out.push(self.unk);
            return;
        }
        let mut pieces = Vec::new();
        let mut start = 0;
        while start < chars.len() {
            let mut end = chars.len();
            let mut found = None;
            while start < end {
                let mut s: String = chars[start..end].iter().collect();
                if start > 0 {
                    s.insert_str(0, &self.prefix);
                }
                if let Some(&id) = self.vocab.get(&s) {
                    found = Some(id);
                    break;
                }
                end -= 1;
            }
            match found {
                Some(id) => {
                    pieces.push(id);
                    start = end;
                }
                None => {
                    out.push(self.unk);
                    return;
                }
            }
        }
        out.extend(pieces);
    }

    /// Encode text into token ids; `add_special` wraps with `[CLS]` … `[SEP]`.
    pub fn encode(&self, text: &str, add_special: bool) -> Vec<u32> {
        let mut ids = Vec::new();
        if add_special {
            if let Some(c) = self.cls {
                ids.push(c);
            }
        }
        for w in self.basic_tokenize(text) {
            self.wordpiece(&w, &mut ids);
        }
        if add_special {
            if let Some(s) = self.sep {
                ids.push(s);
            }
        }
        ids
    }

    pub fn cls_id(&self) -> Option<u32> {
        self.cls
    }

    pub fn sep_id(&self) -> Option<u32> {
        self.sep
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny() -> WordPiece {
        let toks: Vec<String> = [
            "[PAD]", "[UNK]", "[CLS]", "[SEP]", "un", "##aff", "##able", "dark", "mode", "!",
            "cafe", ",", "the",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        WordPiece::from_tokens(&toks, true).unwrap()
    }

    #[test]
    fn wordpiece_greedy_longest_match() {
        let t = tiny();
        assert_eq!(t.encode("unaffable", false), vec![4, 5, 6]);
        assert_eq!(t.encode("Dark MODE!", true), vec![2, 7, 8, 9, 3]);
        assert_eq!(t.encode("zzz", false), vec![1]);
    }

    #[test]
    fn accents_punct_and_cjk() {
        let t = tiny();
        assert_eq!(t.encode("Café, the", false), vec![10, 11, 12]);
        assert_eq!(t.basic_tokenize("a中b"), vec!["a", "中", "b"]);
        assert_eq!(t.basic_tokenize("éx"), vec!["ex"]);
    }
}
