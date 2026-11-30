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
    /// Chars of a text read before tokenizing: [`MAX_TOKENS`] times the median token length,
    /// as Model2Vec cuts. It bounds the work per text, however long the text is.
    max_chars: usize,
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
        Ok(Self::new(vocab, unknown, dim, rows))
    }

    fn new(vocab: HashMap<String, u32>, unknown: Option<u32>, dim: usize, rows: Vec<f32>) -> Self {
        // Model2Vec takes `int(np.median(...))` of the token lengths, in chars.
        let mut lengths: Vec<usize> = vocab.keys().map(|token| token.chars().count()).collect();
        lengths.sort_unstable();
        let middle = lengths.len() / 2;
        let median = match lengths.len() {
            0 => 1,
            n if n % 2 == 1 => lengths[middle],
            _ => (lengths[middle - 1] + lengths[middle]) / 2,
        };
        Self { vocab, unknown, dim, rows, max_chars: MAX_TOKENS * median.max(1) }
    }

    /// The ids of the WordPiece tokens of `text`'s first chars, as BERT's uncased tokenizer
    /// gives them without special tokens. See [`StaticModel::max_chars`].
    pub fn tokens(&self, text: &str) -> Vec<u32> {
        let mut ids = Vec::new();
        self.tokens_into(text, usize::MAX, &mut ids);
        ids
    }

    /// Like [`StaticModel::tokens`], but stops once `known` tokens other than `[UNK]` are in.
    /// Words stream through 1 reused buffer, so memory stays flat.
    fn tokens_into(&self, text: &str, known: usize, ids: &mut Vec<u32>) {
        let (mut piece, mut bounds, mut found) = (String::new(), Vec::new(), 0);
        split(text, self.max_chars, |word| {
            let held = ids.len();
            self.word_piece(word, &mut piece, &mut bounds, ids);
            found += ids[held..].iter().filter(|&&id| Some(id) != self.unknown).count();
            found < known
        });
    }

    /// Greedy longest match first. A word with no full split is 1 unknown token. `piece` and
    /// `bounds` are scratch space, reused across words.
    fn word_piece(
        &self,
        word: &str,
        piece: &mut String,
        bounds: &mut Vec<usize>,
        ids: &mut Vec<u32>,
    ) {
        bounds.clear();
        bounds.extend(word.char_indices().map(|(at, _)| at));
        bounds.push(word.len());
        let chars = bounds.len() - 1;
        let held = ids.len();
        let mut start = 0;
        while start < chars && chars <= MAX_WORD_CHARS {
            let found = (start + 1..=chars).rev().find_map(|end| {
                let text = &word[bounds[start]..bounds[end]];
                let id = if start == 0 {
                    self.vocab.get(text)
                } else {
                    piece.clear();
                    piece.push_str("##");
                    piece.push_str(text);
                    self.vocab.get(piece.as_str())
                };
                id.map(|&id| (id, end))
            });
            let Some((id, end)) = found else { break };
            ids.push(id);
            start = end;
        }
        if start < chars || chars > MAX_WORD_CHARS {
            ids.truncate(held);
            ids.extend(self.unknown);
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
        let mut tokens = Vec::new();
        self.tokens_into(text, MAX_TOKENS, &mut tokens);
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

/// Calls `each` with every word of `text`'s first `max_chars` chars, until it returns false.
/// It is BERT's normalizer and pre-tokenizer, uncased, 1 char at a time. Whitespace splits
/// words, and each punctuation char is a word of its own.
fn split(text: &str, max_chars: usize, mut each: impl FnMut(&str) -> bool) {
    let (mut word, mut chars) = (String::new(), Vec::with_capacity(3));
    for c in text.chars().take(max_chars) {
        chars.clear();
        normalize(c, &mut chars);
        for &c in &chars {
            let alone = punctuation(c);
            if !c.is_whitespace() && !alone {
                word.push(c);
                continue;
            }
            if !word.is_empty() && !each(&word) {
                return;
            }
            word.clear();
            if alone && !each(c.encode_utf8(&mut [0; 4])) {
                return;
            }
        }
    }
    if !word.is_empty() {
        each(&word);
    }
}

/// BERT's normalizer for 1 char, into `out`. It drops control chars and maps whitespace to a
/// space. It spaces out CJK ideographs, splits Hangul syllables into jamo, lowercases, and
/// strips accents as NFD would. Without Unicode tables, accents are stripped from Latin,
/// Greek and Cyrillic letters. Combining marks are dropped in the blocks of [`combining`].
/// Rarer marks stay, as do some format chars.
fn normalize(c: char, out: &mut Vec<char>) {
    if c == '\0' || c == '\u{fffd}' || control(c) || combining(c) {
        return;
    }
    if cjk(c) {
        out.extend([' ', c, ' ']);
    } else if c.is_whitespace() {
        out.push(' ');
    } else if let Some(jamo) = hangul(c) {
        out.extend(jamo.into_iter().flatten());
    } else {
        out.extend(c.to_lowercase().filter(|&c| !combining(c)).map(strip_accent));
    }
}

/// A precomposed Hangul syllable's jamo: leading consonant, vowel and an optional trailing
/// consonant. This is NFD's arithmetic for U+AC00 to U+D7A3.
fn hangul(c: char) -> Option<[Option<char>; 3]> {
    let syllable = u32::from(c).checked_sub(0xac00).filter(|&s| s < 11_172)?;
    let jamo = |base: u32, offset: u32| char::from_u32(base + offset);
    let trailing = (syllable % 28 != 0).then(|| jamo(0x11a7, syllable % 28)).flatten();
    Some([jamo(0x1100, syllable / 588), jamo(0x1161, syllable % 588 / 28), trailing])
}

/// Nonspacing marks that NFD leaves or splits off, which BERT drops: the combining
/// diacritics, and those of Cyrillic, Hebrew, Arabic and Devanagari. Taken from Unicode 16.
fn combining(c: char) -> bool {
    matches!(c,
        '\u{300}'..='\u{36f}'
        | '\u{483}'..='\u{487}'
        | '\u{591}'..='\u{5bd}'
        | '\u{5bf}'
        | '\u{5c1}'..='\u{5c2}'
        | '\u{5c4}'..='\u{5c5}'
        | '\u{5c7}'
        | '\u{610}'..='\u{61a}'
        | '\u{64b}'..='\u{65f}'
        | '\u{670}'
        | '\u{6d6}'..='\u{6dc}'
        | '\u{6df}'..='\u{6e4}'
        | '\u{6e7}'..='\u{6e8}'
        | '\u{6ea}'..='\u{6ed}'
        | '\u{900}'..='\u{902}'
        | '\u{93a}'
        | '\u{93c}'
        | '\u{941}'..='\u{948}'
        | '\u{94d}'
        | '\u{951}'..='\u{957}'
        | '\u{962}'..='\u{963}')
}

/// A lowercase letter without its accents: the base char of its NFD form, when that is 1
/// char plus nonspacing marks. Generated from Unicode 16 for U+00C0 to U+04FF.
fn strip_accent(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' | 'ǎ' | 'ǟ' | 'ǡ' | 'ǻ' | 'ȁ' | 'ȃ'
        | 'ȧ' => 'a',
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => 'c',
        'ď' => 'd',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' | 'ȅ' | 'ȇ' | 'ȩ' => 'e',
        'ĝ' | 'ğ' | 'ġ' | 'ģ' | 'ǧ' | 'ǵ' => 'g',
        'ĥ' | 'ȟ' => 'h',
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ǐ' | 'ȉ' | 'ȋ' => 'i',
        'ĵ' | 'ǰ' => 'j',
        'ķ' | 'ǩ' => 'k',
        'ĺ' | 'ļ' | 'ľ' => 'l',
        'ñ' | 'ń' | 'ņ' | 'ň' | 'ǹ' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ō' | 'ŏ' | 'ő' | 'ơ' | 'ǒ' | 'ǫ' | 'ǭ' | 'ȍ' | 'ȏ' | 'ȫ'
        | 'ȭ' | 'ȯ' | 'ȱ' => 'o',
        'ŕ' | 'ŗ' | 'ř' | 'ȑ' | 'ȓ' => 'r',
        'ś' | 'ŝ' | 'ş' | 'š' | 'ș' => 's',
        'ţ' | 'ť' | 'ț' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' | 'ư' | 'ǔ' | 'ǖ' | 'ǘ' | 'ǚ'
        | 'ǜ' | 'ȕ' | 'ȗ' => 'u',
        'ŵ' => 'w',
        'ý' | 'ÿ' | 'ŷ' | 'ȳ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        'ǣ' | 'ǽ' => 'æ',
        'ǿ' => 'ø',
        'ǯ' => 'ʒ',
        '\u{374}' => '\u{2b9}',
        '\u{37e}' => ';',
        '\u{385}' => '\u{a8}',
        '\u{387}' => '\u{b7}',
        'ά' => 'α',
        'έ' => 'ε',
        'ή' => 'η',
        'ΐ' | 'ί' | 'ϊ' => 'ι',
        'ό' => 'ο',
        'ΰ' | 'ϋ' | 'ύ' => 'υ',
        'ώ' => 'ω',
        'ϓ' | 'ϔ' => 'ϒ',
        'ӑ' | 'ӓ' => 'а',
        'ѓ' => 'г',
        'ѐ' | 'ё' | 'ӗ' => 'е',
        'ӂ' | 'ӝ' => 'ж',
        'ӟ' => 'з',
        'й' | 'ѝ' | 'ӣ' | 'ӥ' => 'и',
        'ќ' => 'к',
        'ӧ' => 'о',
        'ў' | 'ӯ' | 'ӱ' | 'ӳ' => 'у',
        'ӵ' => 'ч',
        'ӹ' => 'ы',
        'ӭ' => 'э',
        'ї' => 'і',
        'ѷ' => 'ѵ',
        'ӛ' => 'ә',
        'ӫ' => 'ө',
        c => c,
    }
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
            let mut words = Vec::new();
            split(text, usize::MAX, |word| {
                words.push(word.to_owned());
                true
            });
            assert_eq!(words, want, "{text}");
        }
    }

    #[test]
    fn word_pieces_take_the_longest_match_first() {
        let model = toy(&["un", "##aff", "##able", "aff", "able", "##a"]);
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

    /// A model whose vocab is exactly `tokens`, after `[UNK]`. Row `id` is `[id]`.
    fn toy(tokens: &[&str]) -> StaticModel {
        let vocab = std::iter::once("[UNK]").chain(tokens.iter().copied());
        let vocab: HashMap<String, u32> =
            vocab.enumerate().map(|(id, token)| (token.to_owned(), id as u32)).collect();
        let rows = (0..vocab.len()).map(|id| id as f32).collect();
        StaticModel::new(vocab, Some(0), 1, rows)
    }

    /// Hugging Face `tokenizers` 0.22.2 on the pinned `tokenizer.json` gave these tokens.
    #[test]
    fn scripts_tokenize_as_hugging_face_does() {
        let cases: [(&str, &[&str]); 6] = [
            (
                "한국어 텍스트",
                &[
                    "ᄒ", "##ᅡ", "##ᆫ", "##ᄀ", "##ᅮ", "##ᆨ", "##ᄋ", "##ᅥ", "ᄐ", "##ᅦ", "##ᆨ", "##ᄉ",
                    "##ᅳ", "##ᄐ", "##ᅳ",
                ],
            ),
            (
                "Ελληνικά άέή",
                &["ε", "##λ", "##λ", "##η", "##ν", "##ι", "##κ", "##α", "α", "##ε", "##η"],
            ),
            ("Ёлка й", &["е", "##л", "##ка", "и"]),
            ("ΆΈΉ ΐΰ ϊϋ", &["α", "##ε", "##η", "ι", "##υ", "ι", "##υ"]),
            (
                "Їжак ўсё ѓќ ѐѝ",
                &["і", "##ж", "##а", "##к", "у", "##с", "##е", "г", "##к", "е", "##и"],
            ),
            (
                "שָׁלוֹם عَرَبِيّ हिन्दी",
                &[
                    "ש", "##ל", "##ו", "##ם", "ع", "##ر", "##ب", "##ي", "ह", "##ि", "##न", "##द",
                    "##ी",
                ],
            ),
        ];
        let all: Vec<&str> = cases.iter().flat_map(|(_, tokens)| tokens.iter().copied()).collect();
        let model = toy(&all);
        let names: HashMap<u32, &str> =
            model.vocab.iter().map(|(t, &id)| (id, t.as_str())).collect();
        for (text, want) in cases {
            let got: Vec<&str> = model.tokens(text).iter().map(|id| names[id]).collect();
            assert_eq!(got, want, "{text}");
        }
    }

    /// Long or hostile notes cost the indexer thread little. The text is cut first, as
    /// Model2Vec does, to 512 times the median token length. That is 3,072 chars for the
    /// real model.
    #[test]
    fn huge_notes_embed_quickly() {
        let model = toy(&["dead", "##beef", "a", "##b", "!"]);
        let mib = 4 << 20;
        let unknown = format!("{} ", "q".repeat(99));
        let cases: [(&str, String); 6] = [
            ("bangs", "!".repeat(mib)),
            ("hex words", "deadbeefcafe0123 ".repeat(mib / 17)),
            ("99-letter unknown words", unknown.repeat(mib / 100)),
            ("1 long word", "ab".repeat(mib / 2)),
            ("ideographs", "我".repeat(mib / 3)),
            ("known words", "dead ".repeat(mib / 5)),
        ];
        for (case, text) in cases {
            let started = std::time::Instant::now();
            let vector = model.embed(&text);
            let took = started.elapsed();
            assert!(took.as_millis() < 500, "{case}: {took:?}");
            assert_eq!(vector.len(), 1, "{case}");
            let cut: String = text.chars().take(model.max_chars).collect();
            assert_eq!(model.tokens(&text), model.tokens(&cut), "{case}: only the cut counts");
        }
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
