//! The Claude Code feed over fixture logs written to the line shapes of Claude Code 2.1.332 (the
//! `version` every fixture line carries).

use std::path::{Path, PathBuf};

use jkb_core::trace::spool;
use jkb_types::trace::{ActivityFeed, Body, FeedCursor, HookEvent, HookKind, Record};

use super::feed::{classify, ClaudeCodeFeed};

const SESSION: &str = "5f0c2a1e-7b7d-4c4e-9a63-2d1f0e8b9c11";
const AGENT: &str = "a1b2c3d4e5f6a7b8";

fn fixtures() -> PathBuf {
    crate::manifest_dir().join("src/harness/claude_code/fixtures")
}

fn feed() -> ClaudeCodeFeed {
    ClaudeCodeFeed::new(crate::jkb_subcommands)
}

/// The fixtures copied into a directory of the test's own, so a test can cut and shrink them.
fn copy() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join(format!("{SESSION}.jsonl"));
    std::fs::copy(fixtures().join(format!("{SESSION}.jsonl")), &main).unwrap();
    let subs = dir.path().join(SESSION).join("subagents");
    std::fs::create_dir_all(&subs).unwrap();
    std::fs::copy(
        fixtures()
            .join(SESSION)
            .join("subagents")
            .join(format!("agent-{AGENT}.jsonl")),
        subs.join(format!("agent-{AGENT}.jsonl")),
    )
    .unwrap();
    (dir, main)
}

fn stop(main: &Path) -> HookEvent {
    feed()
        .hook_event(
            &serde_json::json!({
                "hook_event_name": "Stop",
                "session_id": SESSION,
                "transcript_path": main,
            })
            .to_string(),
        )
        .unwrap()
}

fn subagent_stop(main: &Path) -> HookEvent {
    feed()
        .hook_event(
            &serde_json::json!({
                "hook_event_name": "SubagentStop",
                "session_id": SESSION,
                "transcript_path": main,
                "agent_id": AGENT,
                "agent_type": "jkb-implementer",
            })
            .to_string(),
        )
        .unwrap()
}

fn kinds(records: &[Record]) -> Vec<String> {
    let mut v: Vec<String> = records
        .iter()
        .map(|r| {
            let who = r.common.agent_id.as_deref().unwrap_or("main");
            match &r.body {
                Body::Turn(t) => format!(
                    "{who} turn {} {}..{}",
                    t.request_id,
                    r.common.start_ms % 1_000_000,
                    r.end_or_start() % 1_000_000
                ),
                Body::Tool(t) => format!(
                    "{who} tool {} {} {} err={} child={}",
                    t.tool,
                    t.command_kind.as_deref().unwrap_or("-"),
                    r.end_or_start() - r.common.start_ms,
                    t.error,
                    t.child_agent.as_deref().unwrap_or("-")
                ),
                Body::Prompt(_) => format!("{who} prompt"),
                Body::Agent(a) => format!(
                    "{who} agent {} {}ms",
                    a.agent_type.as_deref().unwrap_or("-"),
                    r.end_or_start() - r.common.start_ms
                ),
                other => format!("{who} {}", other.kind()),
            }
        })
        .collect();
    v.sort();
    v
}

