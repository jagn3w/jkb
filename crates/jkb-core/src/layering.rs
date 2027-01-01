//! The future crate graph, held while jkb-core is still one crate (T6 and T7 of the kernel split).
//!
//! **T7 `layering`.** Every module `lib.rs` declares is placed at a level ([`PLACED`]), and
//! production code may name only its own level or lower:
//!
//! - **code edges:** every `crate::<module>` path, grouped imports included and comments
//!   stripped, points at the same level or lower; the only exceptions are the in-tree defaults of
//!   `Db::open` and `Db::open_in_memory` ([`ALLOWED`]), which S1 cuts;
//! - **SQL edges:** every statement names only tables (and, through `INDEXED BY`, indexes on
//!   tables) owned at its level or lower, read from the live registry. The exceptions are the
//!   pinned cross-layer reads of [`CROSS_READS`]: each a `SELECT` of tables the frozen legacy
//!   migrations created, forcing only legacy indexes, and each row must still match its statement
//!   (a stale pin fails too).
//!
//! **T6 `migration-ownership`.** Every migration outside the frozen legacy set (the kernel's V067
//! on and every extension's own sequence) may create, alter or drop only objects on its own
//! owner's tables, never alter or drop a table a pinned read names, and never drop or re-create
//! an index one forces. To change one, first replace the read with a slot. A table a migration
//! creates under a name no extension owns and removes again before it ends — dropped, or renamed
//! to its owner's table, the one way `SQLite` changes a table's key — is that migration's scratch,
//! nobody's table, so DDL on it is not judged; the rename's target is. Names are compared as
//! `SQLite` resolves them, unquoted and case-insensitively, and a schema-qualified name is refused.
//!
//! Test code is out of scope: tests move with their domain in S1 to S6.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::extension::Registry;

/// The levels of the approved crate graph, lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Layer {
    Kernel,
    Mq,
    Design,
    Work,
    Sessions,
    Exec,
    Distribution,
}

/// Whether a module is compiled into the library or only into its tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Build {
    Production,
    TestOnly,
}

use Build::{Production, TestOnly};
use Layer::{Design, Distribution, Exec, Kernel, Mq, Sessions, Work};

/// Every module `lib.rs` declares, at the level of the crate it moves to, and every item `lib.rs`
/// itself defines. A module missing here fails by name, so a new module is placed in the change
/// that adds it; a test-only module is listed with its marker and its edges are not scanned.
const PLACED: &[(&str, Layer, Build)] = &[
    // L1 kernel
    ("activity", Kernel, Production),
    ("binding", Kernel, Production),
    ("blob", Kernel, Production),
    ("changelog", Kernel, Production),
    ("containment", Kernel, Production),
    ("db", Kernel, Production),
    ("dsl", Kernel, Production),
    ("edge", Kernel, Production),
    ("error", Kernel, Production),
    ("extension", Kernel, Production),
    ("host", Kernel, Production),
    ("id_sequence", Kernel, Production),
    ("ingestion", Kernel, Production),
    ("investigation", Kernel, Production),
    ("item", Kernel, Production),
    ("migrate", Kernel, Production),
    ("mount", Kernel, Production),
    ("nofollow", Kernel, Production),
    ("ns", Kernel, Production),
    ("nstype", Kernel, Production),
    ("placement", Kernel, Production),
    ("query", Kernel, Production),
    ("retire", Kernel, Production),
    ("shared_fs", Kernel, Production),
    ("sql", Kernel, Production),
    ("store", Kernel, Production),
    ("tracer", Kernel, Production),
    ("sync_state", Kernel, Production),
    ("tag", Kernel, Production),
    ("undo", Kernel, Production),
    ("view", Kernel, Production),
    ("refuse_shared_filesystem", Kernel, Production),
    // L2 mq
    ("mq", Mq, Production),
    ("lease", Mq, Production),
    // L3 design
    ("design", Design, Production),
    // L4 work
    ("task", Work, Production),
    ("claim", Work, Production),
    ("lifecycle", Work, Production),
    ("transition", Work, Production),
    ("reviews", Work, Production),
    ("location", Work, Production),
    ("roles", Work, Production),
    ("workflow", Work, Production),
    ("plan", Work, Production),
    ("check_run", Work, Production),
    ("ci_ledger", Work, Production),
    ("message_board", Work, Production),
    ("onboard", Work, Production),
    ("protected", Work, Production),
    ("repo_forge", Work, Production),
    ("land_profile", Work, Production),
    ("land_scrub", Work, Production),
    // L5 sessions
    ("claude_session", Sessions, Production), // harness-leak: the sessions module, placed by name
    ("timeline", Sessions, Production),
    ("notify", Sessions, Production),
    ("removal", Sessions, Production),
    ("session_gate", Sessions, Production),
    ("work_state", Sessions, Production),
    ("board", Sessions, Production),
    ("queue", Sessions, Production),
    ("staging", Sessions, Production),
    ("branch_history", Sessions, Production),
    ("trace", Sessions, Production),
    // Compiled for tests and under the `plan-audit` feature alone: test code (`drop_test_items`).
    ("plan_audit", Sessions, TestOnly),
    // L6 exec
    ("exec", Exec, Production),
    ("exec_delivery", Exec, Production),
    ("assignments", Exec, Production),
    ("autonomy", Exec, Production),
    ("work_floor", Exec, Production),
    ("operator_notice", Exec, Production),
    // L7 distribution: lib.rs's own items
    ("EXTENSIONS", Distribution, Production),
    ("in_tree_registry", Distribution, Production),
    ("in_tree_cell", Distribution, Production),
    ("in_tree_registry_ref", Distribution, TestOnly),
    ("open_knowing", Distribution, TestOnly),
    ("manifest_dir", Distribution, TestOnly),
    ("manifest_dir_tests", Distribution, TestOnly),
    ("layering", Distribution, TestOnly),
];

/// The only upward code edges: the in-tree defaults of the two `Db` opens, which S1 cuts with
/// these entries. `(file, enclosing item)`.
const ALLOWED: &[(&str, &str)] = &[("store.rs", "Db::open"), ("store.rs", "Db::open_in_memory")];

/// A production `SELECT` that reads tables owned above its level, pinned by name.
struct CrossRead {
    /// The file, from `src/`.
    file: &'static str,
    /// The enclosing fn (`Type::fn` for a method) or const, never a line number.
    item: &'static str,
    /// The higher-owned tables it names.
    tables: &'static [&'static str],
    /// The indexes it forces through `INDEXED BY`, each on one of `tables`.
    indexes: &'static [&'static str],
    /// Why it is one statement rather than a slot method.
    why: &'static str,
}

