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
//! an index one forces. To change one, first replace the read with a slot. No rule reads SQL
//! text: the migrations are replayed in the order the open runs them, and each non-legacy one is
//! judged by the CREATE, DROP and ALTER actions `SQLite`'s authorizer reports (resolved names,
//! each index's and trigger's table, the database) and by the `sqlite_schema` rows it added,
//! removed or rewrote, which show a rename's target, the dependants it rewrites, and implicit
//! drops. An action the check does not recognise is denied before it runs. A table its owner
//! retired (`Extension::retired`) allows only that owner's drop, and its name never comes back.
//!
//! Test code is out of scope: tests move with their domain in S1 to S6.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::extension::Registry;
use crate::migrate::Planned;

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
            .prepare("SELECT name, tbl_name FROM sqlite_master WHERE type = 'index'")?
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
type PinReads = BTreeMap<(&'static str, &'static str), (BTreeSet<String>, BTreeSet<String>)>;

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
    seen: &mut PinReads,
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
    let mut seen = PinReads::new();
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
/// migrations created: what exists in every database whatever its registry, read from the
/// replay's schema once the legacy set has run.
fn pin_problems() -> Vec<String> {
    let replay = replay(&registry(), CROSS_READS);
    let legacy = &replay.legacy_schema;
    let created = |kind: &str, name: &str| legacy.get(&fold(name)).filter(|r| r.kind == kind);
    let mut problems = Vec::new();
    for pin in CROSS_READS {
        for table in pin.tables {
            if created("table", table).is_none() {
                problems.push(format!(
                    "the pin of {}::{} reads `{table}`, which no legacy migration created",
                    pin.file, pin.item
                ));
            }
        }
        for index in pin.indexes {
            match created("index", index) {
                None => problems.push(format!(
                    "the pin of {}::{} forces `{index}`, which no legacy migration created",
                    pin.file, pin.item
                )),
                Some(row) if !pin.tables.iter().any(|t| fold(t) == fold(&row.table)) => {
                    problems.push(format!(
                        "the pin of {}::{} forces `{index}`, which is on none of its tables",
                        pin.file, pin.item
                    ));
                }
                Some(_) => {}
            }
        }
    }
    problems
}

// ---- T6: migration ownership ---------------------------------------------------------------------
//
// No rule here reads SQL text. Every migration is replayed in the order the open runs it, and each
// non-legacy one is judged by what `SQLite` reports doing: the actions its authorizer sees, and the
// rows of `sqlite_schema` it added, removed or rewrote.

/// A name as `SQLite` compares identifiers: ASCII case folded.
fn fold(name: &str) -> String {
    name.to_ascii_lowercase()
}

/// One row of `sqlite_schema`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Row {
    kind: String,
    name: String,
    table: String,
    sql: Option<String>,
}

/// `main`'s `sqlite_schema`, by folded name.
type Snapshot = BTreeMap<String, Row>;

fn snapshot(conn: &rusqlite::Connection) -> Snapshot {
    let mut stmt = conn
        .prepare("SELECT type, name, tbl_name, sql FROM main.sqlite_schema")
        .unwrap();
    stmt.query_map([], |r| {
        Ok(Row {
            kind: r.get(0)?,
            name: r.get(1)?,
            table: r.get(2)?,
            sql: r.get(3)?,
        })
    })
    .unwrap()
    .map(|r| {
        let r = r.unwrap();
        (fold(&r.name), r)
    })
    .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Verb {
    Create,
    Drop,
    Alter,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Object {
    Table,
    Index,
    Trigger,
    View,
}

/// One schema action `SQLite` reported: `table` is the object itself for a table or view, and the
/// table `SQLite` names for an index or trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Act {
    verb: Verb,
    object: Object,
    name: String,
    table: String,
    db: String,
}

impl std::fmt::Display for Act {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let verb = match self.verb {
            Verb::Create => "CREATE",
            Verb::Drop => "DROP",
            Verb::Alter => "ALTER",
        };
        let object = match self.object {
            Object::Table => "TABLE",
            Object::Index => "INDEX",
            Object::Trigger => "TRIGGER",
            Object::View => "VIEW",
        };
        write!(f, "`{verb} {object} {}`", self.name)
    }
}

/// What the authorizer saw: a schema action it let run, or what it denied.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Seen {
    Act(Act),
    Refused(String),
}

