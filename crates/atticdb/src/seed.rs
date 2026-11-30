//! `atticdb setup`'s import of the repo's own instruction files: AGENTS.md, CLAUDE.md and
//! `.github/copilot-instructions.md`. Each section under a heading becomes 1 fact,
//! `repo/<repo>/imported/<file>/<heading path>`. Setup shows the plan first, writes on Apply, and never
//! edits the files. It changes only facts it set itself, and deletes none (D125).

use crate::client::HomeReader;
use crate::home::Lookup;
use crate::redact::{Counts, Redactor};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The files, in the order they are read, and each one's key segment. AGENTS.md comes first,
/// so when CLAUDE.md links to it, AGENTS.md's keys win.
const FILES: [(&str, &str); 3] = [
    ("AGENTS.md", "agents-md"),
    ("CLAUDE.md", "claude-md"),
    (".github/copilot-instructions.md", "copilot-instructions-md"),
];
/// The agent the facts are set as. A fact whose current revision is another agent's is kept.
const AGENT: &str = "setup";
/// Most bytes of a section. A longer one is skipped, not cut, so no fact holds half a rule.
const MAX_SECTION: usize = 4096;
/// Most bytes read of a file.
const MAX_FILE: u64 = 1 << 20;
/// Most characters of a section's first line the plan shows.
const LINE: usize = 60;
/// Most characters of 1 heading's slug in a key.
const SEGMENT: usize = 60;
/// Most bytes of a fact key, as the store takes. 60 characters can be 240 bytes, so 6 deep
/// headings can pass it.
const MAX_KEY: usize = 1024;
/// Time added to the store's deadline for each section.
const PER_SECTION: Duration = Duration::from_millis(100);

/// 1 section to set as a fact.
struct Section {
    key: String,
    /// The file it came from, as in [`FILES`].
    file: &'static str,
    /// Its headings, joined by ` > `. Empty for the text before the first heading.
    heading: String,
    content: String,
}

/// What setup would import from a repo's files.
pub(crate) struct Plan {
    repo: String,
    /// The files read, in [`FILES`] order.
    files: Vec<&'static str>,
    sections: Vec<Section>,
    /// 1 line per section or file left out, and why.
    skipped: Vec<String>,
}

/// What 1 section's write did.
enum Done {
    Added,
    Updated,
    Same,
    /// Left as it is, and why.
    Kept(String),
}

/// The import plan for the repo `cwd` is in: its root as [`crate::home::root`] finds it, and
/// its name as the session-start hook reads it. `None` when the root holds none of the files,
/// or the repo has no name.
pub(crate) fn plan(cwd: &Path) -> Option<Plan> {
    let repo = crate::home::repo(cwd)?;
    let root = crate::home::root(cwd);
    let redactor = Redactor::from_env();
    let (mut files, mut sections, mut skipped) = (Vec::new(), Vec::new(), Vec::new());
    let (mut read, mut keys) = (Vec::<(PathBuf, &str)>::new(), HashSet::new());
    for (name, segment) in FILES {
        let path = root.join(name);
        if !path.is_file() {
            continue;
        }
        let real = std::fs::canonicalize(&path).unwrap_or_else(|_| path.clone());
        if let Some((_, first)) = read.iter().find(|(seen, _)| *seen == real) {
            skipped.push(format!("skip {name}: it is the same file as {first}"));
            continue;
        }
        read.push((real, name));
        let text = match text(&path) {
            Ok(text) => text,
            Err(why) => {
                skipped.push(format!("skip {name}: {why}"));
                continue;
            }
        };
        files.push(name);
        for (path, content) in split(&text) {
            let heading = path.join(" > ");
            let shown = if path.is_empty() { "(top)" } else { heading.as_str() };
            let mut hidden = Counts::new();
            redactor.text(&content, &mut hidden);
            if !hidden.is_empty() {
                let types: Vec<&str> = hidden.keys().map(String::as_str).collect();
                let types = types.join(", ");
                skipped.push(format!(
                    "skip {name} \"{shown}\": it looks like it holds a secret ({types})"
                ));
            } else if content.len() > MAX_SECTION {
                skipped.push(format!(
                    "skip {name} \"{shown}\": {} bytes, over the {MAX_SECTION}-byte cap",
                    content.len()
                ));
            } else {
                let key = key(&repo, segment, &path, &mut keys);
                if key.len() > MAX_KEY {
                    skipped.push(format!(
                        "skip {name} \"{shown}\": its key is {} bytes, over the {MAX_KEY}-byte cap",
                        key.len()
                    ));
                } else {
                    sections.push(Section { key, file: name, heading, content });
                }
            }
        }
    }
    (!files.is_empty() || !skipped.is_empty()).then_some(Plan { repo, files, sections, skipped })
}

