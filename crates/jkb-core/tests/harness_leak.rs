//! The harness leak check: no Claude Code reference outside the Claude Code adapter
//! (`crates/jkb-cli/src/harness/claude_code/`), held as a ratchet.
//!
//! It walks `crates/*/src/**/*.rs` and counts, per file, the lines that name Claude Code: the word
//! itself in any case (which covers its variables, its `.claude/` paths and its `/tmp/claude-`
//! scratch root), its hook event names, and its payload and reply fields. The adapter is skipped,
//! and so are the migrations, which are history (they are `.sql`, never walked).
//!
//! **A ratchet.** `harness_leak_baseline.txt`, beside this file, lists `path count`. The test fails
//! when a file's count rises above its line or a file that is not listed matches: a new reference
//! goes in the adapter. A count that falls is fine; lower the baseline with the command the test
//! prints, which refuses to write one that would raise anything.
//!
//! **Exceptions carry a reason.** A line holding `harness-leak: <reason>` (in a `//` comment) is not
//! counted, and a marker with no reason fails the test.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

/// The adapter: everything under it may name Claude Code.
const ADAPTER: &str = "crates/jkb-cli/src/harness/claude_code/";

/// The variable that makes the test write a lowered baseline.
const BLESS_VAR: &str = "JKB_HARNESS_LEAK_BLESS";

/// The exception marker.
const MARKER: &str = "harness-leak:";

/// What names Claude Code, matched case-sensitively and as whole identifiers (so the neutral
/// `SessionStarted` is not its `SessionStart`); the word itself is matched in any case, anywhere.
const NAMES: &[&str] = &[
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "SessionStart",
    "SessionEnd",
    "SubagentStart",
    "SubagentStop",
    "UserPromptSubmit",
    "PermissionDenied",
    "hook_event_name",
    "transcript_path",
    "hookSpecificOutput",
];

/// Whether `line` names Claude Code.
fn leaks(line: &str) -> bool {
    line.to_ascii_lowercase().contains("claude") || NAMES.iter().any(|n| has_word(line, n))
}

/// Whether `word` occurs in `line` with no identifier character on either side.
fn has_word(line: &str, word: &str) -> bool {
    let ident = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    line.match_indices(word).any(|(at, _)| {
        !ident(line[..at].chars().next_back()) && !ident(line[at + word.len()..].chars().next())
    })
}

/// Every file's count of leaking lines under `crates` (a checkout's `crates/`), keyed by its path
/// from the checkout; or the exception markers that give no reason.
fn scan(crates: &Path) -> Result<BTreeMap<String, usize>, Vec<String>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(crates).into_iter().flatten().flatten() {
        walk(&entry.path().join("src"), &mut files);
    }
    let mut counts = BTreeMap::new();
    let mut bad = Vec::new();
    for path in files {
        let rel = format!(
            "crates/{}",
            path.strip_prefix(crates)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/")
        );
        if rel.starts_with(ADAPTER) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let mut n = 0;
        for (i, line) in text.lines().enumerate() {
            if let Some(at) = line.find(MARKER) {
                if line[at + MARKER.len()..].trim().is_empty() {
                    bad.push(format!(
                        "{rel}:{}: a `{MARKER}` marker gives no reason",
                        i + 1
                    ));
                }
                continue;
            }
            if leaks(line) {
                n += 1;
            }
        }
        if n > 0 {
            counts.insert(rel, n);
        }
    }
    if bad.is_empty() {
        Ok(counts)
    } else {
        Err(bad)
    }
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The baseline's counts.
fn read_baseline(text: &str) -> BTreeMap<String, usize> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| {
            let (path, n) = l.rsplit_once(' ')?;
            Some((path.to_owned(), n.parse().ok()?))
        })
        .collect()
}

/// The baseline's text for `counts`.
fn write_baseline(counts: &BTreeMap<String, usize>) -> String {
    let mut out = String::from(
        "# Claude Code references outside the adapter, per file (crates/jkb-core/tests/harness_leak.rs).\n\
         # Only ever lowered: a new reference goes in crates/jkb-cli/src/harness/claude_code/.\n",
    );
    for (path, n) in counts {
        let _ = writeln!(out, "{path} {n}");
    }
    out
}

/// What `current` does that `baseline` does not allow: a count that rose, or a file not listed.
fn raised(baseline: &BTreeMap<String, usize>, current: &BTreeMap<String, usize>) -> Vec<String> {
    current
        .iter()
        .filter_map(|(path, &n)| match baseline.get(path) {
            None => Some(format!(
                "{path}: {n} line(s) name Claude Code, and the file is not in the baseline"
            )),
            Some(&was) if n > was => Some(format!(
                "{path}: {n} line(s) name Claude Code, up from {was}"
            )),
            Some(_) => None,
        })
        .collect()
}

