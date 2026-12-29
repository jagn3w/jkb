//! Claude Code's activity feed: its session logs, folded into neutral trace records.
//!
//! The ONLY code that knows Claude Code's log line shapes, hook payload fields and environment. Read
//! for 2.1.332 (the version the fixtures under `fixtures/` name); the shapes are not a published API,
//! so anything this reader does not recognise is counted as skipped, and an upgrade that changes them
//! shows as a jump in `skipped` rather than a failure.
//!
//! - The main agent's log is the hook payload's `transcript_path`. A subagent's is the payload's
//!   `agent_transcript_path` on `SubagentStop`, else `<session dir>/subagents/agent-<id>.jsonl`, the
//!   session dir being the main log's path without `.jsonl`.
//! - An assistant line carries `requestId`, `message.model` and `message.usage`; one request is
//!   several lines (one per content block), so a turn spans from the line that triggered it (a prompt
//!   or a tool result) to its last line. A `tool_use` block opens a tool call; the `tool_result`
//!   block with its id, in a later user line, closes it. A user line with neither is a prompt.
//! - On every main-agent `Stop` the subagents' logs are folded too, so a running subagent's tokens
//!   reach the coordinator's view at each of its coordinator's turns, not only when it ends.
//!
//! **Incremental.** The cursor is a byte offset per log. A run reads at most [`READ_CAP`] bytes from
//! it, consumes whole lines only, and never advances past a tool call still open (unless the agent
//! or session has ended, when an open call is closed at the last line seen): the next fold re-reads
//! from there, and the records' natural keys make the repeat harmless. A log shorter than its offset
//! restarts from 0.
//!
//! **Private.** A record carries no command text, path, prompt, tool input or output: a shell call is
//! reduced to its [`CommandKind`] token.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io::{BufRead as _, BufReader, Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};

use jkb_core::trace::spool::{id_for, iso_ms};
use jkb_types::trace::{
    ActivityFeed, AgentRun, Body, CommandKind, Common, FeedBatch, FeedCursor, HookEvent, HookKind,
    Prompt, Record, ToolCall, Turn,
};
use serde_json::Value;

/// The most a fold reads from one log in one run.
pub const READ_CAP: u64 = 32 * 1024 * 1024;

/// The harness's name, every record's `harness`.
pub const HARNESS: &str = "claude-code";

/// The cursor key of the main agent's log.
const MAIN: &str = "main";

/// Classifies a `jkb` command line's words into `<sub>[.<sub2>]` only where they are real
/// subcommands, so no argument becomes part of a token. Supplied by the CLI, which knows its own
/// command tree.
pub type JkbSubcommands = fn(&[&str]) -> Option<String>;

/// Claude Code's feed.
pub struct ClaudeCodeFeed {
    jkb: JkbSubcommands,
}

impl ClaudeCodeFeed {
    /// The feed, classifying `jkb` calls with `jkb`.
    #[must_use]
    pub const fn new(jkb: JkbSubcommands) -> Self {
        Self { jkb }
    }
}

/// A subagent id or session id fit for a cursor key and a file name: Claude Code's are hex and
/// dashes.
fn safe_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// The session directory beside a main log: its path without `.jsonl`.
fn session_dir(main_log: &Path) -> Option<PathBuf> {
    let name = main_log.file_name()?.to_str()?;
    let stem = name.strip_suffix(".jsonl")?;
    Some(main_log.with_file_name(stem))
}

