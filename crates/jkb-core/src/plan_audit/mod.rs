//! **The scan detector**, shared by every test of an op Code Factory polls: run an op's body on a
//! traced connection, read each distinct statement's query plan, and name every plan line that reads
//! more of a table that grows with the store than its answer needs.
//!
//! Five rules, each a shape a `slow_sql` line in `jkb serve`'s op log was found in:
//!
//! - [`Rule::Scan`]: `SCAN <large>` that is not `USING COVERING INDEX` — the whole table's rows read
//!   (`held_claims` walked every item's content to reach its claim columns this way).
//! - [`Rule::RowWalk`]: any `SCAN <large>`, covering or not, in a statement that also looks an
//!   `items` row up by its id or through a non-covering index — a walk that loads one item row per
//!   row walked (the design graph's containment join loaded one chunk row per edge for its kind).
//! - [`Rule::KindRange`]: `SEARCH items USING INDEX idx_items_kind_status` that is not covering — a
//!   kind's range read row by row (the graph's node read walked every task body's overflow pages).
//! - [`Rule::RegistryScan`]: any `SCAN` of a [`REGISTRY`] table, covering or not — a read of every
//!   session or subagent ever seen. A covering index makes such a scan cheap per row, not bounded:
//!   the whole-registry group-by of the session states planned this way once its index existed.
//! - [`Rule::Grows`]: a statement whose work grows with history ([`growth`], over [`steps`] on a
//!   fixture and on one four times its size). No plan shows it: the session states read was a
//!   primary-key search per session, fed every session that ever bound a subagent.
//!
//! A finding is allowed only by an [`Allowed`] entry naming its op, its rule, its table and a
//! fragment of its statement, with why: an exception granted for one op never excuses another.
//!
//! **Suite-wide, two of the rules run on every statement every test runs** ([`audit`], through each
//! `Db` connection's [`crate::tracer`]): [`Rule::Scan`] and [`Rule::RegistryScan`], allowed only by
//! [`suite::SUITE`]. The plan of each distinct text is read once per test process. A plan read on a
//! test's small database is the plan at any size, because jkb never runs `ANALYZE`: with no
//! statistics `SQLite`'s planner does not look at table sizes. The other three rules judge hot polled
//! paths and stay in the per-op tests.
//!
//! Compiled for jkb-core's own tests and under its `plan-audit` feature, which every crate that tests
//! the store turns on in its `[dev-dependencies]` (and only there, so no installed build has it).

pub(crate) mod suite;
#[cfg(test)]
mod suite_tests;

#[cfg(test)]
use std::collections::BTreeSet;
use std::collections::HashSet;
#[cfg(test)]
use std::path::Path;
#[cfg(test)]
use std::sync::Arc;
#[cfg(test)]
use std::sync::Mutex;
use std::sync::{LazyLock, PoisonError, RwLock};

use rusqlite::Connection;

/// The tables that grow with the store.
pub(crate) const LARGE: [&str; 10] = [
    "items",
    "changelog",
    "edges",
    "tag_applications",
    "placements",
    "exec_delivery",
    "exec_requests",
    "task_transitions",
    "containment",
    "claude_sessions", // harness-leak: the session registry's table, named by the SQL it guards
];

/// The tables that hold a row per session or subagent ever seen: none is pruned by what a poll asks
/// about, so a scan of one reads the whole registry's history.
pub(crate) const REGISTRY: [&str; 5] = [
    "claude_sessions", // harness-leak: the session registry's tables, named by the SQL they guard
    "claude_session_names", // harness-leak: as above
    "claude_subagent_activity", // harness-leak: as above
    "claude_subagent_ends", // harness-leak: as above
    "agent_bindings",
];

/// A rule of the detector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rule {
    /// `SCAN <large>` not through a covering index.
    Scan,
    /// A scan of a large table that loads an `items` row per row walked.
    RowWalk,
    /// A range of `idx_items_kind_status` read row by row.
    KindRange,
    /// Any scan of a [`REGISTRY`] table.
    RegistryScan,
    /// A statement whose work grows with history ([`growth`]): a per-op test's rule alone.
    #[cfg_attr(not(test), allow(dead_code))]
    Grows,
}

/// One plan line the rules name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Finding {
    /// The rule it breaks.
    pub rule: Rule,
    /// The table it reads.
    pub table: &'static str,
    /// The plan line.
    pub line: String,
    /// The statement.
    pub sql: String,
}