/// The pinned cross-layer reads: each reads exec activity for a session's or task's timeline in
/// one statement, or at work joins sessions' subagent activity. (The amendment's ninth,
/// `timeline/summary.rs`'s `newest`, is now the test-only reference the cards' run index is held
/// to, so it is no production read to pin.)
const CROSS_READS: &[CrossRead] = &[
    CrossRead {
        file: "claude_session.rs", // harness-leak: the sessions module, pinned by file
        item: "end_open_subagents",
        tables: &["exec_delivery", "exec_requests"],
        indexes: &[],
        why: "one UNION of a session's agents: bindings, filed requests, activity",
    },
    CrossRead {
        file: "timeline.rs",
        item: "exec_sql",
        tables: &["exec_requests"],
        indexes: &[],
        why: "the timeline's Exec source, a windowed statement per source by design",
    },
    CrossRead {
        file: "timeline/summary.rs",
        item: "filed_agents",
        tables: &["exec_requests", "exec_delivery"],
        indexes: &[],
        why: "the subagents that filed requests",
    },
    CrossRead {
        file: "timeline/summary.rs",
        item: "Activity::read",
        tables: &["exec_requests", "exec_delivery"],
        indexes: &[],
        why: "the cards' run index: one grouped read for every card",
    },
    CrossRead {
        file: "trace/fold.rs",
        item: "run_requests_sql",
        tables: &["exec_requests"],
        indexes: &[],
        why: "the trace's run-request spans",
    },
    CrossRead {
        file: "work_state.rs",
        item: "RUNNING_RUNS_SQL",
        tables: &["exec_requests"],
        indexes: &["idx_exec_requests_running_task"],
        why: "running requests as work evidence, an arm of the one-pass evidence read",
    },
    CrossRead {
        file: "work_state.rs",
        item: "IDLE_RUNS_SQL",
        tables: &["exec_requests"],
        indexes: &["idx_exec_requests_task"],
        why: "an arm of the one UNION ALL of a task's newest activity",
    },
    CrossRead {
        file: "workflow/store.rs",
        item: "building_since",
        tables: &["claude_subagent_activity"], // harness-leak: a sessions table, pinned by name
        indexes: &[],
        why: "work joining agent_bindings to sessions' subagent activity",
    },
];

/// The level of the extension named `name`.
fn layer_of_extension(name: &str) -> Layer {
    match name {
        "kernel" => Kernel,
        "mq" => Mq,
        "design" => Design,
        "work" => Work,
        "sessions" => Sessions,
        "exec" => Exec,
        other => panic!("extension `{other}` has no level in the crate graph: place it"),
    }
}

fn placed(name: &str) -> Option<(Layer, Build)> {
    PLACED
        .iter()
        .find(|(n, _, _)| *n == name)
        .map(|(_, l, b)| (*l, *b))
}

// ---- reading Rust source -------------------------------------------------------------------------

/// One source file: its code with comments and string contents blanked (newlines kept, so offsets
/// keep their lines), and its string literals by offset.
struct Source {
    code: String,
    strings: Vec<(usize, String)>,
}

impl Source {
    fn lex(text: &str) -> Self {
        let b = text.as_bytes();
        let mut code = String::with_capacity(text.len());
        let mut strings = Vec::new();
        // Blanked byte for byte, so an offset into `text` is the same offset into `code`.
        let blank = |code: &mut String, s: &str| {
            for c in s.chars() {
                if c == '\n' {
                    code.push('\n');
                } else {
                    code.push_str(&" ".repeat(c.len_utf8()));
                }
            }
        };
        let mut i = 0;
        while i < b.len() {
            let rest = &text[i..];
            if rest.starts_with("//") {
                let end = rest.find('\n').map_or(text.len(), |n| i + n);
                blank(&mut code, &text[i..end]);
                i = end;
            } else if rest.starts_with("/*") {
                let mut depth = 0;
                let mut j = i;
                while j < b.len() {
                    if text[j..].starts_with("/*") {
                        depth += 1;
                        j += 2;
                    } else if text[j..].starts_with("*/") {
                        depth -= 1;
                        j += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        j += text[j..].chars().next().map_or(1, char::len_utf8);
                    }
                }
                blank(&mut code, &text[i..j]);
                i = j;
            } else if let Some((open, hashes)) = raw_string_start(text, i) {
                let close = format!("\"{}", "#".repeat(hashes));
                let body_start = i + open;
                let end = text[body_start..]
                    .find(&close)
                    .map_or(text.len(), |n| body_start + n);
                strings.push((i, text[body_start..end].to_owned()));
                code.push_str(&" ".repeat(open));
                blank(&mut code, &text[body_start..end]);
                let stop = (end + close.len()).min(text.len());
                code.push_str(&" ".repeat(stop - end));
                i = stop;
            } else if b[i] == b'"'
                || (b[i] == b'b' && b.get(i + 1) == Some(&b'"') && !ident_before(b, i))
            {
                let start = i;
                let mut j = i + if b[i] == b'b' { 2 } else { 1 };
                let mut value = String::new();
                while j < b.len() && b[j] != b'"' {
                    if b[j] == b'\\' && b.get(j + 1) == Some(&b'\n') {
                        // A line continuation: the newline and the next line's indent vanish.
                        j += 2;
                        while j < b.len() && (b[j] == b' ' || b[j] == b'\t' || b[j] == b'\n') {
                            j += 1;
                        }
                        continue;
                    }
                    if b[j] == b'\\' {
                        value.push(' ');
                        j += 2;
                        continue;
                    }
                    let c = text[j..].chars().next().unwrap();
                    value.push(c);
                    j += c.len_utf8();
                }
                let end = (j + 1).min(text.len());
                strings.push((start, value));
                blank(&mut code, &text[start..end]);
                i = end;
            } else if b[i] == b'\'' {
                // A char literal ('x', '\n', '\u{..}') is blanked; a lifetime is code.
                if let Some(end) = char_literal_end(text, i) {
                    blank(&mut code, &text[i..end]);
                    i = end;
                } else {
                    code.push('\'');
                    i += 1;
                }
            } else {
                let c = rest.chars().next().unwrap();
                code.push(c);
                i += c.len_utf8();
            }
        }
        let mut source = Self { code, strings };
        source.drop_test_items();
        source
    }

    /// Blank every `#[cfg(test)]` item (and drop its strings): test code is out of scope. So is an
    /// item compiled only for tests or under the `plan-audit` feature, which only the
    /// `[dev-dependencies]` of the crates that test the store turn on (`crate::plan_audit`).
    fn drop_test_items(&mut self) {
        let mut cut: Vec<(usize, usize)> = Vec::new();
        let mut from = 0;
        while let Some((start, len)) = self.next_test_marker(from) {
            let mut i = start + len;
            // Further attributes.
            loop {
                i = skip_ws(&self.code, i);
                if self.code[i..].starts_with("#[") {
                    i = matching(&self.code, i + 1, b'[', b']').map_or(self.code.len(), |e| e + 1);
                } else {
                    break;
                }
            }
            let end = item_end(&self.code, i);
            cut.push((start, end));
            from = end.max(start + 1);
        }
        for (start, end) in &cut {
            let blanked: String = self.code[*start..*end]
                .chars()
                .map(|c| {
                    if c == '\n' {
                        "\n".to_owned()
                    } else {
                        " ".repeat(c.len_utf8())
                    }
                })
                .collect();
            self.code.replace_range(*start..*end, &blanked);
        }
        self.strings
            .retain(|(at, _)| !cut.iter().any(|(s, e)| (*s..*e).contains(at)));
    }