/// One shell word list of the first simple command: quotes honoured, stopped at the first
/// unquoted `&&`, `||`, `;`, `|`, `&` or newline.
fn first_command(command: &str) -> Vec<Vec<String>> {
    let mut commands: Vec<Vec<String>> = vec![Vec::new()];
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = command.chars().peekable();
    let mut quote: Option<char> = None;
    let end_word = |commands: &mut Vec<Vec<String>>, word: &mut String, in_word: &mut bool| {
        if *in_word {
            if let Some(c) = commands.last_mut() {
                c.push(std::mem::take(word));
            }
            *in_word = false;
        }
    };
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            if c == q {
                quote = None;
            } else if c == '\\' && q == '"' {
                if let Some(n) = chars.next() {
                    word.push(n);
                }
            } else {
                word.push(c);
            }
            continue;
        }
        match c {
            '\'' | '"' => {
                quote = Some(c);
                in_word = true;
            }
            '\\' => {
                if let Some(n) = chars.next() {
                    if n != '\n' {
                        word.push(n);
                        in_word = true;
                    }
                }
            }
            ' ' | '\t' => end_word(&mut commands, &mut word, &mut in_word),
            '&' | '|' | ';' | '\n' => {
                end_word(&mut commands, &mut word, &mut in_word);
                if matches!(chars.peek(), Some('&' | '|')) {
                    chars.next();
                }
                if commands.len() >= 3 {
                    break;
                }
                commands.push(Vec::new());
            }
            _ => {
                word.push(c);
                in_word = true;
            }
        }
    }
    end_word(&mut commands, &mut word, &mut in_word);
    commands.retain(|c| !c.is_empty());
    commands
}

