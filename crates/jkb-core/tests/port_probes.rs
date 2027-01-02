//! No test picks a port by binding a listener and dropping it.
//!
//! A listener bound on port 0 whose address is read in the same statement is dropped at the
//! statement's end, and the port is free from then on: another test's `bind(0)`, or the local
//! port of any outgoing connect, can take it before the test uses the number. A `jkb serve` started
//! on it then fails `AddrInUse`, and a "closed port" probe can be answered by someone else's
//! listener. `jkb_daemon::testing::HeldPort` holds the port for the test's whole run instead.
//!
//! It walks every crate's `src` and `tests` and fails on any [`BIND`] call whose statement — the
//! text up to the next semicolon — reads [`LOCAL_ADDR`]. A listener kept in a binding
//! (`let listener = TcpListener::bind(..)`) ends its statement before any `local_addr` call, so it is
//! not matched.

use std::path::{Path, PathBuf};

/// The call that binds a listener. Split so this file does not match itself.
const BIND: &str = concat!("TcpListener", "::bind(");

/// The call that, in the same statement as [`BIND`], reads the port of a listener being dropped.
const LOCAL_ADDR: &str = concat!(".local", "_addr()");

/// The 1-based lines of `text` where a listener is bound and dropped in one statement.
fn dropped_binds(text: &str) -> Vec<usize> {
    text.match_indices(BIND)
        .filter(|(at, _)| {
            let rest = &text[*at..];
            let statement = rest.find(';').map_or(rest, |end| &rest[..end]);
            statement.contains(LOCAL_ADDR)
        })
        .map(|(at, _)| text[..at].matches('\n').count() + 1)
        .collect()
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

fn checkout() -> PathBuf {
    PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("cargo sets CARGO_MANIFEST_DIR"))
        .join("../..")
}

#[test]
fn no_test_binds_a_port_and_drops_it() {
    let root = checkout();
    let mut files = Vec::new();
    for entry in std::fs::read_dir(root.join("crates"))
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
        let rel = path
            .strip_prefix(&root)
            .unwrap_or(&path)
            .to_string_lossy()
            .replace('\\', "/");
        for line in dropped_binds(&text) {
            found.push(format!("{rel}:{line}"));
        }
    }
    assert!(
        found.is_empty(),
        "a listener bound and dropped in one statement leaves its port free for anyone to take \
         before the test uses it; hold it with `jkb_daemon::testing::HeldPort` instead:\n{}",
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
}