#[test]
fn a_main_agents_stop_folds_its_turns_tools_and_prompt_and_its_subagents_so_far() {
    let (_d, main) = copy();
    let mut cursor = FeedCursor::default();
    let batch = feed().fold(&stop(&main), &mut cursor);
    assert_eq!(batch.skipped, 0);
    assert_eq!(
        kinds(&batch.records),
        [
            "a1b2c3d4e5f6a7b8 tool Bash jkb:task.show 2000 err=true child=-",
            "a1b2c3d4e5f6a7b8 turn req_s1 706000..710000",
            "a1b2c3d4e5f6a7b8 turn req_s2 712000..720000",
            "main prompt",
            "main tool Agent - 1000 err=false child=a1b2c3d4e5f6a7b8",
            "main tool Bash script:test 296000 err=false child=-",
            "main turn req_1 400000..404000",
            "main turn req_2 700000..705000",
            "main turn req_3 706000..710000",
        ]
    );
    let turn = batch
        .records
        .iter()
        .find_map(|r| match &r.body {
            Body::Turn(t) if t.request_id == "req_1" => Some(t.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        (turn.input, turn.cache_read, turn.cache_write, turn.out),
        (12, 9000, 300, 87),
        "the request's last line has its complete usage"
    );
    assert_eq!(turn.model.as_deref(), Some("claude-opus-4-5"));
    assert_eq!(cursor.offsets.len(), 2, "the main log and the subagent's");
}

#[test]
fn a_subagent_stop_folds_its_log_and_its_run() {
    let (_d, main) = copy();
    let ev = subagent_stop(&main);
    assert_eq!(ev.kind, HookKind::AgentEnded);
    let batch = feed().fold(&ev, &mut FeedCursor::default());
    let k = kinds(&batch.records);
    assert!(
        k.contains(&"a1b2c3d4e5f6a7b8 agent jkb-implementer 14000ms".to_owned()),
        "{k:?}"
    );
    assert!(batch
        .records
        .iter()
        .all(|r| r.common.agent_id.as_deref() == Some(AGENT)));
}

#[test]
fn folding_in_two_halves_cut_mid_line_is_one_fold() {
    let (_d, main) = copy();
    let whole = std::fs::read(&main).unwrap();
    let one = feed()
        .fold(&stop(&main), &mut FeedCursor::default())
        .records;

    // The first half ends mid-line, inside the tool call's result line.
    let cut = whole
        .windows(b"SECRET-OUTPUT".len())
        .position(|w| w == b"SECRET-OUTPUT")
        .unwrap();
    std::fs::write(&main, &whole[..cut]).unwrap();
    let mut cursor = FeedCursor::default();
    let mut both = feed().fold(&stop(&main), &mut cursor).records;
    std::fs::write(&main, &whole).unwrap();
    both.extend(feed().fold(&stop(&main), &mut cursor).records);
    assert_eq!(spool::dedup(both), spool::dedup(one));
}

#[test]
fn a_shrunk_log_restarts_and_its_records_de_duplicate() {
    let (_d, main) = copy();
    let mut cursor = FeedCursor::default();
    let first = feed().fold(&stop(&main), &mut cursor).records;
    let whole = std::fs::read(&main).unwrap();
    // Rewritten shorter (a compaction, a new file at the same path): read from 0 again.
    let first_line_end = whole.iter().position(|b| *b == b'\n').unwrap() + 1;
    std::fs::write(&main, &whole[..first_line_end]).unwrap();
    let _ = feed().fold(&stop(&main), &mut cursor);
    assert_eq!(cursor.offsets["main"], first_line_end as u64);
    std::fs::write(&main, &whole).unwrap();
    let again = feed().fold(&stop(&main), &mut cursor).records;
    let mut all = first.clone();
    all.extend(again);
    assert_eq!(spool::dedup(all), spool::dedup(first));
}

#[test]
fn no_record_carries_a_command_an_output_a_prompt_or_a_path() {
    let (_d, main) = copy();
    let mut records = feed()
        .fold(&stop(&main), &mut FeedCursor::default())
        .records;
    records.extend(
        feed()
            .fold(&subagent_stop(&main), &mut FeedCursor::default())
            .records,
    );
    let text: String = records
        .iter()
        .map(|r| spool::encode(r).unwrap() + "\n")
        .collect();
    for secret in [
        "SECRET-CMD",
        "SECRET-OUTPUT",
        "SECRET-PROMPT-1",
        "SECRET-PROMPT-2",
        "SECRET-PATH",
        "SECRET-ARG",
        "/home/",
    ] {
        assert!(!text.contains(secret), "{secret} leaked:\n{text}");
    }
}

#[test]
fn a_missing_log_folds_to_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join(format!("{SESSION}.jsonl"));
    let batch = feed().fold(&stop(&main), &mut FeedCursor::default());
    assert!(batch.records.is_empty());
}

#[test]
fn hook_events_other_than_the_three_are_not_folded() {
    for name in [
        "PreToolUse",
        "PostToolUse",
        "SessionStart",
        "UserPromptSubmit",
    ] {
        let p = serde_json::json!({"hook_event_name": name, "session_id": SESSION}).to_string();
        assert!(feed().hook_event(&p).is_none(), "{name}");
    }
    assert!(feed().hook_event("garbage").is_none());
    let bad = serde_json::json!({"hook_event_name": "Stop", "session_id": "../x"}).to_string();
    assert!(feed().hook_event(&bad).is_none(), "an unsafe session id");
}

#[test]
fn command_kinds() {
    let k = |c: &str| classify(c, crate::jkb_subcommands).0;
    for (command, kind) in [
        ("./scripts/test.sh -p jkb-core", "script:test"),
        (
            "cd /x/y && ./scripts/check.sh --fast --base main",
            "script:check",
        ),
        ("cd \"/a b\" && scripts/build.sh", "script:build"),
        ("/home/u/repos/jkb/scripts/clippy.sh", "script:clippy"),
        ("JKB_TRACE=0 ./scripts/fix.sh", "script:fix"),
        ("./other/thing.sh", "other"),
        ("jkb task show task:x --json", "jkb:task.show"),
        ("jkb --json search secret words", "jkb:search"),
        ("jkb trace status", "jkb:trace.status"),
        ("jkb not-a-command x", "jkb"),
        ("git -C /p status", "vcs:status"),
        ("git log --oneline", "vcs:log"),
        ("git", "vcs"),
        ("pnpm -C ui test", "pnpm"),
        ("ls -la; rm -rf /", "other"),
        ("echo 'jkb task show' | sh", "other"),
        ("", "other"),
    ] {
        assert_eq!(k(command), kind, "{command}");
    }
}

/// One log line of the shapes above, at second `s` of the fixture's hour.
fn line(kind: &str, s: u32, body: &str) -> String {
    let ts = format!("2026-12-19T11:{:02}:{:02}.000Z", s / 60 % 60, s % 60);
    match kind {
        "call" => format!(
            r#"{{"type":"assistant","requestId":"req_c{s}","timestamp":"{ts}","message":{{"model":"m","content":[{{"type":"tool_use","id":"{body}","name":"Bash","input":{{"command":"./scripts/test.sh"}}}}],"usage":{{"input_tokens":1,"output_tokens":1}}}}}}"#
        ),
        "prompt" => format!(
            r#"{{"type":"user","timestamp":"{ts}","message":{{"role":"user","content":"p"}}}}"#
        ),
        "turn" => format!(
            r#"{{"type":"assistant","requestId":"req_{s}","timestamp":"{ts}","message":{{"model":"m","content":[{{"type":"text","text":"x"}}],"usage":{{"input_tokens":1,"output_tokens":2}}}}}}"#
        ),
        "result" => format!(
            r#"{{"type":"user","timestamp":"{ts}","message":{{"role":"user","content":[{{"type":"tool_result","tool_use_id":"{body}","content":"ok"}}]}}}}"#
        ),
        _ => format!(r#"{{"type":"summary","pad":"{body}"}}"#),
    }
}

fn append_lines(path: &Path, lines: &[String]) {
    use std::io::Write as _;
    let mut f = std::fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(path)
        .unwrap();
    for l in lines {
        writeln!(f, "{l}").unwrap();
    }
}

/// A call that never ends (an agent killed mid-call) is remembered by its line, not by holding the
/// cursor at it: each later fold reads only what is new, so nothing is written twice, and a result
/// that does arrive later still closes the call.
#[test]
fn an_orphan_call_does_not_hold_the_cursor_back_or_write_anything_twice() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join(format!("{SESSION}.jsonl"));
    let mut lines = vec![
        line("call", 0, "toolu_orphan"),
        line("call", 1, "toolu_late"),
    ];
    for i in 0..50 {
        lines.push(line("prompt", 2 + 2 * i, ""));
        lines.push(line("turn", 3 + 2 * i, ""));
    }
    append_lines(&main, &lines);
    let mut cursor = FeedCursor::default();
    let mut all = Vec::new();
    for round in 0..3 {
        let batch = feed().fold(&stop(&main), &mut cursor);
        all.extend(batch.records);
        assert_eq!(
            cursor.offsets["main"],
            std::fs::metadata(&main).unwrap().len(),
            "round {round}: the cursor is at the end of the log"
        );
        append_lines(
            &main,
            &[
                line("prompt", 200 + round, ""),
                line("turn", 210 + round, ""),
            ],
        );
    }
    append_lines(&main, &[line("result", 300, "toolu_late")]);
    all.extend(feed().fold(&stop(&main), &mut cursor).records);

    let ids: Vec<&str> = all.iter().map(|r| r.common.id.as_str()).collect();
    let mut unique = ids.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(ids.len(), unique.len(), "a record was written twice");
    // 53 prompts and 53 turns plus the two calls' own turns, and the late call, closed by its result.
    assert_eq!(all.len(), 53 + 53 + 2 + 1, "{}", all.len());
    let late = all
        .iter()
        .find(|r| matches!(&r.body, Body::Tool(t) if t.tool_use_id == "toolu_late"))
        .expect("the late call closed");
    assert_eq!(late.end_or_start() - late.common.start_ms, 299_000);
    assert!(
        !all.iter()
            .any(|r| matches!(&r.body, Body::Tool(t) if t.tool_use_id == "toolu_orphan")),
        "the orphan is written when it ends, not before"
    );
    assert_eq!(
        cursor.open["main"].len(),
        1,
        "only the orphan is still open"
    );

    // The session's end closes it, unfinished, once.
    let end = feed()
        .hook_event(
            &serde_json::json!({"hook_event_name": "SessionEnd", "session_id": SESSION,
                                "transcript_path": main})
            .to_string(),
        )
        .unwrap();
    let closed = feed().fold(&end, &mut cursor).records;
    assert_eq!(closed.len(), 1);
    assert!(matches!(&closed[0].body, Body::Tool(t) if t.tool_use_id == "toolu_orphan" && t.error));
    assert!(!cursor.open.contains_key("main"));
}

/// More than one read's worth (32 MiB) after an orphan call: the feed keeps reading to the end.
#[test]
fn an_orphan_call_does_not_stop_the_feed_past_one_reads_worth() {
    let dir = tempfile::tempdir().unwrap();
    let main = dir.path().join(format!("{SESSION}.jsonl"));
    let pad = "a".repeat(1024 * 1024);
    let mut lines = vec![line("call", 0, "toolu_orphan")];
    lines.extend((0..33).map(|_| line("pad", 0, &pad)));
    lines.push(line("prompt", 5, ""));
    append_lines(&main, &lines);
    let mut cursor = FeedCursor::default();
    let mut prompts = 0;
    for _ in 0..3 {
        prompts += feed()
            .fold(&stop(&main), &mut cursor)
            .records
            .iter()
            .filter(|r| matches!(r.body, Body::Prompt(_)))
            .count();
    }
    assert_eq!(prompts, 1, "the prompt past 32 MiB is folded, once");
}
