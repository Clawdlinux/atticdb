//! The local model behind hybrid search (D121), built only with the `semantic` feature.
//!
//! It is Model2Vec's `potion-base-8M`: a static table of 29,528 token vectors of 256 values.
//! A text's vector is the mean of its tokens' rows. There is no network at inference, no
//! native code and no new crate. This file holds the 2 parts that need code: BERT's WordPiece
//! tokenizer and a reader for the 1 F32 tensor in `model.safetensors`.
//!
//! `atticdb model fetch` downloads the pinned files once, with curl, and checks their BLAKE3
//! digests. [`StaticModel::load`] checks them again, so a store's index always names the
//! exact weights it was built with.

use atticdb_core::Embedder;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The model's Hugging Face repo. MIT licensed.
pub const REPO: &str = "minishlab/potion-base-8M";
/// The commit its files are pinned to.
pub const REVISION: &str = "bf8b056651a2c21b8d2565580b8569da283cab23";
/// The folder name `atticdb model fetch` uses under `<home>/models`.
pub const NAME: &str = "potion-base-8M";
/// What the vector index records. A new revision or digest gets a new id, so stores rebuild.
const ID: &str = "potion-base-8M@bf8b056";

/// Each file: name, size in bytes and BLAKE3 digest. Hugging Face lists `model.safetensors`
/// with SHA-256 `f65d0f32...a223de2`.
const FILES: [(&str, u64, &str); 2] = [
    ("tokenizer.json", 683_666, "ca033e2ab84c33be3537a08555e3af2986d85eec2e555cbddf12588e39c779e4"),
    (
        "model.safetensors",
        30_236_760,
        "82efbdca782502a13cb343507af0c93329e7c55dcc2894ea6fc61c8780151c0c",
    ),
];
/// Tokens a text is cut to, as Model2Vec does by default.
const MAX_TOKENS: usize = 512;
/// A word with more chars is 1 unknown token, as in BERT.
const MAX_WORD_CHARS: usize = 100;
/// How long curl may take per file, in seconds.
const FETCH_TIME: &str = "600";

/// `potion-base-8M`, loaded and checked.
pub struct StaticModel {
    vocab: HashMap<String, u32>,
    unknown: Option<u32>,
    dim: usize,
    /// Row `id` is `rows[id * dim..(id + 1) * dim]`.
    rows: Vec<f32>,
}

impl std::fmt::Debug for StaticModel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StaticModel")
            .field("id", &ID)
            .field("vocab", &self.vocab.len())
            .field("dim", &self.dim)
            .finish_non_exhaustive()
    }
}

impl StaticModel {
    /// Reads the model from `dir`, which `atticdb model fetch` filled. Every file must match
    /// its pinned size and digest.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let [tokenizer, weights] = FILES.map(|(name, size, digest)| {
            let path = dir.join(name);
            let bytes = std::fs::read(&path).map_err(|error| {
                format!("{}: {error}. Run `atticdb model fetch` first", path.display())
            })?;
            check(name, &bytes, size, digest)?;
            Ok::<_, String>(bytes)
        });
        let (tokenizer, weights) = (tokenizer?, weights?);
        let tokenizer: Value = serde_json::from_slice(&tokenizer)
            .map_err(|error| format!("tokenizer.json: {error}"))?;
        let vocab: HashMap<String, u32> = tokenizer["model"]["vocab"]
            .as_object()
            .ok_or("tokenizer.json has no WordPiece vocab")?
            .iter()
            .filter_map(|(token, id)| Some((token.clone(), u32::try_from(id.as_u64()?).ok()?)))
            .collect();
        let unknown = tokenizer["model"]["unk_token"].as_str().and_then(|unk| vocab.get(unk));
        let unknown = unknown.copied();
        let (rows, count, dim) = embeddings(&weights)?;
        if vocab.values().any(|&id| id as usize >= count) || dim == 0 {
            return Err("model.safetensors is smaller than its vocab".into());
        }
        Ok(Self { vocab, unknown, dim, rows })
    }

    /// The ids of `text`'s WordPiece tokens, as BERT's uncased tokenizer gives them without
    /// special tokens.
    pub fn tokens(&self, text: &str) -> Vec<u32> {
        let mut ids = Vec::new();
        for word in words(&normalize(text)) {
            self.word_piece(&word, &mut ids);
        }
        ids
    }

    /// Greedy longest match first. A word with no full split is 1 unknown token.
    fn word_piece(&self, word: &str, ids: &mut Vec<u32>) {
        let unknown = |ids: &mut Vec<u32>| ids.extend(self.unknown);
        if word.chars().count() > MAX_WORD_CHARS {
            return unknown(ids);
        }
        let (held, mut start) = (ids.len(), 0);
        while start < word.len() {
            let mut end = word.len();
            let found = loop {
                let piece = &word[start..end];
                let id = if start == 0 {
                    self.vocab.get(piece)
                } else {
                    self.vocab.get(&format!("##{piece}"))
                };
                if let Some(&id) = id {
                    break Some(id);
                }
                match word[start..end].char_indices().last() {
                    Some((0, _)) | None => break None,
                    Some((last, _)) => end = start + last,
                }
            };
            let Some(id) = found else {
                ids.truncate(held);
                return unknown(ids);
            };
            ids.push(id);
            start = end;
        }
    }
}

