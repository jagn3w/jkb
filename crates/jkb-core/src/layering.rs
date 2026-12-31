//! The future crate graph, held while jkb-core is still one crate (T6 and T7 of the kernel split).
//!
//! **T7 `layering`.** Every module `lib.rs` declares is placed at a level ([`PLACED`]), and
//! production code may name only its own level or lower:
//!
//! - **code edges:** every `crate::<module>` path, grouped imports included and comments
//!   stripped, points at the same level or lower; the only exceptions are the in-tree defaults of
//!   `Db::open` and `Db::open_in_memory` ([`ALLOWED`]), which S1 cuts;
//! - **SQL edges, where:** a production string literal that contains, as a whole word (ASCII case
//!   folded), the name of a table owned above its level (read from the live registry) or of an
//!   index on one is a cross-layer read, refused unless it lies in a pinned read of
//!   [`CROSS_READS`]. This scan reads no SQL, so it cannot be lexed around: it only finds where a
//!   pin is needed.
//! - **SQL edges, what:** what a pinned read does is what `SQLite` reports preparing it. Each pin
//!   supplies the statements its item runs, as production assembles them; each is prepared (never
//!   stepped) on a head database under an authorizer that records the tables it reads and writes
//!   and denies every other action, and an index it forces is one whose drop makes it fail to
//!   prepare. A pin writes no table above its level; it lists exactly the higher-owned tables its
//!   statements read and the indexes on them they force (a stale pin fails too); its statements
//!   hold every literal of its item that mentions one; and it reads only tables, and forces only
//!   indexes, that the frozen legacy migrations created.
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
//! The body of a view or trigger it adds or rewrites reads and writes only tables owned at its
//! owner's level or lower; `SQLite` reports no body action at `CREATE`, so each is judged by
//! preparing statements that use it; one that does not prepare (it names what does not exist
//! yet), and a trigger none of them fires, is refused.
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
    ("repo_file", Distribution, TestOnly),
    ("crates_scan", Distribution, TestOnly),
    ("manifest_dir_tests", Distribution, TestOnly),
    ("layering", Distribution, TestOnly),
];

/// The only upward code edges: the in-tree defaults of the two `Db` opens, which S1 cuts with
/// these entries. `(file, enclosing item)`.
const ALLOWED: &[(&str, &str)] = &[("store.rs", "Db::open"), ("store.rs", "Db::open_in_memory")];

/// What builds a pin's statements.
type Statements = fn() -> Vec<String>;

/// A production statement that reads tables owned above its level, pinned by name.
struct CrossRead {
    /// The file, from `src/`.
    file: &'static str,
    /// The enclosing fn (`Type::fn` for a method) or const, never a line number.
    item: &'static str,
    /// The higher-owned tables it names.
    tables: &'static [&'static str],
    /// The indexes it forces through `INDEXED BY`, each on one of `tables`.
    indexes: &'static [&'static str],
    /// Every statement `item` runs, built by calling the production const or fn once per variant,
    /// from the enum's own `every()` where the item takes one, so `SQLite` is handed the very text
    /// production prepares and a new variant needs no edit here.
    statements: Statements,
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
        item: "END_OPEN_SUBAGENTS_SQL",
        tables: &["exec_delivery", "exec_requests"],
        indexes: &[],
        statements: || {
            let sql = crate::claude_session::END_OPEN_SUBAGENTS_SQL; // harness-leak: its statement
            vec![sql.to_owned()]
        },
        why: "one UNION of a session's agents: bindings, filed requests, activity",
    },
    CrossRead {
        file: "timeline.rs",
        item: "exec_sql",
        tables: &["exec_requests"],
        indexes: &[],
        statements: || {
            use crate::timeline::{exec_sql, Rows};
            Rows::every().into_iter().map(exec_sql).collect()
        },
        why: "the timeline's Exec source, a windowed statement per source by design",
    },
    CrossRead {
        file: "timeline/summary.rs",
        item: "FILED_AGENTS_SQL",
        tables: &["exec_requests", "exec_delivery"],
        indexes: &[],
        statements: || vec![crate::timeline::FILED_AGENTS_SQL.to_owned()],
        why: "the subagents that filed requests",
    },
    CrossRead {
        file: "timeline/summary.rs",
        item: "ACTIVITY_RUNS_SQL",
        tables: &["exec_requests", "exec_delivery"],
        indexes: &[],
        statements: || vec![crate::timeline::ACTIVITY_RUNS_SQL.to_owned()],
        why: "the cards' run index: one grouped read for every card",
    },
    CrossRead {
        file: "trace/fold.rs",
        item: "run_requests_sql",
        tables: &["exec_requests"],
        indexes: &[],
        statements: || {
            use crate::trace::fold::{run_requests_sql, RunFilter};
            RunFilter::every()
                .into_iter()
                .map(run_requests_sql)
                .collect()
        },
        why: "the trace's run-request spans",
    },
    CrossRead {
        file: "work_state.rs",
        item: "RUNNING_RUNS_SQL",
        tables: &["exec_requests"],
        indexes: &["idx_exec_requests_running_task"],
        statements: || vec![crate::work_state::RUNNING_RUNS_SQL.to_owned()],
        why: "running requests as work evidence, an arm of the one-pass evidence read",
    },
    CrossRead {
        file: "work_state.rs",
        item: "IDLE_RUNS_SQL",
        tables: &["exec_requests"],
        indexes: &["idx_exec_requests_task"],
        statements: || vec![crate::work_state::IDLE_RUNS_SQL.to_owned()],
        why: "an arm of the one UNION ALL of a task's newest activity",
    },
    CrossRead {
        file: "workflow/store.rs",
        item: "BUILDING_SINCE_SQL",
        tables: &["claude_subagent_activity"], // harness-leak: a sessions table, pinned by name
        indexes: &[],
        statements: || vec![crate::workflow::store::BUILDING_SINCE_SQL.to_owned()],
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

/// The registry the real database is opened with.
fn registry() -> std::sync::Arc<Registry> {
    crate::in_tree_registry().unwrap()
}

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

/// What a name in the schema is, for the mention scan.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Mention {
    Table,
    /// An index, on the table named.
    Index {
        table: String,
    },
}

/// What the scan knows of the schema: every owned table, and every index on one, by folded name,
/// with the level of the table's owner.
struct Schema {
    names: BTreeMap<String, (Layer, Mention)>,
}

impl Schema {
    /// The registry's owners' tables, and the index rows of `head` on them.
    fn new(registry: &Registry, head: &Snapshot) -> Self {
        let mut names = BTreeMap::new();
        for extension in registry.extensions() {
            let level = layer_of_extension(extension.name);
            for table in extension.tables {
                names.insert(fold(table.name), (level, Mention::Table));
            }
        }
        for row in head.values().filter(|r| r.kind == "index") {
            let table = fold(&row.table);
            if let Some((level, Mention::Table)) = names.get(&table).cloned() {
                names.insert(fold(&row.name), (level, Mention::Index { table }));
            }
        }
        Self { names }
    }

