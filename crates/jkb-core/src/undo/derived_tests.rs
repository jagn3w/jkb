//! The changelog-and-undo policy, pinned as a literal: for every op and every table, which inverse
//! undoes an entry, whether the entry is the user's work, how an insert into the table comes back,
//! and which tables a bare `jkb undo` reaches past.
//!
//! [`LEGACY`] was captured from the hand-written lists (`INVERSES`, `BOOKKEEPING`, `PASSED_OVER`
//! and `Entity::insert_inverse`) before they were replaced, so it is the record of what they
//! answered. Whatever produces those answers now must produce exactly these.

use crate::changelog::Op;

/// One line per `(table, op)`: `<table> <op> <inverse or -> <work|bookkeeping>`, then one line per
/// table, `<table> insert_inverse <answer>`, then one line per table a bare undo passes over,
/// `<table> passed_over`. `no_such_table` stands for a table this build does not know.
const LEGACY: &[&str] = &[
    "items insert DeleteRow work",
    "items update Columns work",
    "items delete ItemSnapshot work",
    "items claim Columns work",
    "items release Columns work",
    "items reclaim Columns work",
    "items undo - work",
    "namespaces insert DeleteRow work",
    "namespaces update Columns work",
    "namespaces delete ReinsertRow work",
    "namespaces claim - work",
    "namespaces release - work",
    "namespaces reclaim - work",
    "namespaces undo - work",
    "placements insert DeleteRow work",
    "placements update Columns work",
    "placements delete ReinsertRow work",
    "placements claim - work",
    "placements release - work",
    "placements reclaim - work",
    "placements undo - work",
    "edges insert DeleteRow work",
    "edges update EdgeWeight work",
    "edges delete ReinsertRow work",
    "edges claim - work",
    "edges release - work",
    "edges reclaim - work",
    "edges undo - work",
    "tag_defs insert DeleteRow work",
    "tag_defs update Columns work",
    "tag_defs delete - work",
    "tag_defs claim - work",
    "tag_defs release - work",
    "tag_defs reclaim - work",
    "tag_defs undo - work",
    "tag_applications insert DeleteRow work",
    "tag_applications update Columns work",
    "tag_applications delete ReinsertRow work",
    "tag_applications claim - work",
    "tag_applications release - work",
    "tag_applications reclaim - work",
    "tag_applications undo - work",
    "bindings insert DeleteRow work",
    "bindings update Columns work",
    "bindings delete - work",
    "bindings claim - work",
    "bindings release - work",
    "bindings reclaim - work",
    "bindings undo - work",
    "mounts insert DeleteRow work",
    "mounts update MountConfig work",
    "mounts delete ReinsertRow work",
    "mounts claim - work",
    "mounts release - work",
    "mounts reclaim - work",
    "mounts undo - work",
    "blobs insert - work",
    "blobs update - work",
    "blobs delete - work",
    "blobs claim - work",
    "blobs release - work",
    "blobs reclaim - work",
    "blobs undo - work",
    "ingestions insert DeleteRow work",
    "ingestions update Columns work",
    "ingestions delete - work",
    "ingestions claim - work",
    "ingestions release - work",
    "ingestions reclaim - work",
    "ingestions undo - work",
    "containment insert DeleteRow work",
    "containment update ContainmentRow work",
    "containment delete ReinsertRow work",
    "containment claim - work",
    "containment release - work",
    "containment reclaim - work",
    "containment undo - work",
    "sync_state insert - work",
    "sync_state update SyncStateRow bookkeeping",
    "sync_state delete ReinsertRow work",
    "sync_state claim - work",
    "sync_state release - work",
    "sync_state reclaim - work",
    "sync_state undo - work",
    "design_updates insert DesignRevert work",
    "design_updates update - work",
    "design_updates delete - work",
    "design_updates claim - work",
    "design_updates release - work",
    "design_updates reclaim - work",
    "design_updates undo - work",
    "design_snapshots insert - work",
    "design_snapshots update - bookkeeping",
    "design_snapshots delete - work",
    "design_snapshots claim - work",
    "design_snapshots release - work",
    "design_snapshots reclaim - work",
    "design_snapshots undo - work",
    "design_doc_targets insert DeleteRow work",
    "design_doc_targets update Columns work",
    "design_doc_targets delete - work",
    "design_doc_targets claim - work",
    "design_doc_targets release - work",
    "design_doc_targets reclaim - work",
    "design_doc_targets undo - work",
    "design_sources insert DeleteRow work",
    "design_sources update Columns work",
    "design_sources delete - work",
    "design_sources claim - work",
    "design_sources release - work",
    "design_sources reclaim - work",
    "design_sources undo - work",
    "design_history insert DeleteRow work",
    "design_history update - work",
    "design_history delete ReinsertRow work",
    "design_history claim - work",
    "design_history release - work",
    "design_history reclaim - work",
    "design_history undo - work",
    "design_record_grants insert DeleteRow work",
    "design_record_grants update - work",
    "design_record_grants delete - work",
    "design_record_grants claim - work",
    "design_record_grants release - work",
    "design_record_grants reclaim - work",
    "design_record_grants undo - work",
    "exec_requests insert - work",
    "exec_requests update - work",
    "exec_requests delete - work",
    "exec_requests claim - work",
    "exec_requests release - work",
    "exec_requests reclaim - work",
    "exec_requests undo - work",
    "exec_chains insert - work",
    "exec_chains update - work",
    "exec_chains delete - work",
    "exec_chains claim - work",
    "exec_chains release - work",
    "exec_chains reclaim - work",
    "exec_chains undo - work",
    "claude_session_strategies insert DeleteRow work",
    "claude_session_strategies update Columns work",
    "claude_session_strategies delete ReinsertRow work",
    "claude_session_strategies claim - work",
    "claude_session_strategies release - work",
    "claude_session_strategies reclaim - work",
    "claude_session_strategies undo - work",
    "claude_session_autonomy insert DeleteRow work",
    "claude_session_autonomy update Columns work",
    "claude_session_autonomy delete ReinsertRow work",
    "claude_session_autonomy claim - work",
    "claude_session_autonomy release - work",
    "claude_session_autonomy reclaim - work",
    "claude_session_autonomy undo - work",
    "design_self_approvals insert DeleteRow work",
    "design_self_approvals update Columns work",
    "design_self_approvals delete - work",
    "design_self_approvals claim - work",
    "design_self_approvals release - work",
    "design_self_approvals reclaim - work",
    "design_self_approvals undo - work",
    "check_runs insert - work",
    "check_runs update Columns work",
    "check_runs delete - work",
    "check_runs claim - work",
    "check_runs release - work",
    "check_runs reclaim - work",
    "check_runs undo - work",
    "ci_runs insert - work",
    "ci_runs update - work",
    "ci_runs delete - work",
    "ci_runs claim - work",
    "ci_runs release - work",
    "ci_runs reclaim - work",
    "ci_runs undo - work",
    "ci_commits insert - work",
    "ci_commits update - work",
    "ci_commits delete - work",
    "ci_commits claim - work",
    "ci_commits release - work",
    "ci_commits reclaim - work",
    "ci_commits undo - work",
    "branch_history insert - work",
    "branch_history update - work",
    "branch_history delete - work",
    "branch_history claim - work",
    "branch_history release - work",
    "branch_history reclaim - work",
    "branch_history undo - work",
    "session_gates insert DeleteRow work",
    "session_gates update Columns work",
    "session_gates delete - work",
    "session_gates claim - work",
    "session_gates release - work",
    "session_gates reclaim - work",
    "session_gates undo - work",
    "task_assignments insert DeleteRow work",
    "task_assignments update Columns work",
    "task_assignments delete - work",
    "task_assignments claim - work",
    "task_assignments release - work",
    "task_assignments reclaim - work",
    "task_assignments undo - work",
    "changelog insert - work",
    "changelog update - work",
    "changelog delete - work",
    "changelog claim - work",
    "changelog release - work",
    "changelog reclaim - work",
    "changelog undo - bookkeeping",
    "no_such_table insert - work",
    "no_such_table update - work",
    "no_such_table delete - work",
    "no_such_table claim - work",
    "no_such_table release - work",
    "no_such_table reclaim - work",
    "no_such_table undo - work",
    "items insert_inverse DeleteRow",
    "namespaces insert_inverse DeleteRow",
    "placements insert_inverse DeleteRow",
    "edges insert_inverse DeleteRow",
    "tag_defs insert_inverse DeleteRow",
    "tag_applications insert_inverse DeleteRow",
    "bindings insert_inverse DeleteRow",
    "mounts insert_inverse DeleteRow",
    "blobs insert_inverse Never",
    "ingestions insert_inverse DeleteRow",
    "containment insert_inverse DeleteRow",
    "sync_state insert_inverse Never",
    "design_updates insert_inverse Custom(DesignRevert)",
    "design_snapshots insert_inverse Never",
    "design_doc_targets insert_inverse DeleteRow",
    "design_sources insert_inverse DeleteRow",
    "design_history insert_inverse DeleteRow",
    "design_record_grants insert_inverse DeleteRow",
    "exec_requests insert_inverse Irreversible",
    "exec_chains insert_inverse Irreversible",
    "claude_session_strategies insert_inverse DeleteRow",
    "claude_session_autonomy insert_inverse DeleteRow",
    "design_self_approvals insert_inverse DeleteRow",
    "check_runs insert_inverse Never",
    "ci_runs insert_inverse Irreversible",
    "ci_commits insert_inverse Irreversible",
    "branch_history insert_inverse Irreversible",
    "session_gates insert_inverse DeleteRow",
    "task_assignments insert_inverse DeleteRow",
    "changelog insert_inverse Never",
    "exec_requests passed_over",
    "exec_chains passed_over",
    "ci_runs passed_over",
    "ci_commits passed_over",
    "branch_history passed_over",
];