    /// The next attribute at or after `from` that compiles its item for tests alone — `#[cfg(test)]`,
    /// or `#[cfg(any(test, feature = "plan-audit"))]` (its string literal blanked in `code`, so read
    /// back from `strings`) — as its offset and length.
    fn next_test_marker(&self, from: usize) -> Option<(usize, usize)> {
        const TEST: &str = "#[cfg(test)]";
        const AUDIT_HEAD: &str = "#[cfg(any(test, feature = ";
        const AUDIT_TAIL: &str = "))]";
        let test = self.code[from..]
            .find(TEST)
            .map(|at| (from + at, TEST.len()));
        let mut at = from;
        let audit = loop {
            let Some(n) = self.code[at..].find(AUDIT_HEAD) else {
                break None;
            };
            let head = at + n;
            let value_at = head + AUDIT_HEAD.len();
            let feature = self
                .strings
                .iter()
                .find(|(s, _)| *s == value_at)
                .filter(|(_, v)| v == "plan-audit");
            // The literal's quotes and text, blanked in `code`.
            let tail = value_at + "\"plan-audit\"".len();
            if feature.is_some() && self.code[tail..].starts_with(AUDIT_TAIL) {
                break Some((head, tail + AUDIT_TAIL.len() - head));
            }
            at = value_at;
        };
        match (test, audit) {
            (Some(t), Some(a)) => Some(t.min(a)),
            (t, a) => t.or(a),
        }
    }

    fn line_of(&self, offset: usize) -> usize {
        self.code[..offset].matches('\n').count() + 1
    }

    /// The fns (as `Type::fn` inside an `impl`), consts and statics, by the range they span.
    fn items(&self) -> Vec<(usize, usize, String)> {
        let code = &self.code;
        let mut impls: Vec<(usize, usize, String)> = Vec::new();
        for (at, _) in code.match_indices("impl") {
            if !word_at(code, at, "impl") {
                continue;
            }
            let Some(open) = code[at..].find(['{', ';']).map(|n| at + n) else {
                continue;
            };
            if code.as_bytes()[open] != b'{' {
                continue;
            }
            let header = &code[at + 4..open];
            let header = header.rsplit(" for ").next().unwrap_or(header);
            let ty: String = header
                .trim()
                .split(['<', ' ', '('])
                .find(|s| !s.is_empty() && !s.starts_with('\''))
                .unwrap_or_default()
                .rsplit("::")
                .next()
                .unwrap_or_default()
                .to_owned();
            if let Some(close) = matching(code, open, b'{', b'}') {
                impls.push((open, close, ty));
            }
        }
        let mut out = Vec::new();
        for keyword in ["fn", "const", "static"] {
            for (at, _) in code.match_indices(keyword) {
                if !word_at(code, at, keyword) {
                    continue;
                }
                let name_start = skip_ws(code, at + keyword.len());
                let name: String = code[name_start..]
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if name.is_empty() || name == "fn" {
                    continue;
                }
                let end = item_end(code, at);
                let full = match impls.iter().find(|(s, e, _)| (*s..*e).contains(&at)) {
                    Some((_, _, ty)) if keyword == "fn" => format!("{ty}::{name}"),
                    _ => name,
                };
                out.push((at, end, full));
            }
        }
        out
    }

    /// The innermost item containing `offset`.
    fn item_at(items: &[(usize, usize, String)], offset: usize) -> Option<&str> {
        items
            .iter()
            .filter(|(s, e, _)| (*s..*e).contains(&offset))
            .min_by_key(|(s, e, _)| e - s)
            .map(|(_, _, n)| n.as_str())
    }
}

/// The end of the char literal starting at `i` (`'x'`, `'\n'`, `'\u{..}'`), or `None` for a lifetime.
fn char_literal_end(text: &str, i: usize) -> Option<usize> {
    let b = text.as_bytes();
    if b.get(i + 1) == Some(&b'\\') {
        return text
            .get(i + 3..)
            .and_then(|t| t.find('\''))
            .map(|n| i + 3 + n + 1);
    }
    let c = text[i + 1..].chars().next()?;
    let after = i + 1 + c.len_utf8();
    (b.get(after) == Some(&b'\'')).then_some(after + 1)
}

/// A raw string starting at `i` (`r"`, `r#"`, `br"` …): the length of its opening and its hashes.
fn raw_string_start(text: &str, i: usize) -> Option<(usize, usize)> {
    let b = text.as_bytes();
    if ident_before(b, i) {
        return None;
    }
    let mut j = i;
    if b.get(j) == Some(&b'b') {
        j += 1;
    }
    if b.get(j) != Some(&b'r') {
        return None;
    }
    j += 1;
    let hashes = b[j..].iter().take_while(|c| **c == b'#').count();
    (b.get(j + hashes) == Some(&b'"')).then_some((j + hashes + 1 - i, hashes))
}

/// Whether the byte before `i` continues an identifier.
fn ident_before(b: &[u8], i: usize) -> bool {
    i.checked_sub(1)
        .is_some_and(|k| b[k].is_ascii_alphanumeric() || b[k] == b'_')
}

