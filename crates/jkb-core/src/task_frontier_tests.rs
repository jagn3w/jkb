//! The task frontier's reads: `kind:task is:ready` from its own index (`idx_items_ready`, V068),
//! the order [`task::ready_ids`] lists it in, and [`task::is_blocked`].

use std::path::Path;

use rusqlite::Connection;

use jkb_types::{EdgeType, ItemId, TaskStatus};

use crate::plan_audit::{self, Rule};
use crate::query::{Query, Scope, TagPred};
use crate::task::{self, NewTask, Under};
use crate::{claim, edge, item, tag, Db};

/// The frontier's evaluation as it read before V068: every task's row, by kind.
const OLD_READY_SQL: &str = concat!(
    "SELECT i.id FROM items i WHERE i.kind = 'task' AND i.claimant_id IS NULL
       AND ",
    jkb_types::sql_not_terminal!("i.status"),
    " AND NOT EXISTS (
         SELECT 1 FROM edges e JOIN items d ON e.dst_item_id = d.id
         WHERE e.src_item_id = i.id AND e.type = 'depends_on'
           AND ",
    jkb_types::sql_not_terminal!("d.status"),
    ") AND NOT EXISTS (
         SELECT 1 FROM containment ct JOIN items c ON c.id = ct.child_item_id
         WHERE ct.parent_item_id = i.id
           AND ",
    jkb_types::sql_not_terminal!("c.status"),
    ") ORDER BY i.id"
);

/// [`task::ready_ids`]'s ordering statement as it read before V068: each listed task's row.
const OLD_ORDER_SQL: &str = "SELECT id FROM items WHERE id IN (SELECT value FROM json_each(?1))
     ORDER BY priority IS NULL, priority ASC, due IS NULL, date(due) ASC, id LIMIT ?2";

fn new_task(c: &Connection, m: &crate::WriteMeta, uid: &str) -> crate::Result<ItemId> {
    task::create(c, m, &NewTask::new(uid, uid, Under::inbox_of("app")))
}

/// Mixed rows, every way a task can be on or off the frontier: each status, claimed and not, with
/// and without a priority and a due date; a dependency on an open, a reviewed, a finished and a
/// cancelled task, and on a note with no status and one with a status; a parent with an open
/// subtask and one whose subtasks are all finished; a long body; `done` tasks to make the history
/// `extra` long; chunks. The tasks' ids.
fn fixture(path: &Path, extra: usize) -> Vec<ItemId> {
    let db = Db::open(path).unwrap();
    db.write_txn("t", move |c, m| {
        let mut ids = Vec::new();
        for (i, status) in [
            None,
            Some(TaskStatus::InProgress),
            Some(TaskStatus::NeedsReview),
            Some(TaskStatus::Done),
            Some(TaskStatus::Cancelled),
        ]
        .into_iter()
        .cycle()
        .take(20)
        .enumerate()
        {
            let id = new_task(c, m, &format!("task:t{i}"))?;
            if let Some(s) = status {
                task::set_status(c, m, id, s)?;
            }
            if i % 3 == 0 {
                task::set_priority(c, m, id, Some(i64::try_from(i % 4).unwrap()))?;
            }
            if i % 4 == 1 {
                task::set_due(c, m, id, Some(&format!("2026-12-{:02}", 10 + i % 3)))?;
            }
            if i == 6 {
                claim::claim(c, m, id, "agent:x")?;
            }
            if i == 10 {
                let body = format!("A title\n\n{}", "a long body ".repeat(2_000));
                item::set_content(c, m, id, &body, None)?;
            }
            if i == 15 {
                tag::apply(c, m, id, "swarm-settled", "run")?;
            }
            ids.push(id);
        }
        // Dependencies: on open (t1), in review (t2), done (t3), cancelled (t4) tasks.
        for (from, to) in [(5, 1), (10, 2), (11, 3), (16, 4)] {
            task::add_dependency(c, m, ids[from], &format!("task:t{to}"))?;
        }
        // On notes, one with no status (which never settles) and one finished.
        for (from, status) in [(15, None), (0, Some("done"))] {
            let note = item::upsert(
                c,
                m,
                &item::NewItem {
                    uid: format!("note:n{from}"),
                    kind: "note".to_owned(),
                    content: Some("a note".to_owned()),
                    content_hash: None,
                    mime: None,
                },
            )?;
            if let Some(s) = status {
                c.execute(
                    "UPDATE items SET status = ?2 WHERE id = ?1",
                    (note.get(), s),
                )?;
            }
            edge::link(c, m, ids[from], note, EdgeType::DependsOn, None)?;
        }
        // A parent with an open subtask, and one whose only subtask is done.
        let open_sub = new_task(c, m, "task:open-sub")?;
        task::add_subtask(c, m, ids[12], open_sub)?;
        let done_sub = new_task(c, m, "task:done-sub")?;
        task::add_subtask(c, m, ids[17], done_sub)?;
        task::set_status(c, m, done_sub, TaskStatus::Done)?;
        ids.extend([open_sub, done_sub]);
        for i in 0..extra {
            let id = new_task(c, m, &format!("task:old-{i}"))?;
            task::set_status(c, m, id, TaskStatus::Done)?;
        }
        for k in 0..5 {
            item::upsert(
                c,
                m,
                &item::NewItem {
                    uid: format!("chunk:c{k}"),
                    kind: "chunk".to_owned(),
                    content: Some("text".to_owned()),
                    content_hash: None,
                    mime: None,
                },
            )?;
        }
        Ok(ids)
    })
    .unwrap()
}