/// A finding allowed on purpose: in `op` (`"*"`: in any op), a statement containing `fragment` may
/// break `rule` on `table`, because `why`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Allowed {
    /// The op whose test grants it, or `"*"` for every op (the suite list's entries).
    pub op: &'static str,
    /// A fragment of the statement's text.
    pub fragment: &'static str,
    /// The table, or `"*"` for any (a test's whole-table dump, which reads every table).
    pub table: &'static str,
    /// The rule.
    pub rule: Rule,
    /// Why it is allowed.
    #[allow(dead_code)] // read by whoever reads the list, never by the rules
    pub why: &'static str,
}

/// Run `f` on its own connection to the database at `path`, and every statement it ran, in order,
/// with the connection (for a caller that asks it about them after).
#[cfg(test)]
pub(crate) fn traced(path: &Path, f: impl FnOnce(&crate::Conn<'_>)) -> (Connection, Vec<String>) {
    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    let mut conn = crate::db::open(path, &crate::in_tree_registry().unwrap()).unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    conn.trace_v2(
        TraceEventCodes::SQLITE_TRACE_STMT,
        Some(move |e: TraceEvent<'_>| {
            if let TraceEvent::Stmt(_, sql) = e {
                sink.lock().unwrap().push(sql.to_owned());
            }
        }),
    )
    .unwrap();
    f(&crate::Conn::for_test(&conn));
    conn.trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)
        .unwrap();
    let out = seen.lock().unwrap().clone();
    (conn, out)
}

/// Each distinct statement of `ran`, with its query plan's detail lines, read by `EXPLAIN QUERY
/// PLAN` on `conn`. The traced text is the statement as prepared; its parameters are bound NULL for
/// the plan, which `SQLite` makes without their values. A statement that is not a query (`BEGIN`,
/// `COMMIT`, a `PRAGMA`) has no plan worth reading and is left out.
#[cfg(test)]
pub(crate) fn plans_of(conn: &Connection, ran: Vec<String>) -> Vec<(String, Vec<String>)> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for sql in ran {
        let head = sql.trim_start().to_ascii_uppercase();
        // A trigger's subprogram is traced as a comment naming it, not a statement.
        if head.starts_with("--")
            || [
                "BEGIN",
                "COMMIT",
                "ROLLBACK",
                "SAVEPOINT",
                "RELEASE",
                "PRAGMA",
            ]
            .iter()
            .any(|k| head.starts_with(k))
            || !seen.insert(sql.clone())
        {
            continue;
        }
        let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
        let nulls = std::iter::repeat_n(rusqlite::types::Null, stmt.parameter_count());
        let lines = stmt
            .query_map(rusqlite::params_from_iter(nulls), |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        out.push((sql, lines));
    }
    out
}

/// [`traced`] then [`plans_of`]: every distinct statement `f` ran on the database at `path`, with
/// its plan.
#[cfg(test)]
pub(crate) fn plans(path: &Path, f: impl FnOnce(&crate::Conn<'_>)) -> Vec<(String, Vec<String>)> {
    let (conn, ran) = traced(path, f);
    plans_of(&conn, ran)
}

/// The names `table` goes by in `sql`: itself, and each alias it is given (`FROM t d`, `JOIN t AS d`).
pub(crate) fn names_of(sql: &str, table: &str) -> Vec<String> {
    const NOT_ALIASES: [&str; 16] = [
        "WHERE", "JOIN", "ON", "LEFT", "INNER", "CROSS", "USING", "GROUP", "ORDER", "LIMIT",
        "INDEXED", "NOT", "UNION", "SET", "VALUES", "AND",
    ];
    let words: Vec<&str> = sql
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
        .collect();
    let mut out = vec![table.to_owned()];
    for (i, w) in words.iter().enumerate() {
        if !w.eq_ignore_ascii_case(table) {
            continue;
        }
        let mut next = words.get(i + 1).copied();
        if next.is_some_and(|n| n.eq_ignore_ascii_case("AS")) {
            next = words.get(i + 2).copied();
        }
        if let Some(alias) = next {
            if !NOT_ALIASES.iter().any(|k| k.eq_ignore_ascii_case(alias)) {
                out.push(alias.to_owned());
            }
        }
    }
    out
}

/// The table a plan line `<verb> <name> …` reads, when `name` is one of `names`.
fn reads<'a>(line: &'a str, verb: &str, names: &[String]) -> Option<&'a str> {
    let rest = line.strip_prefix(verb)?.strip_prefix(' ')?;
    let name = rest.split(' ').next().unwrap_or("");
    names.iter().any(|n| n == name).then_some(rest)
}