    /// The schema of a head database: [`Bench::at`] `Head`'s.
    fn head(bench: &Bench) -> Self {
        Self::new(&bench.registry, &snapshot(&bench.conn))
    }

    /// The level of table `name` (folded), if an extension owns it.
    fn table_level(&self, name: &str) -> Option<Layer> {
        match self.names.get(name) {
            Some((level, Mention::Table)) => Some(*level),
            _ => None,
        }
    }

    /// The level of index `name` (folded), if it is on an owned table.
    fn index_level(&self, name: &str) -> Option<Layer> {
        match self.names.get(name) {
            Some((level, Mention::Index { .. })) => Some(*level),
            _ => None,
        }
    }
}

/// The words of `text`: its `[A-Za-z0-9_]+` runs, ASCII case folded. No grammar.
fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .map(fold)
        .collect()
}

/// The words of each piece of `text` between `{…}` placeholders, so a `format!` literal can be
/// found in the statement it is spliced into.
fn pieces(text: &str) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    let mut rest = text;
    loop {
        let Some(open) = rest.find('{') else {
            out.push(words(rest));
            break;
        };
        out.push(words(&rest[..open]));
        let Some(close) = rest[open..].find('}') else {
            break;
        };
        rest = &rest[open + close + 1..];
    }
    out.retain(|p| !p.is_empty());
    out
}

/// Whether `piece` occurs in `statement` as a contiguous word sequence: containment, not a
/// reading of SQL, so whitespace, escapes and line continuations cannot make it drift.
fn holds(statement: &[String], piece: &[String]) -> bool {
    piece.is_empty() || statement.windows(piece.len()).any(|w| w == piece)
}

/// One literal of a pinned item that mentions a higher-owned name.
#[derive(Debug, Clone)]
struct Mentioned {
    line: usize,
    /// The higher-owned tables and indexes it names, folded.
    names: BTreeSet<String>,
    /// Its word sequences between `{…}` placeholders.
    pieces: Vec<Vec<String>>,
}

/// What the mention scan found in each pinned item, by `(file, item)`.
type PinMentions = BTreeMap<(&'static str, &'static str), Vec<Mentioned>>;

/// The mention scan of one production file at level `here`: a literal naming a table owned above
/// `here`, or an index on one, is an unpinned cross-layer read unless it lies in an item `pins`
/// names, whose mentions are recorded into `mentions` for the pin judge. It reads no SQL.
fn sql_problems(
    rel: &str,
    here: Layer,
    source: &Source,
    items: &[(usize, usize, String)],
    schema: &Schema,
    pins: &[CrossRead],
    mentions: &mut PinMentions,
) -> Vec<String> {
    let mut problems = Vec::new();
    for (at, text) in &source.strings {
        let item = Source::item_at(items, *at).unwrap_or("");
        let pin = pins.iter().find(|r| r.file == rel && r.item == item);
        let line = source.line_of(*at);
        let mut higher = BTreeSet::new();
        for word in words(text).into_iter().collect::<BTreeSet<_>>() {
            let Some((to, mention)) = schema.names.get(&word) else {
                continue;
            };
            if *to <= here {
                continue;
            }
            if pin.is_none() {
                problems.push(match mention {
                    Mention::Table => format!(
                        "{rel}:{line}: {here:?} SQL names `{word}`, which is {to:?}: an unpinned \
                         cross-layer read"
                    ),
                    Mention::Index { table } => format!(
                        "{rel}:{line}: {here:?} SQL forces `{word}` on `{table}`, which is \
                         {to:?}: an unpinned cross-layer read"
                    ),
                });
            }
            higher.insert(word);
        }
        if let Some(pin) = pin.filter(|_| !higher.is_empty()) {
            mentions
                .entry((pin.file, pin.item))
                .or_default()
                .push(Mentioned {
                    line,
                    names: higher,
                    pieces: pieces(text),
                });
        }
    }
    problems
}

/// The level a production file `rel` is placed at, or `None` when its module is not placed.
fn level_of_file(rel: &str) -> Option<(Layer, Build)> {
    let module = module_of(rel);
    if module == "lib" {
        Some((Distribution, Production))
    } else {
        placed(module)
    }
}

/// The layering scan of the tree `src` (the crate's `src/`) against `pins`: its problems, and what
/// it found in each pinned item.
fn scan(src: &Path, schema: &Schema, pins: &[CrossRead]) -> (Vec<String>, PinMentions) {
    let lib_raw = std::fs::read_to_string(src.join("lib.rs")).unwrap();
    let lib = Source::lex(&lib_raw);
    let mut problems = placement_problems(&lib_declarations(&lib_raw));
    let reexports = reexports(&lib);
    let level = |name: &str| -> Option<Layer> {
        placed(name)
            .map(|(l, _)| l)
            .or_else(|| reexports.get(name).and_then(|m| placed(m)).map(|(l, _)| l))
    };
    let mut files = Vec::new();
    sources(src, src, &mut files);
    files.sort();
    let mut mentions = PinMentions::new();
    for (rel, raw) in &files {
        if is_test_file(rel) {
            continue;
        }
        let Some((here, build)) = level_of_file(rel) else {
            problems.push(format!("{rel}: module `{}` is not placed", module_of(rel)));
            continue;
        };
        if build == TestOnly {
            continue;
        }
        let source = Source::lex(raw);
        let items = source.items();
        problems.extend(code_problems(rel, here, &source, &items, &level));
        problems.extend(sql_problems(
            rel,
            here,
            &source,
            &items,
            schema,
            pins,
            &mut mentions,
        ));
    }
    (problems, mentions)
}

/// What the layering scan finds wrong in the tree `src`: code edges and unpinned SQL mentions.
fn layering_problems(src: &Path) -> Vec<String> {
    let schema = Schema::head(&Bench::at(&At::Head));
    scan(src, &schema, CROSS_READS).0
}

/// What the statement authorizer saw, names as `SQLite` reported them.
#[derive(Debug, Clone, PartialEq, Eq)]
enum StmtSeen {
    Read(String),
    Write(String),
    Refused(String),
}

/// The authorizer's verdict on one action reported while a pinned statement is prepared. It fails
/// closed like [`classify`]: a row read or write of `main` is recorded and allowed (`SQLite`
/// reports no database for a read of no column, `count(*)`'s); a select, a function and a
/// recursive CTE are allowed unrecorded; every other action is denied and recorded.
fn classify_statement(
    ctx: &rusqlite::hooks::AuthContext<'_>,
) -> (Option<StmtSeen>, rusqlite::hooks::Authorization) {
    use rusqlite::hooks::{AuthAction as A, Authorization};
    let db = ctx.database_name;
    let row = |seen: StmtSeen, what: &str, table: &str| {
        if matches!(db, None | Some("main")) {
            (Some(seen), Authorization::Allow)
        } else {
            (
                Some(StmtSeen::Refused(format!(
                    "{what} `{table}` in database `{}`: a pin reads only `main`",
                    db.unwrap_or("")
                ))),
                Authorization::Deny,
            )
        }
    };
    match ctx.action {
        A::Read { table_name, .. } => row(
            StmtSeen::Read(table_name.to_owned()),
            "a read of",
            table_name,
        ),
        A::Insert { table_name } => row(
            StmtSeen::Write(table_name.to_owned()),
            "an insert into",
            table_name,
        ),
        A::Update { table_name, .. } => row(
            StmtSeen::Write(table_name.to_owned()),
            "an update of",
            table_name,
        ),
        A::Delete { table_name } => row(
            StmtSeen::Write(table_name.to_owned()),
            "a delete from",
            table_name,
        ),
        A::Select | A::Function { .. } | A::Recursive => (None, Authorization::Allow),
        other => (
            Some(StmtSeen::Refused(format!(
                "`{other:?}`: a pinned statement only reads and writes rows"
            ))),
            Authorization::Deny,
        ),
    }
}

