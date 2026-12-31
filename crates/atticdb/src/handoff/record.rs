//! Allowlist public messages and completed edits and commands. Never relay raw tool results.

use crate::connect::Harness;
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;

#[derive(Default)]
pub(super) struct Record {
    pub cwd: Option<PathBuf>,
    pub timestamp: Option<String>,
    pub batch: bool,
    pub finished: bool,
    pub stopped: Option<&'static str>,
    pub requests: Vec<String>,
    has_user_items: bool,
    last_is_marker: bool,
    pub steps: Vec<Step>,
    pub message: Option<String>,
    pending: HashMap<String, Tool>,
}

#[derive(PartialEq)]
pub(super) enum Step {
    Edited(String),
    Command { text: String, code: Option<i64>, extra: usize, error: Option<String> },
}

enum Tool {
    Shell(String),
    Edit(Vec<String>),
}

impl Record {
    pub fn has_history(&self) -> bool {
        !self.requests.is_empty() || !self.steps.is_empty() || self.message.is_some()
    }

    /// For a truncated session, read identity from its header without reviving old messages.
    pub fn identify(&mut self, source: Harness, row: &Value, starting: Option<&str>) -> Option<()> {
        let kind = row["type"].as_str().unwrap_or_default();
        let p = &row["payload"];
        let (cwd, id) = match source {
            Harness::ClaudeCode => {
                if row["isSidechain"] == true || row["agentId"].is_string() {
                    return None;
                }
                self.batch |= matches!(
                    row["entrypoint"].as_str(),
                    Some("sdk-cli" | "sdk-py" | "sdk-ts" | "cli-print")
                ) || row["isNonInteractive"] == true;
                (&row["cwd"], &row["sessionId"])
            }
            Harness::Codex => {
                if kind == "session_meta" {
                    for source in [&p["source"], &p["thread_source"]] {
                        if source == "subagent" || source.get("subagent").is_some() {
                            return None;
                        }
                        self.batch |= source == "exec";
                    }
                    self.batch |= p["originator"] == "codex_exec";
                }
                let id = if kind == "session_meta" { &p["id"] } else { &p["session_id"] };
                let cwd = if matches!(kind, "session_meta" | "turn_context") {
                    &p["cwd"]
                } else if kind == "event_msg" && p["item"]["type"] == "CommandExecution" {
                    &p["item"]["cwd"]
                } else {
                    &Value::Null
                };
                (cwd, id)
            }
            _ => return None,
        };
        if starting.is_some_and(|start| id == start || p["session_id"] == start) {
            return None;
        }
        // A later shell `cd` doesn't change the project that owns the session.
        if self.cwd.is_none() {
            self.cwd = cwd.as_str().map(PathBuf::from);
        }
        Some(())
    }

    pub fn push(&mut self, source: Harness, row: &Value, starting: Option<&str>) -> Option<()> {
        self.identify(source, row, starting)?;
        let Some(kind) = row["type"].as_str() else { return Some(()) };
        match source {
            Harness::ClaudeCode => self.claude(kind, row),
            Harness::Codex => self.codex(kind, &row["payload"]),
            _ => return None,
        }
        if let Some(time) = row["timestamp"].as_str() {
            self.timestamp = Some(time.to_owned());
        }
        Some(())
    }

    fn request(&mut self, text: &str, marker: bool) {
        if text.trim().starts_with("[Request interrupted by user") {
            self.finished = false;
            self.stopped = Some("stopped: interrupted by user");
            return;
        }
        // Both apps also log generated context as user input.
        if [
            "<local-command-",
            "<command-",
            "<task-notification>",
            "<bash-",
            "<ide_",
            "<teammate-message",
            "!",
            "<system-reminder>",
            "<environment_context>",
            "<permissions instructions>",
            "# AGENTS.md instructions",
        ]
        .iter()
        .any(|prefix| text.trim_start().starts_with(prefix))
        {
            return;
        }
        if text.trim().is_empty() {
            return;
        }
        // Compare Claude's abbreviated marker in either order. Keep the original text for display.
        let merged = self.requests.last_mut().is_some_and(|last| {
            if !marker && !self.last_is_marker {
                return last.as_str() == text;
            }
            let normalize = |s: &str| {
                s.trim_end().trim_end_matches('…').split_whitespace().collect::<Vec<_>>().join(" ")
            };
            let (old, new) = (normalize(last), normalize(text));
            if !old.starts_with(&new) && !new.starts_with(&old) {
                return false;
            }
            if new.len() > old.len() || new == old && !marker {
                text.clone_into(last);
            }
            true
        });
        if merged {
            self.last_is_marker &= marker;
        } else {
            self.requests.push(text.into());
            self.last_is_marker = marker;
        }
        if !marker {
            self.message = None;
            self.stopped = None;
            self.finished = false;
        }
    }