/// The table names the in-tree registry lists entities for, and `no_such_table`.
fn tables(registry: &crate::Registry) -> Vec<&'static str> {
    let mut tables: Vec<&'static str> = registry
        .entities()
        .map(crate::changelog::Entity::as_str)
        .collect();
    tables.push("no_such_table");
    tables
}

/// The answers the registry-derived policy gives, in [`LEGACY`]'s line format, sorted.
fn derived() -> Vec<String> {
    let registry = crate::in_tree_registry().unwrap();
    let mut lines = Vec::new();
    for table in tables(&registry) {
        for op in Op::ALL {
            let inverse = super::inverse_for(&registry, op.as_str(), table)
                .map_or_else(|| "-".to_owned(), |i| format!("{i:?}"));
            let work = if super::is_work(&registry, op.as_str(), table) {
                "work"
            } else {
                "bookkeeping"
            };
            lines.push(format!("{table} {} {inverse} {work}", op.as_str()));
        }
    }
    for entity in registry.entities() {
        let answer = match entity.insert_inverse() {
            crate::changelog::InsertInverse::DeleteRow => "DeleteRow".to_owned(),
            crate::changelog::InsertInverse::Never => "Never".to_owned(),
            crate::changelog::InsertInverse::Irreversible => "Irreversible".to_owned(),
            crate::changelog::InsertInverse::Custom(c) => format!("Custom({})", c.name),
        };
        lines.push(format!("{} insert_inverse {answer}", entity.as_str()));
    }
    for table in super::passed_over(&registry) {
        lines.push(format!("{table} passed_over"));
    }
    lines.sort();
    lines
}