fn skip_ws(code: &str, mut i: usize) -> usize {
    let b = code.as_bytes();
    while i < b.len() && b[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn word_at(code: &str, at: usize, word: &str) -> bool {
    let b = code.as_bytes();
    let before = at.checked_sub(1).map(|i| b[i]);
    let after = b.get(at + word.len()).copied();
    let ident = |c: Option<u8>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_');
    !ident(before) && !ident(after)
}

/// The offset of the bracket closing the one at `open`.
fn matching(code: &str, open: usize, up: u8, down: u8) -> Option<usize> {
    let b = code.as_bytes();
    let mut depth = 0usize;
    for (i, c) in b.iter().enumerate().skip(open) {
        if *c == up {
            depth += 1;
        } else if *c == down {
            depth -= 1;
            if depth == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// The end of the item starting at `at`: past its body's closing brace, or its `;` at depth 0.
fn item_end(code: &str, at: usize) -> usize {
    let b = code.as_bytes();
    let mut depth = 0i32;
    let mut i = at;
    while i < b.len() {
        match b[i] {
            b';' if depth == 0 => return i + 1,
            b'{' if depth == 0 => {
                return matching(code, i, b'{', b'}').map_or(code.len(), |e| e + 1);
            }
            b'(' | b'[' | b'{' => depth += 1,
            b')' | b']' | b'}' => depth -= 1,
            _ => {}
        }
        i += 1;
    }
    code.len()
}

/// The first segment of every `crate::` path in `code`, grouped imports included, by offset.
fn crate_paths(code: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (at, _) in code.match_indices("crate::") {
        if at > 0 && {
            let c = code.as_bytes()[at - 1];
            c.is_ascii_alphanumeric() || c == b'_' || c == b'$'
        } {
            continue;
        }
        let rest = &code[at + "crate::".len()..];
        let rest_at = at + "crate::".len();
        if rest.starts_with('{') {
            let Some(close) = matching(code, rest_at, b'{', b'}') else {
                continue;
            };
            let inner = &code[rest_at + 1..close];
            let mut depth = 0;
            let mut member = String::new();
            let mut members = Vec::new();
            for c in inner.chars() {
                match c {
                    '{' => depth += 1,
                    '}' => depth -= 1,
                    ',' if depth == 0 => members.push(std::mem::take(&mut member)),
                    _ => {}
                }
                if !(c == ',' && depth == 0) {
                    member.push(c);
                }
            }
            members.push(member);
            for m in members {
                let first: String = m
                    .trim()
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if !first.is_empty() && first != "self" {
                    out.push((at, first));
                }
            }
        } else {
            let first: String = rest
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if !first.is_empty() {
                out.push((at, first));
            }
        }
    }
    out
}

/// Every `.rs` file under `dir`, by its path from `src/`.
fn sources(dir: &Path, src: &Path, out: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|n| n == "migrations") {
                continue;
            }
            sources(&path, src, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let rel = path
                .strip_prefix(src)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, std::fs::read_to_string(&path).unwrap()));
        }
    }
}

/// Whether `rel` is a test file: its tests move with their domain, so they are out of scope.
fn is_test_file(rel: &str) -> bool {
    rel.split('/').any(|s| s == "tests") || rel.ends_with("tests.rs")
}

/// The module `rel` belongs to: its first path segment, or `lib` for `lib.rs`.
fn module_of(rel: &str) -> &str {
    let first = rel.split('/').next().unwrap_or(rel);
    first.strip_suffix(".rs").unwrap_or(first)
}

/// The names `lib.rs` re-exports (`pub use m::{..}`), each with the module it comes from.
fn reexports(lib: &Source) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for (at, _) in lib.code.match_indices("pub use ") {
        let end = lib.code[at..].find(';').map_or(lib.code.len(), |n| at + n);
        let stmt = &lib.code[at + "pub use ".len()..end];
        let (module, rest) = stmt.split_once("::").unwrap_or((stmt, ""));
        let names = rest.trim_matches(|c: char| c == '{' || c == '}' || c.is_whitespace());
        for name in names.split(',') {
            let name = name.trim();
            let alias = name.rsplit(" as ").next().unwrap_or(name).trim();
            if !alias.is_empty() {
                out.insert(alias.to_owned(), module.trim().to_owned());
            }
        }
    }
    out
}

/// What `lib.rs` declares: each `mod` with whether it is `#[cfg(test)]`, and each item it defines.
fn lib_declarations(raw: &str) -> BTreeMap<String, Build> {
    // The production declarations survive the test-item blanking; the rest were test-only. Read
    // the whole text first and the production text second, so a production name ends Production.
    let production = Source::lex(raw).code;
    let whole = strip_comments_only(raw);
    let mut out = BTreeMap::new();
    for (code, build) in [(&whole, TestOnly), (&production, Production)] {
        for keyword in ["mod", "fn", "static"] {
            for (at, _) in code.match_indices(keyword) {
                if !word_at(code, at, keyword) {
                    continue;
                }
                // Only lib.rs's own top level: no indent before the declaration's line start.
                let line_start = code[..at].rfind('\n').map_or(0, |n| n + 1);
                let lead = &code[line_start..at];
                if lead.starts_with(char::is_whitespace) || code[..at].ends_with('\'') {
                    continue;
                }
                let name_start = skip_ws(code, at + keyword.len());
                let name: String = code[name_start..]
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if !name.is_empty() {
                    out.insert(name, build);
                }
            }
        }
    }
    out
}