    fn claude(&mut self, kind: &str, row: &Value) {
        let msg = &row["message"];
        let content = &msg["content"];
        if kind == "last-prompt" {
            self.request(row["lastPrompt"].as_str().unwrap_or_default(), true);
        } else if kind == "user" && row["isMeta"] != true && row["isCompactSummary"] != true {
            if let Some(text) = content.as_str() {
                self.request(text, false);
            }
            for part in content.as_array().into_iter().flatten() {
                match part["type"].as_str() {
                    Some("text") => {
                        if let Some(text) = part["text"].as_str() {
                            self.request(text, false);
                        }
                    }
                    Some("tool_result") => {
                        let result = &row["toolUseResult"];
                        let failed = part["is_error"] == true || result["interrupted"] == true;
                        let error = result["stderr"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .or_else(|| text(&part["content"]));
                        if result["isAsync"] == true
                            || !result["backgroundTaskId"].is_null()
                            || failed && error.is_some_and(refused)
                        {
                            continue;
                        }
                        let code = if failed {
                            result["exitCode"].as_i64().or_else(|| error.and_then(exit_code))
                        } else {
                            Some(0)
                        };
                        self.complete(&part["tool_use_id"], code, error);
                    }
                    _ => {}
                }
            }
        } else if kind == "assistant" {
            if row["isApiErrorMessage"] == true || !msg["error"].is_null() {
                self.stopped = Some(stop_reason(&row["error"], text(content)));
                self.finished = false;
                return;
            }
            self.stopped = None;
            self.finished =
                matches!(msg["stop_reason"].as_str(), Some("end_turn" | "stop_sequence"));
            for part in content.as_array().into_iter().flatten() {
                if part["type"] == "text" {
                    self.message = part["text"].as_str().map(str::to_owned);
                } else if part["type"] == "tool_use" {
                    self.tool(&part["id"], &part["name"], &part["input"]);
                }
            }
        }
    }

    fn codex(&mut self, kind: &str, p: &Value) {
        let Some(action) = p["type"].as_str() else { return };
        match (kind, action) {
            ("event_msg", "item_completed") => self.item(&p["item"]),
            ("event_msg", "task_started" | "turn_aborted") => {
                self.finished = false;
                self.stopped = None;
            }
            ("event_msg", "error") => {
                self.stopped = Some(stop_reason(&p["codex_error_info"], p["message"].as_str()))
            }
            ("event_msg", "task_complete") => {
                if !p["error"].is_null() {
                    self.stopped = Some(stop_reason(&p["error"], None));
                } else {
                    self.finished = true;
                    if let Some(message) = p["last_agent_message"].as_str() {
                        self.message = Some(message.into());
                    }
                }
            }
            ("event_msg", "user_message") if !self.has_user_items => {
                if let Some(message) = p["message"].as_str() {
                    self.request(message, false);
                }
            }
            ("event_msg", "agent_message") => {
                self.message = p["message"].as_str().map(str::to_owned)
            }
            ("event_msg", "patch_apply_end") if p["success"] == true => {
                if let Some(changes) = p["changes"].as_object() {
                    self.steps.extend(changes.keys().cloned().map(Step::Edited));
                }
                self.pending.remove(p["call_id"].as_str().unwrap_or_default());
            }
            ("event_msg", "exec_command_end") => {
                if let (Some(cmd), Some(code)) = (shell(&p["command"]), p["exit_code"].as_i64()) {
                    self.pending.remove(p["call_id"].as_str().unwrap_or_default());
                    let error = p["stderr"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .or_else(|| p["aggregated_output"].as_str());
                    self.run(cmd, Some(code), error);
                }
            }
            ("response_item", "message") => {
                let kinds = &p["internal_chat_message_metadata_passthrough"]["content_item_kinds"];
                for (i, part) in p["content"].as_array().into_iter().flatten().enumerate() {
                    let Some(text) = part["text"].as_str() else { continue };
                    if p["role"] == "assistant" && part["type"] == "output_text" {
                        self.message = Some(text.into());
                        self.finished = p["phase"] == "final_answer";
                    } else if !self.has_user_items
                        && p["role"] == "user"
                        && part["type"] == "input_text"
                        && (kinds.is_null() || kinds[i] == "user.text")
                    {
                        self.request(text, false);
                    }
                }
            }
            ("response_item", "function_call" | "custom_tool_call") => {
                let input = p["arguments"].as_str().and_then(|s| serde_json::from_str(s).ok());
                self.tool(&p["call_id"], &p["name"], input.as_ref().unwrap_or(&p["input"]));
            }
            ("response_item", "function_call_output" | "custom_tool_call_output") => {
                if !p["call_id"].as_str().is_some_and(|id| self.pending.contains_key(id)) {
                    return;
                }
                let Some(output) = text(&p["output"]) else { return };
                if let Some((code, error)) = codex_result(output) {
                    self.complete(&p["call_id"], Some(code), Some(&error));
                }
            }
            _ => {}
        }
    }

    // Codex also logs JavaScript wrappers. Only the completed item says what actually ran.
    fn item(&mut self, item: &Value) {
        let message = || {
            item["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|part| part["text"].as_str())
                .collect::<Vec<_>>()
                .join(" ")
        };
        match item["type"].as_str() {
            Some("UserMessage") => {
                if !self.has_user_items {
                    self.requests.clear();
                    self.has_user_items = true;
                }
                self.request(&message(), false);
            }
            Some("AgentMessage") => {
                let text = message();
                if !text.is_empty() {
                    self.message = Some(text);
                }
                self.finished = item["phase"] == "final_answer";
            }
            Some("CommandExecution") => {
                let code = match item["status"].as_str() {
                    Some("failed") => item["exit_code"].as_i64(),
                    Some("completed") => item["exit_code"].as_i64().or(Some(0)),
                    _ => return,
                };
                if let Some(cmd) = shell(&item["command"]) {
                    self.run(cmd, code, item["aggregated_output"].as_str());
                }
            }
            Some("FileChange") if item["status"] == "completed" => {
                if let Some(changes) = item["changes"].as_object() {
                    self.steps.extend(changes.keys().cloned().map(Step::Edited));
                }
            }
            _ => {}
        }
    }

    fn tool(&mut self, id: &Value, name: &Value, input: &Value) {
        self.finished = false;
        let Some(id) = id.as_str() else { return };
        let tool = match name.as_str() {
            Some("Bash" | "shell" | "shell_command" | "exec_command") => {
                if input["run_in_background"] == true {
                    return;
                }
                let Some(cmd) = shell(&input["command"]).or_else(|| shell(&input["cmd"])) else {
                    return;
                };
                Tool::Shell(cmd)
            }
            Some("Write" | "Edit" | "MultiEdit" | "NotebookEdit") => {
                let Some(path) =
                    input["file_path"].as_str().or_else(|| input["notebook_path"].as_str())
                else {
                    return;
                };
                Tool::Edit(vec![path.into()])
            }
            Some("apply_patch") => {
                let Some(patch) = input.as_str().or_else(|| input["patch"].as_str()) else {
                    return;
                };
                let paths = patch.lines().filter_map(|line| {
                    ["*** Update File: ", "*** Add File: ", "*** Delete File: ", "*** Move to: "]
                        .iter()
                        .find_map(|prefix| line.strip_prefix(prefix))
                });
                Tool::Edit(paths.map(str::to_owned).collect())
            }
            Some("update_plan" | "TodoWrite") => {
                if let Some(plan) = input["plan"].as_array().or_else(|| input["todos"].as_array()) {
                    if let Some(step) = plan
                        .iter()
                        .find(|step| step["status"] == "in_progress" || step["status"] == "pending")
                    {
                        self.message = step["step"]
                            .as_str()
                            .or_else(|| step["content"].as_str())
                            .map(str::to_owned);
                    }
                }
                return;
            }
            _ => return,
        };
        self.pending.insert(id.into(), tool);
    }

    fn complete(&mut self, id: &Value, code: Option<i64>, error: Option<&str>) {
        let Some(tool) = id.as_str().and_then(|id| self.pending.remove(id)) else { return };
        match tool {
            Tool::Edit(paths) if code == Some(0) => {
                self.steps.extend(paths.into_iter().map(Step::Edited))
            }
            Tool::Shell(cmd) => self.run(cmd, code, error),
            _ => {}
        }
    }

    fn run(&mut self, cmd: String, code: Option<i64>, output: Option<&str>) {
        let mut lines =
            cmd.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#'));
        let Some(first) = lines.next() else { return };
        if cmd.trim_end().ends_with('&') {
            return;
        }
        let failed = code != Some(0);
        let diagnostic = if failed || cmd.contains(['|', ';']) {
            output.unwrap_or_default().lines().map(str::trim).find(|line| diagnostic(line))
        } else {
            None
        };
        if !failed && diagnostic.is_none() && reads_only(&cmd) {
            return;
        }
        let error = diagnostic.or_else(|| failed.then_some("command failed")).map(str::to_owned);
        // A chain's exit code isn't the result of an individual Git operation.
        if keep_chain(&cmd) {
            self.steps.push(Step::Command { text: script(&cmd), code, extra: 0, error });
            return;
        }
        let mut line = first;
        for separator in [";", "&&"] {
            if let Some((before, last)) = line.rsplit_once(separator) {
                if !last.trim().is_empty() && reads_only(before) {
                    line = last.trim();
                }
            }
        }
        self.steps.push(Step::Command { text: line.to_owned(), code, extra: lines.count(), error });
    }
}

fn stop_reason(error: &Value, message: Option<&str>) -> &'static str {
    let code = error["codex_error_info"].as_str().or_else(|| error.as_str()).unwrap_or_default();
    let message = message.unwrap_or_default().to_ascii_lowercase();
    if code.contains("limit")
        || message.contains("usage limit")
        || message.contains("hit your limit")
    {
        "stopped: usage limit"
    } else {
        "stopped: API error"
    }
}

fn refused(text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    text.contains("command requires approval")
        || text.starts_with("permission to use bash")
        || text.starts_with("the user doesn't want to proceed")
        || text.starts_with("the user denied")
}

// Give possible undos more room. Don't interpret quoted prose or a branch switch as a restore.
pub(super) fn keep_chain(cmd: &str) -> bool {
    cmd.contains("git")
        && ["restore", "checkout", "reset --hard", "stash"].iter().any(|s| cmd.contains(s))
}

fn script(cmd: &str) -> String {
    let mut lines = Vec::new();
    let mut heredoc = None;
    for line in cmd.lines().map(str::trim) {
        if let Some(end) = heredoc {
            if line == end {
                heredoc = None;
            }
            continue;
        }
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        lines.push(line);
        if let Some((_, tail)) = line.split_once("<<") {
            heredoc = tail
                .trim_start_matches('-')
                .split_whitespace()
                .next()
                .map(|s| s.trim_matches(['\'', '"']));
        }
    }
    lines.join("; ")
}

fn reads_only(cmd: &str) -> bool {
    !cmd.contains(['>', '`', '$'])
        && cmd.split([';', '|', '&', '\n']).all(|part| {
            let mut words = part.split_whitespace();
            match words.next() {
                None | Some("pwd" | "ls" | "cat" | "rg" | "echo" | "printf" | "head" | "tail") => {
                    true
                }
                Some("git") => words.next() == Some("status"),
                Some("sed") => words.next() == Some("-n"),
                _ => false,
            }
        })
}

// A traceback can quote source lines before the actual error.
fn diagnostic(line: &str) -> bool {
    let line = line.to_ascii_lowercase();
    let first = line.split_whitespace().next().unwrap_or_default();
    first.ends_with("error:")
        || first.ends_with("exception:")
        || first.starts_with("error[")
        || matches!(
            first,
            "fail" | "failed" | "failed:" | "fatal:" | "expected" | "expected:" | "panic:"
        )
        || (first == "thread" && line.contains("panicked at"))
        || line.ends_with("not found")
        || line.ends_with("permission denied")
}

fn shell(value: &Value) -> Option<String> {
    if let Some(cmd) = value.as_str() {
        return Some(cmd.to_owned());
    }
    let args = value.as_array()?.iter().map(Value::as_str).collect::<Option<Vec<_>>>()?;
    Some(match args.as_slice() {
        [_, "-c" | "-lc", cmd] => (*cmd).into(),
        _ => args.join(" "),
    })
}

fn text(content: &Value) -> Option<&str> {
    content.as_str().or_else(|| content.as_array()?.iter().find_map(|item| item["text"].as_str()))
}

fn codex_result(output: &str) -> Option<(i64, String)> {
    if let Ok(value) = serde_json::from_str::<Value>(output) {
        let code = value["metadata"]["exit_code"].as_i64()?;
        return Some((code, value["output"].as_str().unwrap_or_default().to_owned()));
    }
    let (header, body) = output.split_once("Output:").unwrap_or((output, ""));
    Some((exit_code(header)?, body.to_owned()))
}

fn exit_code(text: &str) -> Option<i64> {
    text.lines().find_map(|line| {
        let code = line
            .strip_prefix("Process exited with code ")
            .or_else(|| line.strip_prefix("Exit code: "))
            .or_else(|| line.strip_prefix("Exit code "))?;
        code.trim().parse().ok()
    })
}