impl Embedder for StaticModel {
    fn id(&self) -> &str {
        ID
    }

    fn dim(&self) -> usize {
        self.dim
    }

    /// The sum of the known tokens' rows. Unknown tokens are dropped, as Model2Vec does. The
    /// index scales it to unit length.
    fn embed(&self, text: &str) -> Vec<f32> {
        let mut sum = vec![0.0; self.dim];
        let mut tokens = self.tokens(text);
        tokens.retain(|&id| Some(id) != self.unknown);
        for id in tokens.into_iter().take(MAX_TOKENS) {
            let row = &self.rows[id as usize * self.dim..(id as usize + 1) * self.dim];
            sum.iter_mut().zip(row).for_each(|(sum, value)| *sum += value);
        }
        sum
    }
}

/// Checks a file's size and BLAKE3 digest.
fn check(name: &str, bytes: &[u8], size: u64, digest: &str) -> Result<(), String> {
    let got = blake3::hash(bytes).to_hex();
    if bytes.len() as u64 != size || got.as_str() != digest {
        return Err(format!(
            "{name} is not the pinned {REPO} file. Run `atticdb model fetch` again"
        ));
    }
    Ok(())
}

/// The `embeddings` tensor of a safetensors file: its F32 values, rows and columns. The file
/// is an 8-byte little-endian header length, a JSON header, then the raw tensor bytes.
fn embeddings(bytes: &[u8]) -> Result<(Vec<f32>, usize, usize), String> {
    let bad = |why: &str| format!("model.safetensors: {why}");
    let (len, rest) = bytes.split_first_chunk::<8>().ok_or_else(|| bad("too short"))?;
    let len = usize::try_from(u64::from_le_bytes(*len)).map_err(|_| bad("header too long"))?;
    let header = rest.get(..len).ok_or_else(|| bad("header too long"))?;
    let header: Value = serde_json::from_slice(header).map_err(|error| bad(&error.to_string()))?;
    let tensor = &header["embeddings"];
    let shape: Vec<usize> = tensor["shape"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| usize::try_from(n.as_u64()?).ok())
        .collect();
    let offsets: Vec<usize> = tensor["data_offsets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|n| usize::try_from(n.as_u64()?).ok())
        .collect();
    let (&[rows, cols], &[from, to]) = (&shape[..], &offsets[..]) else {
        return Err(bad("no 2-dimensional embeddings tensor"));
    };
    if tensor["dtype"] != "F32" || to.checked_sub(from) != rows.checked_mul(cols * 4) {
        return Err(bad("embeddings are not F32 of their shape"));
    }
    let data = rest[len..].get(from..to).ok_or_else(|| bad("tensor past the end"))?;
    let values = data.as_chunks::<4>().0.iter().map(|bytes| f32::from_le_bytes(*bytes));
    Ok((values.collect(), rows, cols))
}

/// BERT's normalizer, uncased: drops control chars, maps whitespace to a space, spaces out CJK
/// ideographs, lowercases and strips accents. Without Unicode tables it strips the accents of
/// Latin letters and drops combining marks. Rarer marks stay, as do some format chars.
fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c == '\0' || c == '\u{fffd}' || control(c) {
            continue;
        }
        if cjk(c) {
            out.extend([' ', c, ' ']);
        } else if c.is_whitespace() {
            out.push(' ');
        } else {
            for lower in c.to_lowercase() {
                out.extend(strip_accent(lower));
            }
        }
    }
    out
}