/// The UTF-8 text of `path`, at most [`MAX_FILE`] bytes.
fn text(path: &Path) -> Result<String, String> {
    let file = std::fs::File::open(path).map_err(|error| format!("can't read it: {error}"))?;
    let mut bytes = Vec::new();
    file.take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("can't read it: {error}"))?;
    if bytes.len() as u64 > MAX_FILE {
        return Err("it is over 1 MiB".into());
    }
    String::from_utf8(bytes).map_err(|_| "it is not UTF-8".into())
}

/// The subtree of `repo`'s imported facts. The chat-start block lists the repo's other facts
/// before these.
pub(crate) fn imported(repo: &str) -> String {
    format!("repo/{repo}/imported/")
}

/// `repo/<repo>/imported/<segment>/<slug>/...`, with `-2`, `-3` and so on after a key already
/// in `keys`. The new key goes in `keys`.
fn key(repo: &str, segment: &str, path: &[String], keys: &mut HashSet<String>) -> String {
    let mut key = format!("{}{segment}", imported(repo));
    for heading in path {
        key = format!("{key}/{}", slug(heading));
    }
    let mut unique = key.clone();
    let mut n = 1;
    while keys.contains(&unique) {
        n += 1;
        unique = format!("{key}-{n}");
    }
    keys.insert(unique.clone());
    unique
}

/// A heading as 1 key segment: lower case letters and digits, with 1 `-` for each run of
/// anything else. At most [`SEGMENT`] characters. `section` when nothing is left.
fn slug(heading: &str) -> String {
    let mut slug = String::new();
    for c in heading.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    let slug: String = slug.chars().take(SEGMENT).collect();
    let slug = slug.trim_end_matches('-');
    if slug.is_empty() {
        "section".into()
    } else {
        slug.to_owned()
    }
}

/// The non-empty sections of a markdown text: each heading's path and the text under it, up
/// to the next heading, without blank lines at either end. The text before the first heading
/// has an empty path. Only `#` headings count, and none inside fenced code. When the first
/// heading is the only level 1 heading, it is the title. It is left out of every path, and
/// the text under it joins the text before it.
fn split(text: &str) -> Vec<(Vec<String>, String)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut fence = None;
    let headings: Vec<Option<(usize, String)>> = lines
        .iter()
        .map(|line| match fence {
            Some(open) => {
                if closes(line, open) {
                    fence = None;
                }
                None
            }
            None => {
                fence = opens(line);
                fence.is_none().then(|| heading(line)).flatten()
            }
        })
        .collect();
    let mut levels = headings.iter().flatten().map(|(level, _)| *level);
    let first = levels.next();
    let title = first == Some(1) && levels.all(|level| level != 1);
    let mut stack: Vec<(usize, String)> = Vec::new();
    let mut sections: Vec<(Vec<String>, Vec<&str>)> = vec![(Vec::new(), Vec::new())];
    let mut seen_heading = false;
    for (line, heading) in lines.iter().zip(headings) {
        match heading {
            Some(_) if title && !seen_heading => seen_heading = true,
            Some((level, text)) => {
                seen_heading = true;
                while stack.last().is_some_and(|(above, _)| *above >= level) {
                    stack.pop();
                }
                stack.push((level, text));
                sections.push((stack.iter().map(|(_, text)| text.clone()).collect(), Vec::new()));
            }
            None => {
                if let Some((_, body)) = sections.last_mut() {
                    body.push(line);
                }
            }
        }
    }
    let blank = |line: &&str| line.trim().is_empty();
    sections
        .into_iter()
        .filter_map(|(path, body)| {
            let start = body.iter().position(|line| !blank(line))?;
            let end = body.iter().rposition(|line| !blank(line))?;
            Some((path, body[start..=end].join("\n")))
        })
        .collect()
}