/// A token's part from a word: lowercase letters, digits, `-` and `_` only.
fn token_word(w: &str) -> Option<&str> {
    (!w.is_empty()
        && w.len() <= 40
        && w.starts_with(|c: char| c.is_ascii_lowercase())
        && w.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_'))
    .then_some(w)
}

/// Classify a shell command (see [`CommandKind`]): its first simple command after a leading
/// `cd <dir> &&` and any `VAR=value` assignments.
#[must_use]
pub fn classify(command: &str, jkb: JkbSubcommands) -> CommandKind {
    let commands = first_command(command);
    let mut it = commands.into_iter();
    let mut words = it.next().unwrap_or_default();
    if words.first().map(String::as_str) == Some("cd") {
        words = it.next().unwrap_or_default();
    }
    let mut rest: &[String] = &words;
    while let Some(first) = rest.first() {
        let is_assign = first.split_once('=').is_some_and(|(k, _)| {
            !k.is_empty() && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        });
        if is_assign || first == "env" || first == "command" || first == "exec" || first == "time" {
            rest = &rest[1..];
        } else {
            break;
        }
    }
    let Some(program) = rest.first() else {
        return CommandKind::other();
    };
    let base = program.rsplit('/').next().unwrap_or(program);
    // A dev script: `./scripts/<name>.sh`, `scripts/<name>.sh`, or an absolute path to one.
    if let Some(stem) = base.strip_suffix(".sh") {
        let parent = program
            .strip_suffix(base)
            .unwrap_or("")
            .trim_end_matches('/');
        if parent.ends_with("scripts") {
            if let Some(name) = token_word(stem) {
                return CommandKind(format!("script:{name}"));
            }
        }
        return CommandKind::other();
    }
    let args: Vec<&str> = rest[1..].iter().map(String::as_str).collect();
    match base {
        "jkb" => {
            let words: Vec<&str> = args
                .iter()
                .copied()
                .filter(|a| !a.starts_with('-'))
                .take(2)
                .collect();
            match jkb(&words) {
                Some(sub) => CommandKind(format!("jkb:{sub}")),
                None => CommandKind("jkb".to_owned()),
            }
        }
        "git" => {
            // Options before the subcommand, two of which take a value.
            let mut i = 0;
            while i < args.len() && args[i].starts_with('-') {
                i += if matches!(args[i], "-C" | "-c") { 2 } else { 1 };
            }
            match args.get(i).copied().and_then(token_word) {
                Some(sub) => CommandKind(format!("vcs:{sub}")),
                None => CommandKind("vcs".to_owned()),
            }
        }
        "pnpm" => CommandKind("pnpm".to_owned()),
        _ => CommandKind::other(),
    }
}

/// A tool call opened by a `tool_use` block and not yet closed.
struct Open {
    record: Record,
    /// The byte offset of the line that opened it: what the cursor remembers while it is open.
    line_at: u64,
}

/// The most tool calls one log keeps open between folds; past it the oldest is closed unfinished. A
/// log only ever has a few calls in flight, so this is reached only by calls that never ended.
const MAX_OPEN: usize = 64;
/// The longest line the feed restores an open call from.
const MAX_OPEN_LINE: u64 = 1024 * 1024;

/// What reading one log produced.
struct LogFold {
    records: Vec<Record>,
    skipped: u64,
    next_offset: u64,
    /// The calls still open at its end, by id: the line offset each was opened on.
    open: BTreeMap<String, u64>,
    first_ms: Option<i64>,
    last_ms: Option<i64>,
}

/// The common fields of a record of this feed.
fn common(id: String, session: &str, agent: Option<&str>, start_ms: i64) -> Common {
    Common {
        id,
        harness: Some(HARNESS.to_owned()),
        session: Some(session.to_owned()),
        agent_id: agent.map(str::to_owned),
        start_ms,
        source: Some("log".to_owned()),
        ..Common::default()
    }
}

fn usage_of(m: &Value) -> Option<(u64, u64, u64, u64)> {
    let u = m.get("usage")?;
    let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
    Some((
        n("input_tokens"),
        n("cache_read_input_tokens"),
        n("cache_creation_input_tokens"),
        n("output_tokens"),
    ))
}

impl ClaudeCodeFeed {
    /// Fold one log from `offset`. `last` closes any tool call left open (the agent or session ended).
    #[allow(clippy::too_many_lines)]
    fn fold_log(
        &self,
        path: &Path,
        offset: u64,
        session: &str,
        agent: Option<&str>,
        last: bool,
        remembered: &BTreeMap<String, u64>,
    ) -> Option<LogFold> {
        let mut f = File::open(path).ok()?;
        let len = f.metadata().ok()?.len();
        // Shorter than the cursor: a new file at the path. Read it from the start, and forget the
        // calls the old one left open: their lines are read again.
        let restart = len < offset;
        let offset = if restart { 0 } else { offset };
        let mut open: HashMap<String, Open> = HashMap::new();
        if !restart {
            for (id, &at) in remembered {
                if at < offset {
                    if let Some(o) = self.restore_open(&mut f, at, id, session, agent) {
                        open.insert(id.clone(), o);
                    }
                }
            }
        }
        f.seek(SeekFrom::Start(offset)).ok()?;
        let mut buf = Vec::new();
        f.take(READ_CAP).read_to_end(&mut buf).ok()?;
        // Whole lines only: a torn last line waits for the next run. A line longer than the whole
        // read is passed over (its tail fails to parse and is skipped), so it cannot stop the feed.
        let whole = match buf.iter().rposition(|b| *b == b'\n') {
            Some(i) => i + 1,
            None if buf.len() as u64 == READ_CAP => buf.len(),
            None => 0,
        };
        buf.truncate(whole);

        let mut out = LogFold {
            records: Vec::new(),
            skipped: 0,
            next_offset: offset + whole as u64,
            open: BTreeMap::new(),
            first_ms: None,
            last_ms: None,
        };
        let mut turns: HashMap<String, usize> = HashMap::new();
        // The time of the newest line that was not part of a model request: what triggers the next.
        let mut trigger: Option<i64> = None;
        let mut at = offset;
        for line in buf.split(|b| *b == b'\n') {
            let line_at = at;
            at += line.len() as u64 + 1;
            if line.is_empty() {
                continue;
            }
            let Ok(v) = serde_json::from_slice::<Value>(line) else {
                out.skipped += 1;
                continue;
            };
            let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
            if kind != "assistant" && kind != "user" {
                continue; // titles, summaries, modes: not activity
            }
            let Some(ts) = v.get("timestamp").and_then(Value::as_str).and_then(iso_ms) else {
                out.skipped += 1;
                continue;
            };
            out.first_ms.get_or_insert(ts);
            out.last_ms = Some(out.last_ms.map_or(ts, |l| l.max(ts)));
            let Some(message) = v.get("message") else {
                out.skipped += 1;
                continue;
            };
            if kind == "assistant" {
                let Some(request) = v.get("requestId").and_then(Value::as_str) else {
                    // A synthetic line (an interruption notice): no model request behind it.
                    continue;
                };
                let i = *turns.entry(request.to_owned()).or_insert_with(|| {
                    let start = trigger.unwrap_or(ts).min(ts);
                    let mut c = common(
                        id_for(&["turn", session, agent.unwrap_or(""), request]),
                        session,
                        agent,
                        start,
                    );
                    c.end_ms = Some(ts);
                    out.records.push(Record {
                        common: c,
                        body: Body::Turn(Turn {
                            request_id: request.to_owned(),
                            model: None,
                            ..Turn::default()
                        }),
                    });
                    out.records.len() - 1
                });
                let r = &mut out.records[i];
                r.common.end_ms = Some(r.common.end_ms.unwrap_or(ts).max(ts));
                if let Body::Turn(t) = &mut r.body {
                    if t.model.is_none() {
                        t.model = message
                            .get("model")
                            .and_then(Value::as_str)
                            .filter(|m| m.len() <= 64 && !m.starts_with('<'))
                            .map(str::to_owned);
                    }
                    if let Some((input, cr, cw, o)) = usage_of(message) {
                        // Each line of a request repeats its usage, the last one complete.
                        t.input = t.input.max(input);
                        t.cache_read = t.cache_read.max(cr);
                        t.cache_write = t.cache_write.max(cw);
                        t.out = t.out.max(o);
                    }
                }
                let (calls, bad) = self.tool_calls(message, session, agent, ts, line_at);
                out.skipped += bad;
                open.extend(calls);
                continue;
            }
            // A user line: tool results, or a prompt.
            trigger = Some(ts);
            let content = message.get("content");
            let results: Vec<&Value> = content
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
                        .collect()
                })
                .unwrap_or_default();
            if results.is_empty() {
                let meta = v.get("isMeta").and_then(Value::as_bool).unwrap_or(false);
                if agent.is_none() && !meta {
                    out.records.push(Record {
                        common: common(
                            id_for(&["prompt", session, &ts.to_string()]),
                            session,
                            None,
                            ts,
                        ),
                        body: Body::Prompt(Prompt {}),
                    });
                }
                continue;
            }
            let child = v
                .get("toolUseResult")
                .and_then(|r| r.get("agentId"))
                .and_then(Value::as_str)
                .filter(|a| safe_id(a));
            for b in results {
                let Some(id) = b.get("tool_use_id").and_then(Value::as_str) else {
                    out.skipped += 1;
                    continue;
                };
                // A result whose call is in an earlier fold: that fold left its offset at the call,
                // so this one re-read it; one with no call at all is skipped.
                let Some(mut o) = open.remove(id) else {
                    out.skipped += 1;
                    continue;
                };
                o.record.common.end_ms = Some(ts.max(o.record.common.start_ms));
                if let Body::Tool(t) = &mut o.record.body {
                    t.error = b.get("is_error").and_then(Value::as_bool).unwrap_or(false);
                    t.child_agent = child.map(str::to_owned);
                }
                out.records.push(o.record);
            }
        }
        // Still open: remembered by the line that opened it, never by holding the offset back. Closed
        // unfinished instead when the log ended, when its id cannot name a state entry, or past
        // MAX_OPEN (oldest first).
        let mut left: Vec<(String, Open)> = open.into_iter().collect();
        left.sort_by_key(|(_, o)| std::cmp::Reverse(o.line_at));
        for (i, (id, mut o)) in left.into_iter().enumerate() {
            if !last && i < MAX_OPEN && safe_id(&id) {
                out.open.insert(id, o.line_at);
                continue;
            }
            o.record.common.end_ms = out
                .last_ms
                .map(|e| e.max(o.record.common.start_ms))
                .or(Some(o.record.common.start_ms));
            if let Body::Tool(t) = &mut o.record.body {
                t.error = true;
            }
            out.records.push(o.record);
        }
        Some(out)
    }

    /// The tool calls an assistant line's `message` opens, and how many blocks it could not read.
    fn tool_calls(
        &self,
        message: &Value,
        session: &str,
        agent: Option<&str>,
        ts: i64,
        line_at: u64,
    ) -> (Vec<(String, Open)>, u64) {
        let mut calls = Vec::new();
        let mut bad = 0;
        for block in message
            .get("content")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice)
        {
            if block.get("type").and_then(Value::as_str) != Some("tool_use") {
                continue;
            }
            let (Some(id), Some(name)) = (
                block.get("id").and_then(Value::as_str),
                block.get("name").and_then(Value::as_str),
            ) else {
                bad += 1;
                continue;
            };
            let command_kind = (name == "Bash")
                .then(|| {
                    block
                        .get("input")
                        .and_then(|i| i.get("command"))
                        .and_then(Value::as_str)
                        .map(|c| self.command_kind(c).0)
                })
                .flatten();
            let tool = if name.len() <= 64 && token_safe(name) {
                name.to_owned()
            } else {
                "other".to_owned()
            };
            calls.push((
                id.to_owned(),
                Open {
                    record: Record {
                        common: common(
                            id_for(&["tool", session, agent.unwrap_or(""), id]),
                            session,
                            agent,
                            ts,
                        ),
                        body: Body::Tool(ToolCall {
                            tool_use_id: id.to_owned(),
                            tool,
                            error: false,
                            command_kind,
                            child_agent: None,
                        }),
                    },
                    line_at,
                },
            ));
        }
        (calls, bad)
    }

    /// The open call `id` from the line at `at`, which a previous fold remembered it by.
    fn restore_open(
        &self,
        f: &mut File,
        at: u64,
        id: &str,
        session: &str,
        agent: Option<&str>,
    ) -> Option<Open> {
        f.seek(SeekFrom::Start(at)).ok()?;
        // Read up to the line's end only, in buffer-sized steps, never the whole MiB bound.
        let mut line = Vec::new();
        BufReader::new((&mut *f).take(MAX_OPEN_LINE))
            .read_until(b'\n', &mut line)
            .ok()?;
        let body = line.strip_suffix(b"\n")?;
        let v: Value = serde_json::from_slice(body).ok()?;
        let ts = v
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(iso_ms)?;
        let (calls, _) = self.tool_calls(v.get("message")?, session, agent, ts, at);
        calls.into_iter().find(|(i, _)| i == id).map(|(_, o)| o)
    }

    /// The last timestamp of a log, from its final 256 KiB: a subagent's end.
    fn last_ms(path: &Path) -> Option<i64> {
        let mut f = File::open(path).ok()?;
        let len = f.metadata().ok()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(256 * 1024)))
            .ok()?;
        let mut buf = Vec::new();
        f.read_to_end(&mut buf).ok()?;
        buf.split(|b| *b == b'\n').rev().find_map(|line| {
            let v: Value = serde_json::from_slice(line).ok()?;
            v.get("timestamp").and_then(Value::as_str).and_then(iso_ms)
        })
    }

    /// The first timestamp of a log: a subagent's start.
    fn first_ms(path: &Path) -> Option<i64> {
        let mut buf = Vec::new();
        File::open(path)
            .ok()?
            .take(1024 * 1024)
            .read_to_end(&mut buf)
            .ok()?;
        buf.split(|b| *b == b'\n').find_map(|line| {
            let v: Value = serde_json::from_slice(line).ok()?;
            v.get("timestamp").and_then(Value::as_str).and_then(iso_ms)
        })
    }
}