/// Every finding of the three rules in `plans`, except those `allow` grants `op`.
pub(crate) fn findings(
    op: &str,
    plans: &[(String, Vec<String>)],
    allow: &[Allowed],
) -> Vec<Finding> {
    let mut out = Vec::new();
    for (sql, lines) in plans {
        let mut found = Vec::new();
        let items = names_of(sql, "items");
        // R2's second half: a line that loads an items row.
        let loads_item = lines.iter().any(|l| {
            reads(l, "SEARCH", &items).is_some_and(|rest| {
                rest.contains("USING INTEGER PRIMARY KEY") || rest.contains("USING INDEX")
            })
        });
        for table in LARGE {
            let names = names_of(sql, table);
            for line in lines {
                if let Some(rest) = reads(line, "SCAN", &names) {
                    if !rest.contains("USING COVERING INDEX") {
                        found.push((Rule::Scan, table, line));
                    } else if loads_item {
                        found.push((Rule::RowWalk, table, line));
                    }
                }
            }
        }
        for line in lines {
            if reads(line, "SEARCH", &items)
                .is_some_and(|rest| rest.contains("USING INDEX idx_items_kind_status"))
            {
                found.push((Rule::KindRange, "items", line));
            }
        }
        for table in REGISTRY {
            let names = names_of(sql, table);
            for line in lines {
                if reads(line, "SCAN", &names).is_some() {
                    found.push((Rule::RegistryScan, table, line));
                }
            }
        }
        for (rule, table, line) in found {
            if !allowed(op, rule, table, sql, allow) {
                out.push(Finding {
                    rule,
                    table,
                    line: line.clone(),
                    sql: sql.clone(),
                });
            }
        }
    }
    out
}

/// Whether `allow` grants `op` the finding of `rule` on `table` in `sql`.
fn allowed(op: &str, rule: Rule, table: &str, sql: &str, allow: &[Allowed]) -> bool {
    allow.iter().any(|a| {
        (a.op == "*" || a.op == op)
            && a.rule == rule
            && (a.table == "*" || a.table == table)
            && sql.contains(a.fragment)
    })
}

/// The statement heads the suite audit reads no plan for: a transaction's control, a pragma, schema
/// changes (no query to plan), and an `EXPLAIN` (the audit's own, or a test's).
const NOT_PLANNED: [&str; 10] = [
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "SAVEPOINT",
    "RELEASE",
    "PRAGMA",
    "CREATE",
    "DROP",
    "ALTER",
    "EXPLAIN",
];

/// The statement texts this process has audited, by hash: each is planned once, whichever `Db` ran it.
/// A read lock first: nearly every statement a test runs is a text the process has seen, and the
/// suite's parallel tests would otherwise queue on one lock for each of them.
static AUDITED: LazyLock<RwLock<HashSet<u64>>> = LazyLock::new(RwLock::default);

/// Whether the text `sql` (hashed `hash`) is one the suite audit plans and the process has not seen
/// before, marking it seen.
pub(crate) fn first_sight(hash: u64, sql: &str) -> bool {
    let head = sql.trim_start();
    if NOT_PLANNED.iter().any(|k| {
        head.get(..k.len())
            .is_some_and(|h| h.eq_ignore_ascii_case(k))
    }) {
        return false;
    }
    if AUDITED
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .contains(&hash)
    {
        return false;
    }
    AUDITED
        .write()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(hash)
}

/// How many times the suite audit planned each text (for the test that it plans each once).
#[cfg(test)]
static EXPLAINED: LazyLock<Mutex<std::collections::HashMap<String, usize>>> =
    LazyLock::new(Mutex::default);

/// How many times the suite audit planned `sql` in this process.
#[cfg(test)]
pub(crate) fn times_explained(sql: &str) -> usize {
    EXPLAINED.lock().unwrap().get(sql).copied().unwrap_or(0)
}