/// Up to 3 spaces, then what is after them.
fn unindented(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches(' ');
    (line.len() - rest.len() <= 3).then_some(rest)
}

/// The fence `line` opens: its character and length. 3 or more `` ` `` or `~`.
fn opens(line: &str) -> Option<(char, usize)> {
    let rest = unindented(line)?;
    let c = rest.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let len = rest.chars().take_while(|d| *d == c).count();
    (len >= 3).then_some((c, len))
}

/// Whether `line` closes the fence `open`: at least as many of its character, and nothing
/// after them but spaces.
fn closes(line: &str, (c, len): (char, usize)) -> bool {
    let Some(rest) = unindented(line) else { return false };
    let run = rest.chars().take_while(|d| *d == c).count();
    run >= len && rest[run * c.len_utf8()..].trim().is_empty()
}

/// The level and text of the `#` heading on `line`. The closing `#`s are left out.
fn heading(line: &str) -> Option<(usize, String)> {
    let rest = unindented(line)?;
    let level = rest.chars().take_while(|c| *c == '#').count();
    let after = &rest[level..];
    if !(1..=6).contains(&level) || !(after.is_empty() || after.starts_with([' ', '\t'])) {
        return None;
    }
    let text = after.trim();
    let open = text.trim_end_matches('#');
    let text = if open.is_empty() || open.ends_with([' ', '\t']) { open.trim_end() } else { text };
    Some((level, text.to_owned()))
}

/// `a`, `a and b`, or `a, b and c`.
fn list(names: &[&str]) -> String {
    match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        Some((last, _)) => (*last).to_owned(),
        None => String::new(),
    }
}

/// The first line of `content`, cut to [`LINE`] characters plus `...`.
fn first_line(content: &str) -> String {
    let line = content.lines().next().unwrap_or_default().trim();
    match line.char_indices().nth(LINE) {
        Some((at, _)) => format!("{}...", &line[..at]),
        None => line.to_owned(),
    }
}

impl Plan {
    /// How many sections it would set.
    pub(crate) fn len(&self) -> usize {
        self.sections.len()
    }

    /// The question setup asks before the plan.
    pub(crate) fn question(&self) -> String {
        let n = self.sections.len();
        let s = if n == 1 { "" } else { "s" };
        let files = list(&self.files);
        format!("Import {n} section{s} of {files} as facts under {}? [Y/n] ", imported(&self.repo))
    }

    /// Prints 1 line per section to set, with its key and first line, then 1 per skip, then
    /// the counts.
    pub(crate) fn show(&self) {
        if !self.files.is_empty() {
            let files = list(&self.files);
            let under = imported(&self.repo);
            println!("Facts from {files}, under {under}. The files stay as they are:");
        }
        for section in &self.sections {
            println!("  {}: {}", section.key, first_line(&section.content));
        }
        for skipped in &self.skipped {
            println!("  {skipped}");
        }
        println!(
            "  {} to set, {} skipped. Setup changes only facts it set, and deletes none.",
            self.sections.len(),
            self.skipped.len()
        );
    }

    /// Sets each section in the home, and prints 1 line for each one added, updated, kept or
    /// failed, then the counts. Returns whether none failed.
    pub(crate) fn apply(&self) -> bool {
        println!("Facts:");
        let wait = crate::setup::STORE_TIMEOUT + PER_SECTION * self.sections.len() as u32;
        let mut home = match HomeReader::in_home(&self.repo, Instant::now() + wait, &Lookup::ENV) {
            Ok(home) => home,
            Err(why) => {
                println!("  failed: {why}");
                return false;
            }
        };
        home.guard_facts();
        let (mut added, mut updated, mut same, mut kept, mut ok) = (0, 0, 0, 0, true);
        for section in &self.sections {
            let key = &section.key;
            match set(&mut home, section) {
                Ok(Done::Added) => {
                    added += 1;
                    println!("  {key}: added");
                }
                Ok(Done::Updated) => {
                    updated += 1;
                    println!("  {key}: updated");
                }
                Ok(Done::Same) => same += 1,
                Ok(Done::Kept(why)) => {
                    kept += 1;
                    println!("  {key}: kept, as {why}");
                }
                Err(why) => {
                    ok = false;
                    println!("  {key}: failed: {why}");
                }
            }
        }
        println!("  {added} added, {updated} updated, {same} unchanged, {kept} kept.");
        ok
    }
}

