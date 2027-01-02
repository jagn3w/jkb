//! No test picks a port by binding a listener and dropping it.
//!
//! A listener bound on port 0 whose address is read in the same statement is dropped at the
//! statement's end, and the port is free from then on: another test's `bind(0)`, or the local
//! port of any outgoing connect, can take it before the test uses the number. A `jkb serve` started
//! on it then fails `AddrInUse`, and a "closed port" probe can be answered by someone else's
//! listener. `jkb_daemon::testing::HeldPort` holds the port for the test's whole run instead.
//!
//! It walks every crate's `src` and `tests` and fails on a [`BIND`] call in either of two shapes:
//!
//! - its statement — the text up to the next semicolon — reads [`LOCAL_ADDR`], so the listener is
//!   dropped as soon as the statement ends;
//! - it is held in a `let NAME = ..` whose very next statement is the block's tail expression or a
//!   `return`, and that statement uses `NAME` only through [`LOCAL_ADDR`]: the listener drops at
//!   the block's end and only its address gets out, as in a `free_port()` helper.
//!
//! A listener kept in a binding and handed on, or still in use after the statement that follows its
//! `let`, is not matched. Nor is one whose address is read into a local and returned a statement
//! later: catching that takes a real lexer.

use std::path::{Path, PathBuf};

/// The call that binds a listener. Split so this file does not match itself.
const BIND: &str = concat!("TcpListener", "::bind(");

/// The call that reads the port of a listener being dropped: in the same statement as [`BIND`],
/// or as the only use of the listener's `let` name in the statement that ends its block.
const LOCAL_ADDR: &str = concat!(".local", "_addr()");

/// The 1-based lines of `text` where a listener is bound and dropped in one statement, or bound
/// into a local whose block then returns only its address.
fn dropped_binds(text: &str) -> Vec<usize> {
    text.match_indices(BIND)
        .filter(|(at, _)| {
            let rest = &text[*at..];
            let statement = rest.find(';').map_or(rest, |end| &rest[..end]);
            statement.contains(LOCAL_ADDR) || returns_only_its_address(text, *at)
        })
        .map(|(at, _)| text[..at].matches('\n').count() + 1)
        .collect()
}

/// Whether the [`BIND`] at byte `at` of `text` is held in a `let NAME` whose next statement is
/// the block's tail or a `return`, and mentions `NAME` only as `NAME.local_addr()`.
fn returns_only_its_address(text: &str, at: usize) -> bool {
    let opens = text[..at].rfind([';', '{', '}']).map_or(0, |i| i + 1);
    let Some(name) = let_name(&text[opens..at]) else {
        return false;
    };
    let (binding, closed) = next_statement(&text[at..]);
    if closed || at + binding.len() >= text.len() {
        return false;
    }
    let (next, tail) = next_statement(&text[at + binding.len() + 1..]);
    let returned = next
        .trim_start()
        .strip_prefix("return")
        .is_some_and(|after| !after.starts_with(is_ident));
    let uses = mentions(next, name);
    (tail || returned) && uses > 0 && uses == address_reads(next, name)
}

/// The `NAME` of a `let [mut] NAME [: T] =` that opens `prefix`, when only a path
/// (`std::net::`) stands between the `=` and the bind that follows `prefix`.
fn let_name(prefix: &str) -> Option<&str> {
    let rest = prefix.trim_start().strip_prefix("let")?;
    if !rest.starts_with(char::is_whitespace) {
        return None;
    }
    let rest = rest.trim_start();
    let rest = rest
        .strip_prefix("mut")
        .filter(|r| r.starts_with(char::is_whitespace))
        .map_or(rest, str::trim_start);
    let end = rest.find(|c: char| !is_ident(c)).unwrap_or(rest.len());
    let (name, rest) = rest.split_at(end);
    if name.is_empty() {
        return None;
    }
    let rest = rest.trim_start();
    if !rest.starts_with(['=', ':']) {
        return None;
    }
    let (_, value) = rest.split_once('=')?;
    value
        .chars()
        .all(|c| is_ident(c) || c == ':' || c.is_whitespace())
        .then_some(name)
}