/// The authorizer's verdict on one reported action. It fails closed: an action this check does
/// not recognise is denied, so the statement never runs.
// One arm per action SQLite can report, so the list is checkable at a glance.
#[allow(clippy::too_many_lines)]
fn classify(
    ctx: &rusqlite::hooks::AuthContext<'_>,
) -> (Option<Seen>, rusqlite::hooks::Authorization) {
    use rusqlite::hooks::{AuthAction as A, Authorization};
    let db = ctx.database_name.unwrap_or("");
    let refuse = |what: String| (Some(Seen::Refused(what)), Authorization::Deny);
    let ddl = |verb: Verb, object: Object, name: &str, table: &str, db: &str| {
        let act = Act {
            verb,
            object,
            name: name.to_owned(),
            table: table.to_owned(),
            db: db.to_owned(),
        };
        if db == "main" {
            (Some(Seen::Act(act)), Authorization::Allow)
        } else {
            refuse(format!(
                "{act} in database `{db}`: a migration changes only `main`"
            ))
        }
    };
    // SQLite's own schema bookkeeping is allowed in any database: the diff judges its effect.
    let dml = |table: &str, what: &str| {
        if db == "main" || matches!(fold(table).as_str(), "sqlite_master" | "sqlite_temp_master") {
            (None, Authorization::Allow)
        } else {
            refuse(format!(
                "{what} `{table}` in database `{db}`: a migration reads and writes only `main`"
            ))
        }
    };
    let temp = |what: &str, name: &str| {
        refuse(format!(
            "`{what} {name}`: a migration changes only `main`, never `temp`"
        ))
    };
    match ctx.action {
        A::CreateTable { table_name } => ddl(Verb::Create, Object::Table, table_name, table_name, db),
        A::CreateIndex {
            index_name,
            table_name,
        } => ddl(Verb::Create, Object::Index, index_name, table_name, db),
        A::CreateTrigger {
            trigger_name,
            table_name,
        } => ddl(Verb::Create, Object::Trigger, trigger_name, table_name, db),
        A::CreateView { view_name } => ddl(Verb::Create, Object::View, view_name, view_name, db),
        A::DropTable { table_name } => ddl(Verb::Drop, Object::Table, table_name, table_name, db),
        A::DropIndex {
            index_name,
            table_name,
        } => ddl(Verb::Drop, Object::Index, index_name, table_name, db),
        A::DropTrigger {
            trigger_name,
            table_name,
        } => ddl(Verb::Drop, Object::Trigger, trigger_name, table_name, db),
        A::DropView { view_name } => ddl(Verb::Drop, Object::View, view_name, view_name, db),
        // `ALTER TABLE` carries its database in the action, and the context's is then `None`.
        A::AlterTable {
            database_name,
            table_name,
        } => ddl(Verb::Alter, Object::Table, table_name, table_name, database_name),
        A::Read { table_name, .. } => dml(table_name, "a read of"),
        A::Insert { table_name } => dml(table_name, "an insert into"),
        A::Update { table_name, .. } => dml(table_name, "an update of"),
        A::Delete { table_name } => dml(table_name, "a delete from"),
        // A reindex rebuilds an index and changes no schema.
        A::Select | A::Function { .. } | A::Recursive | A::Reindex { .. } => {
            (None, Authorization::Allow)
        }
        A::CreateTempTable { table_name } => temp("CREATE TEMP TABLE", table_name),
        A::CreateTempIndex { index_name, .. } => temp("CREATE TEMP INDEX", index_name),
        A::CreateTempTrigger { trigger_name, .. } => temp("CREATE TEMP TRIGGER", trigger_name),
        A::CreateTempView { view_name } => temp("CREATE TEMP VIEW", view_name),
        A::DropTempTable { table_name } => temp("DROP TEMP TABLE", table_name),
        A::DropTempIndex { index_name, .. } => temp("DROP TEMP INDEX", index_name),
        A::DropTempTrigger { trigger_name, .. } => temp("DROP TEMP TRIGGER", trigger_name),
        A::DropTempView { view_name } => temp("DROP TEMP VIEW", view_name),
        A::Attach { filename } => refuse(format!(
            "`ATTACH '{filename}'`: a migration changes only `main`"
        )),
        A::Detach { database_name } => refuse(format!(
            "`DETACH {database_name}`: a migration changes only `main`"
        )),
        // `ALTER TABLE … ADD COLUMN` with a CHECK or NOT NULL constraint has `SQLite` verify the
        // table through `pragma_quick_check`, a read that changes nothing. Measured on exec V1.
        A::Pragma {
            pragma_name: "quick_check",
            ..
        } => (None, Authorization::Allow),
        A::Pragma { pragma_name, .. } => refuse(format!(
            "`PRAGMA {pragma_name}`: the migration runner owns the connection's pragmas"
        )),
        A::Transaction { operation } => refuse(format!(
            "a transaction's {operation:?}: the migration runner owns the transaction"
        )),
        A::Savepoint {
            operation,
            savepoint_name,
        } => refuse(format!(
            "savepoint `{savepoint_name}`'s {operation:?}: the migration runner owns the transaction"
        )),
        A::Analyze { table_name } => refuse(format!(
            "`ANALYZE {table_name}`: it creates `sqlite_stat` tables no extension owns"
        )),
        A::CreateVtable {
            table_name,
            module_name,
        } => refuse(format!(
            "`CREATE VIRTUAL TABLE {table_name} USING {module_name}`: this check does not judge a \
             virtual table's shadow tables"
        )),
        A::DropVtable {
            table_name,
            module_name,
        } => refuse(format!(
            "`DROP TABLE {table_name}` of a `{module_name}` virtual table: this check does not \
             judge a virtual table's shadow tables"
        )),
        A::Unknown { code, .. } => refuse(format!(
            "an action `SQLite` reported as code {code}, which this check does not know"
        )),
        other => refuse(format!("`{other:?}`, an action this check does not know")),
    }
}

