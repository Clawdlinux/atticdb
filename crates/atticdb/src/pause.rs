//! Capture pauses: 1 switch per agent name and 1 for every app. While a switch is on, the
//! server refuses that app's writes, and its chat-start hook loads nothing.
//!
//! Each switch is a fact in the tenant: `atticdb/pause/all`, or `atticdb/pause/app/<agent>`.
//! On is a value, off is a delete. So a switch lives in the store, survives a restart, and its
//! history says who flipped it and when (D123). Only `POST /v1/pause` writes these keys. Fact
//! writes and forgets under [`PREFIX`] are refused, so an agent can't turn its own switch off
//! through its memory tools.

use crate::api;
use crate::http::Response;
use atticdb_core::{Engine, EngineError, FactQuery, NewFact, StoredFact};
use serde_json::{json, Map, Value};

/// The keys of the switches. No other write may touch them.
pub const PREFIX: &str = "atticdb/pause/";
const ALL: &str = "atticdb/pause/all";
const APP: &str = "atticdb/pause/app/";
/// Why a write under [`PREFIX`] is refused.
const RESERVED: &str = "keys under atticdb/pause/ hold the pause switches. Change them with \
    atticdb pause and atticdb resume";

/// Whether `key` is a switch's, so only `POST /v1/pause` may write it.
pub(crate) fn reserved(key: &str) -> bool {
    key.starts_with(PREFIX)
}

/// 403 `reserved` for a write under [`PREFIX`].
pub(crate) fn refuse_reserved() -> Response {
    Response::json(
        403,
        &json!({"outcome": "not_committed", "error": "reserved", "message": RESERVED}),
    )
}

/// The switch's key: every app for `None`, else `agent`'s.
fn key(agent: Option<&str>) -> String {
    agent.map_or_else(|| ALL.to_owned(), |agent| format!("{APP}{agent}"))
}

/// `agent` as typed after `atticdb resume`: quoted when a shell would split or expand it.
fn word(agent: &str) -> String {
    let plain = agent.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b));
    if plain && !agent.is_empty() {
        agent.to_owned()
    } else {
        format!("'{}'", agent.replace('\'', r"'\''"))
    }
}

/// What a paused app is told: `all` for the switch of every app, `app` for its own. `then`
/// says what didn't happen. Empty when neither is on.
pub(crate) fn message(all: bool, app: Option<&str>, then: &str) -> String {
    match (all, app) {
        (false, None) => String::new(),
        (true, None) => format!(
            "capture is paused for every app. {then} To resume, run atticdb resume, or use the \
             switch in atticdb studio --allow-forget."
        ),
        (false, Some(app)) => format!(
            "capture is paused for {app}. {then} To resume, run atticdb resume {}, or use its \
             switch in atticdb studio --allow-forget.",
            word(app)
        ),
        (true, Some(app)) => format!(
            "capture is paused for every app and for {app}. {then} To resume, run atticdb resume \
             and atticdb resume {}, or use the switches in atticdb studio --allow-forget.",
            word(app)
        ),
    }
}

/// The 403 `paused` for a write as `agent`, or `None` when its capture is on. An empty agent
/// has only the switch of every app. A failed read refuses the write too, so a pause never
/// fails open.
pub(crate) fn refuse(engine: &Engine, tenant: &str, agent: &str) -> Option<Response> {
    let on = |agent: Option<&str>| engine.fact_get(tenant, &key(agent)).map(|fact| fact.is_some());
    let switches = on(None).and_then(|all| {
        let app = if agent.is_empty() { false } else { on(Some(agent))? };
        Ok((all, app))
    });
    let (all, app) = match switches {
        Ok(switches) => switches,
        Err(error) => return Some(failed(&error)),
    };
    if !all && !app {
        return None;
    }
    let message = message(all, app.then_some(agent), "Nothing was written.");
    Some(Response::json(
        403,
        &json!({"outcome": "not_committed", "error": "paused", "message": message}),
    ))
}

/// The engine's error, as a write that wrote nothing.
fn failed(error: &EngineError) -> Response {
    let (status, name) = api::classify(&error.kind);
    Response::json(status, &json!({"outcome": "not_committed", "error": name}))
}

/// 1 switch as `GET /v1/pause` shows it: who turned it on, when, and at which LSN.
fn switch(fact: &StoredFact) -> Value {
    json!({"by": fact.agent, "since_ns": fact.commit_time_ns, "lsn": fact.lsn})
}

