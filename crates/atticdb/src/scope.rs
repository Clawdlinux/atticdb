//! Scoped tokens (design 0013). A scoped token reads and writes only part of its tenant: the
//! fact keys and session names that match its patterns. It may pin the agent it writes as.
//!
//! Reads are filtered, so a scoped token sees a store that holds only its scope. A write
//! outside it gets 403 `out_of_scope`. `POST /v1/pause` and forgets by session or LSN need the
//! tenant's own token.

use crate::api::Route;
use crate::http::Response;
use atticdb_core::forget::Selector;
use atticdb_core::View;
use serde_json::{json, Map, Value};
use std::sync::Arc;

/// AtticDB's own keys (`docs/memory-tree.md`). A scoped token never writes under them.
pub const RESERVED: &str = "atticdb/";

/// 1 pattern: `*` matches every name, `<prefix>*` every name that starts with the prefix, and
/// anything else only itself.
#[derive(Clone, Debug, Eq, PartialEq)]
enum Pattern {
    All,
    Prefix(String),
    Exact(String),
}

impl Pattern {
    fn parse(text: &str) -> Result<Self, String> {
        let (body, star) = text.strip_suffix('*').map_or((text, false), |body| (body, true));
        if text.is_empty() || body.contains('*') {
            return Err(format!("pattern {text:?} must be *, <prefix>* or an exact name"));
        }
        Ok(match (body.is_empty(), star) {
            (true, _) => Self::All,
            (false, true) => Self::Prefix(body.to_owned()),
            (false, false) => Self::Exact(body.to_owned()),
        })
    }

    fn matches(&self, name: &str) -> bool {
        match self {
            Self::All => true,
            Self::Prefix(prefix) => name.starts_with(prefix.as_str()),
            Self::Exact(exact) => name == exact,
        }
    }

    fn text(&self) -> String {
        match self {
            Self::All => "*".into(),
            Self::Prefix(prefix) => format!("{prefix}*"),
            Self::Exact(exact) => exact.clone(),
        }
    }
}

/// Key and session patterns.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct Patterns {
    keys: Vec<Pattern>,
    sessions: Vec<Pattern>,
}

impl Patterns {
    fn parse(value: Value, field: &str) -> Result<Self, String> {
        let shape = format!("{field} must be an object with keys and sessions lists of strings");
        let Value::Object(mut fields) = value else { return Err(shape) };
        let mut list = |name: &str| -> Result<Vec<Pattern>, String> {
            match fields.remove(name) {
                None => Ok(Vec::new()),
                Some(Value::Array(items)) => items
                    .iter()
                    .map(|item| item.as_str().ok_or_else(|| shape.clone()).and_then(Pattern::parse))
                    .collect(),
                Some(_) => Err(shape.clone()),
            }
        };
        let (keys, sessions) = (list("keys")?, list("sessions")?);
        if !fields.is_empty() {
            return Err(shape);
        }
        Ok(Self { keys, sessions })
    }
}

/// What a scoped token may do, from 1 entry of the config's `scoped_tokens`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Grant {
    /// The entry's `name`, unique in its tenant. 403s and log lines show it. Not a secret.
    pub name: String,
    agent: Option<String>,
    /// The `read` patterns plus the `write` ones: a token reads what it may write.
    read: Patterns,
    write: Patterns,
}

const FIELDS: &str = "tenant, name, token, agent, read and write";

/// Patterns per grant, `read` and `write` together. A scoped search checks each session and
/// fact key against them, so this bounds its cost.
pub const MAX_PATTERNS: usize = 256;