/// The action judge: what the reported actions of `owner`'s migration `file` do that T6 refuses.
fn action_problems(
    acts: &[Act],
    owner: &str,
    file: &str,
    registry: &Registry,
    pins: &[CrossRead],
) -> BTreeSet<String> {
    let mut problems = BTreeSet::new();
    for act in acts {
        let table = fold(&act.table);
        let retirer = registry.retired_by(&table);
        // (a) A retired table: its owner's drop, in whatever spelling SQLite resolved, and nothing else.
        let own_drop =
            act.verb == Verb::Drop && act.object == Object::Table && retirer == Some(owner);
        if let Some(retirer) = retirer.filter(|_| !own_drop) {
            problems.insert(format!(
                "{file}: {act} names `{table}`, which `{retirer}` retired: the only DDL on a \
                 retired table is its owner's drop"
            ));
        } else if !own_drop {
            // (b) Ownership: a table nobody owns (a scratch table) is refused like another's.
            let table_owner = registry.owner_of(&table);
            if table_owner != Some(owner) {
                problems.insert(format!(
                    "{file}: {act} is DDL on `{table}`, which is {}'s, not {owner}'s",
                    table_owner.unwrap_or("no extension")
                ));
            }
        }
        // (c) A table a pin names is never altered or dropped.
        if act.object == Object::Table && matches!(act.verb, Verb::Alter | Verb::Drop) {
            for pin in pins
                .iter()
                .filter(|p| p.tables.iter().any(|t| fold(t) == table))
            {
                problems.insert(format!(
                    "{file}: {act} changes a table the pinned read {}::{} names: replace the read \
                     with a slot first",
                    pin.file, pin.item
                ));
            }
        }
        // (d) An index a pin forces is never dropped or re-created: a byte-identical re-create
        // leaves no diff, so only this rule sees it.
        if act.object == Object::Index && matches!(act.verb, Verb::Create | Verb::Drop) {
            let index = fold(&act.name);
            for pin in pins
                .iter()
                .filter(|p| p.indexes.iter().any(|i| fold(i) == index))
            {
                problems.insert(format!(
                    "{file}: {act} changes an index the pinned read {}::{} forces: replace the \
                     read with a slot first",
                    pin.file, pin.item
                ));
            }
        }
    }
    problems
}

/// Every schema row that differs between `before` and `after`, as (before, after).
fn changed_rows<'a>(
    before: &'a Snapshot,
    after: &'a Snapshot,
) -> Vec<(Option<&'a Row>, Option<&'a Row>)> {
    let names: BTreeSet<&String> = before.keys().chain(after.keys()).collect();
    names
        .into_iter()
        // SQLite creates it for an owner's AUTOINCREMENT table, and the legacy set made it anyway.
        .filter(|name| name.as_str() != "sqlite_sequence")
        .map(|name| (before.get(name), after.get(name)))
        .filter(|(b, a)| b != a)
        .collect()
}

/// The diff judge: what the schema rows `owner`'s migration `file` added, removed or rewrote do
/// that T6 refuses. It sees what no action reports: a rename's target, the dependants a rename
/// rewrites, and implicit drops.
fn diff_problems(
    before: &Snapshot,
    after: &Snapshot,
    owner: &str,
    file: &str,
    registry: &Registry,
    pins: &[CrossRead],
) -> BTreeSet<String> {
    let mut problems = BTreeSet::new();
    for (b, a) in changed_rows(before, after) {
        let Some(row) = a.or(b) else { continue };
        let how = match (b, a) {
            (None, _) => "adds",
            (_, None) => "removes",
            _ => "rewrites",
        };
        let what = format!("the schema row `{} {}`", row.kind, row.name);
        let tables: BTreeSet<String> = b.iter().chain(a.iter()).map(|r| fold(&r.table)).collect();
        // (e) Every row it touches is on one of its owner's tables, except a row leaving with a
        // table its owner retired and dropped here.
        for table in &tables {
            let table_owner = registry.owner_of(table);
            let retired_drop = a.is_none()
                && registry.retired_by(table) == Some(owner)
                && !after.contains_key(table);
            if table_owner != Some(owner) && !retired_drop {
                problems.insert(format!(
                    "{file}: it {how} {what} on `{table}`, which is {}'s, not {owner}'s",
                    table_owner.unwrap_or("no extension")
                ));
            }
        }
        // (f) A retired name never comes back, by a create or a rename to it.
        if let Some(a) = a {
            let names: BTreeSet<String> = [fold(&a.name), fold(&a.table)].into_iter().collect();
            for name in names {
                if let Some(retirer) = registry.retired_by(&name) {
                    problems.insert(format!(
                        "{file}: it {how} {what}, which brings back `{name}`, which `{retirer}` \
                         retired: a retired name is never re-created"
                    ));
                }
            }
        }
        // (g) A pinned table's own row, or a forced index, is never changed.
        let name = fold(&row.name);
        for pin in pins {
            if row.kind == "table" && pin.tables.iter().any(|t| fold(t) == name) {
                problems.insert(format!(
                    "{file}: it {how} {what}, a table the pinned read {}::{} names: replace the \
                     read with a slot first",
                    pin.file, pin.item
                ));
            }
            if row.kind == "index" && pin.indexes.iter().any(|i| fold(i) == name) {
                problems.insert(format!(
                    "{file}: it {how} {what}, an index the pinned read {}::{} forces: replace the \
                     read with a slot first",
                    pin.file, pin.item
                ));
            }
        }
    }
    problems
}

/// What judging one migration found.
struct Verdict {
    /// Whether `SQLite` applied it: false when the authorizer denied an action or it failed.
    applied: bool,
    problems: BTreeSet<String>,
    /// How many schema rows it added, removed or rewrote.
    changed: usize,
}