/// A tool name fit for a record: letters, digits, `_`, `-`, `.` and `:` (`mcp__server__tool`).
fn token_safe(s: &str) -> bool {
    s.bytes()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b':'))
}

impl ActivityFeed for ClaudeCodeFeed {
    fn harness(&self) -> &'static str {
        HARNESS
    }

    fn hook_event(&self, payload: &str) -> Option<HookEvent> {
        let v: Value = serde_json::from_str(payload).ok()?;
        let field = |k: &str| {
            v.get(k)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        };
        let kind = match field("hook_event_name")?.as_str() {
            "Stop" => HookKind::TurnEnded,
            "SubagentStop" => HookKind::AgentEnded,
            "SessionEnd" => HookKind::SessionEnded,
            _ => return None,
        };
        let session = field("session_id").filter(|s| safe_id(s))?;
        let main_log = field("transcript_path").map(PathBuf::from);
        let agent_id = field("agent_id").filter(|a| safe_id(a));
        let agent_log = if kind == HookKind::AgentEnded {
            field("agent_transcript_path")
                .map(PathBuf::from)
                .or_else(|| {
                    let dir = session_dir(main_log.as_deref()?)?;
                    Some(
                        dir.join("subagents")
                            .join(format!("agent-{}.jsonl", agent_id.as_deref()?)),
                    )
                })
        } else {
            None
        };
        // A `Stop` that carries an agent id is a subagent's turn, not the main agent's: its
        // `SubagentStop` folds it.
        if kind == HookKind::TurnEnded && agent_id.is_some() {
            return None;
        }
        Some(HookEvent {
            kind,
            session,
            agent_type: field("agent_type").filter(|t| t.len() <= 64 && token_safe(t)),
            agent_id: if kind == HookKind::AgentEnded {
                agent_id
            } else {
                None
            },
            main_log,
            agent_log,
        })
    }

    fn fold(&self, event: &HookEvent, cursor: &mut FeedCursor) -> FeedBatch {
        let mut batch = FeedBatch::default();
        let ended = event.kind == HookKind::SessionEnded;
        let mut logs: Vec<(String, Option<String>, PathBuf, bool)> = Vec::new();
        match event.kind {
            HookKind::TurnEnded | HookKind::SessionEnded => {
                if let Some(main) = &event.main_log {
                    logs.push((MAIN.to_owned(), None, main.clone(), ended));
                    // Every subagent's log too, so a running one's tokens are current.
                    if let Some(dir) = session_dir(main).map(|d| d.join("subagents")) {
                        if let Ok(entries) = std::fs::read_dir(&dir) {
                            let mut subs: Vec<(String, PathBuf)> = entries
                                .flatten()
                                .filter_map(|e| {
                                    let name = e.file_name().to_str()?.to_owned();
                                    let id = name.strip_prefix("agent-")?.strip_suffix(".jsonl")?;
                                    safe_id(id).then(|| (id.to_owned(), e.path()))
                                })
                                .collect();
                            subs.sort();
                            for (id, path) in subs {
                                logs.push((id.clone(), Some(id), path, ended));
                            }
                        }
                    }
                }
            }
            HookKind::AgentEnded => {
                if let (Some(id), Some(path)) = (&event.agent_id, &event.agent_log) {
                    logs.push((id.clone(), Some(id.clone()), path.clone(), true));
                }
            }
        }
        for (key, agent, path, last) in logs {
            let offset = cursor.offsets.get(&key).copied().unwrap_or(0);
            let remembered = cursor.open.get(&key).cloned().unwrap_or_default();
            let Some(f) = self.fold_log(
                &path,
                offset,
                &event.session,
                agent.as_deref(),
                last,
                &remembered,
            ) else {
                batch.skipped += u64::from(event.kind == HookKind::AgentEnded);
                continue;
            };
            batch.records.extend(f.records);
            batch.skipped += f.skipped;
            cursor.offsets.insert(key.clone(), f.next_offset);
            if f.open.is_empty() {
                cursor.open.remove(&key);
            } else {
                cursor.open.insert(key, f.open);
            }
        }
        if event.kind == HookKind::AgentEnded {
            if let (Some(id), Some(path)) = (&event.agent_id, &event.agent_log) {
                if let (Some(start), Some(end)) = (Self::first_ms(path), Self::last_ms(path)) {
                    let mut c = common(
                        id_for(&["agent", &event.session, id]),
                        &event.session,
                        Some(id),
                        start,
                    );
                    c.end_ms = Some(end.max(start));
                    batch.records.push(Record {
                        common: c,
                        body: Body::Agent(AgentRun {
                            agent_type: event.agent_type.clone(),
                        }),
                    });
                }
            }
        }
        batch
    }

    fn command_kind(&self, command: &str) -> CommandKind {
        classify(command, self.jkb)
    }
}