/// Where `JKB_PLAN_AUDIT_RECORD` asks the suite audit to append its findings, one JSON line each,
/// instead of failing the test that ran them: how a baseline is taken.
static RECORD: LazyLock<Option<std::path::PathBuf>> = LazyLock::new(|| {
    std::env::var_os("JKB_PLAN_AUDIT_RECORD")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
});

/// The suite audit of `texts`, statements a job labelled `label` ran on `conn`: each one's plan, read
/// by [`crate::tracer::plan_lines`] (a text whose plan cannot be read, say of a temporary table its
/// job dropped, is skipped), judged by [`Rule::Scan`] and [`Rule::RegistryScan`] under
/// [`suite::SUITE`]. Under `JKB_PLAN_AUDIT_RECORD` the findings are appended to that file and none is
/// returned.
pub(crate) fn audit(conn: &Connection, label: &'static str, texts: Vec<String>) -> Vec<Finding> {
    let mut plans = Vec::new();
    for sql in texts {
        #[cfg(test)]
        {
            *EXPLAINED.lock().unwrap().entry(sql.clone()).or_default() += 1;
        }
        if let Some(lines) = crate::tracer::plan_lines(conn, &sql) {
            plans.push((sql, lines));
        }
    }
    let found: Vec<Finding> = findings(label, &plans, suite::SUITE)
        .into_iter()
        .filter(|f| matches!(f.rule, Rule::Scan | Rule::RegistryScan))
        .collect();
    if found.is_empty() {
        return found;
    }
    if let Some(path) = RECORD.as_ref() {
        if record(path, &found).is_ok() {
            return Vec::new();
        }
    }
    found
}