/// The statement that opens `after`: its text up to the first `;` or closing bracket at bracket
/// depth 0, and whether a closing bracket ended it (the statement is its block's tail).
fn next_statement(after: &str) -> (&str, bool) {
    let mut depth = 0usize;
    for (i, c) in after.char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' if depth == 0 => return (&after[..i], true),
            ')' | ']' | '}' => depth -= 1,
            ';' if depth == 0 => return (&after[..i], false),
            _ => {}
        }
    }
    (after, false)
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The byte offsets in `seg` where `name` stands as a whole word.
fn word_at<'a>(seg: &'a str, name: &'a str) -> impl Iterator<Item = usize> + 'a {
    seg.match_indices(name).map(|(i, _)| i).filter(move |&i| {
        !seg[..i].ends_with(is_ident) && !seg[i + name.len()..].starts_with(is_ident)
    })
}

/// How many times `name` stands as a whole word in `seg`.
fn mentions(seg: &str, name: &str) -> usize {
    word_at(seg, name).count()
}

/// How many of `name`'s whole-word mentions in `seg` read [`LOCAL_ADDR`] on it.
fn address_reads(seg: &str, name: &str) -> usize {
    word_at(seg, name)
        .filter(|&i| seg[i + name.len()..].trim_start().starts_with(LOCAL_ADDR))
        .count()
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

fn manifest_dir() -> PathBuf {
    PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"))
}

/// The `crates/` directory, whose every crate's source this test walks.
fn crates_scan() -> PathBuf {
    manifest_dir().join("..")
}

#[test]
fn no_test_binds_a_port_and_drops_it() {
    let crates = crates_scan();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&crates)
        .expect("the checkout's crates")
        .flatten()
    {
        walk(&entry.path().join("src"), &mut files);
        walk(&entry.path().join("tests"), &mut files);
    }
    assert!(
        files.len() > 100,
        "the walk found the sources: {}",
        files.len()
    );
    files.sort();
    let mut found = Vec::new();
    for path in files {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let rel = format!(
            "crates/{}",
            path.strip_prefix(&crates)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/")
        );
        for line in dropped_binds(&text) {
            found.push(format!("{rel}:{line}"));
        }
    }
    assert!(
        found.is_empty(),
        "a listener bound and dropped at once, or returned as only its address, leaves its port \
         free for anyone to take before the test uses it; hold it with \
         `jkb_daemon::testing::HeldPort` instead:\n{}",
        found.join("\n")
    );
}

#[test]
fn a_dropped_bind_is_matched_and_a_kept_one_is_not() {
    let dropped = format!(
        "fn a() {{\n    let port = std::net::{BIND}\"127.0.0.1:0\")\n        .unwrap()\n        {LOCAL_ADDR}\n        .unwrap();\n}}\n"
    );
    assert_eq!(dropped_binds(&dropped), vec![2]);
    let kept = format!(
        "fn b() {{\n    let listener = {BIND}\"127.0.0.1:0\").unwrap();\n    let addr = listener{LOCAL_ADDR}.unwrap();\n}}\n"
    );
    assert_eq!(dropped_binds(&kept), Vec::<usize>::new());

    // A helper that holds the listener in a local and returns only its address drops it at its
    // end: as a tail expression, as a `return`, and as a block expression.
    let helper = format!(
        "fn free_port() -> u16 {{ let l = std::net::{BIND}\"127.0.0.1:0\").unwrap(); l{LOCAL_ADDR}.unwrap().port() }}\n"
    );
    assert_eq!(dropped_binds(&helper), vec![1]);
    let returned = format!(
        "fn free_port() -> u16 {{\n    let mut l: std::net::TcpListener = {BIND}\"127.0.0.1:0\")\n        .unwrap();\n    return l\n        {LOCAL_ADDR}\n        .unwrap()\n        .port();\n}}\n"
    );
    assert_eq!(dropped_binds(&returned), vec![2]);
    let block = format!(
        "fn c() {{\n    let port = {{ let l = {BIND}\"127.0.0.1:0\").unwrap(); l{LOCAL_ADDR}.unwrap() }};\n    serve(port);\n}}\n"
    );
    assert_eq!(dropped_binds(&block), vec![2]);

    // A tail that moves the listener along with its address keeps it.
    let moved = format!(
        "fn d() -> Self {{\n    let l = {BIND}\"127.0.0.1:0\").unwrap();\n    Self {{ addr: l{LOCAL_ADDR}.unwrap(), l }}\n}}\n"
    );
    assert_eq!(dropped_binds(&moved), Vec::<usize>::new());
    let paired = format!(
        "fn e() -> (String, TcpListener) {{\n    let l = {BIND}\"127.0.0.1:0\").unwrap();\n    let base = format!(\"http://{{}}\", l{LOCAL_ADDR}.unwrap());\n    (base, l)\n}}\n"
    );
    assert_eq!(dropped_binds(&paired), Vec::<usize>::new());
}