/// `GET /v1/pause`: `{"all": <switch> or null, "apps": [{"agent", "by", "since_ns", "lsn"}]}`,
/// apps in byte order of their agent. Only switches that are on show.
pub fn state(engine: &Engine, tenant: &str) -> Response {
    let (mut all, mut apps, mut after) = (Value::Null, Vec::new(), None);
    loop {
        let query = FactQuery {
            prefix: PREFIX.to_owned(),
            after,
            limit: api::MAX_WINDOW_TURNS,
            max_bytes: api::MAX_WINDOW_BYTES,
        };
        let page = match engine.fact_list(tenant, query) {
            Ok(page) => page,
            Err(error) => {
                let (status, name) = api::classify(&error.kind);
                return Response::json(status, &json!({"error": name}));
            }
        };
        for fact in &page.facts {
            if fact.key == ALL {
                all = switch(fact);
            } else if let Some(agent) = fact.key.strip_prefix(APP) {
                let mut app = switch(fact);
                app["agent"] = json!(agent);
                apps.push(app);
            }
        }
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    Response::json(200, &json!({"all": all, "apps": apps}))
}

/// `POST /v1/pause`: `{"agent": <name>}` or `{"all": true}`, with `"paused"`, an optional
/// `"by"` and `"idem_key"`. A switch already in that state is left as is: the answer is
/// committed with `"changed": false`, so a retry of a lost answer reads the same. Else on
/// writes a value as `by`, and off a delete, under the retry key. Every committed answer has
/// `"paused"`: the switch now. A retry that got its original receipt reads the switch again,
/// since it may have flipped since. A failed read makes it null.
pub fn set(engine: &Engine, tenant: &str, body: Vec<u8>) -> Response {
    let parsed = serde_json::from_slice(&body).map_err(|_| "body must be JSON".to_owned());
    let (agent, paused, by, idem) = match parsed.and_then(parse) {
        Ok(parsed) => parsed,
        Err(message) => {
            return Response::json(
                400,
                &json!({"outcome": "not_committed", "error": "invalid_input", "message": message}),
            )
        }
    };
    let key = key(agent.as_deref());
    let current = match engine.fact_get(tenant, &key) {
        Ok(current) => current,
        Err(error) => return failed(&error),
    };
    if current.is_some() == paused {
        let lsn = current.map(|fact| fact.lsn);
        return Response::json(
            200,
            &json!({"outcome": "committed", "changed": false, "deduplicated": false,
                    "lsn": lsn, "paused": paused}),
        );
    }
    let written = if paused {
        let what = agent.as_deref().map_or("every app".to_owned(), str::to_owned);
        let content = format!("Capture is paused for {what}.").into_bytes();
        let fact = NewFact { key: key.clone(), content, meta: Vec::new(), agent: by };
        engine.fact_put(tenant, fact, Some(&idem), None)
    } else {
        engine.fact_delete(tenant, &key, &by, Some(&idem), None)
    };
    match written {
        Ok(written) => {
            let now = match written.deduplicated {
                true => engine.fact_get(tenant, &key).map(|fact| fact.is_some()).ok(),
                false => Some(paused),
            };
            Response::json(
                200,
                &json!({"outcome": "committed", "changed": true,
                        "deduplicated": written.deduplicated, "txn": written.txn,
                        "lsn": written.lsn, "paused": now}),
            )
        }
        Err(error) if error.outcome == atticdb_tape::Outcome::Committed => Response::json(
            200,
            &json!({"outcome": "committed", "changed": true, "receipt": null,
                    "error": api::classify(&error.kind).1, "paused": paused}),
        ),
        Err(error) => {
            let (status, name) = api::classify(&error.kind);
            let outcome = crate::outcome::name(error.outcome);
            Response::json(status, &json!({"outcome": outcome, "error": name}))
        }
    }
}

/// The agent (`None` for every app), the state, `by` and the retry key.
type Parsed = (Option<String>, bool, String, String);

fn parse(value: Value) -> Result<Parsed, String> {
    let Value::Object(mut fields) = value else {
        return Err("body must be a JSON object".into());
    };
    let text = |fields: &mut Map<String, Value>, name: &str, max: usize| match fields.remove(name) {
        None => Ok(None),
        Some(Value::String(text)) if (1..=max).contains(&text.len()) => Ok(Some(text)),
        Some(_) => Err(format!("{name} must be a string of 1 to {max} bytes")),
    };
    let idem = text(&mut fields, "idem_key", 128)?.ok_or("idem_key must be 1 to 128 bytes")?;
    let by = text(&mut fields, "by", 255)?.unwrap_or_default();
    let agent = text(&mut fields, "agent", 255)?;
    let Some(Value::Bool(paused)) = fields.remove("paused") else {
        return Err("paused must be true or false".into());
    };
    let agent = match (agent, fields.remove("all")) {
        (Some(agent), None) => Some(agent),
        (None, Some(Value::Bool(true))) => None,
        _ => return Err("pass agent, or all: true".into()),
    };
    if !fields.is_empty() {
        return Err("pass only agent or all, paused, by and idem_key".into());
    }
    Ok((agent, paused, by, idem))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_resume_hint_quotes_what_a_shell_would_split() {
        let hint = |agent: &str| super::message(false, Some(agent), "x");
        assert!(hint("claude-code").contains("run atticdb resume claude-code, or"));
        assert!(hint("my app").contains("run atticdb resume 'my app', or"));
        assert!(hint("it's").contains(r"run atticdb resume 'it'\''s', or"));
        assert!(hint("$HOME").contains("run atticdb resume '$HOME', or"));
    }
}