impl Grant {
    /// The grant of 1 `scoped_tokens` entry, from its fields less `tenant` and `token`.
    pub fn parse(mut fields: Map<String, Value>) -> Result<Self, String> {
        let text = |value: Option<Value>, name: &str| match value {
            None => Ok(None),
            Some(Value::String(text)) if (1..=255).contains(&text.len()) => Ok(Some(text)),
            Some(_) => Err(format!("{name} must be a string of 1 to 255 bytes")),
        };
        let name = text(fields.remove("name"), "name")?
            .ok_or("name must be a string of 1 to 255 bytes")?;
        let agent = text(fields.remove("agent"), "agent")?;
        let patterns = |value: Option<Value>, field| {
            value.map_or(Ok(Patterns::default()), |v| Patterns::parse(v, field))
        };
        let read = patterns(fields.remove("read"), "read")?;
        let write = patterns(fields.remove("write"), "write")?;
        if let Some(field) = fields.keys().next() {
            return Err(format!("unknown field {field:?}, expected {FIELDS}"));
        }
        let lists = [&read.keys, &read.sessions, &write.keys, &write.sessions];
        let count: usize = lists.iter().map(|patterns| patterns.len()).sum();
        if count == 0 {
            return Err("a scoped token needs at least 1 read or write pattern".into());
        }
        if count > MAX_PATTERNS {
            return Err(format!(
                "{name} has {count} patterns, at most {MAX_PATTERNS} in read and write together"
            ));
        }
        let mut read = read;
        read.keys.extend(write.keys.iter().cloned());
        read.sessions.extend(write.sessions.iter().cloned());
        Ok(Self { name, agent, read, write })
    }

    /// The agent this token writes as, if it's pinned.
    pub fn agent(&self) -> Option<&str> {
        self.agent.as_deref()
    }

    /// Whether this token reads fact `key`.
    pub fn reads_key(&self, key: &str) -> bool {
        self.read.keys.iter().any(|pattern| pattern.matches(key))
    }

    /// Whether this token reads the turns of `session`, for every agent.
    pub fn reads_session(&self, session: &str) -> bool {
        self.read.sessions.iter().any(|pattern| pattern.matches(session))
    }

    /// Whether this token reads every key and session.
    pub fn reads_all(&self) -> bool {
        let all = |patterns: &[Pattern]| patterns.contains(&Pattern::All);
        all(&self.read.keys) && all(&self.read.sessions)
    }

    /// What a list under `prefix` may read: the key prefixes to list and the exact keys to
    /// get. A range inside another is left out, and so is a key inside a range. So a list never
    /// walks a key outside the scope, and every cursor it returns is readable. `None` when
    /// every key is readable.
    pub fn narrow(&self, prefix: &str) -> Option<(Vec<String>, Vec<String>)> {
        let (mut ranges, mut keys) = (Vec::new(), Vec::new());
        for pattern in &self.read.keys {
            match pattern {
                Pattern::All => return None,
                Pattern::Prefix(own) if own.starts_with(prefix) => ranges.push(own.clone()),
                Pattern::Prefix(own) if prefix.starts_with(own.as_str()) => {
                    ranges.push(prefix.to_owned())
                }
                Pattern::Exact(key) if key.starts_with(prefix) => keys.push(key.clone()),
                Pattern::Prefix(_) | Pattern::Exact(_) => {}
            }
        }
        ranges.sort_unstable();
        ranges.dedup();
        let inside = |name: &str, ranges: &[String]| {
            ranges.iter().any(|range| name != range && name.starts_with(range.as_str()))
        };
        let outer: Vec<String> =
            ranges.iter().filter(|range| !inside(range, &ranges)).cloned().collect();
        keys.retain(|key| !outer.iter().any(|range| key.starts_with(range.as_str())));
        keys.sort_unstable();
        keys.dedup();
        Some((outer, keys))
    }

    /// Refuses what this token may not do on any body. Runs on the head, before the body is
    /// read.
    pub fn admit(&self, route: Route) -> Result<(), Response> {
        match route {
            Route::PauseSet => Err(self.refuse(
                "may not set pause switches: that needs the \
                                                tenant's owner token",
            )),
            Route::Append if self.write.sessions.is_empty() => {
                Err(self.refuse(&format!("may not append turns. {}", self.writes())))
            }
            Route::FactPut | Route::FactDelete | Route::Forget if self.write.keys.is_empty() => {
                Err(self.refuse(&format!("may not write facts or forget. {}", self.writes())))
            }
            _ => Ok(()),
        }
    }