/// What `SQLite` said preparing one pinned statement, names folded.
#[derive(Debug, Default)]
struct PinFacts {
    reads: BTreeSet<String>,
    writes: BTreeSet<String>,
    /// The indexes whose drop makes it fail to prepare with `no such index:`.
    forced: BTreeSet<String>,
    problems: BTreeSet<String>,
}

/// Prepare `sql` (never step it) on `conn` under [`classify_statement`], and say what it reported
/// and whether it prepared. The authorizer is cleared again before it returns.
fn prepared_seen(
    conn: &mut rusqlite::Connection,
    sql: &str,
) -> (Vec<StmtSeen>, Result<(), String>) {
    use rusqlite::hooks::{AuthContext, Authorization};
    let sink: std::sync::Arc<std::sync::Mutex<Vec<StmtSeen>>> = std::sync::Arc::default();
    let hook = std::sync::Arc::clone(&sink);
    conn.authorizer(Some(move |ctx: AuthContext<'_>| {
        let (seen, verdict) = classify_statement(&ctx);
        if let Some(seen) = seen {
            hook.lock().unwrap().push(seen);
        }
        verdict
    }))
    .unwrap();
    let prepared = conn.prepare(sql).map(drop).map_err(|e| e.to_string());
    conn.authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
        .unwrap();
    let seen = std::mem::take(&mut *sink.lock().unwrap());
    (seen, prepared)
}

/// Prepare `sql` (never step it) on `conn`, a head database, under [`classify_statement`], then
/// probe each index on a table it reads or writes: inside a savepoint, drop it and prepare again;
/// `no such index:` marks it forced. An index `SQLite` will not drop (a constraint's autoindex)
/// goes with its table alone, which T6 holds a pinned table to, so it is not probed. `label` names
/// the pin.
fn pin_statement(conn: &mut rusqlite::Connection, label: &str, sql: &str) -> PinFacts {
    let head = snapshot(conn);
    let (seen, prepared) = prepared_seen(conn, sql);
    let mut facts = PinFacts::default();
    for seen in seen {
        match seen {
            StmtSeen::Read(t) => {
                facts.reads.insert(fold(&t));
            }
            StmtSeen::Write(t) => {
                facts.writes.insert(fold(&t));
            }
            StmtSeen::Refused(what) => {
                facts
                    .problems
                    .insert(format!("the pinned read {label}: denied {what}"));
            }
        }
    }
    if let Err(e) = prepared {
        if facts.problems.is_empty() {
            facts.problems.insert(format!(
                "the pinned read {label} does not prepare on a head database: {e}"
            ));
        }
        return facts;
    }
    for row in head.values().filter(|r| r.kind == "index") {
        let table = fold(&row.table);
        if !(facts.reads.contains(&table) || facts.writes.contains(&table)) {
            continue;
        }
        conn.execute_batch("SAVEPOINT t7").unwrap();
        let drop = format!("DROP INDEX {}", crate::extension::quoted(&row.name));
        if conn.execute_batch(&drop).is_ok() {
            if let Err(e) = conn.prepare(sql) {
                if e.to_string().starts_with("no such index:") {
                    facts.forced.insert(fold(&row.name));
                }
            }
        }
        conn.execute_batch("ROLLBACK TO t7; RELEASE t7").unwrap();
    }
    facts
}

/// What the pin judge found, and how much it judged.
struct PinReport {
    problems: Vec<String>,
    pins: usize,
    statements: usize,
}

