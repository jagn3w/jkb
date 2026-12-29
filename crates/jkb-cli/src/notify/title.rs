//! Claude Code's own title for a session, read from its transcript — the name ladder's fourth rung
//! (the Sessions design, "A session is named by what you called it, its work, or what Claude calls
//! it").
//!
//! **Measured, not read** (on the installed `claude` 2.1.332, 2026-12-10, from the writer and the
//! session listing in its own code, since the sandbox the hook was built in cannot read
//! `~/.claude/projects`): Claude appends a title to the session's transcript JSONL as one record per
//! line,
//!
//! ```text
//! {"type":"custom-title","customTitle":"<the operator's /rename>","sessionId":"<id>"}
//! {"type":"ai-title","aiTitle":"<the title Claude generated>","sessionId":"<id>"}
//! ```
//!
//! and re-appends both at a resume, a compaction and an exit. Several of each may exist: the last
//! one wins. `claude --resume` lists `customTitle ?? aiTitle ?? summary ?? firstPrompt`, reading
//! only the first and last 64 KiB of the file — so a title is always in one of those two windows
//! once Claude has re-appended it, and this reads exactly them. The hook payloads of
//! `UserPromptSubmit` and `SessionStart` also carry `session_title`, which is the custom title alone
//! (`/rename`), never the generated one; the caller prefers it. A `summary` record is a compaction's
//! digest, not a title, and is not read.

use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::Path;

/// How much of each end of a transcript is read: the window Claude's own session listing reads.
pub const WINDOW: u64 = 64 * 1024;

/// The title a transcript gives its session, as Claude's listing would show it: the newest
/// `custom-title`, else the newest `ai-title`. `None` when the file cannot be read or holds neither.
/// A record naming another session is skipped.
#[must_use]
pub fn from_transcript(path: &Path, session: &str) -> Option<String> {
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    let mut text = Vec::new();
    if len <= 2 * WINDOW {
        f.read_to_end(&mut text).ok()?;
    } else {
        let mut head = vec![0; usize::try_from(WINDOW).ok()?];
        f.read_exact(&mut head).ok()?;
        f.seek(SeekFrom::Start(len - WINDOW)).ok()?;
        let mut tail = Vec::new();
        f.read_to_end(&mut tail).ok()?;
        // A newline between the windows, so the head's cut last line and the tail's cut first line
        // never join into one that parses.
        text = head;
        text.push(b'\n');
        text.extend_from_slice(&tail);
    }
    in_text(&String::from_utf8_lossy(&text), session)
}

/// [`from_transcript`] over the text already read: the records in file order.
#[must_use]
pub fn in_text(text: &str, session: &str) -> Option<String> {
    let mut custom = None;
    let mut generated = None;
    for line in text.lines() {
        // Claude writes compact JSON, so a record of either kind carries this text; a message that
        // merely quotes it has its quotes escaped, and the parse below holds it to the record's type.
        if !line.contains("-title\"") {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let field = |k: &str| v.get(k).and_then(serde_json::Value::as_str);
        if field("sessionId").is_some_and(|s| s != session) {
            continue;
        }
        match field("type") {
            Some("custom-title") => {
                if let Some(t) = field("customTitle").filter(|t| !t.trim().is_empty()) {
                    custom = Some(t.to_owned());
                }
            }
            Some("ai-title") => {
                if let Some(t) = field("aiTitle").filter(|t| !t.trim().is_empty()) {
                    generated = Some(t.to_owned());
                }
            }
            _ => {}
        }
    }
    custom.or(generated)
}

#[cfg(test)]
mod tests;
