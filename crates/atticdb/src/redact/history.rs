//! Additional filtering for history sent across apps. Stored memory keeps its existing rules.

use super::{scan, word, Counts, Redactor};

impl Redactor {
    pub(crate) fn history(&self, raw: &str) -> String {
        let text = self.text(&visible(raw), &mut Counts::new());
        scan(&text, |bytes, at, before| {
            if before.is_some_and(word) || !bytes[at].is_ascii() {
                return None;
            }
            let rest = &text[at..];
            if let Some(length) = aws_secret(rest) {
                return Some((at + length, "[secret:credential]".into()));
            }
            if !word(bytes[at]) || before == Some(b'[') && rest.starts_with("secret:") {
                return None;
            }
            let value = assigned(rest, &text[..at])?;
            let prefix = &rest[..rest.len() - value.len()];
            let length = match value.as_bytes().first()? {
                quote @ (b'\'' | b'"') => {
                    let mut escaped = false;
                    let end = value.as_bytes()[1..].iter().position(|byte| {
                        let close = byte == quote && !escaped;
                        escaped = *byte == b'\\' && !escaped;
                        close
                    });
                    end.map_or(value.len(), |index| index + 2)
                }
                _ => value
                    .find(|c: char| c.is_whitespace() || "'\",;&}".contains(c))
                    .unwrap_or(value.len()),
            };
            let value = &value[..length];
            let parser_call = prefix.trim_end().strip_suffix('=').is_some_and(|name| {
                name.trim_end().eq_ignore_ascii_case("token")
                    && value.strip_suffix("()").is_some_and(|call| {
                        call.contains('.') && call.bytes().all(|b| word(b) || b == b'.')
                    })
            });
            if value.bytes().all(|b| b.is_ascii_digit())
                || value.starts_with("[secret:") && value.ends_with(']')
                || parser_call
            {
                return None;
            }
            Some((at + prefix.len() + length, format!("{prefix}[secret:credential]")))
        })
    }
}

fn assigned<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let n = text.bytes().take_while(|&b| word(b)).count();
    let name = text[..n].to_ascii_lowercase().replace('-', "_");
    let rest = text[n..].trim_start_matches(['\'', '"']);
    let auth = name == "bearer" && prefix.trim_end().ends_with(':');
    let curl = matches!(name.as_str(), "_u" | "__user")
        && prefix
            .rsplit([';', '|', '&', '\n'])
            .next()?
            .split_whitespace()
            .any(|word| word == "curl" || word.ends_with("/curl"));
    if (auth || curl || matches!(name.as_str(), "__password" | "__token" | "__api_key"))
        && rest.starts_with(char::is_whitespace)
    {
        return Some(rest.trim_start());
    }
    let rest = rest.trim_start();
    // The shared header scanner already handled X-Api-Key, including its prose exclusions.
    if rest.starts_with("::")
        || text[..n].eq_ignore_ascii_case("x-api-key") && text[n..].starts_with(':')
    {
        return None;
    }
    let value = rest.strip_prefix(['=', ':'])?.trim_start();
    let parameter = prefix.ends_with(['?', '&'])
        && matches!(
            name.as_str(),
            "key" | "signature" | "auth" | "code" | "x_amz_signature" | "x_goog_signature"
        );
    let named =
        ["password", "passwd", "secret", "token", "api_key", "apikey", "access_key", "private_key"]
            .iter()
            .any(|key| name.contains(key));
    (parameter || named).then_some(value)
}

fn aws_secret(text: &str) -> Option<usize> {
    // AWS secret access keys are 40 base64 characters, without an identifying prefix.
    let key = text.as_bytes().get(..40)?;
    let base64 = |b: &u8| b.is_ascii_alphanumeric() || b"+/=".contains(b);
    (key.iter().all(base64)
        && !text.as_bytes().get(40).is_some_and(base64)
        && key.iter().any(u8::is_ascii_lowercase)
        && key.iter().any(u8::is_ascii_uppercase)
        && key.iter().any(u8::is_ascii_digit))
    .then_some(40)
}

/// Terminal decoration and zero-width characters can split a credential.
fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' if chars.next_if_eq(&']').is_some() => {
                while let Some(c) = chars.next() {
                    if c == '\x07' || c == '\x1b' && chars.next_if_eq(&'\\').is_some() {
                        break;
                    }
                }
            }
            '\x1b' | '\u{9b}' => {
                if c == '\u{9b}' || chars.next_if_eq(&'[').is_some() {
                    chars.find(|c| ('@'..='~').contains(c));
                }
            }
            '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{202a}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{fe00}'..='\u{fe0f}'
            | '\u{feff}'
            | '\u{e0000}'..='\u{e01ef}' => {}
            c if c.is_control() && !c.is_whitespace() => {}
            _ => out.push(c),
        }
    }
    out
}