fn strip_comments_only(raw: &str) -> String {
    raw.lines()
        .map(|l| match l.find("//") {
            Some(i) => &l[..i],
            None => l,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

// ---- reading SQL ---------------------------------------------------------------------------------

/// One SQL reference in a string literal: the keyword before it and the name.
fn sql_refs(text: &str) -> Vec<(String, String)> {
    let words: Vec<&str> = text
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .collect();
    let mut out = Vec::new();
    for (i, w) in words.iter().enumerate() {
        let upper = w.to_ascii_uppercase();
        let next = |k: usize| words.get(i + k).map(|s| (*s).to_owned());
        match upper.as_str() {
            "FROM" | "JOIN" | "INTO" | "UPDATE" => {
                let deleting =
                    upper == "FROM" && i > 0 && words[i - 1].eq_ignore_ascii_case("DELETE");
                if let Some(n) = next(1) {
                    out.push((
                        if deleting {
                            "DELETE FROM".to_owned()
                        } else {
                            upper
                        },
                        n,
                    ));
                }
            }
            "INDEXED"
                if words
                    .get(i + 1)
                    .is_some_and(|s| s.eq_ignore_ascii_case("BY")) =>
            {
                if let Some(n) = next(2) {
                    out.push(("INDEXED BY".to_owned(), n));
                }
            }
            _ => {}
        }
    }
    out
}

/// Whether a literal defines schema, which no pin may.
fn defines(text: &str) -> bool {
    let upper = text.to_ascii_uppercase();
    let words: BTreeSet<&str> = upper
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .collect();
    ["CREATE", "DROP", "ALTER"]
        .iter()
        .any(|w| words.contains(w))
}

/// Every index of a fresh database, with the table it is on.
fn index_tables() -> BTreeMap<String, String> {
    let db = crate::Db::open_in_memory().unwrap();
    db.read(|c| {
        let rows = c
            .prepare("SELECT lower(name), lower(tbl_name) FROM sqlite_master WHERE type = 'index'")?
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
        Ok(rows)
    })
    .unwrap()
}

/// The registry the real database is opened with.
fn registry() -> std::sync::Arc<Registry> {
    crate::in_tree_registry().unwrap()
}

/// What each pin's statement was found to read: its higher-owned tables and forced indexes.
type Seen = BTreeMap<(&'static str, &'static str), (BTreeSet<String>, BTreeSet<String>)>;

/// Every lib.rs declaration is placed, with its marker; every placed name is declared.
fn placement_problems(declared: &BTreeMap<String, Build>) -> Vec<String> {
    let mut problems = Vec::new();
    for (name, build) in declared {
        match placed(name) {
            None => problems.push(format!(
                "lib.rs declares `{name}`, which PLACED does not list: place it at a level"
            )),
            Some((_, want)) if want != *build => problems.push(format!(
                "lib.rs declares `{name}` as {build:?}, which PLACED lists as {want:?}"
            )),
            Some(_) => {}
        }
    }
    for (name, _, _) in PLACED {
        if !declared.contains_key(*name) {
            problems.push(format!(
                "PLACED lists `{name}`, which lib.rs does not declare"
            ));
        }
    }
    problems
}

/// The code edges of one production file at level `here`.
fn code_problems(
    rel: &str,
    here: Layer,
    source: &Source,
    items: &[(usize, usize, String)],
    level: &dyn Fn(&str) -> Option<Layer>,
) -> Vec<String> {
    let mut problems = Vec::new();
    for (at, name) in crate_paths(&source.code) {
        let Some(to) = level(&name) else { continue };
        if to <= here {
            continue;
        }
        let item = Source::item_at(items, at).unwrap_or("");
        if ALLOWED.contains(&(rel, item)) {
            continue;
        }
        problems.push(format!(
            "{rel}:{}: {here:?} code names `crate::{name}`, which is {to:?}",
            source.line_of(at)
        ));
    }
    problems
}

/// What the scan knows of the schema: each index's table, and each table's level.
struct Schema {
    indexes: BTreeMap<String, String>,
    registry: std::sync::Arc<Registry>,
}

impl Schema {
    fn table_level(&self, table: &str) -> Option<Layer> {
        self.registry.owner_of(table).map(layer_of_extension)
    }
}

/// The SQL edges of one production file at level `here`, recording what each pin's statement
/// reads into `seen`.
fn sql_problems(
    rel: &str,
    here: Layer,
    source: &Source,
    items: &[(usize, usize, String)],
    schema: &Schema,
    seen: &mut Seen,
) -> Vec<String> {
    let mut problems = Vec::new();
    for (at, text) in &source.strings {
        let item = Source::item_at(items, *at).unwrap_or("").to_owned();
        let pin = CROSS_READS.iter().find(|r| r.file == rel && r.item == item);
        let line = source.line_of(*at);
        for (keyword, name) in sql_refs(text) {
            let is_index = keyword == "INDEXED BY";
            let target = if is_index {
                let Some(table) = schema.indexes.get(&name) else {
                    problems.push(format!(
                        "{rel}:{line}: `INDEXED BY {name}` names no index of a fresh database"
                    ));
                    continue;
                };
                table.clone()
            } else {
                name.clone()
            };
            let Some(to) = schema.table_level(&target) else {
                continue;
            };
            if to <= here {
                continue;
            }
            let Some(pin) = pin else {
                problems.push(if is_index {
                    format!(
                        "{rel}:{line}: {here:?} SQL forces `{name}` on `{target}`, which is \
                         {to:?}: an unpinned cross-layer read"
                    )
                } else {
                    format!(
                        "{rel}:{line}: {here:?} SQL names `{target}`, which is {to:?}: an \
                         unpinned cross-layer read"
                    )
                });
                continue;
            };
            // A pin reads the higher table: it may write its own (an `INSERT … SELECT` into a
            // table of its level), never the higher one, and never defines schema.
            if matches!(keyword.as_str(), "INTO" | "UPDATE" | "DELETE FROM") || defines(text) {
                problems.push(format!(
                    "{rel}:{line}: the pinned read `{}` writes `{target}`, so it is not a \
                     SELECT: a pin only reads",
                    pin.item
                ));
            }
            let entry = seen.entry((pin.file, pin.item)).or_default();
            if is_index {
                entry.1.insert(name);
            } else {
                entry.0.insert(target);
            }
        }
    }
    problems
}

/// What the layering scan finds wrong in the tree `src` (the crate's `src/`).
fn layering_problems(src: &Path) -> Vec<String> {
    let lib_raw = std::fs::read_to_string(src.join("lib.rs")).unwrap();
    let lib = Source::lex(&lib_raw);
    let mut problems = placement_problems(&lib_declarations(&lib_raw));
    let reexports = reexports(&lib);
    let level = |name: &str| -> Option<Layer> {
        placed(name)
            .map(|(l, _)| l)
            .or_else(|| reexports.get(name).and_then(|m| placed(m)).map(|(l, _)| l))
    };
    let schema = Schema {
        indexes: index_tables(),
        registry: registry(),
    };
    let mut files = Vec::new();
    sources(src, src, &mut files);
    files.sort();
    let mut seen = Seen::new();
    for (rel, raw) in &files {
        if is_test_file(rel) {
            continue;
        }
        let module = module_of(rel);
        let here = if module == "lib" {
            Some((Distribution, Production))
        } else {
            placed(module)
        };
        let Some((here, build)) = here else {
            problems.push(format!("{rel}: module `{module}` is not placed"));
            continue;
        };
        if build == TestOnly {
            continue;
        }
        let source = Source::lex(raw);
        let items = source.items();
        problems.extend(code_problems(rel, here, &source, &items, &level));
        problems.extend(sql_problems(rel, here, &source, &items, &schema, &mut seen));
    }

    // Each row still matches its statement, in both directions.
    for pin in CROSS_READS {
        let (tables, forced) = seen.remove(&(pin.file, pin.item)).unwrap_or_default();
        let want: BTreeSet<String> = pin.tables.iter().map(|t| (*t).to_owned()).collect();
        if tables != want {
            problems.push(format!(
                "the pin of {}::{} lists tables {want:?}, and its statement reads {tables:?}: a \
                 stale pin",
                pin.file, pin.item
            ));
        }
        let want: BTreeSet<String> = pin.indexes.iter().map(|t| (*t).to_owned()).collect();
        if forced != want {
            problems.push(format!(
                "the pin of {}::{} lists forced indexes {want:?}, and its statement forces \
                 {forced:?}: a stale pin",
                pin.file, pin.item
            ));
        }
    }
    problems
}

/// Every pin reads only tables, and forces only indexes on them, that the frozen legacy
/// migrations created: what exists in every database whatever its registry.
fn pin_problems() -> Vec<String> {
    let legacy = legacy_sql();
    let created = |kind: &str, name: &str| {
        legacy.iter().any(|sql| {
            ddl(sql).iter().any(|d| {
                d.verb == "CREATE" && d.object.eq_ignore_ascii_case(kind) && d.name == name
            })
        })
    };
    let indexes = index_tables();
    let mut problems = Vec::new();
    for pin in CROSS_READS {
        for table in pin.tables {
            if !created("TABLE", table) {
                problems.push(format!(
                    "the pin of {}::{} reads `{table}`, which no legacy migration created",
                    pin.file, pin.item
                ));
            }
        }
        for index in pin.indexes {
            if !created("INDEX", index) {
                problems.push(format!(
                    "the pin of {}::{} forces `{index}`, which no legacy migration created",
                    pin.file, pin.item
                ));
            }
            if !indexes
                .get(*index)
                .is_some_and(|t| pin.tables.contains(&t.as_str()))
            {
                problems.push(format!(
                    "the pin of {}::{} forces `{index}`, which is on none of its tables",
                    pin.file, pin.item
                ));
            }
        }
    }
    problems
}

// ---- T6: migration ownership ---------------------------------------------------------------------

/// One DDL statement: `CREATE INDEX name ON table` is `{ verb: CREATE, object: INDEX, name, on }`,
/// and `ALTER TABLE name RENAME TO target` carries `renamed_to: Some(target)`.
///
/// Every name is normalised as `SQLite` resolves it: unquoted (`"x"`, `` `x` ``, `[x]`) and
/// lowercased, since `SQLite` matches identifiers case-insensitively — `Exec_Requests` is
/// `exec_requests`. A schema-qualified name (`main.x`, `temp.x`) is not resolved but flagged in
/// `qualified`, and [`migration_problems`] refuses it: the qualifier names a schema the check cannot
/// see (`temp`, an attached database), so taking the last segment would judge `temp.exec_requests`
/// as exec's table when it is not, and no migration needs one — a migration runs on `main`.
#[derive(Debug)]
struct Ddl {
    verb: String,
    object: String,
    name: String,
    on: Option<String>,
    renamed_to: Option<String>,
    /// Whether any name the statement carries is schema-qualified.
    qualified: bool,
}

/// A token of a migration's SQL, as [`ddl`] reads it.
#[derive(Debug, PartialEq)]
enum Token {
    /// An identifier or keyword: `upper` is its uppercase when unquoted (so a quoted `"TABLE"` is
    /// never the keyword), `name` its normalised form.
    Word { upper: Option<String>, name: String },
    /// `.`, the schema qualifier's separator.
    Dot,
    /// Anything else: punctuation, a string literal, a number's sign.
    Other,
}

/// The tokens of `text`, comments already removed.
fn tokens(text: &str) -> Vec<Token> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
        } else if c.is_ascii_alphanumeric() || c == '_' {
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                i += 1;
            }
            let word: String = chars[start..i].iter().collect();
            out.push(Token::Word {
                upper: Some(word.to_ascii_uppercase()),
                name: word.to_ascii_lowercase(),
            });
        } else if let Some(close) = match c {
            '"' => Some('"'),
            '`' => Some('`'),
            '[' => Some(']'),
            '\'' => Some('\''),
            _ => None,
        } {
            let start = i + 1;
            i = start;
            let mut word = String::new();
            while i < chars.len() {
                if chars[i] == close {
                    // A doubled quote is the quote itself; `]` has no escape.
                    if close != ']' && chars.get(i + 1) == Some(&close) {
                        word.push(close);
                        i += 2;
                        continue;
                    }
                    break;
                }
                word.push(chars[i]);
                i += 1;
            }
            i += 1;
            out.push(if c == '\'' {
                Token::Other
            } else {
                Token::Word {
                    upper: None,
                    name: word.to_ascii_lowercase(),
                }
            });
        } else {
            out.push(if c == '.' { Token::Dot } else { Token::Other });
            i += 1;
        }
    }
    out
}

