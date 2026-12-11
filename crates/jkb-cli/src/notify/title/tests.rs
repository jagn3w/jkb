//! Reading Claude's title from a transcript in the measured format.

use std::io::Write as _;

use super::{from_transcript, in_text, WINDOW};

const FIXTURE: &str = include_str!("../fixtures/transcript.jsonl");
const SESSION: &str = "5f0c2a1e-7b7d-4c4e-9a63-2d1f0e8b9c11";

/// The newest generated title of this session wins; another session's record, a compaction summary
/// and a message that merely quotes a title record are not titles.
#[test]
fn the_newest_generated_title_of_the_session_is_read() {
    assert_eq!(
        in_text(FIXTURE, SESSION).as_deref(),
        Some("Session naming ladder")
    );
    assert_eq!(in_text(FIXTURE, "someone-else"), None);
}

/// The operator's `/rename` beats any generated title, wherever it falls.
#[test]
fn a_custom_title_wins_over_a_generated_one() {
    let renamed = format!(
        "{{\"type\":\"custom-title\",\"customTitle\":\"My name\",\"sessionId\":\"{SESSION}\"}}\n{FIXTURE}"
    );
    assert_eq!(in_text(&renamed, SESSION).as_deref(), Some("My name"));
    let blank = format!(
        "{FIXTURE}{{\"type\":\"custom-title\",\"customTitle\":\"  \",\"sessionId\":\"{SESSION}\"}}\n"
    );
    assert_eq!(
        in_text(&blank, SESSION).as_deref(),
        Some("Session naming ladder"),
        "a blank custom title is none"
    );
}

/// A long transcript is read at its two ends only, as Claude's own listing reads it: a title in the
/// tail is found, one buried in the middle is not, and a missing file is no title.
#[test]
fn a_long_transcript_is_read_at_both_ends() {
    let dir = tempfile::tempdir().unwrap();
    let filler = format!(
        "{{\"type\":\"user\",\"sessionId\":\"{SESSION}\",\"message\":{{\"content\":\"{}\"}}}}\n",
        "x".repeat(1000)
    );
    let record = |t: &str| {
        format!("{{\"type\":\"ai-title\",\"aiTitle\":\"{t}\",\"sessionId\":\"{SESSION}\"}}\n")
    };
    let pad = usize::try_from(WINDOW).unwrap() / filler.len() + 2;
    let write = |name: &str, parts: &[String]| {
        let path = dir.path().join(name);
        let mut f = std::fs::File::create(&path).unwrap();
        for p in parts {
            f.write_all(p.as_bytes()).unwrap();
        }
        path
    };
    let middle = write(
        "middle.jsonl",
        &[filler.repeat(pad), record("Buried"), filler.repeat(pad)],
    );
    assert_eq!(from_transcript(&middle, SESSION), None);
    let ends = write(
        "ends.jsonl",
        &[
            record("Early"),
            filler.repeat(3 * pad),
            record("Re-appended at the end"),
        ],
    );
    assert_eq!(
        from_transcript(&ends, SESSION).as_deref(),
        Some("Re-appended at the end")
    );
    let head_only = write("head.jsonl", &[record("Early"), filler.repeat(3 * pad)]);
    assert_eq!(
        from_transcript(&head_only, SESSION).as_deref(),
        Some("Early")
    );
    assert_eq!(
        from_transcript(&dir.path().join("absent.jsonl"), SESSION),
        None
    );
}