/// The baseline to write for `current`: refused when it would raise anything over `baseline`.
fn bless(
    baseline: &BTreeMap<String, usize>,
    current: &BTreeMap<String, usize>,
) -> Result<String, Vec<String>> {
    let up = raised(baseline, current);
    if up.is_empty() {
        Ok(write_baseline(current))
    } else {
        Err(up)
    }
}

/// This crate's directory, read at run time from the `CARGO_MANIFEST_DIR` that `cargo test` sets.
fn manifest_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"))
}

/// The `crates/` directory, whose every crate's source this test walks.
fn crates_scan() -> PathBuf {
    manifest_dir().join("..")
}

#[test]
fn no_new_claude_code_reference_outside_the_adapter() {
    let baseline_path = manifest_dir().join("tests/harness_leak_baseline.txt"); // beside this file
    let baseline = read_baseline(&std::fs::read_to_string(&baseline_path).unwrap_or_default());
    let current = match scan(&crates_scan()) {
        Ok(c) => c,
        Err(bad) => panic!("{}", bad.join("\n")),
    };
    if std::env::var_os(BLESS_VAR).is_some() {
        match bless(&baseline, &current) {
            Ok(text) => std::fs::write(&baseline_path, text).unwrap(),
            Err(up) => panic!(
                "refusing to write a baseline that raises the count:\n{}",
                up.join("\n")
            ),
        }
        return;
    }
    let up = raised(&baseline, &current);
    assert!(
        up.is_empty(),
        "Claude Code is named outside its adapter ({ADAPTER}); move the reference there, or mark \
         a line `// {MARKER} <reason>`:\n{}",
        up.join("\n")
    );
    let lowered = baseline
        .iter()
        .any(|(path, &was)| current.get(path).copied().unwrap_or(0) < was);
    if lowered {
        eprintln!(
            "the harness leak count fell; lower its baseline with: \
             {BLESS_VAR}=1 ./scripts/test.sh -p jkb-core --test harness_leak"
        );
    }
}

/// The scanner finds a reference outside the adapter and not inside it, honours a marker with a
/// reason, and refuses one without.
#[test]
fn the_scanner_counts_outside_the_adapter_only() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let file = |rel: &str, text: &str| {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    };
    file(
        "crates/x/src/a.rs",
        "let v = \"CLAUDE_CODE_X\";\nfn ok() {}\n",
    );
    file(
        "crates/jkb-cli/src/harness/claude_code/a.rs",
        "let v = \"CLAUDE_CODE_X\";\n",
    );
    file(
        "crates/x/src/b.rs",
        "\"PreToolUse\" // harness-leak: the legacy spelling parses forever\n\"SubagentStop\"\n\
         HarnessEvent::SessionStarted\nPostToolUseFailure\n",
    );
    let counts = scan(&root.join("crates")).unwrap();
    assert_eq!(counts.get("crates/x/src/a.rs"), Some(&1));
    // `SubagentStop` and `PostToolUseFailure` count; the marked line and the neutral
    // `SessionStarted` do not.
    assert_eq!(counts.get("crates/x/src/b.rs"), Some(&2));
    assert!(
        !counts.keys().any(|k| k.contains("claude_code")),
        "{counts:?}"
    );

    file("crates/x/src/c.rs", "\"x\" // harness-leak:   \n");
    let bad = scan(&root.join("crates")).unwrap_err();
    assert!(bad[0].contains("crates/x/src/c.rs:1"), "{bad:?}");
}

/// The ratchet: a raised count or a new file fails, and blessing refuses to write either; a lower
/// count passes and blesses to the lower number.
#[test]
fn the_ratchet_only_ever_lowers() {
    let base: BTreeMap<String, usize> = [("a.rs".to_owned(), 3)].into();
    let up: BTreeMap<String, usize> = [("a.rs".to_owned(), 4)].into();
    let new: BTreeMap<String, usize> = [("a.rs".to_owned(), 3), ("b.rs".to_owned(), 1)].into();
    let down: BTreeMap<String, usize> = [("a.rs".to_owned(), 2)].into();
    assert_eq!(raised(&base, &up).len(), 1);
    assert_eq!(raised(&base, &new).len(), 1);
    assert!(raised(&base, &down).is_empty());
    assert!(bless(&base, &up).is_err());
    assert!(bless(&base, &new).is_err());
    let text = bless(&base, &down).unwrap();
    assert_eq!(read_baseline(&text), down);
}
