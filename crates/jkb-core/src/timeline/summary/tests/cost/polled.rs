//! The scan detector ([`plan_audit`]) over every other op Code Factory polls, on the summary's
//! operator-shape fixture: `task.unplanned`, `task.board` and `mq.poll`. Each test runs the
//! `jkb-core` reads the op's `jkb-api` handler composes — the handlers add no SQL of their own — and
//! asserts no finding outside the op's own allowances.

use super::super::T0;
use super::{
    slow_summary_fixture, Noise, BINDINGS, BINDINGS_TABLE, BINDINGS_WHY, GRAPH_NODES,
    GRAPH_NODES_WHY, NOISE_GROUP, NOISE_TOPIC,
};

/// The session registry's tables the allowances name.
const SESSIONS_TABLE: &str = "claude_sessions"; // harness-leak: the registry tables it allows
const ACTIVITY_TABLE: &str = "claude_subagent_activity"; // harness-leak: as above

/// `work_state::launched_live`'s live sessions: a walk of the registry's partial index of rows not
/// ended.
const LIVE_SESSIONS: &str = "INDEXED BY idx_claude_sessions_live_seen WHERE ended_at IS NULL"; // harness-leak: the registry index it allows
const LIVE_SESSIONS_WHY: &str = "the live sessions a launch is listed for: the partial index of \
    process rows not ended, one row each, never the rows that have ended";
use crate::plan_audit::{self, Allowed, Rule};

fn fixture() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jkb.db");
    slow_summary_fixture(&path, Noise::UNIT);
    (dir, path)
}

/// What `task.unplanned` is known to read on purpose.
const UNPLANNED_ALLOWED: &[Allowed] = &[Allowed {
    op: "task.unplanned",
    fragment: "WHERE i.id IN (SELECT i.id FROM items i INDEXED BY idx_items_task_graph",
    table: "items",
    rule: Rule::RowWalk,
    why: "`plan::unplanned_first`: the filter, order and limit walk the task index alone; the \
          rows read are only the listed tasks', for their titles",
}];

/// `task.unplanned` for one task named in `of` (`jkb_api::tasks::unplanned`): the unplanned set, the
/// task's reference and its own work, and for each listed task its claim, its strategy and its
/// findings.
#[test]
fn task_unplanned_scans_no_large_table() {
    let (_dir, path) = fixture();
    let read = plan_audit::plans(&path, |c| {
        let all = crate::plan::unplanned(c).unwrap();
        assert!(!all.is_empty(), "the fixture holds no unplanned task");
        let id = crate::task::resolve_ref(c, &all[0].uid).unwrap().unwrap();
        crate::plan::own_work(c, id).unwrap();
        for t in &all {
            crate::claim::holder(c, t.id).unwrap();
            crate::workflow::store::current(c, t.id).unwrap();
        }
        let ids: Vec<_> = all.iter().map(|t| t.id).collect();
        crate::plan::found_in_of(c, &ids).unwrap();
    });
    plan_audit::assert_clean(
        "task.unplanned",
        &read,
        "WITH RECURSIVE own",
        UNPLANNED_ALLOWED,
    );
}

/// What `task.board` is known to read on purpose.
const BOARD_ALLOWED: &[Allowed] = &[
    Allowed {
        op: "task.board",
        fragment: GRAPH_NODES,
        table: "items",
        rule: Rule::KindRange,
        why: GRAPH_NODES_WHY,
    },
    Allowed {
        op: "task.board",
        fragment: BINDINGS,
        table: BINDINGS_TABLE,
        rule: Rule::RegistryScan,
        why: BINDINGS_WHY,
    },
    Allowed {
        op: "task.board",
        fragment: "SELECT session, agent_id, item_id FROM agent_bindings",
        table: BINDINGS_TABLE,
        rule: Rule::RegistryScan,
        why: "the whole derivation's bindings (`work_state::InScope`, every task in scope): the board \
              derives every task's state, and any task may have been bound at any time",
    },
    Allowed {
        op: "task.board",
        fragment: "FROM claude_subagent_activity a", // harness-leak: the registry table it allows
        table: ACTIVITY_TABLE,
        rule: Rule::RegistryScan,
        why: "the whole derivation's running subagents: a subagent bound to any task the board \
              shows may be running",
    },
    Allowed {
        op: "task.board",
        fragment: LIVE_SESSIONS,
        table: SESSIONS_TABLE,
        rule: Rule::RegistryScan,
        why: LIVE_SESSIONS_WHY,
    },
    Allowed {
        op: "task.board",
        fragment: LIVE_SESSIONS,
        table: SESSIONS_TABLE,
        rule: Rule::Scan,
        why: LIVE_SESSIONS_WHY,
    },
    Allowed {
        op: "task.board",
        fragment: "SELECT uid, metadata FROM items WHERE kind = ?1 ORDER BY uid",
        table: "items",
        rule: Rule::KindRange,
        why: "the work queues (`queue::load_world_in`): one item a repo, and their metadata is read",
    },
];

/// `task.board` (`jkb_core::board::board`), unfiltered and for one repo.
#[test]
fn task_board_scans_no_large_table() {
    let (_dir, path) = fixture();
    let roles = [crate::roles::Role::Operator];
    let read = plan_audit::plans(&path, |c| {
        let all = crate::board::board(c, &roles, &crate::board::BoardFilter::default()).unwrap();
        let repo = crate::board::BoardFilter {
            repo: Some("t".to_owned()),
            ..crate::board::BoardFilter::default()
        };
        let one = crate::board::board(c, &roles, &repo).unwrap();
        assert!(
            !all.cards.is_empty() && !one.cards.is_empty(),
            "the fixture shows no card"
        );
    });
    plan_audit::assert_clean("task.board", &read, "FROM containment", BOARD_ALLOWED);
}

/// What `mq.poll` is known to read on purpose.
const POLL_ALLOWED: &[Allowed] = &[];

/// `mq.poll`: the read that asks whether a poll is needed, on a topic and on the run-request index,
/// then the poll itself, for a group with messages behind it.
#[test]
fn mq_poll_scans_no_large_table() {
    let (_dir, path) = fixture();
    let read = plan_audit::plans(&path, |c| {
        assert!(crate::mq::poll_needed(c, NOISE_TOPIC, NOISE_GROUP, 10, None, T0).unwrap());
        crate::exec::index_poll_needed(c, NOISE_GROUP, 10, None, T0).unwrap();
        let meta = crate::WriteMeta::for_test(1, "t");
        let got = crate::mq::poll(c, &meta, NOISE_TOPIC, NOISE_GROUP, 10, None, T0).unwrap();
        assert!(!got.is_empty(), "the poll handed nothing over");
    });
    plan_audit::assert_clean("mq.poll", &read, "mq_", POLL_ALLOWED);
}