/// BERT's pre-tokenizer: split on whitespace, and every punctuation char is its own word.
fn words(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut word = String::new();
    for c in text.chars() {
        if c.is_whitespace() || punctuation(c) {
            if !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            if punctuation(c) {
                words.push(c.to_string());
            }
        } else {
            word.push(c);
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// Unicode's "other" chars that BERT drops: controls, and common format and private ones.
fn control(c: char) -> bool {
    if matches!(c, '\t' | '\n' | '\r') {
        return false;
    }
    c.is_control()
        || matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}')
        || matches!(c, '\u{2060}'..='\u{2064}' | '\u{feff}' | '\u{e000}'..='\u{f8ff}')
}

/// The CJK ideograph blocks BERT spaces out.
fn cjk(c: char) -> bool {
    matches!(c,
        '\u{4e00}'..='\u{9fff}'
        | '\u{3400}'..='\u{4dbf}'
        | '\u{20000}'..='\u{2a6df}'
        | '\u{2a700}'..='\u{2b73f}'
        | '\u{2b740}'..='\u{2b81f}'
        | '\u{2b820}'..='\u{2ceaf}'
        | '\u{f900}'..='\u{faff}'
        | '\u{2f800}'..='\u{2fa1f}')
}

/// Every ASCII char that isn't a letter, digit or space, as BERT has it, and the common
/// Unicode punctuation.
fn punctuation(c: char) -> bool {
    c.is_ascii_punctuation()
        || matches!(c, '¡' | '§' | '«' | '¶' | '·' | '»' | '¿')
        || matches!(c, '\u{2010}'..='\u{2027}' | '\u{2030}'..='\u{205e}')
        || matches!(c, '\u{3001}'..='\u{3003}' | '\u{3008}'..='\u{3011}' | '\u{3014}'..='\u{301f}')
        || matches!(c, '\u{ff01}'..='\u{ff0f}' | '\u{ff1a}'..='\u{ff20}' | '\u{ff3b}'..='\u{ff40}')
        || matches!(c, '\u{ff5b}'..='\u{ff65}')
}

/// A lowercase Latin letter without its accent. Combining marks give nothing.
fn strip_accent(c: char) -> Option<char> {
    // Latin letters U+00C0 to U+024F whose NFD form is 1 ASCII letter and marks.
    const FROM: &str =
        "àáâãäåçèéêëìíîïñòóôõöùúûüýÿāăąćĉċčďēĕėęěĝğġģĥĩīĭįĵķĺļľńņňōŏőŕŗřśŝşšţťũūŭůűųŵŷź\
                        żžơưǎǐǒǔǖǘǚǜǟǡǧǩǫǭǰǵǹǻȁȃȅȇȉȋȍȏȑȓȕȗșțȟȧȩȫȭȯȱȳ";
    const TO: &str =
        "aaaaaaceeeeiiiinooooouuuuyyaaaccccdeeeeegggghiiiijklllnnnooorrrssssttuuuuuuwyz\
                      zzouaiouuuuuaagkoojgnaaaeeiioorruusthaeooooy";
    if ('\u{300}'..='\u{36f}').contains(&c) {
        return None;
    }
    Some(FROM.chars().position(|from| from == c).and_then(|at| TO.chars().nth(at)).unwrap_or(c))
}

/// The default model folder: `<home>/models/potion-base-8M`.
pub fn default_dir() -> Result<PathBuf, String> {
    Ok(crate::home::dir()?.join("models").join(NAME))
}

/// `atticdb model fetch [--dir <dir>]`: downloads the pinned files with curl, checks them, and
/// moves each into place. Prints the folder and the config line that turns hybrid search on.
pub fn fetch(dir: Option<&Path>) -> u8 {
    match try_fetch(dir) {
        Ok(dir) => {
            println!("atticdb: {REPO} is in {}", dir.display());
            println!(
                "Turn hybrid search on with \"semantic_model\": {} in the server config,",
                Value::from(dir.display().to_string())
            );
            println!("or start the server with --semantic-model {}", dir.display());
            0
        }
        Err(message) => {
            eprintln!("atticdb: {message}");
            1
        }
    }
}

fn try_fetch(dir: Option<&Path>) -> Result<PathBuf, String> {
    let dir = match dir {
        Some(dir) => std::path::absolute(dir).map_err(|error| error.to_string())?,
        None => default_dir()?,
    };
    std::fs::create_dir_all(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    for (name, size, digest) in FILES {
        let path = dir.join(name);
        if std::fs::read(&path).is_ok_and(|bytes| check(name, &bytes, size, digest).is_ok()) {
            continue;
        }
        let url = format!("https://huggingface.co/{REPO}/resolve/{REVISION}/{name}");
        eprintln!("atticdb: downloading {url}");
        let bytes = crate::update::get(&url, FETCH_TIME, size)?;
        check(name, &bytes, size, digest)?;
        let part = dir.join(format!("{name}.part"));
        let written = std::fs::write(&part, &bytes).and_then(|()| std::fs::rename(&part, &path));
        written.map_err(|error| format!("{}: {error}", path.display()))?;
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn text_splits_into_words_as_bert_does() {
        let cases: [(&str, &[&str]); 6] = [
            ("Hello, World!", &["hello", ",", "world", "!"]),
            ("FIN-88 v0.3.1", &["fin", "-", "88", "v0", ".", "3", ".", "1"]),
            ("Café  naïve\tÅngström Łódź", &["cafe", "naive", "angstrom", "łodz"]),
            ("我爱Rust", &["我", "爱", "rust"]),
            ("zero\u{200b}width\u{7}bell", &["zerowidthbell"]),
            ("“quoted” \u{2014} dash", &["“", "quoted", "”", "\u{2014}", "dash"]),
        ];
        for (text, want) in cases {
            assert_eq!(words(&normalize(text)), want, "{text}");
        }
    }

    #[test]
    fn word_pieces_take_the_longest_match_first() {
        let vocab = ["[UNK]", "un", "##aff", "##able", "aff", "able", "##a"];
        let model = StaticModel {
            vocab: vocab.iter().enumerate().map(|(id, t)| (t.to_string(), id as u32)).collect(),
            unknown: Some(0),
            dim: 1,
            rows: (0..vocab.len()).map(|id| id as f32).collect(),
        };
        let cases: [(&str, &[u32]); 5] = [
            ("unaffable", &[1, 2, 3]),
            ("affable able", &[4, 3, 5]),
            ("unaffablex", &[0]),
            ("una", &[1, 6]),
            (&"a".repeat(101), &[0]),
        ];
        for (text, want) in cases {
            assert_eq!(model.tokens(text), want, "{text}");
        }
        assert_eq!(model.embed("unaffable zzz"), [6.0], "unknown tokens add nothing");
    }

    #[test]
    fn safetensors_header_and_rows_are_checked() {
        let file = |header: &str, data: &[f32]| {
            let mut out = (header.len() as u64).to_le_bytes().to_vec();
            out.extend_from_slice(header.as_bytes());
            out.extend(data.iter().flat_map(|x| x.to_le_bytes()));
            out
        };
        let good = r#"{"embeddings":{"dtype":"F32","shape":[2,2],"data_offsets":[0,16]}}"#;
        let got = embeddings(&file(good, &[1.0, 2.0, 3.0, 4.0])).unwrap();
        assert_eq!(got, (vec![1.0, 2.0, 3.0, 4.0], 2, 2));
        let half = r#"{"embeddings":{"dtype":"F16","shape":[2,2],"data_offsets":[0,8]}}"#;
        let short = r#"{"embeddings":{"dtype":"F32","shape":[2,2],"data_offsets":[0,16]}}"#;
        assert!(embeddings(&file(half, &[1.0, 2.0])).is_err(), "F16");
        assert!(embeddings(&file(short, &[1.0])).is_err(), "cut short");
        assert!(embeddings(&[1, 0]).is_err(), "no header");
    }
}
