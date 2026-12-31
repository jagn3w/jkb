//! **The suite audit's allow list**: every statement a test runs that may scan a large table (or the
//! session registry) anyway, and why.
//!
//! An entry is an [`Allowed`]: `op` is an activity label (`"*"` for any), `fragment` a substring of
//! the statement's text as it runs and of one line of its source (so
//! `every_suite_allowance_is_live_and_reasoned` can find it there), `table` and `rule` the finding
//! it excuses (`table` `"*"` for any), and `why` the reason. A deliberate whole-table read (a
//! one-shot sweep, `doctor`, a rebuild, an unindexable query its asker chose) is allowed with its
//! real reason, and a reviewed deferral with the per-op test's. A scan found when the audit began and
//! not yet reviewed reads `"baseline, unreviewed"`: each is a task to fix, and this list only
//! shrinks. Each entry's comment names where its statement was first found.

use super::{Allowed, Rule};

/// The label of a test's whole-table dump ([`crate::activity::labelled`]): every row of a table,
/// to compare two states or search everything stored. Its scans are its purpose.
pub(crate) const TABLE_DUMP: &str = "test.table_dump";

/// The allowances (see the module docs).
pub(crate) const SUITE: &[Allowed] = &[
    // A test's whole-table dump (`undo::tests::dump`, `dump_rows`; jkb-cli's `ci_poll` tests).
    Allowed {
        op: TABLE_DUMP,
        fragment: "FROM",
        table: "*",
        rule: Rule::Scan,
        why: "a test comparing or searching every row of a table: whole by design, never run by jkb",
    },
    Allowed {
        op: TABLE_DUMP,
        fragment: "FROM",
        table: "*",
        rule: Rule::RegistryScan,
        why: "a test comparing or searching every row of a table: whole by design, never run by jkb",
    },
    // Deliberate whole-table reads: one-shot sweeps, the index stages, the query engine's unindexable predicates.
    // jkb-core/src/claude_session.rs:543 (harness-leak: the registry it names)
    Allowed {
        op: "*",
        fragment: "SELECT session FROM claude_sessions GROUP BY session HAVING max(seen_at) < ?1", // harness-leak: the session registry the allowance names
        table: "claude_sessions", // harness-leak: the session registry the allowance names
        rule: Rule::RegistryScan,
        why: "the registry's retention prune, once per session start (`session.started`), never on a poll: finding what aged out reads the registry whole",
    },
    // jkb-core/src/claude_session.rs:543 (harness-leak: the registry it names)
    Allowed {
        op: "*",
        fragment: "SELECT session FROM claude_sessions GROUP BY session HAVING max(seen_at) < ?1", // harness-leak: the session registry the allowance names
        table: "claude_sessions", // harness-leak: the session registry the allowance names
        rule: Rule::Scan,
        why: "the registry's retention prune, once per session start (`session.started`), never on a poll: finding what aged out reads the registry whole",
    },
    // jkb-core/src/claude_session/names.rs:142 (harness-leak: the registry it names)
    Allowed {
        op: "*",
        fragment: "DELETE FROM claude_session_names WHERE updated_at < ?1 AND session <> ?2", // harness-leak: the session registry the allowance names
        table: "claude_session_names", // harness-leak: the session registry the allowance names
        rule: Rule::RegistryScan,
        why: "the registry's retention prune, once per session start (`session.started`), never on a poll: what its session prune left behind",
    },
    // jkb-core/src/autonomy.rs:1006
    Allowed {
        op: "*",
        fragment: "WHERE session NOT IN (SELECT session FROM claude_sessions) AND session <> ?1", // harness-leak: the session registry the allowance names
        table: "claude_subagent_ends", // harness-leak: the session registry the allowance names
        rule: Rule::RegistryScan,
        why: "the registry's retention prune, once per session start (`session.started`), never on a poll: what its session prune left behind",
    },
    // jkb-core/src/autonomy.rs:1006
    Allowed {
        op: "*",
        fragment: "WHERE session NOT IN (SELECT session FROM claude_sessions) AND session <> ?1", // harness-leak: the session registry the allowance names
        table: "claude_subagent_activity", // harness-leak: the session registry the allowance names
        rule: Rule::RegistryScan,
        why: "the registry's retention prune, once per session start (`session.started`), never on a poll: what its session prune left behind",
    },
    // jkb-core/src/work_state.rs:263
    Allowed {
        op: "*",
        fragment: "SELECT DISTINCT session FROM claude_sessions INDEXED BY idx_claude_sessions_live_seen WHERE ended_at IS NULL", // harness-leak: the session registry the allowance names
        table: "claude_sessions", // harness-leak: the session registry the allowance names
        rule: Rule::RegistryScan,
        why: "the live sessions a launch is listed for: the partial index of process rows not ended, one row each, never the rows that have ended",
    },
    // jkb-core/src/work_state.rs:263
    Allowed {
        op: "*",
        fragment: "SELECT DISTINCT session FROM claude_sessions INDEXED BY idx_claude_sessions_live_seen WHERE ended_at IS NULL", // harness-leak: the session registry the allowance names
        table: "claude_sessions", // harness-leak: the session registry the allowance names
        rule: Rule::Scan,
        why: "the live sessions a launch is listed for: the partial index of process rows not ended, one row each, never the rows that have ended",
    },
    // jkb-core/src/timeline.rs:436
    Allowed {
        op: "*",
        fragment: "SELECT session, agent_id, item_id FROM agent_bindings ORDER BY session, agent_id",
        table: "agent_bindings",
        rule: Rule::RegistryScan,
        why: "`Bindings::read`: every binding, which attributes an old transition to the session its actor spoke for; bounding it is a retention decision, deferred",
    },
    // jkb-core/src/timeline.rs:436
    Allowed {
        op: "*",
        fragment: "SELECT session, agent_id, item_id FROM agent_bindings",
        table: "agent_bindings",
        rule: Rule::RegistryScan,
        why: "the whole derivation's bindings (`work_state::InScope`, every task in scope): the board derives every task's state, and any task may have been bound at any time",
    },
    // jkb-core/src/work_state.rs:412
    Allowed {
        op: "*",
        fragment: "WHERE NOT EXISTS (SELECT 1 FROM claude_subagent_ends e", // harness-leak: the session registry the allowance names
        table: "claude_subagent_activity", // harness-leak: the session registry the allowance names
        rule: Rule::RegistryScan,
        why: "the running subagents (`task.board`'s whole derivation, `claude_session::running_subagents`): a subagent bound to any task may be running", // harness-leak: the session registry the allowance names
    },
    // jkb-core/src/timeline/summary.rs:1995
    Allowed {
        op: "*",
        fragment: "FROM exec_requests r LEFT JOIN exec_delivery d ON d.request_id = r.id",
        table: "exec_requests",
        rule: Rule::Scan,
        why: "Activity::read: every session's newest run request, a whole-history group-by read once a summary (not once a card); bounding it to the named sessions is deferred until the op log shows it matters",
    },
    // jkb-index/src/vector.rs:36
    Allowed {
        op: "*",
        fragment: "NOT IN (SELECT id FROM items WHERE content IS NOT",
        table: "items",
        rule: Rule::Scan,
        why: "the stale-vector sweep and its count (`jkb index --sweep`, `doctor`, `kb.health`): a whole-index walk by design",
    },
    // jkb-index/tests/integration.rs:1016 T
    Allowed {
        op: "*",
        fragment: "SELECT i.id FROM items i",
        table: "items",
        rule: Rule::Scan,
        why: "the query engine (`Query::evaluate`): a structural query is a filter over items, and one no index serves (match-all, `due:today`, a negation, the ready frontier's anti-joins) reads every item. Its hot callers (the ready frontier, the unplanned view) are tasks of their own",
    },
    // jkb-core/src/timeline.rs:599
    Allowed {
        op: "*",
        fragment: "LIKE 'session:%' AND instr(t.agent_id, '@' || ?1 || ':') > 0)",
        table: "task_transitions",
        rule: Rule::Scan,
        why: "timeline::last_event_reads: each actor's newest status move, a whole-history read; bounding it is deferred with Activity::read's",
    },
    // jkb-core/src/item.rs:181
    Allowed {
        op: "*",
        fragment: "FROM items i WHERE i.content IS NOT NULL",
        table: "items",
        rule: Rule::Scan,
        why: "`kb grep` reads the content of every item in its scope, by design; and the embed pass before any vector table exists, which has every item with content to embed",
    },
    // jkb-ingest/src/pipeline.rs:736
    Allowed {
        op: "*",
        fragment: "JOIN items c ON c.id = e.src_item_id AND c.kind = 'chunk'",
        table: "items",
        rule: Rule::Scan,
        why: "the index stage's rechunk backlog (`index_pending`): a sweep after a capture, never on a poll",
    },
    // jkb-core/src/item.rs:169
    Allowed {
        op: "*",
        fragment: "OR NOT EXISTS (SELECT 1 FROM vector_sources vs",
        table: "items",
        rule: Rule::Scan,
        why: "the embed pass's backlog (items with no current vector): the index stage's sweep after a capture, never on a poll",
    },
    // jkb-index/src/vector.rs:893
    Allowed {
        op: "*",
        fragment: "WHERE content IS NOT NULL AND kind <> 'document'",
        table: "items",
        rule: Rule::Scan,
        why: "the vector index's rebuild (`jkb index --rebuild`): re-embeds every item, so it reads them all",
    },
    // Statements of the tests themselves.
    // jkb-api/src/land/tests.rs:170 T
    Allowed {
        op: "*",
        fragment: "SELECT count(*) FROM exec_requests WHERE kind = 'land'",
        table: "exec_requests",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-cli/tests/cli.rs:5192 T
    Allowed {
        op: "*",
        fragment: "SELECT DISTINCT actor FROM changelog",
        table: "changelog",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/autonomy/tests.rs:99 T
    Allowed {
        op: "*",
        fragment: "SELECT id, created_at FROM exec_delivery WHERE kind = 'autonomy_nudge' ORDER BY id",
        table: "exec_delivery",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/changelog.rs:943 T
    Allowed {
        op: "*",
        fragment: "SELECT op FROM changelog ORDER BY id DESC LIMIT 1",
        table: "changelog",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/claude_session/tests.rs:409 T (harness-leak: the registry it names)
    Allowed {
        op: "*",
        fragment: "SELECT seen_at, session, pid FROM claude_sessions WHERE", // harness-leak: the session registry the allowance names
        table: "claude_sessions", // harness-leak: the session registry the allowance names
        rule: Rule::RegistryScan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/claude_session/tests.rs:409 T (harness-leak: the registry it names)
    Allowed {
        op: "*",
        fragment: "SELECT seen_at, session, pid FROM claude_sessions WHERE", // harness-leak: the session registry the allowance names
        table: "claude_sessions", // harness-leak: the session registry the allowance names
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/claude_session/tests.rs:347 T (harness-leak: the registry it names)
    Allowed {
        op: "*",
        fragment: "DELETE FROM claude_sessions WHERE pid = '0' AND instance = 'a'", // harness-leak: the session registry the allowance names
        table: "claude_sessions", // harness-leak: the session registry the allowance names
        rule: Rule::RegistryScan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/claude_session/tests.rs:347 T (harness-leak: the registry it names)
    Allowed {
        op: "*",
        fragment: "DELETE FROM claude_sessions WHERE pid = '0' AND instance = 'a'", // harness-leak: the session registry the allowance names
        table: "claude_sessions", // harness-leak: the session registry the allowance names
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/exec/chain/tests.rs:205 T
    Allowed {
        op: "*",
        fragment: "SELECT count(*) FROM exec_delivery WHERE kind = 'exec_chain_result'",
        table: "exec_delivery",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/exec/chain/tests.rs:212 T
    Allowed {
        op: "*",
        fragment: "SELECT count(*) FROM exec_delivery WHERE kind = 'exec_result'",
        table: "exec_delivery",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/exec/tests.rs:2174 T
    Allowed {
        op: "*",
        fragment: "SELECT count(*) FROM exec_requests WHERE state = 'expired'",
        table: "exec_requests",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/plan.rs:1931 T
    Allowed {
        op: "*",
        fragment: "SELECT parent_item_id AS parent, child_item_id AS child FROM containment",
        table: "containment",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/retire_tests.rs:194 T
    Allowed {
        op: "*",
        fragment: "SELECT * FROM items ORDER BY id",
        table: "items",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/retire_tests.rs:195 T
    Allowed {
        op: "*",
        fragment: "SELECT * FROM placements ORDER BY item_id, namespace_id, role",
        table: "placements",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/retire_tests.rs:196 T
    Allowed {
        op: "*",
        fragment: "SELECT * FROM tag_applications ORDER BY id",
        table: "tag_applications",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/retire_tests.rs:197 T
    Allowed {
        op: "*",
        fragment: "SELECT * FROM edges ORDER BY id",
        table: "edges",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/retire_tests.rs:198 T
    Allowed {
        op: "*",
        fragment: "SELECT * FROM containment ORDER BY child_item_id",
        table: "containment",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/retire_tests.rs:428 T
    Allowed {
        op: "*",
        fragment: "SELECT count(DISTINCT txn_id) FROM changelog WHERE actor = 'doctor'",
        table: "changelog",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/timeline/summary/tests.rs:167 T
    Allowed {
        op: "*",
        fragment: "UPDATE items SET claimant_id = NULL, claimed_at = NULL",
        table: "items",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/timeline/summary/tests.rs:936 T
    Allowed {
        op: "*",
        fragment: "UPDATE claude_session_names SET claude_title = NULL", // harness-leak: the session registry the allowance names
        table: "claude_session_names", // harness-leak: the session registry the allowance names
        rule: Rule::RegistryScan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/timeline/tests.rs:252 T
    Allowed {
        op: "*",
        fragment: "UPDATE claude_sessions SET ended_at = ?1, end_reason = 'other'", // harness-leak: the session registry the allowance names
        table: "claude_sessions", // harness-leak: the session registry the allowance names
        rule: Rule::RegistryScan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/timeline/tests.rs:252 T
    Allowed {
        op: "*",
        fragment: "UPDATE claude_sessions SET ended_at = ?1, end_reason = 'other'", // harness-leak: the session registry the allowance names
        table: "claude_sessions", // harness-leak: the session registry the allowance names
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/undo.rs:6277 T
    Allowed {
        op: "*",
        fragment: "SELECT DISTINCT txn_id FROM changelog WHERE op <> 'undo' ORDER BY txn_id",
        table: "changelog",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/task.rs:927
    Allowed {
        op: "*",
        fragment: "SELECT count(*) FROM containment",
        table: "containment",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/undo.rs:2772 T
    Allowed {
        op: "*",
        fragment: "SELECT weight FROM edges",
        table: "edges",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/undo.rs:4114 T
    Allowed {
        op: "*",
        fragment: "UPDATE edges SET created_at = '2001-02-03T04:05:06.007Z'",
        table: "edges",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/work_state.rs:251
    Allowed {
        op: "*",
        fragment: "SELECT session, count(*) FILTER (WHERE ended_at IS NULL),",
        table: "claude_sessions", // harness-leak: the session registry the allowance names
        rule: Rule::RegistryScan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/work_state/tests.rs:1089 T
    Allowed {
        op: "*",
        fragment: "SELECT session, coalesce(operator_name, first_message) FROM",
        table: "claude_session_names", // harness-leak: the session registry the allowance names
        rule: Rule::RegistryScan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-ingest/tests/pipeline.rs:1344 T
    Allowed {
        op: "*",
        fragment: "SELECT count(*) FROM items WHERE content IS NOT NULL",
        table: "items",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-sync/tests/sync.rs:1529 T
    Allowed {
        op: "*",
        fragment: "DELETE FROM placements WHERE role = 'primary'",
        table: "placements",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-sync/tests/sync.rs:707 T
    Allowed {
        op: "*",
        fragment: "WHERE b.uri = ?1 AND p.role = 'primary'",
        table: "placements",
        rule: Rule::Scan,
        why: "a test's own fixture or inspection, never run by jkb",
    },
    // jkb-core/src/claude_session.rs `list_sql` (harness-leak: the registry it names)
    Allowed {
        op: "*",
        fragment: "ORDER BY seen_at ",
        table: "claude_sessions", // harness-leak: the session registry the allowance names
        rule: Rule::RegistryScan,
        why: "the session listing's first page: an index walk in order, bounded by LIMIT ?; resumed pages are range seeks (the listing's plan test pins both)",
    },
    // jkb-core/src/claude_session.rs `list_sql` (harness-leak: the registry it names)
    Allowed {
        op: "*",
        fragment: "ORDER BY seen_at ",
        table: "claude_sessions", // harness-leak: the session registry the allowance names
        rule: Rule::Scan,
        why: "the session listing's first page: an index walk in order, bounded by LIMIT ?; resumed pages are range seeks (the listing's plan test pins both)",
    },
    // Found when the audit began and not yet reviewed: each is a scan on a path that may be hot, and a task to fix.
    // jkb-core/src/claim.rs:341
    Allowed {
        op: "*",
        fragment: "SELECT id, uid, claimant_id, claimed_at FROM items",
        table: "items",
        rule: Rule::Scan,
        why: "baseline, unreviewed",
    },
    // jkb-core/src/exec.rs:1161
    Allowed {
        op: "*",
        fragment: "AND started_at + timeout_ms + ?2 <= ?1 ORDER BY id",
        table: "exec_requests",
        rule: Rule::Scan,
        why: "baseline, unreviewed",
    },
    // jkb-core/src/exec_delivery.rs:454
    Allowed {
        op: "*",
        fragment: "AND EXISTS (SELECT 1 FROM task_assignments a WHERE a.delivery_id = d.id AND a.state =",
        table: "exec_delivery",
        rule: Rule::Scan,
        why: "baseline, unreviewed",
    },
    // jkb-core/src/exec_delivery.rs:488
    Allowed {
        op: "*",
        fragment: "(d.agent_id IS NULL OR d.agent_gone_at IS NOT NULL OR r.ended_at + ?5 <= ?1)",
        table: "exec_requests",
        rule: Rule::Scan,
        why: "baseline, unreviewed",
    },
    // jkb-core/src/exec_delivery.rs:477
    Allowed {
        op: "*",
        fragment: "AND s.ended_at IS NULL AND s.inbox_socket IS NOT NULL AND s.inbox_token IS NOT NULL",
        table: "exec_delivery",
        rule: Rule::Scan,
        why: "baseline, unreviewed",
    },
    // jkb-core/src/exec/land.rs:357
    Allowed {
        op: "*",
        fragment: "SELECT id FROM exec_requests WHERE kind = 'land' AND state = 'pending'",
        table: "exec_requests",
        rule: Rule::Scan,
        why: "baseline, unreviewed",
    },
    // jkb-core/src/staging.rs:456
    Allowed {
        op: "*",
        fragment: "WHERE onto = ?1 AND event IN ('land', 'observed_landed') ORDER BY id",
        table: "task_transitions",
        rule: Rule::Scan,
        why: "baseline, unreviewed",
    },
    // jkb-core/src/exec/land.rs:185
    Allowed {
        op: "*",
        fragment: "SELECT id FROM exec_requests WHERE kind = 'land' AND state = 'running'",
        table: "exec_requests",
        rule: Rule::Scan,
        why: "baseline, unreviewed",
    },
    // jkb-core/src/trace/fold.rs:427
    Allowed {
        op: "*",
        fragment: "SELECT session, agent_id, agent_type FROM claude_subagent_activity", // harness-leak: the session registry the allowance names
        table: "claude_subagent_activity", // harness-leak: the session registry the allowance names
        rule: Rule::RegistryScan,
        why: "baseline, unreviewed",
    },
    // jkb-core/src/trace/report.rs:205
    Allowed {
        op: "*",
        fragment: "SELECT b.session, b.agent_id, i.uid FROM agent_bindings b JOIN items i ON i.id = b.item_id",
        table: "agent_bindings",
        rule: Rule::RegistryScan,
        why: "baseline, unreviewed",
    },
    // jkb-core/src/timeline.rs:1027
    Allowed {
        op: "*",
        fragment: "FROM exec_requests e LEFT JOIN items i ON i.id = e.task_id",
        table: "exec_requests",
        rule: Rule::Scan,
        why: "baseline, unreviewed",
    },
    // jkb-ingest/src/pipeline.rs:1094
    Allowed {
        op: "*",
        fragment: "SELECT id FROM items WHERE uid = ?1 OR uid GLOB ?2 ORDER BY",
        table: "items",
        rule: Rule::Scan,
        why: "baseline, unreviewed",
    },
    // jkb-core/src/operator_notice.rs:166
    Allowed {
        op: "*",
        fragment: "ORDER BY session LIMIT ?1",
        table: "claude_sessions", // harness-leak: the session registry the allowance names
        rule: Rule::RegistryScan,
        why: "baseline, unreviewed",
    },
    // jkb-core/src/work_floor.rs:617
    Allowed {
        op: "*",
        fragment: "SELECT land FROM exec_requests WHERE kind = 'land'",
        table: "exec_requests",
        rule: Rule::Scan,
        why: "baseline, unreviewed",
    },
    // jkb-core/src/work_floor.rs:641
    Allowed {
        op: "*",
        fragment: "SELECT at, item_id, to_status FROM task_transitions ORDER BY id DESC",
        table: "task_transitions",
        rule: Rule::Scan,
        why: "baseline, unreviewed",
    },

];