/// The DDL statements of a migration's SQL.
fn ddl(sql: &str) -> Vec<Ddl> {
    let text: String = sql
        .lines()
        .map(|l| l.find("--").map_or(l, |i| &l[..i]))
        .collect::<Vec<_>>()
        .join("\n");
    let tokens = tokens(&text);
    let keyword = |j: usize| match tokens.get(j) {
        Some(Token::Word { upper: Some(u), .. }) => Some(u.as_str()),
        _ => None,
    };
    // The (possibly qualified) name starting at token `j`: its last segment, whether it was
    // qualified, and the index after it.
    let name_at = |j: usize| -> Option<(String, bool, usize)> {
        let Some(Token::Word { name, .. }) = tokens.get(j) else {
            return None;
        };
        if tokens.get(j + 1) == Some(&Token::Dot) {
            if let Some(Token::Word { name: last, .. }) = tokens.get(j + 2) {
                return Some((last.clone(), true, j + 3));
            }
        }
        Some((name.clone(), false, j + 1))
    };
    let mut out = Vec::new();
    for i in 0..tokens.len() {
        let Some(verb) = keyword(i).filter(|v| matches!(*v, "CREATE" | "ALTER" | "DROP")) else {
            continue;
        };
        let mut j = i + 1;
        while keyword(j).is_some_and(|w| matches!(w, "UNIQUE" | "TEMP" | "TEMPORARY" | "VIRTUAL")) {
            j += 1;
        }
        let Some(object) =
            keyword(j).filter(|o| matches!(*o, "TABLE" | "INDEX" | "TRIGGER" | "VIEW"))
        else {
            continue;
        };
        j += 1;
        // IF [NOT] EXISTS
        while keyword(j).is_some_and(|w| matches!(w, "IF" | "NOT" | "EXISTS")) {
            j += 1;
        }
        let Some((name, mut qualified, after)) = name_at(j) else {
            continue;
        };
        let on = if matches!(object, "INDEX" | "TRIGGER") {
            (after..tokens.len())
                .find(|k| keyword(*k) == Some("ON"))
                .and_then(|k| name_at(k + 1))
                .map(|(on, q, _)| {
                    qualified |= q;
                    on
                })
        } else {
            None
        };
        // `RENAME TO`, not `RENAME COLUMN … TO`.
        let renamed_to = (verb == "ALTER"
            && object == "TABLE"
            && keyword(after) == Some("RENAME")
            && keyword(after + 1) == Some("TO"))
        .then(|| name_at(after + 2))
        .flatten()
        .map(|(target, q, _)| {
            qualified |= q;
            target
        });
        out.push(Ddl {
            verb: verb.to_owned(),
            object: object.to_owned(),
            name,
            on,
            renamed_to,
            qualified,
        });
    }
    out
}

/// Every frozen legacy migration's SQL, named by the pin `LEGACY`.
fn legacy_sql() -> Vec<String> {
    crate::migrate::kernel_runner()
        .get_migrations()
        .iter()
        .filter(|m| legacy_names().contains(&format!("V{:03}__{}.sql", m.version(), m.name())))
        .map(|m| m.sql().unwrap_or_default().to_owned())
        .collect()
}

/// The frozen legacy set's file names, read from the one pin.
fn legacy_names() -> BTreeSet<String> {
    crate::extension::tests::LEGACY
        .lines()
        .filter_map(|l| l.split_once("  ").map(|(_, n)| n.to_owned()))
        .collect()
}