/// The frontier queries the tests ask: everything, a scope, an exclusion, a status, an id list.
fn queries(ids: &[ItemId]) -> Vec<(&'static str, Query)> {
    vec![
        ("everything", Query::default()),
        (
            "a scope",
            Query {
                scope: Scope::Subtree("tasks".to_owned()),
                ..Query::default()
            },
        ),
        (
            "an exclusion",
            Query {
                exclude_tags: vec![TagPred {
                    facet: "swarm-settled".to_owned(),
                    op: crate::query::CmpOp::Eq,
                    value: "run".to_owned(),
                }],
                ..Query::default()
            },
        ),
        (
            "a status",
            Query {
                status: Some("in_progress".to_owned()),
                ..Query::default()
            },
        ),
        (
            "some ids",
            Query {
                ids: ids.iter().step_by(2).copied().collect(),
                ..Query::default()
            },
        ),
    ]
}

/// What [`task::ready_ids`] answered before V068: the same filter through the engine's general
/// path (`kinds`, not `kind`, so not the task frontier), ordered from each row.
fn old_ready_ids(c: &Connection, q: Query, limit: i64) -> crate::Result<Vec<ItemId>> {
    let ids = Query {
        kind: None,
        kinds: vec!["task".to_owned()],
        ready: true,
        limit: None,
        ..q
    }
    .evaluate(c)?;
    let out = c
        .prepare(OLD_ORDER_SQL)?
        .query_map(
            rusqlite::params![crate::sql::json_ids(ids.iter().map(|i| i.get())), limit],
            |r| Ok(ItemId::new(r.get(0)?)),
        )?
        .collect::<rusqlite::Result<_>>()?;
    Ok(out)
}