/// Append each of `found` to `path` as one JSON line.
fn record(path: &std::path::Path, found: &[Finding]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut out = String::new();
    for f in found {
        out.push_str(
            &serde_json::json!({
                "rule": format!("{:?}", f.rule),
                "table": f.table,
                "line": f.line,
                "sql": f.sql,
            })
            .to_string(),
        );
        out.push('\n');
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(out.as_bytes())
}

/// What a test whose statements broke the suite audit panics with: each finding, and the remedy.
pub(crate) fn failure(found: &[Finding]) -> String {
    use std::fmt::Write as _;
    let mut out = String::from(
        "the plan audit found a statement reading more of a large table than it needs:\n",
    );
    for f in found {
        let _ = writeln!(
            out,
            "  {:?} on {}: plan line `{}`\n    in: {}",
            f.rule,
            f.table,
            f.line,
            f.sql.split_whitespace().collect::<Vec<_>>().join(" ")
        );
    }
    out.push_str(
        "Remedy: add an index the statement can use, or, if the scan is deliberate (a one-shot \
         sweep, never on a poll path), an allowance with its why in \
         crates/jkb-core/src/plan_audit/suite.rs.",
    );
    out
}

/// Run `f` on its own connection to the database at `path`, and the virtual-machine steps each
/// statement it ran took, summed over its runs, by statement text: the work a statement did, which
/// a query plan does not show (a keyed search fed a key set that grows with history plans the same
/// at any size).
///
/// Each run is measured from its start (`SQLITE_TRACE_STMT`) to its end (`SQLITE_TRACE_PROFILE`) as
/// the difference of the statement's `SQLITE_STMTSTATUS_VM_STEP` counter, which accumulates over
/// the life of a prepared statement: so a statement cached and run again is counted once a run.
#[cfg(test)]
pub(crate) fn steps(
    path: &Path,
    f: impl FnOnce(&crate::Conn<'_>),
) -> std::collections::BTreeMap<String, i64> {
    use rusqlite::trace::{TraceEvent, TraceEventCodes};
    use rusqlite::StatementStatus;
    use std::collections::{BTreeMap, HashMap};
    type Tally = (HashMap<String, i64>, BTreeMap<String, i64>);
    let mut conn = crate::db::open(path, &crate::in_tree_registry().unwrap()).unwrap();
    let tally: Arc<Mutex<Tally>> = Arc::default();
    let sink = Arc::clone(&tally);
    conn.trace_v2(
        TraceEventCodes::SQLITE_TRACE_STMT | TraceEventCodes::SQLITE_TRACE_PROFILE,
        Some(move |e: TraceEvent<'_>| {
            let mut t = sink.lock().unwrap();
            let (started, totals) = &mut *t;
            match e {
                // A trigger's subprogram is traced as a comment naming it: part of its statement.
                TraceEvent::Stmt(_, sql) if sql.trim_start().starts_with("--") => {}
                TraceEvent::Stmt(stmt, _) => {
                    let at = i64::from(stmt.get_status(StatementStatus::VmStep));
                    started.insert(stmt.sql().into_owned(), at);
                }
                TraceEvent::Profile(stmt, _) => {
                    let sql = stmt.sql().into_owned();
                    let now = i64::from(stmt.get_status(StatementStatus::VmStep));
                    let from = started.remove(&sql).unwrap_or(0);
                    *totals.entry(sql).or_default() += now - from;
                }
                _ => {}
            }
        }),
    )
    .unwrap();
    f(&crate::Conn::for_test(&conn));
    conn.trace_v2(TraceEventCodes::empty(), None::<fn(TraceEvent<'_>)>)
        .unwrap();
    let out = tally.lock().unwrap().1.clone();
    out
}

/// The work a statement may grow by from `base` to a fixture four times its size and still count
/// as bounded: one more b-tree level, never anything linear in history.
#[cfg(test)]
fn grown_past(base: i64, grown: i64) -> bool {
    grown > base * 5 / 4 + 200
}

/// [`Rule::Grows`]: every statement of `grown` (its [`steps`] on a fixture four times `base`'s)
/// whose work exceeds its work on `base` by more than [`grown_past`]'s slack, except those `allow`
/// grants `op`. A statement `base` never ran is measured from nothing. Its finding's `line` is
/// `vm steps <base> -> <grown>`, and its `table` the first [`LARGE`] or [`REGISTRY`] table the
/// statement names.
#[cfg(test)]
pub(crate) fn growth(
    op: &str,
    base: &std::collections::BTreeMap<String, i64>,
    grown: &std::collections::BTreeMap<String, i64>,
    allow: &[Allowed],
) -> Vec<Finding> {
    let mut out = Vec::new();
    for (sql, &after) in grown {
        let before = base.get(sql).copied().unwrap_or(0);
        if !grown_past(before, after) {
            continue;
        }
        let table = first_table(sql);
        if !allowed(op, Rule::Grows, table, sql, allow) {
            out.push(Finding {
                rule: Rule::Grows,
                table,
                line: format!("vm steps {before} -> {after}"),
                sql: sql.clone(),
            });
        }
    }
    out
}

/// The first [`LARGE`] or [`REGISTRY`] table `sql` names, by where it is named; `""` for none.
#[cfg(test)]
fn first_table(sql: &str) -> &'static str {
    let lower = sql.to_ascii_lowercase();
    let ident = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    LARGE
        .iter()
        .chain(REGISTRY.iter())
        .filter_map(|t| {
            lower
                .match_indices(t)
                .find(|(at, _)| {
                    !ident(lower[..*at].chars().next_back())
                        && !ident(lower[at + t.len()..].chars().next())
                })
                .map(|(at, _)| (at, *t))
        })
        .min()
        .map_or("", |(_, t)| t)
}

/// Assert `plans` saw a statement containing `witness` (else the trace is blind) and that the rules
/// find nothing `allow` does not grant `op`.
#[cfg(test)]
pub(crate) fn assert_clean(
    op: &str,
    plans: &[(String, Vec<String>)],
    witness: &str,
    allow: &[Allowed],
) {
    assert!(
        plans.iter().any(|(sql, _)| sql.contains(witness)),
        "{op}: the trace saw no statement containing `{witness}`: the detector is blind"
    );
    let found = findings(op, plans, allow);
    assert!(
        found.is_empty(),
        "{op} reads more of a large table than it needs: {found:#?}"
    );
}

#[cfg(test)]
mod tests {
    use super::{findings, growth, steps, Allowed, Rule};

    fn plan(sql: &str, lines: &[&str]) -> (String, Vec<String>) {
        (
            sql.to_owned(),
            lines.iter().map(|l| (*l).to_owned()).collect(),
        )
    }

    fn rules(plans: &[(String, Vec<String>)]) -> Vec<(Rule, &'static str)> {
        findings("op", plans, &[])
            .into_iter()
            .map(|f| (f.rule, f.table))
            .collect()
    }

    /// R1 sees a scan by alias as well as by name, and lets a covering index's scan through.
    #[test]
    fn the_scan_rule_sees_aliases_and_spares_covering_indexes() {
        let plans = [
            plan(
                "SELECT d.kind FROM exec_delivery d WHERE d.session = ?1",
                &["SCAN d"],
            ),
            plan(
                "SELECT id FROM items WHERE claimant_id IS NOT NULL",
                &["SCAN items"],
            ),
            plan(
                "SELECT agent_id, max(at) FROM task_transitions GROUP BY agent_id",
                &["SCAN task_transitions USING COVERING INDEX idx_x"],
            ),
        ];
        assert_eq!(
            rules(&plans),
            [(Rule::Scan, "exec_delivery"), (Rule::Scan, "items")]
        );
    }

    /// R2 flags the old containment join's real plan, and passes a covering scan with no items
    /// lookup.
    #[test]
    fn the_row_walk_rule_flags_the_old_containment_join() {
        let join = plan(
            "SELECT c.parent_item_id, c.child_item_id, i.kind FROM containment c
               JOIN items i ON i.id = c.child_item_id
              ORDER BY c.parent_item_id, c.position, c.child_item_id",
            &[
                "SCAN c USING COVERING INDEX idx_containment_parent",
                "SEARCH i USING INTEGER PRIMARY KEY (rowid=?)",
            ],
        );
        assert_eq!(rules(&[join]), [(Rule::RowWalk, "containment")]);
        let walk = plan(
            "SELECT parent_item_id, child_item_id FROM containment INDEXED BY idx_containment_parent
              ORDER BY parent_item_id, position, child_item_id",
            &["SCAN containment USING COVERING INDEX idx_containment_parent"],
        );
        assert_eq!(rules(&[walk]), []);
        // A non-covering index lookup of the item is a row load too.
        let by_index = plan(
            "SELECT t.item_id, i.uid FROM tag_applications t JOIN items i ON i.uid = t.value",
            &[
                "SCAN t USING COVERING INDEX idx_tags",
                "SEARCH i USING INDEX sqlite_autoindex_items_1 (uid=?)",
            ],
        );
        assert_eq!(rules(&[by_index]), [(Rule::RowWalk, "tag_applications")]);
    }

    /// R3 flags a kind range read row by row, and passes a covering one.
    #[test]
    fn the_kind_range_rule_flags_the_old_kind_in_read() {
        let old = plan(
            "SELECT id, uid, kind, status FROM items WHERE kind IN (?1, ?2, ?3, 'task')",
            &["SEARCH items USING INDEX idx_items_kind_status (kind=?)"],
        );
        assert_eq!(rules(&[old]), [(Rule::KindRange, "items")]);
        let covering = plan(
            "SELECT id, kind FROM items INDEXED BY idx_items_kind_status WHERE kind < ?1",
            &["SEARCH items USING COVERING INDEX idx_items_kind_status (kind<?)"],
        );
        assert_eq!(rules(&[covering]), []);
    }

    /// An allowance names its op, its rule and its table: it excuses nothing else.
    #[test]
    fn an_allowance_excuses_only_its_own_op_rule_and_table() {
        let old = plan(
            "SELECT id FROM items WHERE kind IN (?1, ?2)",
            &["SEARCH items USING INDEX idx_items_kind_status (kind=?)"],
        );
        let allow = |op, rule| Allowed {
            op,
            fragment: "WHERE kind IN (?1, ?2)",
            table: "items",
            rule,
            why: "a test",
        };
        let plans = [old];
        assert!(findings("a", &plans, &[allow("a", Rule::KindRange)]).is_empty());
        assert_eq!(
            findings("b", &plans, &[allow("a", Rule::KindRange)]).len(),
            1
        );
        assert_eq!(findings("a", &plans, &[allow("a", Rule::Scan)]).len(), 1);
    }

    /// The session registry's table, named by the statements below.
    const SESSIONS: &str = "claude_sessions"; // harness-leak: the registry table the rule is about

    /// R4 flags the real plan, on today's schema, of the whole-registry group-by the session states
    /// read before: with the registry's state index (the sessions extension's V1) it scans a
    /// covering index, which R1 spares.
    #[test]
    fn the_registry_rule_flags_the_whole_registry_group_by() {
        let db = crate::Db::open_in_memory().unwrap();
        let sql = format!(
            "SELECT session, count(*) FILTER (WHERE ended_at IS NULL),
                    count(*) FILTER (WHERE pid = '')
               FROM {SESSIONS} GROUP BY session"
        );
        let plans = db.read(move |c| Ok(super::plans_of(c, vec![sql]))).unwrap();
        let lines = &plans[0].1;
        assert!(
            lines
                .iter()
                .any(|l| l.starts_with(&format!("SCAN {SESSIONS} USING COVERING INDEX"))),
            "the statement's plan: {lines:#?}"
        );
        assert_eq!(rules(&plans), [(Rule::RegistryScan, SESSIONS)]);
        // A keyed search of the registry is no finding.
        let keyed = plan(
            "SELECT count(*) FROM claude_sessions WHERE session = ?1", // harness-leak: the registry table the rule is about
            &["SEARCH claude_sessions USING COVERING INDEX idx_claude_sessions_state (session=?)"], // harness-leak: as above
        );
        assert_eq!(rules(&[keyed]), []);
    }

    /// A registry of `n` sessions, each with a live and an ended process row, in a database at
    /// `path`.
    fn registry_of(path: &std::path::Path, n: usize) {
        let db = crate::Db::open(path).unwrap();
        db.write_txn("t", move |c, _| {
            for i in 0..n {
                for (pid, ended) in [("1", None), ("2", Some(2_i64))] {
                    c.execute(
                        &format!(
                            "INSERT INTO {SESSIONS} (session, pid, instance, cwd, started_at,
                                                     start_source, seen_at, ended_at, end_reason)
                             VALUES (?1, ?2, 'h', '/w', 1, 'startup', 1, ?3,
                                     CASE WHEN ?3 IS NULL THEN NULL ELSE 'other' END)"
                        ),
                        rusqlite::params![format!("s-{i:06}"), pid, ended],
                    )?;
                }
            }
            Ok(())
        })
        .unwrap();
    }

    /// The states of the sessions of the JSON array `?1`, keyed.
    fn states_sql() -> String {
        format!(
            "SELECT session, count(*) FILTER (WHERE ended_at IS NULL) FROM {SESSIONS}
              WHERE session IN (SELECT value FROM json_each(?1)) GROUP BY session"
        )
    }

    /// The work of the keyed states read on a registry of `n` sessions, asked about every session
    /// (`every`) or about three.
    fn states_steps(n: usize, every: bool) -> std::collections::BTreeMap<String, i64> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jkb.db");
        registry_of(&path, n);
        let asked: Vec<String> = (0..if every { n } else { 3 })
            .map(|i| format!("s-{i:06}"))
            .collect();
        steps(&path, |c| {
            let rows = c
                .prepare_cached(&states_sql())
                .unwrap()
                .query_map([crate::sql::json_strings(&asked)], |r| {
                    r.get::<_, String>(0)
                })
                .unwrap()
                .count();
            assert_eq!(rows, asked.len());
        })
    }

    /// R5 flags a keyed read fed every session the registry holds, whose plan is a search at any
    /// size, and passes the same read fed a fixed few.
    #[test]
    fn the_growth_rule_flags_a_key_set_that_grows_with_history() {
        let every = growth(
            "op",
            &states_steps(100, true),
            &states_steps(400, true),
            &[],
        );
        assert_eq!(
            every.iter().map(|f| (f.rule, f.table)).collect::<Vec<_>>(),
            [(Rule::Grows, SESSIONS)],
            "{every:#?}"
        );
        assert!(every[0].line.starts_with("vm steps "), "{every:#?}");
        let few = growth(
            "op",
            &states_steps(100, false),
            &states_steps(400, false),
            &[],
        );
        assert_eq!(few, [], "a fixed key set grew: {few:#?}");
    }

    /// An R5 allowance excuses only its own op.
    #[test]
    fn a_growth_allowance_excuses_only_its_own_op() {
        let (base, grown) = (states_steps(100, true), states_steps(400, true));
        let allow = [Allowed {
            op: "a",
            fragment: "json_each(?1)) GROUP BY session",
            table: SESSIONS,
            rule: Rule::Grows,
            why: "a test",
        }];
        assert!(growth("a", &base, &grown, &allow).is_empty());
        assert_eq!(growth("b", &base, &grown, &allow).len(), 1);
        let other_rule = [Allowed {
            rule: Rule::RegistryScan,
            ..allow[0]
        }];
        assert_eq!(growth("a", &base, &grown, &other_rule).len(), 1);
    }
}