/// Judge `owner`'s migration `file` on `conn`, inside `SAVEPOINT t6`: kept when `keep` and it
/// applied, rolled back otherwise.
fn judged(
    conn: &mut rusqlite::Connection,
    migration: (&str, &str, &str),
    registry: &Registry,
    pins: &[CrossRead],
    keep: bool,
) -> Verdict {
    use rusqlite::hooks::{AuthContext, Authorization};
    let (owner, file, sql) = migration;
    let before = snapshot(conn);
    // Issued before the authorizer is set, which would deny it.
    conn.execute_batch("SAVEPOINT t6").unwrap();
    let sink: std::sync::Arc<std::sync::Mutex<Vec<Seen>>> = std::sync::Arc::default();
    let hook = std::sync::Arc::clone(&sink);
    conn.authorizer(Some(move |ctx: AuthContext<'_>| {
        let (seen, verdict) = classify(&ctx);
        if let Some(seen) = seen {
            hook.lock().unwrap().push(seen);
        }
        verdict
    }))
    .unwrap();
    let applied = conn.execute_batch(sql);
    conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
        .unwrap();
    let after = snapshot(conn);
    let seen = std::mem::take(&mut *sink.lock().unwrap());

    let mut acts = Vec::new();
    let mut problems = BTreeSet::new();
    for s in seen {
        match s {
            Seen::Act(act) => acts.push(act),
            Seen::Refused(what) => {
                problems.insert(format!("{file}: denied {what}"));
            }
        }
    }
    let verdict = if let Err(e) = applied {
        if problems.is_empty() {
            problems.insert(format!("{file}: SQLite refused it: {e}"));
        }
        Verdict {
            applied: false,
            problems,
            changed: 0,
        }
    } else {
        problems.extend(action_problems(&acts, owner, file, registry, pins));
        problems.extend(diff_problems(&before, &after, owner, file, registry, pins));
        Verdict {
            applied: true,
            problems,
            changed: changed_rows(&before, &after).len(),
        }
    };
    if !(keep && verdict.applied) {
        conn.execute_batch("ROLLBACK TO t6").unwrap();
    }
    conn.execute_batch("RELEASE t6").unwrap();
    verdict
}

/// Where a fixture's database stands.
enum At {
    /// After every migration.
    Head,
    /// Just before the migration file named, so a fixture can stand in for it.
    Before(&'static str),
}

/// What T6 found replaying the migrations the open runs.
struct Replay {
    /// The database the fresh-order pass built.
    conn: rusqlite::Connection,
    /// The schema once the frozen legacy set has run: what exists in every database whatever its
    /// registry.
    legacy_schema: Snapshot,
    /// How many legacy migrations ran, unjudged.
    legacy: usize,
    /// How many non-legacy migrations the fresh-order pass judged.
    judged: usize,
    problems: BTreeSet<String>,
}

/// A raw in-memory connection with foreign keys off, as the runner holds them. Not through `Db`:
/// the authorizer needs `&mut Connection`, and `Db` owns its connection on the writer thread.
fn replay_connection() -> rusqlite::Connection {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch("PRAGMA foreign_keys = OFF;").unwrap();
    conn
}

/// [`replay_sequence`] over the migrations `registry`'s open runs ([`crate::migrate::sequence`]).
fn replay(registry: &Registry, pins: &[CrossRead]) -> Replay {
    replay_sequence(&crate::migrate::sequence(registry), registry, pins)
}

/// Judge every non-legacy migration of `sequence` in both orders a database runs it in. A legacy
/// migration runs unjudged.
///
/// - **Fresh order:** the whole sequence in run order, as a new database is opened.
/// - **Upgrade order:** for each owner O, every other sequence at head and then O's own, as a
///   database opened by an older build meets O's newer migrations. Only here does a migration
///   meet objects a sequence that runs after it creates, and `SQLite` reports nothing for a
///   `DROP … IF EXISTS` of a missing object, so a fresh-order pass alone lets a kernel migration
///   drop an extension's table on every upgraded database.
fn replay_sequence(sequence: &[Planned], registry: &Registry, pins: &[CrossRead]) -> Replay {
    let mut conn = replay_connection();
    let mut legacy_schema = None;
    let (mut legacy, mut judged_count) = (0, 0);
    let mut problems = BTreeSet::new();
    for m in sequence {
        if m.legacy {
            conn.execute_batch(&m.sql)
                .unwrap_or_else(|e| panic!("legacy {}: {e}", m.file));
            legacy += 1;
            continue;
        }
        legacy_schema.get_or_insert_with(|| snapshot(&conn));
        let verdict = judged(&mut conn, (m.owner, &m.file, &m.sql), registry, pins, true);
        judged_count += 1;
        problems.extend(verdict.problems);
    }
    let legacy_schema = legacy_schema.unwrap_or_else(|| snapshot(&conn));

    let mut owners: Vec<&str> = Vec::new();
    for m in sequence.iter().filter(|m| !m.legacy) {
        if !owners.contains(&m.owner) {
            owners.push(m.owner);
        }
    }
    for owner in owners {
        let mut upgraded = replay_connection();
        for m in sequence.iter().filter(|m| m.legacy) {
            upgraded.execute_batch(&m.sql).unwrap();
        }
        for m in sequence.iter().filter(|m| !m.legacy && m.owner != owner) {
            // A migration that cannot run before `owner`'s newer ones needs them, so no
            // database holds that state: it is left out, not judged.
            upgraded.execute_batch("SAVEPOINT other").unwrap();
            if upgraded.execute_batch(&m.sql).is_err() {
                upgraded.execute_batch("ROLLBACK TO other").unwrap();
            }
            upgraded.execute_batch("RELEASE other").unwrap();
        }
        for m in sequence.iter().filter(|m| !m.legacy && m.owner == owner) {
            let verdict = judged(
                &mut upgraded,
                (m.owner, &m.file, &m.sql),
                registry,
                pins,
                true,
            );
            problems.extend(
                verdict
                    .problems
                    .into_iter()
                    .map(|p| format!("{p} (upgrade order: every other sequence at head)")),
            );
        }
    }
    Replay {
        conn,
        legacy_schema,
        legacy,
        judged: judged_count,
        problems,
    }
}

/// One test's database, migrated to `At` once, on which each fixture case is judged and rolled
/// back. The migrations before it are the ones [`replay`] judges; here they only run.
struct Bench {
    conn: rusqlite::Connection,
    registry: std::sync::Arc<Registry>,
}

impl Bench {
    fn at(stop: &At) -> Self {
        let registry = registry();
        let conn = replay_connection();
        for m in crate::migrate::sequence(&registry) {
            if matches!(stop, At::Before(file) if m.file == *file) {
                break;
            }
            conn.execute_batch(&m.sql)
                .unwrap_or_else(|e| panic!("{}: {e}", m.file));
        }
        Self { conn, registry }
    }