    /// Checks a fact write's key and sets its agent.
    pub fn write_key(&self, key: &str, agent: &mut String) -> Result<(), Response> {
        if key.starts_with(RESERVED) || !self.write.keys.iter().any(|p| p.matches(key)) {
            let why = format!("may not write key {key}. {}", self.writes());
            return Err(self.refuse(&why));
        }
        self.pin(agent)
    }

    /// Checks an append's session and sets its agent.
    pub fn write_session(&self, session: &str, agent: &mut String) -> Result<(), Response> {
        if !self.write.sessions.iter().any(|pattern| pattern.matches(session)) {
            let why = format!("may not append to session {session}. {}", self.writes());
            return Err(self.refuse(&why));
        }
        self.pin(agent)
    }

    /// A forget by key is a write of that key. By session or LSN it needs the owner token: an
    /// LSN can name any record, and a session's notes are the whole team's.
    pub fn forget(&self, selector: &Selector) -> Result<(), Response> {
        match selector {
            Selector::FactKey(key) => self.write_key(key, &mut String::new()).map(drop),
            Selector::Session { .. } => Err(self.refuse(
                "may not forget a session: that needs the tenant's owner token. Forget fact \
                 keys you may write instead",
            )),
            Selector::Lsns(_) => Err(self.refuse(
                "may not forget by LSN: an LSN can name a record outside this token's scope. \
                 That needs the tenant's owner token",
            )),
        }
    }

    /// An empty `agent` becomes the pinned one. Another one is refused.
    fn pin(&self, agent: &mut String) -> Result<(), Response> {
        match &self.agent {
            None => Ok(()),
            Some(pinned) if agent.is_empty() || agent == pinned => {
                pinned.clone_into(agent);
                Ok(())
            }
            Some(pinned) => {
                Err(self.refuse(&format!("may not write as agent {agent}. It writes as {pinned}")))
            }
        }
    }

    /// `It writes keys ...; sessions ...`, or that it writes nothing.
    fn writes(&self) -> String {
        let list = |patterns: &[Pattern]| {
            patterns.iter().map(Pattern::text).collect::<Vec<_>>().join(", ")
        };
        match (self.write.keys.is_empty(), self.write.sessions.is_empty()) {
            (true, true) => "It only reads".into(),
            (false, true) => format!("It writes keys {}", list(&self.write.keys)),
            (true, false) => format!("It appends to sessions {}", list(&self.write.sessions)),
            (false, false) => format!(
                "It writes keys {} and appends to sessions {}",
                list(&self.write.keys),
                list(&self.write.sessions)
            ),
        }
    }

    /// 403 `out_of_scope`, naming this token. Nothing was written.
    fn refuse(&self, why: &str) -> Response {
        let name = &self.name;
        Response::json(
            403,
            &json!({"outcome": "not_committed", "error": "out_of_scope", "scope": name,
                    "message": format!("token {name} {why}")}),
        )
    }
}

/// Who a request acts as: the tenant its token picks, and the token's grant. A tenant's own
/// token has no grant and may do everything.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Access {
    /// The tenant.
    pub tenant: String,
    /// `None` for the tenant's own token.
    pub grant: Option<Arc<Grant>>,
}

impl Access {
    /// The tenant's own token.
    pub fn owner(tenant: &str) -> Self {
        Self { tenant: tenant.to_owned(), grant: None }
    }

    /// [`Grant::admit`], or nothing for the owner.
    pub fn admit(&self, route: Route) -> Result<(), Response> {
        self.grant.as_ref().map_or(Ok(()), |grant| grant.admit(route))
    }

    /// The grant's name, or `""` for the owner.
    pub fn token_name(&self) -> &str {
        self.grant.as_ref().map_or("", |grant| grant.name.as_str())
    }

    /// Whether this token reads fact `key`.
    pub fn reads_key(&self, key: &str) -> bool {
        self.grant.as_ref().is_none_or(|grant| grant.reads_key(key))
    }

    /// Whether this token reads the turns of `session`.
    pub fn reads_session(&self, session: &str) -> bool {
        self.grant.as_ref().is_none_or(|grant| grant.reads_session(session))
    }
}