/// The derived answers equal the captured ones, line for line (in sorted order: the legacy lists
/// were ordered by declaration, the registry by table name, and the order carries no meaning).
#[test]
fn the_derived_undo_policy_equals_the_legacy_lists() {
    let derived = derived();
    let mut legacy: Vec<String> = LEGACY.iter().map(|l| (*l).to_owned()).collect();
    legacy.sort();
    let rendered = derived.join("\n");
    assert_eq!(
        derived, legacy,
        "the undo policy differs from the captured legacy answers; the derived lines are:\n{rendered}"
    );
}

/// The registry lists exactly the 28 tables the legacy entity list named — none lost in the move
/// to per-extension specs, none gained — and the entities added since (`branch_history`,
/// `design_record_grants`).
#[test]
fn the_registry_lists_exactly_the_legacy_entities() {
    let registry = crate::in_tree_registry().unwrap();
    let listed: Vec<&str> = registry
        .entities()
        .map(crate::changelog::Entity::as_str)
        .collect();
    let mut legacy: Vec<&str> = LEGACY
        .iter()
        .filter_map(|l| l.split_once(" insert_inverse ").map(|(t, _)| t))
        .collect();
    legacy.sort_unstable();
    assert_eq!(listed, legacy);
    assert_eq!(listed.len(), 30);
}