/// **The frontier answers as it did before its index**: over mixed rows, for every query and limit,
/// [`task::ready_ids`] lists exactly the tasks, in the order, that the frontier listed reading every
/// task's row; and the old statement, verbatim, finds the same set.
#[test]
fn the_frontier_answers_as_before_its_index_on_mixed_rows() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jkb.db");
    let ids = fixture(&path, 0);
    let db = Db::open(&path).unwrap();
    let (new, old, verbatim) = {
        let (ids, again) = (ids.clone(), ids.clone());
        let new = db
            .read(move |c| {
                let mut out = Vec::new();
                for (what, q) in queries(&ids) {
                    for limit in [None, Some(0), Some(1), Some(3)] {
                        out.push((what, limit, task::ready_ids(c, q.clone(), limit)?));
                    }
                }
                Ok(out)
            })
            .unwrap();
        // The reference reads every task, by design: the suite audit allows this label's scans.
        let (old, _) = crate::activity::labelled(plan_audit::suite::TABLE_DUMP, || {
            db.read(move |c| {
                let mut out = Vec::new();
                for (what, q) in queries(&again) {
                    for limit in [None, Some(0), Some(1), Some(3)] {
                        let l = limit.map_or(-1, |l: usize| i64::try_from(l).unwrap());
                        out.push((what, limit, old_ready_ids(c, q.clone(), l)?));
                    }
                }
                let verbatim: Vec<ItemId> = c
                    .prepare(OLD_READY_SQL)?
                    .query_map([], |r| Ok(ItemId::new(r.get(0)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                Ok((out, verbatim))
            })
            .unwrap()
        });
        (new, old.0, old.1)
    };
    assert_eq!(new, old);
    let mut everything = new[0].2.clone();
    everything.sort();
    assert_eq!(everything, verbatim, "the old statement's set");
    // The fixture proves something: some tasks are on the frontier, and each way off it is taken.
    let on: Vec<&ItemId> = new[0].2.iter().collect();
    for (i, why) in [
        (3, "done"),
        (4, "cancelled"),
        (6, "claimed"),
        (5, "waits on an open task"),
        (10, "waits on a task in review"),
        (15, "waits on a note with no status"),
        (12, "has an open subtask"),
    ] {
        assert!(
            !on.contains(&&ids[i]),
            "t{i} is on the frontier, but it {why}"
        );
    }
    for (i, why) in [
        (0, "waits only on a finished note"),
        (1, "is in progress"),
        (2, "is in review"),
        (11, "waits only on a done task"),
        (16, "waits only on a cancelled task"),
        (17, "has only a done subtask"),
    ] {
        assert!(
            on.contains(&&ids[i]),
            "t{i} is off the frontier, but it {why}"
        );
    }
    assert!(
        new.iter()
            .filter(|(_, limit, _)| limit.is_none())
            .all(|(_, _, ids)| !ids.is_empty()),
        "a query reads nothing, so it proves nothing: {new:?}"
    );
}

/// The statements `f` ran on the database at `path`, with their plans, whose text starts `head`.
fn plans_starting(
    path: &Path,
    head: &str,
    f: impl FnOnce(&crate::Conn<'_>),
) -> Vec<(String, Vec<String>)> {
    plan_audit::plans(path, f)
        .into_iter()
        .filter(|(sql, _)| sql.trim_start().starts_with(head))
        .collect()
}

/// **The plan pin.** The frontier's evaluation walks `idx_items_ready` alone (V068) and its order
/// searches it by id, so neither reads a task's row to decide, and neither breaks the scan or
/// kind-range rules; dropping the index, the statement with the index unnamed walks every task's
/// row by kind again, which is what the index replaced.
#[test]
fn the_frontier_reads_its_own_index_and_walks_every_task_without_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jkb.db");
    fixture(&path, 0);
    let read = plans_starting(&path, crate::query::SELECT_TASK_FRONTIER, |c| {
        let scoped = Query {
            scope: Scope::Subtree("tasks".to_owned()),
            ..Query::default()
        };
        task::ready_ids(c, Query::default(), Some(1)).unwrap();
        task::ready_ids(c, scoped, Some(1)).unwrap();
    });
    assert_eq!(read.len(), 3, "two evaluations and the order: {read:#?}");
    for (sql, lines) in &read {
        assert!(
            lines.iter().any(|l| {
                l == "SCAN i USING COVERING INDEX idx_items_ready"
                    || l.starts_with("SEARCH i USING COVERING INDEX idx_items_ready (id=?")
            }),
            "{sql}: {lines:#?}"
        );
    }
    let broken: Vec<_> = plan_audit::findings("task.ready", &read, &[])
        .into_iter()
        .filter(|f| matches!(f.rule, Rule::Scan | Rule::KindRange))
        .collect();
    assert!(broken.is_empty(), "{broken:#?}");

    // Without the index: the named statement refuses, and the same text unnamed walks every task.
    let conn = crate::db::open(&path, &crate::in_tree_registry().unwrap()).unwrap();
    conn.execute_batch("DROP INDEX idx_items_ready").unwrap();
    let unnamed: Vec<(String, Vec<String>)> = read
        .iter()
        .map(|(sql, _)| {
            assert!(conn.prepare(sql).is_err(), "{sql} plans without its index");
            let sql = sql.replace(" INDEXED BY idx_items_ready", "");
            let plan = plan_audit::plans_of(&conn, vec![sql.clone()]);
            (sql, plan.into_iter().next().unwrap().1)
        })
        .collect();
    let walks: Vec<_> = plan_audit::findings("task.ready", &unnamed[..1], &[])
        .into_iter()
        .filter(|f| f.rule == Rule::KindRange)
        .collect();
    assert!(
        !walks.is_empty(),
        "without its index the frontier still reads only its own rows: {unnamed:#?}"
    );
}

/// The frontier statement's head is not the one the suite audit's allowance for the engine's
/// whole-table filters names, so a scan of it would fail the test that ran it, while the same scan
/// under the engine's general head is excused.
#[test]
fn no_suite_allowance_excuses_a_scan_of_the_frontier() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jkb.db");
    fixture(&path, 0);
    let read = plans_starting(&path, crate::query::SELECT_TASK_FRONTIER, |c| {
        task::ready_ids(c, Query::default(), None).unwrap();
    });
    assert_eq!(read.len(), 2, "the evaluation and the order: {read:#?}");
    let mut evaluations = 0;
    for (sql, _) in read {
        let scanned = [(sql.clone(), vec!["SCAN i".to_owned()])];
        assert!(
            !plan_audit::findings("task.ready", &scanned, plan_audit::suite::SUITE).is_empty(),
            "the suite list excuses a scan of {sql}"
        );
        if sql.contains("NOT EXISTS") {
            evaluations += 1;
            let general = sql.replace(
                crate::query::SELECT_TASK_FRONTIER,
                "SELECT i.id FROM items i",
            );
            let scanned = [(general, vec!["SCAN i".to_owned()])];
            assert!(
                plan_audit::findings("task.ready", &scanned, plan_audit::suite::SUITE).is_empty(),
                "the engine's general allowance no longer names its head"
            );
        }
    }
    assert_eq!(evaluations, 1, "the evaluation");
}

/// **The frontier's cost is the open work's**: four times the finished tasks cost its reads no more
/// work, where the read before V068 grew with them.
#[test]
fn the_frontier_does_not_grow_with_finished_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let (base, grown) = (dir.path().join("base.db"), dir.path().join("grown.db"));
    fixture(&base, 60);
    fixture(&grown, 240);
    let read = |path: &Path| {
        plan_audit::steps(path, |c| {
            task::ready_ids(c, Query::default(), Some(1)).unwrap();
        })
    };
    let grew = plan_audit::growth("task.ready", &read(&base), &read(&grown), &[]);
    assert!(grew.is_empty(), "{grew:#?}");
    let old = |path: &Path| {
        plan_audit::steps(path, |c| {
            c.prepare(OLD_READY_SQL)
                .unwrap()
                .query_map([], |r| r.get::<_, i64>(0))
                .unwrap()
                .for_each(drop);
        })
    };
    assert!(
        !plan_audit::growth("task.ready", &old(&base), &old(&grown), &[]).is_empty(),
        "the old read did not grow either, so this fixture proves nothing"
    );
}

/// [`task::is_blocked`] is two keyed searches: the task's own `depends_on` edges, then each
/// dependency by id. Nothing it reads grows with the store.
#[test]
fn is_blocked_searches_one_task_s_edges() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("jkb.db");
    let ids = fixture(&path, 0);
    let read = plans_starting(&path, "SELECT 1 FROM edges e", |c| {
        assert!(task::is_blocked(c, ids[5]).unwrap());
        assert!(!task::is_blocked(c, ids[11]).unwrap());
    });
    assert_eq!(read.len(), 1, "{read:#?}");
    let lines = &read[0].1;
    assert_eq!(
        lines,
        &[
            "SEARCH e USING COVERING INDEX sqlite_autoindex_edges_1 (src_item_id=?)",
            "SEARCH d USING INTEGER PRIMARY KEY (rowid=?)",
        ],
        "{read:#?}"
    );
}