/// The engine skips what a token can't read inside its walks. So hidden records fill no page,
/// and no cursor names one.
impl View for Access {
    fn key(&self, key: &str) -> bool {
        self.reads_key(key)
    }

    fn session(&self, _: &str, session: &str) -> bool {
        self.reads_session(session)
    }

    fn all(&self) -> bool {
        self.grant.as_ref().is_none_or(|grant| grant.reads_all())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::{Grant, Pattern};
    use serde_json::{json, Value};

    fn grant(value: Value) -> Result<Grant, String> {
        let Value::Object(fields) = value else { unreachable!() };
        Grant::parse(fields)
    }

    #[test]
    fn patterns_match_all_a_prefix_or_1_name() {
        let cases = [
            ("*", "anything", true),
            ("*", "", true),
            ("user/alice/*", "user/alice/x", true),
            ("user/alice/*", "user/alice/", true),
            ("user/alice/*", "user/alicex", false),
            ("user/alice/*", "user/bob/x", false),
            ("run-42", "run-42", true),
            ("run-42", "run-420", false),
            ("run-*", "run-420", true),
        ];
        for (pattern, name, want) in cases {
            assert_eq!(Pattern::parse(pattern).unwrap().matches(name), want, "{pattern} {name}");
        }
        for bad in ["", "a*b", "**", "*a"] {
            assert!(Pattern::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_list_narrows_to_the_readable_ranges_and_keys() {
        let keys = json!(["s/run-42/*", "s/*", "x/y", "s/run-42/z", "t/*", "t/a/*"]);
        let grant = grant(json!({"name": "s", "read": {"keys": keys}})).unwrap();
        let list = |ranges: &[&str], keys: &[&str]| {
            let owned = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
            Some((owned(ranges), owned(keys)))
        };
        let cases = [
            ("", list(&["s/", "t/"], &["x/y"])),
            ("s/", list(&["s/"], &[])),
            ("s/run-42/a/", list(&["s/run-42/a/"], &[])),
            ("t/a", list(&["t/a"], &[])),
            ("x/", list(&[], &["x/y"])),
            ("x/y", list(&[], &["x/y"])),
            ("user/", list(&[], &[])),
        ];
        for (prefix, want) in cases {
            assert_eq!(grant.narrow(prefix), want, "{prefix:?}");
        }
        let all = super::Grant::parse(
            json!({"name": "a", "read": {"keys": ["s/*", "*"]}}).as_object().unwrap().clone(),
        );
        assert_eq!(all.unwrap().narrow("s/"), None, "every key is readable");
    }

    #[test]
    fn grants_need_a_name_and_a_pattern_and_no_unknown_field() {
        let cases = [
            (json!({"write": {"keys": ["*"]}}), "name"),
            (json!({"name": "", "write": {"keys": ["*"]}}), "name"),
            (json!({"name": "a"}), "at least 1"),
            (json!({"name": "a", "read": {}}), "at least 1"),
            (json!({"name": "a", "read": {"keys": "*"}}), "read must be"),
            (json!({"name": "a", "read": {"keys": [1]}}), "read must be"),
            (json!({"name": "a", "read": {"keys": ["*"], "ids": []}}), "read must be"),
            (json!({"name": "a", "write": {"keys": ["a*b"]}}), "pattern"),
            (json!({"name": "a", "agent": "", "write": {"keys": ["*"]}}), "agent"),
            (json!({"name": "a", "role": "member", "write": {"keys": ["*"]}}), "unknown field"),
            (
                json!({"name": "a", "read": {"keys": vec!["k/*"; 200], "sessions": ["s"]},
                       "write": {"keys": vec!["w"; 56]}}),
                "a has 257 patterns, at most 256",
            ),
        ];
        for (value, named) in cases {
            let error = grant(value.clone()).unwrap_err();
            assert!(error.contains(named), "{value}: {error}");
        }
        let most = json!({"name": "a", "read": {"keys": vec!["k"; 255]}, "write": {"keys": ["w"]}});
        assert!(grant(most).is_ok(), "256 patterns load");
    }
}