/// What T6 refuses in one non-legacy migration of `owner`'s sequence.
fn migration_problems(
    owner: &str,
    file: &str,
    sql: &str,
    registry: &Registry,
    pins: &[CrossRead],
) -> Vec<String> {
    let indexes = index_tables();
    let statements = ddl(sql);
    let scratch = scratch_tables(&statements, registry);
    let mut problems = Vec::new();
    for d in statements {
        if d.qualified {
            problems.push(format!(
                "{file}: `{} {} {}` names a schema-qualified object: write the bare name, as a \
                 migration runs on `main` and this check cannot see another schema",
                d.verb, d.object, d.name
            ));
            continue;
        }
        if let Some(target) = &d.renamed_to {
            let target_owner = registry.owner_of(target);
            if target_owner != Some(owner) {
                problems.push(format!(
                    "{file}: `ALTER TABLE {} RENAME TO {target}` names `{target}`, which is {}'s, \
                     not {owner}'s",
                    d.name,
                    target_owner.unwrap_or("no extension")
                ));
            }
        }
        let table = match d.object.as_str() {
            "TABLE" | "VIEW" => Some(d.name.clone()),
            "INDEX" => d.on.clone().or_else(|| indexes.get(&d.name).cloned()),
            "TRIGGER" => d.on.clone(),
            _ => None,
        };
        if let Some(table) = table.as_ref().filter(|t| !scratch.contains(*t)) {
            let table_owner = registry.owner_of(table);
            if table_owner != Some(owner) {
                problems.push(format!(
                    "{file}: `{} {} {}` is DDL on `{table}`, which is {}'s, not {owner}'s",
                    d.verb,
                    d.object,
                    d.name,
                    table_owner.unwrap_or("no extension")
                ));
            }
            if d.object == "TABLE" && matches!(d.verb.as_str(), "ALTER" | "DROP") {
                for pin in pins.iter().filter(|p| p.tables.contains(&table.as_str())) {
                    problems.push(format!(
                        "{file}: `{} TABLE {table}` changes a table the pinned read {}::{} names: \
                         replace the read with a slot first",
                        d.verb, pin.file, pin.item
                    ));
                }
            }
        }
        if d.object == "INDEX" && matches!(d.verb.as_str(), "DROP" | "CREATE") {
            for pin in pins.iter().filter(|p| p.indexes.contains(&d.name.as_str())) {
                problems.push(format!(
                    "{file}: `{} INDEX {}` changes an index the pinned read {}::{} forces: \
                     replace the read with a slot first",
                    d.verb, d.name, pin.file, pin.item
                ));
            }
        }
    }
    problems
}

/// The tables `statements` create under a name no extension owns and remove again — the last DDL on
/// the name drops it or renames it away — so none outlives the migration: its scratch, as a rebuild
/// that changes a table's key needs (create the new shape, copy, drop the old, rename).
fn scratch_tables(statements: &[Ddl], registry: &Registry) -> BTreeSet<String> {
    statements
        .iter()
        .filter(|d| d.object == "TABLE" && d.verb == "CREATE")
        .map(|d| d.name.clone())
        .filter(|name| registry.owner_of(name).is_none())
        .filter(|name| {
            statements
                .iter()
                .rev()
                .find(|d| d.object == "TABLE" && &d.name == name)
                .is_some_and(|d| d.verb == "DROP" || d.renamed_to.is_some())
        })
        .collect()
}

/// Every non-legacy migration of every sequence, with its owner.
fn non_legacy_migrations() -> Vec<(String, String, String)> {
    let legacy = legacy_names();
    let mut out = Vec::new();
    for m in crate::migrate::kernel_runner().get_migrations() {
        let name = format!("V{:03}__{}.sql", m.version(), m.name());
        if !legacy.contains(&name) {
            out.push((
                "kernel".to_owned(),
                name,
                m.sql().unwrap_or_default().to_owned(),
            ));
        }
    }
    for ext in registry().extensions() {
        if let Some(migrations) = &ext.migrations {
            for m in (migrations.runner)().get_migrations() {
                out.push((
                    ext.name.to_owned(),
                    format!("{}/V{:03}__{}.sql", ext.name, m.version(), m.name()),
                    m.sql().unwrap_or_default().to_owned(),
                ));
            }
        }
    }
    out
}

// ---- the tests -----------------------------------------------------------------------------------

fn src() -> std::path::PathBuf {
    crate::manifest_dir().join("src")
}