    /// Judge `sql` as `owner`'s migration `file`, then roll it back.
    fn judge(&mut self, owner: &str, file: &str, sql: &str, pins: &[CrossRead]) -> Verdict {
        judged(
            &mut self.conn,
            (owner, file, sql),
            &self.registry,
            pins,
            false,
        )
    }

    /// [`Bench::judge`], asserting `SQLite` applied it, so a refusal is the rule's and never a
    /// syntax error's.
    fn problems(
        &mut self,
        owner: &str,
        file: &str,
        sql: &str,
        pins: &[CrossRead],
    ) -> BTreeSet<String> {
        let verdict = self.judge(owner, file, sql, pins);
        assert!(verdict.applied, "{sql}: {:?}", verdict.problems);
        verdict.problems
    }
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
/// reads, judged by what `SQLite` reports it doing. The fixtures below show what each rule refuses.
#[test]
fn every_non_legacy_migration_touches_only_its_owners_tables() {
    let replay = replay(&registry(), CROSS_READS);
    assert!(
        replay.problems.is_empty(),
        "{}",
        replay
            .problems
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
    assert_eq!(replay.legacy, 66, "the exemption is the frozen pin");
    assert!(
        replay.judged >= 11,
        "only {} migrations were judged: the pass must not be vacuous",
        replay.judged
    );
}

/// T6 fixture: a `DROP … IF EXISTS` of another owner's object that a later sequence creates
/// reports nothing in fresh order, where the object does not exist yet, and drops it on every
/// upgraded database. Judged at its real place in the real pass, the upgrade order refuses it:
/// a kernel migration against exec's table and index, and an earlier-registered extension's
/// (work's) against a later one's (exec's) table.
#[test]
fn a_drop_if_exists_of_a_later_sequences_object_is_refused() {
    let registry = registry();
    let mut sequence = crate::migrate::sequence(&registry);
    let after_last = |sequence: &[Planned], owner: &str| {
        sequence.iter().rposition(|m| m.owner == owner).unwrap() + 1
    };
    let at = after_last(&sequence, "kernel");
    sequence.insert(
        at,
        Planned {
            owner: "kernel",
            file: "V070__x.sql".to_owned(),
            sql: "DROP TABLE IF EXISTS operator_notices;\n\
                  DROP INDEX IF EXISTS idx_exec_requests_created;"
                .to_owned(),
            legacy: false,
        },
    );
    let at = after_last(&sequence, "work");
    assert!(
        at < after_last(&sequence, "exec"),
        "work's sequence runs before exec's"
    );
    sequence.insert(
        at,
        Planned {
            owner: "work",
            file: "work/V002__x.sql".to_owned(),
            sql: "DROP TABLE IF EXISTS operator_notices;".to_owned(),
            legacy: false,
        },
    );
    let problems = replay_sequence(&sequence, &registry, CROSS_READS).problems;
    for want in [
        "V070__x.sql: `DROP TABLE operator_notices` is DDL on `operator_notices`, which is exec's, \
         not kernel's",
        "V070__x.sql: `DROP INDEX idx_exec_requests_created` is DDL on `exec_requests`, which is \
         exec's, not kernel's",
        "work/V002__x.sql: `DROP TABLE operator_notices` is DDL on `operator_notices`, which is \
         exec's, not work's",
    ] {
        assert!(
            problems.iter().any(|p| p.starts_with(want)),
            "{want}: {problems:#?}"
        );
    }
}

/// T6: the replay is the open. Its schema at head is the one `Db::open_in_memory` builds, the
/// migration histories aside, so a replay that drifts from the real open fails by name.
#[test]
fn the_replay_reaches_the_schema_the_open_builds() {
    let replay = replay(&registry(), CROSS_READS);
    let db = crate::Db::open_in_memory().unwrap();
    let opened: Snapshot = db
        .read(|c| Ok(snapshot(c)))
        .unwrap()
        .into_iter()
        .filter(|(_, r)| {
            r.table != "refinery_schema_history"
                && !r.table.starts_with(crate::extension::HISTORY_PREFIX)
        })
        .collect();
    let head = snapshot(&replay.conn);
    let drift = changed_rows(&opened, &head);
    assert!(drift.is_empty(), "(open, replay): {drift:#?}");
    assert!(
        head.contains_key("vector_provenance"),
        "the replay reached head"
    );
}

/// T6: the frozen legacy set is the kernel sequence's first migrations, which the replay's
/// legacy snapshot assumes.
#[test]
fn legacy_is_the_kernel_sequences_prefix() {
    let legacy: Vec<&str> = crate::extension::tests::LEGACY
        .lines()
        .filter_map(|l| l.split_once("  ").map(|(_, n)| n))
        .collect();
    assert_eq!(legacy.len(), 66);
    let sequence = crate::migrate::sequence(&registry());
    let (head, rest) = sequence.split_at(legacy.len());
    assert_eq!(
        head.iter().map(|m| m.file.as_str()).collect::<Vec<_>>(),
        legacy
    );
    assert!(head.iter().all(|m| m.legacy && m.owner == "kernel"));
    assert!(rest.iter().all(|m| !m.legacy));
}

/// T6 fixture: a kernel V070 creating an index on an exec table is domain DDL; the same migration
/// on a kernel table passes.
#[test]
fn a_kernel_migration_indexing_a_domain_table_is_refused() {
    let mut bench = Bench::at(&At::Head);
    let bad = "CREATE INDEX idx_exec_requests_kind ON exec_requests (kind);";
    let problems = bench.problems("kernel", "V070__x.sql", bad, CROSS_READS);
    assert!(
        problems
            .iter()
            .any(|p| p.contains("which is exec's, not kernel's")),
        "{problems:?}"
    );
    let good = "CREATE INDEX idx_items_kind_uid ON items (kind, uid);";
    let problems = bench.problems("kernel", "V070__x.sql", good, CROSS_READS);
    assert!(problems.is_empty(), "{problems:?}");
}

/// T6 fixture: exec altering a table a pinned read names is refused, naming the read; without the
/// pin it passes.
#[test]
fn an_extension_altering_a_pinned_table_is_refused_naming_the_read() {
    let mut bench = Bench::at(&At::Head);
    let sql = "ALTER TABLE exec_requests ADD COLUMN t6_note TEXT;";
    let problems = bench.problems("exec", "exec/V005__x.sql", sql, CROSS_READS);
    // Each judge names the read: the action, and the rewritten row.
    for want in [
        "`ALTER TABLE exec_requests` changes a table the pinned read timeline.rs::exec_sql names",
        "rewrites the schema row `table exec_requests`, a table the pinned read \
         timeline.rs::exec_sql names",
    ] {
        assert!(
            problems.iter().any(|p| p.contains(want)),
            "{want}: {problems:?}"
        );
    }
    let unpinned: Vec<CrossRead> = CROSS_READS
        .iter()
        .filter(|p| !p.tables.contains(&"exec_requests"))
        .map(copy)
        .collect();
    let problems = bench.problems("exec", "exec/V005__x.sql", sql, &unpinned);
    assert!(problems.is_empty(), "{problems:?}");
}

/// T6 fixture: exec dropping or re-creating an index a pin forces is refused, naming the read;
/// without the pin it passes. A byte-identical drop and re-create leaves no schema diff, so only
/// the reported actions see it.
#[test]
fn an_extension_changing_a_forced_index_is_refused_naming_the_read() {
    let mut bench = Bench::at(&At::Head);
    let stored = snapshot(&bench.conn)["idx_exec_requests_task"]
        .sql
        .clone()
        .unwrap();
    let identical = format!("DROP INDEX idx_exec_requests_task;\n{stored};");
    let unpinned: Vec<CrossRead> = CROSS_READS
        .iter()
        .filter(|p| p.item != "IDLE_RUNS_SQL")
        .map(copy)
        .collect();
    for sql in [
        "DROP INDEX idx_exec_requests_task;",
        "DROP INDEX IF EXISTS idx_exec_requests_task;\n\
         CREATE INDEX idx_exec_requests_task ON exec_requests (task_id, created_at);",
        identical.as_str(),
    ] {
        let problems = bench.problems("exec", "exec/V005__x.sql", sql, CROSS_READS);
        assert!(
            problems
                .iter()
                .any(|p| p.contains("work_state.rs::IDLE_RUNS_SQL")),
            "{sql}: {problems:?}"
        );
        let problems = bench.problems("exec", "exec/V005__x.sql", sql, &unpinned);
        assert!(problems.is_empty(), "{sql}: {problems:?}");
    }
    // Each judge names the read: the reported drop, and the removed row.
    let problems = bench.problems(
        "exec",
        "exec/V005__x.sql",
        "DROP INDEX idx_exec_requests_task;",
        CROSS_READS,
    );
    for want in [
        "`DROP INDEX idx_exec_requests_task` changes an index the pinned read \
         work_state.rs::IDLE_RUNS_SQL forces",
        "removes the schema row `index idx_exec_requests_task`, an index the pinned read \
         work_state.rs::IDLE_RUNS_SQL forces",
    ] {
        assert!(
            problems.iter().any(|p| p.contains(want)),
            "{want}: {problems:?}"
        );
    }
    let verdict = bench.judge("exec", "exec/V005__x.sql", &identical, CROSS_READS);
    assert_eq!(verdict.changed, 0, "the identical re-create leaves no diff");
    assert!(!verdict.problems.is_empty());
}

/// T6 fixture: an index named in other letters, or schema-qualified, is the same index to
/// `SQLite`, so it is judged as itself: each spelling is refused exactly as the exact one is.
#[test]
fn an_index_in_any_spelling_is_judged_as_itself() {
    let mut bench = Bench::at(&At::Head);
    for (owner, file) in [("kernel", "V070__x.sql"), ("exec", "exec/V005__x.sql")] {
        let exact = bench.problems(
            owner,
            file,
            "DROP INDEX idx_exec_requests_task;",
            CROSS_READS,
        );
        if owner == "kernel" {
            assert!(
                exact
                    .iter()
                    .any(|p| p.contains("which is exec's, not kernel's")),
                "{exact:?}"
            );
        } else {
            assert!(
                exact
                    .iter()
                    .all(|p| p.contains("work_state.rs::IDLE_RUNS_SQL"))
                    && !exact.is_empty(),
                "{exact:?}"
            );
        }
        for sql in [
            "DROP INDEX IDX_EXEC_REQUESTS_TASK;",
            "DROP INDEX main.idx_exec_requests_task;",
            "DROP INDEX IF EXISTS \"Idx_Exec_Requests_Task\";",
        ] {
            let problems = bench.problems(owner, file, sql, CROSS_READS);
            assert_eq!(problems, exact, "{owner} {sql}");
        }
        let temp = bench.judge(
            owner,
            file,
            "DROP INDEX temp.idx_exec_requests_task;",
            CROSS_READS,
        );
        assert!(!temp.applied, "{owner}: {:?}", temp.problems);
        assert!(
            temp.problems
                .iter()
                .any(|p| p.contains("SQLite refused it")),
            "{owner}: {:?}",
            temp.problems
        );
    }
}

/// T6 fixture: a table its owner retired allows only that owner's drop, in any spelling `SQLite`
/// resolves to it. Its `CREATE`, an `ALTER`, an index on it, a `RENAME TO` it, and a drop of it by
/// another owner are all refused.
#[test]
fn a_retired_table_allows_only_its_owners_drop() {
    let registry = registry();
    assert_eq!(registry.retired_by("vector_sources"), Some("kernel"));
    let mut bench = Bench::at(&At::Before("V069__vector_provenance_per_table.sql"));
    for sql in [
        "DROP TABLE vector_sources;",
        "drop table if exists vector_sources;",
        "DROP TABLE\n    vector_sources",
        "DROP TABLE \"vector_sources\";",
        "DROP TABLE Vector_Sources;",
    ] {
        let problems = bench.problems("kernel", "V069__x.sql", sql, CROSS_READS);
        assert!(problems.is_empty(), "{sql}: {problems:?}");
    }
    for (owner, sql) in [
        ("kernel", "ALTER TABLE vector_sources ADD COLUMN x TEXT;"),
        ("kernel", "CREATE INDEX idx_x ON vector_sources (seq);"),
        ("exec", "DROP TABLE vector_sources;"),
    ] {
        let problems = bench.problems(owner, "V069__x.sql", sql, CROSS_READS);
        assert!(
            problems
                .iter()
                .any(|p| p.contains("which `kernel` retired")),
            "{owner}: {sql}: {problems:?}"
        );
    }
    let mut bench = Bench::at(&At::Head);
    for sql in [
        "CREATE TABLE vector_sources (id INTEGER);",
        "CREATE TABLE IF NOT EXISTS vector_sources (id INTEGER);",
        "CREATE TABLE Vector_Sources (id INTEGER);",
    ] {
        let problems = bench.problems("kernel", "V070__x.sql", sql, CROSS_READS);
        assert!(
            problems
                .iter()
                .any(|p| p.contains("which `kernel` retired")),
            "{sql}: {problems:?}"
        );
    }
    // No action names the target of a rename: the diff's rule sees it come back.
    let sql = "ALTER TABLE vector_provenance RENAME TO vector_sources;";
    let problems = bench.problems("kernel", "V070__x.sql", sql, CROSS_READS);
    assert!(
        problems
            .iter()
            .any(|p| p.contains("brings back `vector_sources`")),
        "{problems:?}"
    );
}

/// T6 fixture: a `RENAME TO` is judged by its target, which only the schema diff shows, so a
/// migration cannot rename its own table onto a name it does not own; renaming its own column
/// passes.
#[test]
fn a_rename_onto_another_owners_table_is_refused() {
    let mut bench = Bench::at(&At::Head);
    let sql = "ALTER TABLE vector_provenance RENAME TO provenance_v2;";
    let problems = bench.problems("kernel", "V070__x.sql", sql, CROSS_READS);
    assert!(
        problems
            .iter()
            .any(|p| p.contains("`provenance_v2`, which is no extension's, not kernel's")),
        "{problems:?}"
    );
    let own = "ALTER TABLE vector_provenance RENAME COLUMN seq TO written;";
    let problems = bench.problems("kernel", "V070__x.sql", own, CROSS_READS);
    assert!(problems.is_empty(), "{problems:?}");
}

/// T6 unit: a rename that rewrites another owner's trigger is refused, naming the trigger and its
/// owner, though no action reported touching it.
#[test]
fn a_rename_rewriting_another_owners_trigger_is_refused() {
    let row = |kind: &str, name: &str, table: &str, sql: &str| {
        (
            name.to_owned(),
            Row {
                kind: kind.to_owned(),
                name: name.to_owned(),
                table: table.to_owned(),
                sql: Some(sql.to_owned()),
            },
        )
    };
    let before: Snapshot = [
        row(
            "table",
            "items",
            "items",
            "CREATE TABLE items (id INTEGER, kind TEXT)",
        ),
        row(
            "trigger",
            "exec_t",
            "exec_requests",
            "CREATE TRIGGER exec_t AFTER INSERT ON exec_requests BEGIN SELECT kind FROM items; END",
        ),
    ]
    .into_iter()
    .collect();
    let after: Snapshot = [
        row(
            "table",
            "items",
            "items",
            "CREATE TABLE items (id INTEGER, sort TEXT)",
        ),
        row(
            "trigger",
            "exec_t",
            "exec_requests",
            "CREATE TRIGGER exec_t AFTER INSERT ON exec_requests BEGIN SELECT sort FROM items; END",
        ),
    ]
    .into_iter()
    .collect();
    let problems = diff_problems(
        &before,
        &after,
        "kernel",
        "V070__x.sql",
        &registry(),
        CROSS_READS,
    );
    assert_eq!(
        problems.into_iter().collect::<Vec<_>>(),
        ["V070__x.sql: it rewrites the schema row `trigger exec_t` on `exec_requests`, which is \
          exec's, not kernel's"]
    );
}

/// T6 fixture: the open finding's inputs, a `--` inside a string and one inside a block comment,
/// used to hide a foreign drop from the text reader. `SQLite` reports the drop it will run.
#[test]
fn a_foreign_drop_hidden_from_text_is_refused() {
    let mut bench = Bench::at(&At::Head);
    for sql in [
        "SELECT '--'; DROP TABLE exec_requests;",
        "/* --x */ DROP TABLE exec_requests;",
        "DROP/**/TABLE exec_requests",
        "DROP TABLE [exec_requests]",
    ] {
        let problems = bench.problems("kernel", "V070__x.sql", sql, CROSS_READS);
        assert!(
            problems.iter().any(|p| p.contains(
                "`DROP TABLE exec_requests` is DDL on `exec_requests`, which is exec's, not kernel's"
            )),
            "{sql}: {problems:?}"
        );
    }
}

/// T6 fixture: what the check cannot judge is denied before it runs, and leaves the schema as it
/// was.
#[test]
fn what_sqlite_cannot_be_trusted_with_is_denied() {
    let mut bench = Bench::at(&At::Head);
    for sql in [
        "CREATE TEMP TABLE t(x);",
        "CREATE TABLE temp.t(x);",
        "ATTACH ':memory:' AS aux;",
        "PRAGMA foreign_keys = ON;",
        "BEGIN; COMMIT;",
        "SAVEPOINT s;",
        "ANALYZE;",
        "CREATE VIRTUAL TABLE f USING fts5(a);",
    ] {
        let before = snapshot(&bench.conn);
        let verdict = bench.judge("kernel", "V070__x.sql", sql, CROSS_READS);
        assert!(!verdict.applied, "{sql}");
        assert!(
            verdict.problems.iter().any(|p| p.contains(": denied ")),
            "{sql}: {:?}",
            verdict.problems
        );
        assert_eq!(snapshot(&bench.conn), before, "{sql}");
    }
    let fks: i64 = bench
        .conn
        .query_row("PRAGMA foreign_keys", [], |r| r.get(0))
        .unwrap();
    assert_eq!(fks, 0, "the denied pragma never ran");
}

/// T6 unit: the authorizer fails closed on an action it does not know, and tells `main` from the
/// other databases.
#[test]
fn classify_refuses_an_unknown_action() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    let ctx = |action, database_name| AuthContext {
        action,
        database_name,
        accessor: None,
    };
    let unknown = ctx(
        AuthAction::Unknown {
            code: 0,
            arg1: None,
            arg2: None,
        },
        None,
    );
    assert!(matches!(
        classify(&unknown),
        (Some(Seen::Refused(_)), Authorization::Deny)
    ));
    let create = |db| ctx(AuthAction::CreateTable { table_name: "t" }, Some(db));
    assert!(matches!(
        classify(&create("main")),
        (
            Some(Seen::Act(Act {
                verb: Verb::Create,
                object: Object::Table,
                ..
            })),
            Authorization::Allow
        )
    ));
    assert!(matches!(
        classify(&create("aux")),
        (Some(Seen::Refused(_)), Authorization::Deny)
    ));
    let bookkeeping = ctx(
        AuthAction::Update {
            table_name: "sqlite_temp_master",
            column_name: "sql",
        },
        Some("temp"),
    );
    assert!(matches!(
        classify(&bookkeeping),
        (None, Authorization::Allow)
    ));
    let foreign = ctx(AuthAction::Insert { table_name: "t" }, Some("temp"));
    assert!(matches!(
        classify(&foreign),
        (Some(Seen::Refused(_)), Authorization::Deny)
    ));
}

/// T6 fixture: an owner's drop takes the table's indexes with it, which no action reports and the
/// diff allows.
#[test]
fn an_owners_implicit_drops_pass() {
    let mut bench = Bench::at(&At::Head);
    assert!(snapshot(&bench.conn).contains_key("idx_vector_provenance_seq"));
    let verdict = bench.judge(
        "kernel",
        "V070__x.sql",
        "DROP TABLE vector_provenance;",
        CROSS_READS,
    );
    assert!(
        verdict.applied && verdict.problems.is_empty(),
        "{:?}",
        verdict.problems
    );
    assert!(
        verdict.changed >= 2,
        "the table and its index left: {}",
        verdict.changed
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