/// Sets `section` unless its fact holds the same text, or its current revision is another
/// agent's. A key with no value whose last revision is a delete or a forget is kept too.
fn set(home: &mut HomeReader, section: &Section) -> Result<Done, String> {
    let key = &section.key;
    let current = home.read(AGENT, "fact_get", &json!({"key": key}))?;
    let fact = &current["fact"];
    let done = if fact.is_null() {
        let history = home.read(AGENT, "fact_history", &json!({"key": key}))?;
        if let Some(newest) = history["revisions"].get(0) {
            if newest["redacted"] == true {
                return Ok(Done::Kept("it was forgotten".into()));
            }
            return Ok(Done::Kept(format!("{} deleted it", agent(newest))));
        }
        Done::Added
    } else if fact["content"] == section.content.as_str() {
        return Ok(Done::Same);
    } else if fact["agent"] != AGENT {
        return Ok(Done::Kept(format!("{} changed it", agent(fact))));
    } else {
        Done::Updated
    };
    let meta = json!({"kind": "import", "source": section.file, "heading": section.heading});
    let args = json!({"key": key, "content": section.content, "meta": meta});
    match home.set_fact(AGENT, &args) {
        Ok(_) => Ok(done),
        Err(error) if error.starts_with("conflict:") => {
            Err("it changed while setup ran. Run setup again.".into())
        }
        Err(error) => Err(error.lines().next().unwrap_or_default().to_owned()),
    }
}

/// The agent of a fact or revision, or `someone`.
fn agent(fact: &Value) -> &str {
    fact["agent"].as_str().filter(|agent| !agent.is_empty()).unwrap_or("someone")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(text: &str) -> Vec<(String, String)> {
        split(text).into_iter().map(|(path, body)| (path.join(" > "), body)).collect()
    }

    #[test]
    fn split_keeps_fenced_hashes_and_drops_a_lone_title() {
        let text = "# Title\nintro\n\n## A\n\n```\n# code\n```\n### B ##\nb\n## Empty\n\n## C\nc\n";
        let want = [("", "intro"), ("A", "```\n# code\n```"), ("A > B", "b"), ("C", "c")];
        let want: Vec<(String, String)> =
            want.iter().map(|(path, body)| ((*path).into(), (*body).into())).collect();
        assert_eq!(paths(text), want);
    }

    #[test]
    fn split_keeps_h1s_when_there_are_2() {
        let text = "top\n# One\n1\n#Not\n# Two\n~~~~\n## no\n~~~\n~~~~\n";
        assert_eq!(
            paths(text),
            [
                ("".into(), "top".into()),
                ("One".into(), "1\n#Not".into()),
                ("Two".into(), "~~~~\n## no\n~~~\n~~~~".into())
            ]
        );
    }

    #[test]
    fn keys_are_slugs_made_unique() {
        let mut keys = HashSet::new();
        let path = |p: &[&str]| p.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            key("r", "agents-md", &path(&["Build & Test!"]), &mut keys),
            "repo/r/imported/agents-md/build-test"
        );
        assert_eq!(
            key("r", "agents-md", &path(&["build test"]), &mut keys),
            "repo/r/imported/agents-md/build-test-2"
        );
        assert_eq!(
            key("r", "agents-md", &path(&["🚀", "Über"]), &mut keys),
            "repo/r/imported/agents-md/section/über"
        );
        assert_eq!(key("r", "agents-md", &[], &mut keys), "repo/r/imported/agents-md");
    }
}