/// T7: the tree holds the crate graph.
#[test]
fn every_module_names_only_its_level_or_lower() {
    let problems = layering_problems(&src());
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// T7: each pin reads legacy tables and forces legacy indexes on them.
#[test]
fn every_pinned_read_is_of_legacy_tables_and_indexes() {
    let problems = pin_problems();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// T6: no migration outside the frozen legacy set touches another owner's table or what a pin
/// reads. Today there is none; the fixtures below show what each rule refuses.
#[test]
fn every_non_legacy_migration_touches_only_its_owners_tables() {
    let registry = registry();
    let mut problems = Vec::new();
    for (owner, file, sql) in non_legacy_migrations() {
        problems.extend(migration_problems(
            &owner,
            &file,
            &sql,
            &registry,
            CROSS_READS,
        ));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    assert_eq!(legacy_names().len(), 66, "the exemption is the frozen pin");
}

/// T6 fixture: a kernel V067 creating an index on an exec table is domain DDL; the same migration
/// on a kernel table passes.
#[test]
fn a_kernel_migration_indexing_a_domain_table_is_refused() {
    let registry = registry();
    let bad = "CREATE INDEX idx_exec_requests_kind ON exec_requests (kind);";
    let problems = migration_problems("kernel", "V067__x.sql", bad, &registry, CROSS_READS);
    assert!(
        problems
            .iter()
            .any(|p| p.contains("which is exec's, not kernel's")),
        "{problems:?}"
    );
    let good = "CREATE INDEX idx_items_kind_uid ON items (kind, uid);";
    assert!(migration_problems("kernel", "V067__x.sql", good, &registry, CROSS_READS).is_empty());
}

/// T6 fixture: a kernel rebuild of its own table through a scratch table passes — created, copied,
/// the old dropped, the scratch renamed over it. A scratch table left behind is refused, as is one
/// renamed to another owner's table, and a scratch name that is another owner's table is judged as
/// that table.
#[test]
fn a_rebuild_through_a_scratch_table_passes_only_when_it_leaves_none() {
    let registry = registry();
    let rebuild = "CREATE TABLE vector_sources_new (item_id INTEGER, table_name TEXT);\n\
                   INSERT INTO vector_sources_new SELECT item_id, 't' FROM vector_sources;\n\
                   DROP TABLE vector_sources;\n\
                   ALTER TABLE vector_sources_new RENAME TO vector_sources;\n\
                   CREATE INDEX idx_vector_sources_seq ON vector_sources (seq);";
    let problems = migration_problems("kernel", "V069__x.sql", rebuild, &registry, CROSS_READS);
    assert!(problems.is_empty(), "{problems:?}");

    let dropped = "CREATE TABLE scratch_rows (id INTEGER);\nDROP TABLE scratch_rows;";
    assert!(
        migration_problems("kernel", "V069__x.sql", dropped, &registry, CROSS_READS).is_empty()
    );

    let left = "CREATE TABLE vector_sources_new (item_id INTEGER);";
    let problems = migration_problems("kernel", "V069__x.sql", left, &registry, CROSS_READS);
    assert!(
        problems
            .iter()
            .any(|p| p.contains("which is no extension's")),
        "{problems:?}"
    );

    let recreated = "CREATE TABLE scratch_rows (id INTEGER);\nDROP TABLE scratch_rows;\n\
                     CREATE TABLE scratch_rows (id INTEGER);";
    let problems = migration_problems("kernel", "V069__x.sql", recreated, &registry, CROSS_READS);
    assert!(
        !problems.is_empty(),
        "a scratch table re-created at the end was let through"
    );

    let onto_another = "CREATE TABLE exec_scratch (id INTEGER);\n\
                        ALTER TABLE exec_scratch RENAME TO exec_requests;";
    let problems = migration_problems(
        "kernel",
        "V069__x.sql",
        onto_another,
        &registry,
        CROSS_READS,
    );
    assert!(
        problems
            .iter()
            .any(|p| p.contains("RENAME TO exec_requests") && p.contains("exec's, not kernel's")),
        "{problems:?}"
    );

    let owned_name = "CREATE TABLE exec_requests (id INTEGER);\nDROP TABLE exec_requests;";
    let problems = migration_problems("kernel", "V069__x.sql", owned_name, &registry, CROSS_READS);
    assert!(
        problems.iter().any(|p| p.contains("exec's, not kernel's")),
        "{problems:?}"
    );

    // Names are compared as `SQLite` resolves them: case-insensitively and unquoted, so a scratch
    // name that is another owner's table in other letters or quotes is that table.
    for sql in [
        "CREATE TABLE IF NOT EXISTS Exec_Requests (id INTEGER);\nDROP TABLE Exec_Requests;",
        "CREATE TABLE \"exec_requests\" (id INTEGER);\nDROP TABLE [EXEC_REQUESTS];",
        "CREATE TABLE s (id INTEGER);\nALTER TABLE s RENAME TO Exec_Requests;",
        "CREATE TABLE s (id INTEGER);\nALTER TABLE s RENAME TO `exec_requests`;",
    ] {
        let problems = migration_problems("kernel", "V069__x.sql", sql, &registry, CROSS_READS);
        assert!(
            problems.iter().any(|p| p.contains("exec's, not kernel's")),
            "{sql}: {problems:?}"
        );
    }
    // A schema-qualified name is refused outright, wherever it appears.
    for sql in [
        "CREATE TABLE main.s (id INTEGER);\nDROP TABLE main.exec_requests;",
        "CREATE TABLE s (id INTEGER);\nDROP TABLE main.exec_requests;",
        "CREATE TABLE main.s (id INTEGER);\nALTER TABLE main.s RENAME TO exec_requests;",
        "CREATE TABLE s (id INTEGER);\nALTER TABLE s RENAME TO main.vector_sources;",
        "CREATE TABLE \"main\".\"s\" (id INTEGER);\nDROP TABLE \"main\".\"s\";",
        "CREATE INDEX idx_x ON main.vector_sources (seq);",
    ] {
        let problems = migration_problems("kernel", "V069__x.sql", sql, &registry, CROSS_READS);
        assert!(
            problems.iter().any(|p| p.contains("schema-qualified")),
            "{sql}: {problems:?}"
        );
    }

    let rename_column = "ALTER TABLE vector_sources RENAME COLUMN seq TO written;";
    assert!(migration_problems(
        "kernel",
        "V069__x.sql",
        rename_column,
        &registry,
        CROSS_READS
    )
    .is_empty());
}

/// T6 fixture: exec altering a table a pinned read names is refused, naming the read; without the
/// pin it passes.
#[test]
fn an_extension_altering_a_pinned_table_is_refused_naming_the_read() {
    let registry = registry();
    let sql = "ALTER TABLE exec_requests ADD COLUMN note TEXT;";
    let problems = migration_problems("exec", "exec/V001__x.sql", sql, &registry, CROSS_READS);
    assert!(
        problems.iter().any(|p| p.contains("timeline.rs::exec_sql")),
        "{problems:?}"
    );
    let unpinned: Vec<CrossRead> = CROSS_READS
        .iter()
        .filter(|p| !p.tables.contains(&"exec_requests"))
        .map(copy)
        .collect();
    assert!(migration_problems("exec", "exec/V001__x.sql", sql, &registry, &unpinned).is_empty());
}

/// T6 fixture: exec dropping or re-creating an index a pin forces is refused, naming the read;
/// without the pin it passes.
#[test]
fn an_extension_changing_a_forced_index_is_refused_naming_the_read() {
    let registry = registry();
    for sql in [
        "DROP INDEX idx_exec_requests_task;",
        "DROP INDEX IF EXISTS idx_exec_requests_task;\n\
         CREATE INDEX idx_exec_requests_task ON exec_requests (task_id, created_at);",
    ] {
        let problems = migration_problems("exec", "exec/V001__x.sql", sql, &registry, CROSS_READS);
        assert!(
            problems
                .iter()
                .any(|p| p.contains("work_state.rs::IDLE_RUNS_SQL")),
            "{sql}: {problems:?}"
        );
        let unpinned: Vec<CrossRead> = CROSS_READS
            .iter()
            .filter(|p| p.item != "IDLE_RUNS_SQL")
            .map(copy)
            .collect();
        assert!(
            migration_problems("exec", "exec/V001__x.sql", sql, &registry, &unpinned).is_empty(),
            "{sql}"
        );
    }
}

/// T6 fixture: an index is judged by its table and its pins however its name is spelled. Before
/// names were normalised, a qualified `DROP INDEX main.idx_…` read its name as `main`, and an
/// uppercase one missed the index map, so neither had a table to judge and both passed.
#[test]
fn an_index_named_in_other_letters_or_qualified_is_still_judged() {
    let registry = registry();
    let upper = "DROP INDEX IDX_EXEC_REQUESTS_TASK;";
    let problems = migration_problems("kernel", "V069__x.sql", upper, &registry, CROSS_READS);
    assert!(
        problems.iter().any(|p| p.contains("exec's, not kernel's")),
        "{problems:?}"
    );
    let problems = migration_problems("exec", "exec/V001__x.sql", upper, &registry, CROSS_READS);
    assert!(
        problems
            .iter()
            .any(|p| p.contains("work_state.rs::IDLE_RUNS_SQL")),
        "{problems:?}"
    );
    let qualified = "DROP INDEX main.idx_exec_requests_task;";
    let problems = migration_problems("kernel", "V069__x.sql", qualified, &registry, CROSS_READS);
    assert!(
        problems.iter().any(|p| p.contains("schema-qualified")),
        "{problems:?}"
    );
}

fn copy(p: &CrossRead) -> CrossRead {
    CrossRead {
        file: p.file,
        item: p.item,
        tables: p.tables,
        indexes: p.indexes,
        why: p.why,
    }
}

/// Every pin says why it is one statement.
#[test]
fn every_pin_says_why() {
    assert!(CROSS_READS.iter().all(|p| !p.why.is_empty()));
}