/// The one pin judge, on `bench` at head: each pin's statements, as `SQLite` reports preparing
/// them, against its row and against what the mention scan found in its item.
///
/// - **Reads only:** no statement writes a table above the pin's level (an `INSERT … SELECT` into
///   its own level's table is its own), and none is refused an action.
/// - **Stale, both ways:** the higher-owned tables its statements read are its `tables`, and the
///   indexes on them they force are its `indexes`.
/// - **Cover:** every higher name its item's literals mention is read or forced by a statement,
///   and every such literal, split at `{…}`, occurs word for word in one, so `statements` cannot
///   omit a branch.
fn judge_pins(
    bench: &mut Bench,
    schema: &Schema,
    pins: &[CrossRead],
    mentions: &PinMentions,
) -> PinReport {
    let mut problems = Vec::new();
    let mut statements = 0;
    for pin in pins {
        let label = format!("{}::{}", pin.file, pin.item);
        let Some((here, _)) = level_of_file(pin.file) else {
            problems.push(format!("the pin of {label} is in a module no level places"));
            continue;
        };
        let (mut reads, mut writes, mut forced) =
            (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
        let mut texts = Vec::new();
        for sql in (pin.statements)() {
            let facts = pin_statement(&mut bench.conn, &label, &sql);
            statements += 1;
            problems.extend(facts.problems);
            reads.extend(facts.reads);
            writes.extend(facts.writes);
            forced.extend(facts.forced);
            texts.push(words(&sql));
        }
        for table in &writes {
            if let Some(to) = schema.table_level(table).filter(|to| *to > here) {
                problems.push(format!(
                    "the pinned read {label} writes `{table}`, which is {to:?}: a pin only reads"
                ));
            }
        }
        let higher_reads: BTreeSet<String> = reads
            .iter()
            .filter(|t| schema.table_level(t).is_some_and(|to| to > here))
            .cloned()
            .collect();
        let want: BTreeSet<String> = pin.tables.iter().map(|t| fold(t)).collect();
        if higher_reads != want {
            problems.push(format!(
                "the pin of {label} lists tables {want:?}, and SQLite reports its statements read \
                 {higher_reads:?}: a stale pin"
            ));
        }
        let higher_forced: BTreeSet<String> = forced
            .iter()
            .filter(|i| schema.index_level(i).is_some_and(|to| to > here))
            .cloned()
            .collect();
        let want: BTreeSet<String> = pin.indexes.iter().map(|i| fold(i)).collect();
        if higher_forced != want {
            problems.push(format!(
                "the pin of {label} lists forced indexes {want:?}, and its statements force \
                 {higher_forced:?}: a stale pin"
            ));
        }
        let Some(literals) = mentions.get(&(pin.file, pin.item)) else {
            problems.push(format!(
                "the pin of {label} names an item with no literal that mentions a name above \
                 {here:?}: a stale pin"
            ));
            continue;
        };
        for literal in literals {
            let line = literal.line;
            for name in &literal.names {
                if !(reads.contains(name) || writes.contains(name) || forced.contains(name)) {
                    problems.push(format!(
                        "the pin of {label}: its literal at line {line} names `{name}`, which none \
                         of its statements reads or forces: `statements` misses a branch"
                    ));
                }
            }
            for piece in &literal.pieces {
                if !texts.iter().any(|t| holds(t, piece)) {
                    let shown: Vec<&str> = piece.iter().take(8).map(String::as_str).collect();
                    problems.push(format!(
                        "the pin of {label}: its literal at line {line} (`{} …`) occurs in none of \
                         its statements: `statements` misses a branch",
                        shown.join(" ")
                    ));
                }
            }
        }
    }
    PinReport {
        problems,
        pins: pins.len(),
        statements,
    }
}

/// Every pin reads only tables, and forces only indexes on them, that the frozen legacy
/// migrations created: what exists in every database whatever its registry, read from the
/// replay's schema once the legacy set has run.
fn legacy_problems(pins: &[CrossRead]) -> Vec<String> {
    let replay = replay(&registry(), pins);
    let legacy = &replay.legacy_schema;
    let created = |kind: &str, name: &str| legacy.get(&fold(name)).filter(|r| r.kind == kind);
    let mut problems = Vec::new();
    for pin in pins {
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

/// The pin judge over the real tree and [`CROSS_READS`], on one head database, with the legacy
/// check after it.
fn pin_problems() -> PinReport {
    let mut bench = Bench::at(&At::Head);
    let schema = Schema::head(&bench);
    let (_, mentions) = scan(&src(), &schema, CROSS_READS);
    let mut report = judge_pins(&mut bench, &schema, CROSS_READS, &mentions);
    report.problems.extend(legacy_problems(CROSS_READS));
    report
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

/// The body judge, rule (h): what the bodies of the views and triggers `owner`'s migration `file`
/// added or rewrote read and write, which `SQLite` reports only when a statement using one is
/// compiled, never at its `CREATE`. Each is probed on `conn`, the migrated database, by preparing
/// (never stepping) statements under [`classify_statement`]: `SELECT *` of a view, and for a
/// trigger an `INSERT`, an `UPDATE` of every assignable column (and of `rowid`, on a rowid table)
/// and a `DELETE` of its table. Those fire every trigger whose `UPDATE OF` names a column that
/// exists, but not one naming a column that does not exist yet, which a later `ADD COLUMN` makes
/// live without rewriting the trigger's row: so a trigger is refused unless dropping it changes
/// the program of at least one probe ([`fires`]). Nothing is read from a body's SQL. Every table a probe
/// reports is judged, whichever object's body it came from, so nested views and triggers are held
/// too; a table owned above `owner`'s level is refused, and so is a probe that does not prepare (a
/// body naming what does not exist yet, as a lower level's view over a higher one's tables does in
/// fresh order). A trigger on a view is refused: its probe could not tell a missing `INSTEAD OF`
/// trigger from a broken body. Returns the problems and how many objects were probed.
fn body_problems(
    conn: &mut rusqlite::Connection,
    before: &Snapshot,
    after: &Snapshot,
    owner: &str,
    file: &str,
    registry: &Registry,
) -> (BTreeSet<String>, usize) {
    let level = layer_of_extension(owner);
    let mut problems = BTreeSet::new();
    let mut bodies = 0;
    for (_, a) in changed_rows(before, after) {
        let Some(row) = a.filter(|r| matches!(r.kind.as_str(), "view" | "trigger")) else {
            continue;
        };
        bodies += 1;
        let (kind, name) = (row.kind.as_str(), &row.name);
        let probes = if kind == "view" {
            vec![format!("SELECT * FROM {}", crate::extension::quoted(name))]
        } else if after
            .get(&fold(&row.table))
            .is_some_and(|t| t.kind == "view")
        {
            problems.insert(format!(
                "{file}: the trigger `{name}` is on the view `{}`: this check does not judge a \
                 trigger on a view",
                row.table
            ));
            continue;
        } else {
            let table = crate::extension::quoted(&row.table);
            let mut stmt = conn
                .prepare("SELECT name FROM pragma_table_xinfo(?1) WHERE hidden = 0")
                .unwrap();
            let columns: Vec<String> = stmt
                .query_map([&row.table], |r| r.get::<_, String>(0))
                .unwrap()
                .map(|c| {
                    let c = crate::extension::quoted(&c.unwrap());
                    format!("{c} = {c}")
                })
                .collect();
            drop(stmt);
            let mut columns = columns;
            // `pragma_table_xinfo` omits the rowid, which `UPDATE OF rowid` fires on.
            let rowid_table = conn.prepare(&format!("SELECT rowid FROM {table}")).is_ok();
            if rowid_table && !columns.iter().any(|c| fold(c).starts_with("\"rowid\" ")) {
                columns.push("rowid = rowid".to_owned());
            }
            let mut statements = vec![format!("INSERT INTO {table} DEFAULT VALUES")];
            if !columns.is_empty() {
                statements.push(format!("UPDATE {table} SET {}", columns.join(", ")));
            }
            statements.push(format!("DELETE FROM {table}"));
            if !fires(conn, name, &statements) {
                problems.insert(format!(
                    "{file}: the trigger `{name}`: its probes never fire it, so its body cannot be \
                     judged"
                ));
            }
            statements
        };
        for probe in probes {
            let (seen, prepared) = prepared_seen(conn, &probe);
            let mut refused = false;
            for seen in seen {
                let (verb, table) = match seen {
                    StmtSeen::Read(t) => ("reads", fold(&t)),
                    StmtSeen::Write(t) => ("writes", fold(&t)),
                    StmtSeen::Refused(what) => {
                        refused = true;
                        problems
                            .insert(format!("{file}: the {kind} `{name}`'s body: denied {what}"));
                        continue;
                    }
                };
                let Some(o) = registry.owner_of(&table) else {
                    continue;
                };
                if layer_of_extension(o) > level {
                    problems.insert(format!(
                        "{file}: the {kind} `{name}`'s body {verb} `{table}`, which is {o}'s \
                         ({:?}), above {owner}'s ({level:?})",
                        layer_of_extension(o)
                    ));
                }
            }
            if let Err(e) = prepared {
                if !refused {
                    problems.insert(format!(
                        "{file}: the {kind} `{name}` does not prepare after its migration: {e}: a \
                         body names only what exists when it is created"
                    ));
                }
            }
        }
    }
    (problems, bodies)
}

/// Whether any of `statements` compiles the trigger `name`: its program (`EXPLAIN`'s opcodes, or
/// the error preparing it) differs once the trigger is dropped, inside a savepoint rolled back
/// after. Judged from the program, not the authorizer, because a body that reads no table (`SELECT
/// 1`) reports no action.
fn fires(conn: &rusqlite::Connection, name: &str, statements: &[String]) -> bool {
    let programs = |conn: &rusqlite::Connection| -> Vec<Result<Vec<String>, String>> {
        statements
            .iter()
            .map(|sql| {
                let mut stmt = conn
                    .prepare(&format!("EXPLAIN {sql}"))
                    .map_err(|e| e.to_string())?;
                let opcodes = stmt
                    .query_map([], |r| r.get::<_, String>(1))
                    .map_err(|e| e.to_string())?;
                opcodes
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .map_err(|e| e.to_string())
            })
            .collect()
    };
    let with = programs(conn);
    conn.execute_batch("SAVEPOINT t6h").unwrap();
    conn.execute_batch(&format!("DROP TRIGGER {}", crate::extension::quoted(name)))
        .unwrap();
    let without = programs(conn);
    conn.execute_batch("ROLLBACK TO t6h; RELEASE t6h").unwrap();
    with != without
}

/// What judging one migration found.
struct Verdict {
    /// Whether `SQLite` applied it: false when the authorizer denied an action or it failed.
    applied: bool,
    problems: BTreeSet<String>,
    /// How many schema rows it added, removed or rewrote.
    changed: usize,
    /// How many views and triggers it added or rewrote, each probed by rule (h).
    bodies: usize,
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
            bodies: 0,
        }
    } else {
        problems.extend(action_problems(&acts, owner, file, registry, pins));
        problems.extend(diff_problems(&before, &after, owner, file, registry, pins));
        let (body, bodies) = body_problems(conn, &before, &after, owner, file, registry);
        problems.extend(body);
        Verdict {
            applied: true,
            problems,
            changed: changed_rows(&before, &after).len(),
            bodies,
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
    /// How many views and triggers rule (h) probed in the fresh order, and in the upgrade order.
    bodies: (usize, usize),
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
    let mut bodies = (0, 0);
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
        bodies.0 += verdict.bodies;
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
            bodies.1 += verdict.bodies;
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
        bodies,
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

/// T7: each pin's statements read what its row lists, as `SQLite` reports preparing them, hold
/// every literal of its item that mentions a higher-owned name, and read legacy tables and force
/// legacy indexes on them.
#[test]
fn every_pinned_read_is_what_sqlite_says_it_reads() {
    let report = pin_problems();
    assert!(report.problems.is_empty(), "{}", report.problems.join("\n"));
    assert!(report.pins >= 8, "only {} pins were judged", report.pins);
    assert!(
        report.statements >= 13,
        "only {} statements were judged: the pass must not be vacuous",
        report.statements
    );
}

/// A fixture pin.
fn fixture(
    file: &'static str,
    item: &'static str,
    tables: &'static [&'static str],
    indexes: &'static [&'static str],
    statements: Statements,
) -> CrossRead {
    CrossRead {
        file,
        item,
        tables,
        indexes,
        statements,
        why: "a fixture",
    }
}

/// The mention scan of fixture file `rel`, holding `text`, against `pins`.
fn scanned(
    schema: &Schema,
    rel: &str,
    text: &str,
    pins: &[CrossRead],
) -> (Vec<String>, PinMentions) {
    let (here, _) = level_of_file(rel).unwrap();
    let source = Source::lex(text);
    let items = source.items();
    let mut mentions = PinMentions::new();
    let problems = sql_problems(rel, here, &source, &items, schema, pins, &mut mentions);
    (problems, mentions)
}

/// The pin judge's problems with fixture `pin`, whose item is read from `text` in its file.
fn judged_pin(bench: &mut Bench, schema: &Schema, pin: &CrossRead, text: &str) -> Vec<String> {
    let pins = std::slice::from_ref(pin);
    let (problems, mentions) = scanned(schema, pin.file, text, pins);
    assert!(
        problems.is_empty(),
        "the pinned item is no unpinned read: {problems:?}"
    );
    judge_pins(bench, schema, pins, &mentions).problems
}

/// `const <item>: &str = <sql>;`, the Rust source of a pin's item holding one literal.
fn const_source(item: &str, sql: &str) -> String {
    format!("const {item}: &str = {sql:?};")
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|n| (*n).to_owned()).collect()
}

/// T7 fixture: a higher-owned name is a mention however the SQL around it is spelled, since the
/// scan reads words, never grammar: a comma join, a schema prefix, a quoted name in other letters,
/// a name after a comment or a subquery, and a bare name in a `const` spliced in later. A literal
/// naming no higher-owned name is not one.
#[test]
fn a_mention_of_a_higher_owned_name_in_any_spelling_needs_a_pin() {
    let schema = Schema::head(&Bench::at(&At::Head));
    let unpinned = "item.rs:1: Kernel SQL names `exec_requests`, which is Exec: an unpinned \
                    cross-layer read";
    for text in [
        r#"fn f() { q("SELECT 1 FROM items, exec_requests"); }"#,
        r#"fn f() { q("SELECT 1 FROM main.exec_requests"); }"#,
        r#"fn f() { q("SELECT 1 FROM \"EXEC_Requests\""); }"#,
        r#"fn f() { q("SELECT 1 FROM /* x */ exec_requests"); }"#,
        r#"fn f() { q("SELECT 1 FROM (SELECT 2) s, exec_requests"); }"#,
        r#"const T: &str = "exec_requests";"#,
    ] {
        let (problems, _) = scanned(&schema, "item.rs", text, CROSS_READS);
        assert_eq!(problems, [unpinned], "{text}");
    }
    let (problems, _) = scanned(
        &schema,
        "item.rs",
        r#"fn f() { q("SELECT 1 FROM x INDEXED BY Idx_Exec_Requests_Task"); }"#,
        CROSS_READS,
    );
    assert_eq!(
        problems,
        [
            "item.rs:1: Kernel SQL forces `idx_exec_requests_task` on `exec_requests`, which is \
          Exec: an unpinned cross-layer read"
        ]
    );
    for text in [
        r#"fn f() { q("the request was refused: no table named"); }"#,
        r#"fn f() { q("SELECT 1 FROM items JOIN tags ON tags.item_id = items.id"); }"#,
        // Exec names its own tables.
        r#"fn f() { q("SELECT 1 FROM exec_requests"); }"#,
    ] {
        let rel = if text.contains("exec_requests") {
            "exec.rs"
        } else {
            "item.rs"
        };
        let (problems, _) = scanned(&schema, rel, text, CROSS_READS);
        assert!(problems.is_empty(), "{text}: {problems:?}");
    }
}

/// T7 unit: the statement authorizer records row reads and writes of `main` (and a read with no
/// database, which `SQLite` reports for `count(*)`), allows a select, a function and a recursive
/// CTE unrecorded, and denies everything else.
#[test]
fn classify_statement_records_rows_and_denies_the_rest() {
    use rusqlite::hooks::{AuthAction as A, AuthContext, Authorization, TransactionOperation};
    let ctx = |action, database_name| AuthContext {
        action,
        database_name,
        accessor: None,
    };
    let read = |db| {
        ctx(
            A::Read {
                table_name: "t",
                column_name: "",
            },
            db,
        )
    };
    for db in [None, Some("main")] {
        assert_eq!(
            classify_statement(&read(db)),
            (Some(StmtSeen::Read("t".to_owned())), Authorization::Allow)
        );
    }
    assert!(matches!(
        classify_statement(&read(Some("temp"))),
        (Some(StmtSeen::Refused(_)), Authorization::Deny)
    ));
    for action in [
        A::Insert { table_name: "t" },
        A::Update {
            table_name: "t",
            column_name: "c",
        },
        A::Delete { table_name: "t" },
    ] {
        assert_eq!(
            classify_statement(&ctx(action, Some("main"))),
            (Some(StmtSeen::Write("t".to_owned())), Authorization::Allow),
            "{action:?}"
        );
        assert!(matches!(
            classify_statement(&ctx(action, Some("aux"))),
            (Some(StmtSeen::Refused(_)), Authorization::Deny)
        ));
    }
    for action in [
        A::Select,
        A::Function {
            function_name: "max",
        },
        A::Recursive,
    ] {
        assert_eq!(
            classify_statement(&ctx(action, None)),
            (None, Authorization::Allow),
            "{action:?}"
        );
    }
    for action in [
        A::CreateTable { table_name: "t" },
        A::Pragma {
            pragma_name: "foreign_keys",
            pragma_value: None,
        },
        A::Attach {
            filename: ":memory:",
        },
        A::Savepoint {
            operation: TransactionOperation::Begin,
            savepoint_name: "s",
        },
        A::CreateVtable {
            table_name: "f",
            module_name: "fts5",
        },
        A::Unknown {
            code: 0,
            arg1: None,
            arg2: None,
        },
    ] {
        assert!(
            matches!(
                classify_statement(&ctx(action, Some("main"))),
                (Some(StmtSeen::Refused(_)), Authorization::Deny)
            ),
            "{action:?}"
        );
    }
}

/// T7 fixture: a pinned statement is judged by what `SQLite` reports preparing it. A `count(*)`
/// reads its table (reported with no column and no database); an update or a delete of a higher
/// table is a write no pin may make; an `INSERT … SELECT` into its own level's table passes; a
/// schema statement is denied; a syntax error reports `SQLite`'s message.
#[test]
fn a_pinned_statement_is_judged_by_what_sqlite_reports() {
    const COUNT: &str = "SELECT count(*) FROM exec_requests";
    const UPDATE: &str = "UPDATE exec_requests SET note = NULL WHERE id = 1";
    const DELETE: &str = "DELETE FROM exec_requests WHERE id = 1";
    const OWN: &str = "INSERT INTO claude_subagent_ends (session, agent_id, ended_at) SELECT session, '', 0 FROM exec_requests"; // harness-leak: a sessions table, as the real pin writes
    let mut bench = Bench::at(&At::Head);
    let schema = Schema::head(&bench);

    let facts = pin_statement(&mut bench.conn, "p", COUNT);
    assert!(facts.problems.is_empty(), "{:?}", facts.problems);
    assert_eq!(facts.reads, set(&["exec_requests"]));
    assert!(facts.writes.is_empty() && facts.forced.is_empty());
    let pin = fixture("timeline.rs", "P", &["exec_requests"], &[], || {
        vec![COUNT.to_owned()]
    });
    let problems = judged_pin(&mut bench, &schema, &pin, &const_source("P", COUNT));
    assert!(problems.is_empty(), "{problems:?}");

    let writes: [(&str, Statements); 2] = [
        (UPDATE, || vec![UPDATE.to_owned()]),
        (DELETE, || vec![DELETE.to_owned()]),
    ];
    for (sql, statements) in writes {
        let facts = pin_statement(&mut bench.conn, "p", sql);
        assert!(facts.problems.is_empty(), "{sql}: {:?}", facts.problems);
        assert!(facts.writes.contains("exec_requests"), "{sql}");
        let pin = fixture("timeline.rs", "P", &["exec_requests"], &[], statements);
        let problems = judged_pin(&mut bench, &schema, &pin, &const_source("P", sql));
        assert!(
            problems.contains(
                &"the pinned read timeline.rs::P writes `exec_requests`, which is Exec: a pin \
                  only reads"
                    .to_owned()
            ),
            "{sql}: {problems:?}"
        );
    }

    let pin = fixture("timeline.rs", "P", &["exec_requests"], &[], || {
        vec![OWN.to_owned()]
    });
    let problems = judged_pin(&mut bench, &schema, &pin, &const_source("P", OWN));
    assert!(problems.is_empty(), "{problems:?}");

    let facts = pin_statement(&mut bench.conn, "p", "CREATE TABLE t7_x (a)");
    assert!(
        facts
            .problems
            .iter()
            .any(|p| p.starts_with("the pinned read p: denied `CreateTable")),
        "{:?}",
        facts.problems
    );
    assert!(!snapshot(&bench.conn).contains_key("t7_x"));

    let facts = pin_statement(&mut bench.conn, "p", "SELEC 1 FROM exec_requests");
    let problems: Vec<&String> = facts.problems.iter().collect();
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(
        problems[0].starts_with("the pinned read p does not prepare on a head database: ")
            && problems[0].contains("syntax error"),
        "{problems:?}"
    );
}

/// T7 fixture: an index is forced when dropping it makes the statement fail to prepare with
/// `no such index:`, `SQLite`'s error for a missing `INDEXED BY` target. The same statement
/// without `INDEXED BY` forces nothing, so a pin listing the index is stale; the probe leaves every
/// index in place.
#[test]
fn a_forced_index_is_the_one_whose_drop_fails_the_prepare() {
    const PLAIN: &str = "SELECT task_id, session, agent_type, role, started_at
       FROM exec_requests
      WHERE state = 'running' AND task_id IS NOT NULL";
    let forced = crate::work_state::RUNNING_RUNS_SQL;
    let hint = ["indexed", "by", "idx_exec_requests_running_task"];
    let unforced: Vec<String> = words(forced)
        .into_iter()
        .filter(|w| !hint.contains(&w.as_str()))
        .collect();
    assert_eq!(
        unforced,
        words(PLAIN),
        "PLAIN is the statement less its hint"
    );
    let mut bench = Bench::at(&At::Head);
    let schema = Schema::head(&bench);
    let before = snapshot(&bench.conn);

    let facts = pin_statement(&mut bench.conn, "p", forced);
    assert!(facts.problems.is_empty(), "{:?}", facts.problems);
    assert_eq!(facts.forced, set(&["idx_exec_requests_running_task"]));
    let facts = pin_statement(&mut bench.conn, "p", PLAIN);
    assert!(facts.problems.is_empty(), "{:?}", facts.problems);
    assert!(facts.forced.is_empty(), "{:?}", facts.forced);
    assert_eq!(
        snapshot(&bench.conn),
        before,
        "the probe rolls every drop back"
    );

    let pin = fixture(
        "work_state.rs",
        "P",
        &["exec_requests"],
        &["idx_exec_requests_running_task"],
        || vec![PLAIN.to_owned()],
    );
    let problems = judged_pin(&mut bench, &schema, &pin, &const_source("P", PLAIN));
    assert_eq!(
        problems,
        ["the pin of work_state.rs::P lists forced indexes {\"idx_exec_requests_running_task\"}, \
          and its statements force {}: a stale pin"]
    );
}

/// T7 fixture: a pin is stale in either direction: listing a table its statements do not read, or
/// missing one they do, or naming an item with no literal that mentions a higher-owned name.
#[test]
fn a_stale_pin_fails_both_ways() {
    const ONE: &str = "SELECT id FROM exec_requests";
    const TWO: &str =
        "SELECT d.agent_id FROM exec_requests r JOIN exec_delivery d ON d.request_id = r.id";
    let mut bench = Bench::at(&At::Head);
    let schema = Schema::head(&bench);
    let extra = fixture(
        "timeline.rs",
        "P",
        &["exec_requests", "exec_delivery"],
        &[],
        || vec![ONE.to_owned()],
    );
    assert_eq!(
        judged_pin(&mut bench, &schema, &extra, &const_source("P", ONE)),
        [
            "the pin of timeline.rs::P lists tables {\"exec_delivery\", \"exec_requests\"}, and \
          SQLite reports its statements read {\"exec_requests\"}: a stale pin"
        ]
    );
    let missing = fixture("timeline.rs", "P", &["exec_requests"], &[], || {
        vec![TWO.to_owned()]
    });
    assert_eq!(
        judged_pin(&mut bench, &schema, &missing, &const_source("P", TWO)),
        [
            "the pin of timeline.rs::P lists tables {\"exec_requests\"}, and SQLite reports its \
          statements read {\"exec_delivery\", \"exec_requests\"}: a stale pin"
        ]
    );
    let gone = fixture("timeline.rs", "Q", &["exec_requests"], &[], || {
        vec![ONE.to_owned()]
    });
    assert_eq!(
        judged_pin(&mut bench, &schema, &gone, &const_source("P", "SELECT 1")),
        [
            "the pin of timeline.rs::Q names an item with no literal that mentions a name above \
          Sessions: a stale pin"
        ]
    );
}

/// T7 fixture: a pin's statements hold every literal of its item that mentions a higher-owned
/// name, so `statements` cannot omit a branch: one omitted branch reading another table fails by
/// the name, one reading the same table by its words; with both supplied the pin passes.
#[test]
fn a_pin_omitting_a_branch_fails_naming_the_literal() {
    const TEXT: &str = r#"fn two(c: &C, a: u8) {
    match a {
        0 => c.prepare("SELECT id FROM exec_requests"),
        1 => c.prepare("SELECT state FROM exec_requests WHERE id = 1"),
        _ => c.prepare("SELECT request_id FROM exec_delivery"),
    }
}"#;
    let mut bench = Bench::at(&At::Head);
    let schema = Schema::head(&bench);
    let short = fixture("timeline.rs", "two", &["exec_requests"], &[], || {
        vec!["SELECT id FROM exec_requests".to_owned()]
    });
    let problems = judged_pin(&mut bench, &schema, &short, TEXT);
    for want in [
        "the pin of timeline.rs::two: its literal at line 4 (`select state from exec_requests \
         where id 1 …`) occurs in none of its statements: `statements` misses a branch",
        "the pin of timeline.rs::two: its literal at line 5 names `exec_delivery`, which none of \
         its statements reads or forces: `statements` misses a branch",
        "the pin of timeline.rs::two: its literal at line 5 (`select request_id from \
         exec_delivery …`) occurs in none of its statements: `statements` misses a branch",
    ] {
        assert!(problems.contains(&want.to_owned()), "{want}: {problems:#?}");
    }
    let whole = fixture(
        "timeline.rs",
        "two",
        &["exec_requests", "exec_delivery"],
        &[],
        || {
            vec![
                "SELECT id FROM exec_requests".to_owned(),
                "SELECT state\n FROM exec_requests WHERE id = 1".to_owned(),
                "SELECT request_id FROM exec_delivery".to_owned(),
            ]
        },
    );
    let problems = judged_pin(&mut bench, &schema, &whole, TEXT);
    assert!(problems.is_empty(), "{problems:#?}");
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
    // Exec V1's four repin triggers, at least, in each order: a probe that judged nothing fails.
    let (fresh, upgrade) = replay.bodies;
    assert!(
        fresh >= 4 && upgrade >= 4,
        "rule (h) probed {fresh} bodies in fresh order and {upgrade} in upgrade order"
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
        statements: p.statements,
        why: p.why,
    }
}

/// Every pin says why it is one statement.
#[test]
fn every_pin_says_why() {
    assert!(CROSS_READS.iter().all(|p| !p.why.is_empty()));
}

/// T6 rule (h), the measurement it rests on, pinned on the bundled `SQLite`: creating a view or
/// trigger reports no action of its body, and a body over a missing table is created all the
/// same. If `SQLite` ever reports body reads at create time, this fails, and the probe in
/// [`body_problems`] can give way to the create's own actions.
#[test]
fn sqlite_reports_no_body_action_creating_a_view_or_trigger() {
    use rusqlite::hooks::{AuthAction as A, AuthContext, Authorization};
    let mut bench = Bench::at(&At::Head);
    let mut run = |sql: &str| {
        let sink: std::sync::Arc<std::sync::Mutex<(Vec<Act>, Vec<String>)>> =
            std::sync::Arc::default();
        let hook = std::sync::Arc::clone(&sink);
        bench.conn.execute_batch("SAVEPOINT m").unwrap();
        bench
            .conn
            .authorizer(Some(move |ctx: AuthContext<'_>| {
                let mut seen = hook.lock().unwrap();
                if let A::Read { table_name, .. } = ctx.action {
                    seen.1.push(fold(table_name));
                }
                let (act, verdict) = classify(&ctx);
                if let Some(Seen::Act(act)) = act {
                    seen.0.push(act);
                }
                verdict
            }))
            .unwrap();
        let applied = bench.conn.execute_batch(sql).map_err(|e| e.to_string());
        bench
            .conn
            .authorizer(None::<fn(AuthContext<'_>) -> Authorization>)
            .unwrap();
        bench
            .conn
            .execute_batch("ROLLBACK TO m; RELEASE m")
            .unwrap();
        let seen = std::mem::take(&mut *sink.lock().unwrap());
        (applied, seen.0, seen.1)
    };
    for (sql, object) in [
        (
            "CREATE VIEW t6_v AS SELECT id FROM exec_requests;",
            Object::View,
        ),
        (
            "CREATE TRIGGER t6_t AFTER INSERT ON items \
             WHEN EXISTS (SELECT id FROM exec_requests) \
             BEGIN SELECT id FROM exec_requests; END;",
            Object::Trigger,
        ),
        (
            "CREATE VIEW t6_v AS SELECT x FROM no_such_table;",
            Object::View,
        ),
    ] {
        let (applied, acts, reads) = run(sql);
        assert_eq!(applied, Ok(()), "{sql}");
        assert!(
            matches!(acts.as_slice(), [a] if a.verb == Verb::Create && a.object == object),
            "{sql}: {acts:?}"
        );
        assert!(
            !reads.iter().any(|t| t == "exec_requests"),
            "SQLite now reports a body's reads at create time ({sql}): {reads:?}"
        );
    }
}

/// T6 rule (h) fixture: a kernel migration re-creating one of its own tables' names as a view over
/// an exec table passes (b) and (e), since the name is the kernel's, and (h) refuses it by what the
/// view's body reads. The same view over a kernel table passes.
#[test]
fn a_view_reading_a_higher_table_is_refused() {
    let mut bench = Bench::at(&At::Head);
    let bad =
        "DROP TABLE undo_watermark; CREATE VIEW undo_watermark AS SELECT id FROM exec_requests;";
    let verdict = bench.judge("kernel", "V070__x.sql", bad, CROSS_READS);
    assert!(verdict.applied, "{:?}", verdict.problems);
    assert_eq!(verdict.bodies, 1);
    assert_eq!(
        verdict.problems.into_iter().collect::<Vec<_>>(),
        [
            "V070__x.sql: the view `undo_watermark`'s body reads `exec_requests`, which is exec's \
          (Exec), above kernel's (Kernel)"
        ]
    );
    let good = "DROP TABLE undo_watermark; CREATE VIEW undo_watermark AS SELECT id FROM items;";
    let problems = bench.problems("kernel", "V070__x.sql", good, CROSS_READS);
    assert!(problems.is_empty(), "{problems:?}");
}

/// T6 rule (h) fixture: a kernel trigger on a kernel table whose `WHEN` reads an exec table, whose
/// body writes one, or whose body reads a kernel view over one, is refused naming the exec table.
/// An exec trigger on an exec table reading the kernel's `items` passes: a lower read is allowed.
#[test]
fn a_trigger_body_reading_or_writing_a_higher_table_is_refused() {
    let mut bench = Bench::at(&At::Head);
    for (sql, want) in [
        (
            "CREATE TRIGGER t6_when AFTER INSERT ON undo_watermark \
             WHEN EXISTS (SELECT id FROM exec_requests) BEGIN SELECT 1; END;",
            "V070__x.sql: the trigger `t6_when`'s body reads `exec_requests`, which is exec's \
             (Exec), above kernel's (Kernel)",
        ),
        (
            "CREATE TRIGGER t6_write AFTER DELETE ON undo_watermark \
             BEGIN INSERT INTO operator_notices (session) VALUES ('s'); END;",
            "V070__x.sql: the trigger `t6_write`'s body writes `operator_notices`, which is exec's \
             (Exec), above kernel's (Kernel)",
        ),
        (
            "DROP TABLE sync_state; CREATE VIEW sync_state AS SELECT id FROM exec_requests; \
             CREATE TRIGGER t6_nested AFTER UPDATE ON undo_watermark \
             BEGIN SELECT id FROM sync_state; END;",
            "V070__x.sql: the trigger `t6_nested`'s body reads `exec_requests`, which is exec's \
             (Exec), above kernel's (Kernel)",
        ),
    ] {
        let problems = bench.problems("kernel", "V070__x.sql", sql, CROSS_READS);
        assert!(problems.contains(want), "{sql}: {problems:#?}");
    }
    let good =
        "CREATE TRIGGER t6_ok AFTER INSERT ON exec_output BEGIN SELECT kind FROM items; END;";
    let problems = bench.problems("exec", "exec/V005__x.sql", good, CROSS_READS);
    assert!(problems.is_empty(), "{problems:?}");
}

/// T6 rule (h) fixture: a body naming what does not exist does not prepare, and is refused. This
/// is what holds the fresh order, where a lower level's body over a higher level's tables runs
/// before they exist.
#[test]
fn a_body_naming_what_does_not_exist_yet_is_refused() {
    let mut bench = Bench::at(&At::Head);
    for (sql, want) in [
        (
            "DROP TABLE undo_watermark; \
             CREATE VIEW undo_watermark AS SELECT x FROM no_such_table;",
            "V070__x.sql: the view `undo_watermark` does not prepare after its migration: ",
        ),
        (
            "CREATE TRIGGER t6_missing AFTER INSERT ON undo_watermark \
             BEGIN SELECT x FROM no_such_table; END;",
            "V070__x.sql: the trigger `t6_missing` does not prepare after its migration: ",
        ),
    ] {
        let problems = bench.problems("kernel", "V070__x.sql", sql, CROSS_READS);
        assert!(
            problems
                .iter()
                .any(|p| p.starts_with(want) && p.contains("no such table")),
            "{sql}: {problems:#?}"
        );
    }
}

/// T6 rule (h) fixture: a trigger on a view is refused outright, since its probe could not tell a
/// missing `INSTEAD OF` trigger from a broken body.
#[test]
fn a_trigger_on_a_view_is_refused() {
    let mut bench = Bench::at(&At::Head);
    let sql = "DROP TABLE undo_watermark; CREATE VIEW undo_watermark AS SELECT id FROM items; \
               CREATE TRIGGER t6_instead INSTEAD OF INSERT ON undo_watermark BEGIN SELECT 1; END;";
    let problems = bench.problems("kernel", "V070__x.sql", sql, CROSS_READS);
    assert_eq!(
        problems.into_iter().collect::<Vec<_>>(),
        ["V070__x.sql: the trigger `t6_instead` is on the view `undo_watermark`: this check does \
          not judge a trigger on a view"]
    );
}

/// T6 rule (h) fixture: `pragma_table_xinfo` omits the rowid, so the `UPDATE` probe sets it too,
/// and a kernel trigger `UPDATE OF rowid` writing an exec table is judged by its body like any
/// other.
#[test]
fn a_trigger_on_update_of_rowid_is_judged() {
    let mut bench = Bench::at(&At::Head);
    let sql = "CREATE TRIGGER t6_rowid AFTER UPDATE OF rowid ON undo_watermark \
               BEGIN INSERT INTO operator_notices (session) VALUES ('s'); END;";
    let problems = bench.problems("kernel", "V070__x.sql", sql, CROSS_READS);
    assert_eq!(
        problems.into_iter().collect::<Vec<_>>(),
        ["V070__x.sql: the trigger `t6_rowid`'s body writes `operator_notices`, which is exec's \
          (Exec), above kernel's (Kernel)"]
    );
}

/// T6 rule (h) fixture: a trigger its probes never fire is refused, since its body is never
/// compiled: a dormant `UPDATE OF` a column that does not exist yet, which a later `ADD COLUMN`
/// would make live without rewriting the trigger's row. A trigger whose body reads no table is
/// still seen to fire, from its program: it passes.
#[test]
fn a_trigger_no_probe_fires_is_refused() {
    let mut bench = Bench::at(&At::Head);
    let dormant = "CREATE TRIGGER t6_dormant AFTER UPDATE OF later_col ON undo_watermark \
                   BEGIN INSERT INTO operator_notices (session) SELECT x FROM no_such_table; END;";
    let problems = bench.problems("kernel", "V070__x.sql", dormant, CROSS_READS);
    assert_eq!(
        problems.into_iter().collect::<Vec<_>>(),
        ["V070__x.sql: the trigger `t6_dormant`: its probes never fire it, so its body cannot be \
          judged"]
    );
    let empty = "CREATE TRIGGER t6_empty AFTER INSERT ON undo_watermark BEGIN SELECT 1; END;";
    let problems = bench.problems("kernel", "V070__x.sql", empty, CROSS_READS);
    assert!(problems.is_empty(), "{problems:?}");
}
