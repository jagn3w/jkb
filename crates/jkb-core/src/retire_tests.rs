//! The retirement migration changes nothing in jkb but what it names: built here exactly as the
//! `tasks` serializer left a store, with core APIs, and compared row for row.

use rusqlite::Connection;
use serde_json::json;

use jkb_types::{ConflictPolicy, EdgeType, ItemId, PlacementRole, SyncMode, TaskStatus};

use super::{apply, plan};
use crate::{
    binding, blob, claim, item, mount, ns, placement, reviews, sync_state, tag, task, undo, Db,
    WriteMeta,
};

const TASKS_FILE: &str = "file:///r/ct/tasks.md";
const DESIGN_FILE: &str = "file:///r/ct/design.md";
const OVERRIDE_FILE: &str = "file:///r/docs/plan.md";
const BASE: &[u8] = b"## Backlog\n\n- [ ] alpha ^a\n";

/// The ids the fixture made.
struct Fx {
    /// The tasks bound to lines of `tasks.md`.
    tasks: Vec<ItemId>,
    /// The `document` item beside them, under the `document` mount.
    design: ItemId,
    /// The task whose binding overrides its serializer to `tasks`, under a `document` mount.
    override_task: ItemId,
}

fn mount_at(c: &Connection, m: &WriteMeta, path: &str, dir: &str, ser: &str, inc: &str) {
    let id = ns::ensure(c, m, path).unwrap();
    mount::create(
        c,
        m,
        id,
        dir,
        SyncMode::Bidirectional,
        ser,
        Some(inc),
        None,
        ConflictPolicy::Manual,
    )
    .unwrap();
}

fn journal(c: &Connection, m: &WriteMeta, uri: &str, ser: &str, status: &str, document: bool) {
    let hash = blob::hash_bytes(BASE);
    blob::store(c, &hash, BASE, None).unwrap();
    sync_state::upsert(
        c,
        m,
        &sync_state::SyncStateWrite {
            uri,
            serializer: ser,
            status,
            last_synced_hash: Some(&hash),
            base_blob_hash: Some(&hash),
            parse_error: (status != "ok").then_some("stuck"),
            quarantine_blob_hash: None,
            document: document.then_some(r#"{"layout":[{"section":"backlog"}],"sections":[]}"#),
        },
    )
    .unwrap();
}

fn new_task(c: &Connection, m: &WriteMeta, uid: &str, home: &str) -> ItemId {
    let mut spec = task::NewTask::new(uid, uid, task::Under::inbox_of("ct"));
    home.clone_into(&mut spec.home);
    spec.priority = Some(2);
    spec.due = Some("2026-12-31".to_owned());
    spec.tags = vec![("area".to_owned(), "sync".to_owned())];
    task::create(c, m, &spec).unwrap()
}

/// A `tasks` mount and a `document` mount over one directory, a second `document` mount carrying a
/// `tasks` override, tasks in every status with priority, due, tags, a mirror, `depends_on` and
/// `parent_of` with containment, a claim and a parked need; journal rows with a document and a base
/// blob; and section namespaces carrying sync's keys beside a `type`.
fn fixture(db: &Db) -> Fx {
    db.write_txn("t", |c, m| {
        mount_at(c, m, "repos/ct/tasks", "file:///r/ct", "tasks", "tasks.md");
        mount_at(
            c,
            m,
            "repos/ct/design",
            "file:///r/ct",
            "document",
            "design.md",
        );
        mount_at(c, m, "repos/docs", "file:///r/docs", "document", "**/*.md");
        let home = "repos/ct/tasks/tasks.md/backlog";
        let mut tasks = Vec::new();
        for (local, status) in [
            ("a", None),
            ("b", Some(TaskStatus::InProgress)),
            ("c", Some(TaskStatus::Done)),
            ("d", Some(TaskStatus::Cancelled)),
        ] {
            let id = new_task(c, m, &format!("{TASKS_FILE}#{local}"), home);
            binding::set(
                c,
                m,
                id,
                &format!("{TASKS_FILE}#{local}"),
                Some(SyncMode::Bidirectional),
                None,
            )?;
            if let Some(s) = status {
                task::set_status(c, m, id, s)?;
            }
            tasks.push(id);
        }
        let (a, b, c_id) = (tasks[0], tasks[1], tasks[2]);
        crate::edge::link(c, m, b, a, EdgeType::DependsOn, None)?;
        task::add_subtask(c, m, a, c_id)?;
        let other = ns::ensure(c, m, "repos/other")?;
        placement::place(c, m, a, other, PlacementRole::Reference, 0)?;
        claim::claim(c, m, b, "host:1")?;
        item::set_unresolved_needs(c, m, a, &["ghost".to_owned()])?;
        tag::apply(c, m, b, "kind", "bug")?;
        journal(c, m, TASKS_FILE, "tasks", "needs_attention", true);

        let section = ns::ensure(c, m, home)?;
        ns::set_metadata(
            c,
            m,
            section,
            &json!({"sync_section": true, "header_line": "## Backlog", "prose": "p",
                    "position": 1, "type": "debugging"}),
        )?;
        let file_ns = ns::ensure(c, m, "repos/ct/tasks/tasks.md")?;
        ns::set_metadata(c, m, file_ns, &json!({"layout": [], "type": "debugging"}))?;

        let design = item::upsert(
            c,
            m,
            &item::NewItem {
                uid: DESIGN_FILE.to_owned(),
                kind: "document".to_owned(),
                content: Some("design".to_owned()),
                content_hash: None,
                mime: None,
            },
        )?;
        let dns = ns::ensure(c, m, "repos/ct/design/design.md")?;
        placement::place(c, m, design, dns, PlacementRole::Primary, 0)?;
        binding::set(
            c,
            m,
            design,
            DESIGN_FILE,
            Some(SyncMode::Bidirectional),
            None,
        )?;
        journal(c, m, DESIGN_FILE, "document", "ok", false);

        let override_task = new_task(c, m, "task:override", "repos/docs/plan.md");
        binding::set(
            c,
            m,
            override_task,
            OVERRIDE_FILE,
            Some(SyncMode::Bidirectional),
            Some("tasks"),
        )?;
        journal(c, m, OVERRIDE_FILE, "tasks", "ok", true);
        Ok(Fx {
            tasks,
            design,
            override_task,
        })
    })
    .unwrap()
}

/// Every row `sql` returns, each column rendered, in the query's order.
fn dump(conn: &Connection, sql: &str) -> Vec<Vec<String>> {
    let mut stmt = conn.prepare(sql).unwrap();
    let n = stmt.column_count();
    stmt.query_map([], |r| {
        (0..n)
            .map(|i| Ok(format!("{:?}", r.get_ref(i)?)))
            .collect::<rusqlite::Result<Vec<_>>>()
    })
    .unwrap()
    .collect::<rusqlite::Result<_>>()
    .unwrap()
}

/// Everything about the items that the retirement must leave alone.
fn knowledge(db: &Db) -> Vec<Vec<Vec<String>>> {
    db.read(|c| {
        Ok([
            "SELECT * FROM items ORDER BY id",
            "SELECT * FROM placements ORDER BY item_id, namespace_id, role",
            "SELECT * FROM tag_applications ORDER BY id",
            "SELECT * FROM edges ORDER BY id",
            "SELECT * FROM containment ORDER BY child_item_id",
            "SELECT hash FROM blobs ORDER BY hash",
            "SELECT count(*) FROM items",
            "SELECT count(*) FROM edges",
        ]
        .iter()
        .map(|sql| dump(c, sql))
        .collect())
    })
    .unwrap()
}

/// The rows the retirement does change, for the undo test.
fn bookkeeping(db: &Db) -> Vec<Vec<Vec<String>>> {
    db.read(|c| {
        Ok([
            "SELECT * FROM mounts ORDER BY namespace_id",
            "SELECT * FROM bindings ORDER BY item_id",
            "SELECT * FROM sync_state ORDER BY uri",
            "SELECT * FROM namespaces ORDER BY id",
        ]
        .iter()
        .map(|sql| dump(c, sql))
        .collect())
    })
    .unwrap()
}

fn retire(db: &Db) -> super::Retirement {
    db.write_txn("doctor", |c, m| apply(c, m)).unwrap()
}

fn uri_of(db: &Db, id: ItemId) -> String {
    db.read(move |c| binding::get(c, id))
        .unwrap()
        .map(|b| b.uri)
        .unwrap()
}

fn metadata_of(db: &Db, path: &str) -> serde_json::Value {
    let path = path.to_owned();
    db.read(move |c| {
        let id = ns::get(c, &path)?.unwrap();
        ns::get_metadata(c, id)
    })
    .unwrap()
    .unwrap()
}

fn kind_of(db: &Db, path: &str) -> String {
    let path = path.to_owned();
    db.read(move |c| {
        Ok(c.query_row(
            "SELECT kind FROM namespaces WHERE path = ?1",
            [&path],
            |r| r.get::<_, String>(0),
        )?)
    })
    .unwrap()
}

#[test]
fn retiring_leaves_every_item_edge_tag_placement_and_status_as_it_was() {
    let db = Db::open_in_memory().unwrap();
    let fx = fixture(&db);
    let before = knowledge(&db);

    let done = retire(&db);
    assert_eq!(done.serializer, "tasks");
    assert_eq!(done.items, 5, "four lines and the override: {done:?}");
    assert_eq!(done.parked_needs, 1);
    assert_eq!(knowledge(&db), before, "nothing about an item changed");

    for &id in fx.tasks.iter().chain([&fx.override_task]) {
        assert_eq!(uri_of(&db, id), "managed:");
    }
    assert_eq!(uri_of(&db, fx.design), DESIGN_FILE);
    let mounts: Vec<String> = db
        .read(|c| mount::all(c))
        .unwrap()
        .into_iter()
        .map(|(p, _)| p)
        .collect();
    assert_eq!(mounts, ["repos/ct/design", "repos/docs"]);
    assert_eq!(kind_of(&db, "repos/ct/tasks"), "logical");
    for uri in [TASKS_FILE, OVERRIDE_FILE] {
        assert!(db.read(move |c| sync_state::get(c, uri)).unwrap().is_none());
    }
    assert_eq!(
        metadata_of(&db, "repos/ct/tasks/tasks.md/backlog"),
        json!({"type": "debugging"})
    );
    assert_eq!(
        metadata_of(&db, "repos/ct/tasks/tasks.md"),
        json!({"type": "debugging"})
    );
    let base = blob::hash_bytes(BASE);
    assert_eq!(
        db.read(move |c| blob::load(c, &base)).unwrap().as_deref(),
        Some(BASE),
        "the base blob still loads"
    );
    assert!(
        db.read(|c| plan(c)).unwrap().is_empty(),
        "nothing left to retire"
    );
}

#[test]
fn a_document_mount_beside_a_tasks_mount_is_left_alone() {
    let db = Db::open_in_memory().unwrap();
    let fx = fixture(&db);
    let snapshot = |db: &Db| {
        let id = fx.design;
        db.read(move |c| {
            Ok((
                dump(
                    c,
                    "SELECT m.* FROM mounts m JOIN namespaces n ON n.id = m.namespace_id
                     WHERE n.path = 'repos/ct/design'",
                ),
                binding::get(c, id)?,
                sync_state::get(c, DESIGN_FILE)?,
            ))
        })
        .unwrap()
    };
    let before = snapshot(&db);
    retire(&db);
    assert_eq!(snapshot(&db), before);
    assert_eq!(kind_of(&db, "repos/ct/design"), "mount");
}

#[test]
fn a_tasks_override_under_a_document_mount_is_detached() {
    let db = Db::open_in_memory().unwrap();
    let fx = fixture(&db);
    let planned = db.read(|c| plan(c)).unwrap();
    assert_eq!(
        planned.overrides,
        [super::RetiredBinding {
            uid: "task:override".to_owned(),
            uri: OVERRIDE_FILE.to_owned(),
        }]
    );
    retire(&db);
    assert_eq!(uri_of(&db, fx.override_task), "managed:");
    let id = fx.override_task;
    assert_eq!(
        db.read(move |c| binding::get(c, id))
            .unwrap()
            .unwrap()
            .serializer,
        None
    );
    assert!(
        db.read(|c| mount::all(c))
            .unwrap()
            .iter()
            .any(|(p, _)| p == "repos/docs"),
        "the document mount it sat under stays"
    );
}

#[test]
fn a_document_file_inside_a_tasks_mount_is_detached_not_orphaned() {
    let db = Db::open_in_memory().unwrap();
    let id = db
        .write_txn("t", |c, m| {
            mount_at(c, m, "repos/t", "file:///r/t", "tasks", "**/*.md");
            let id = new_task(c, m, "task:note", "repos/t/notes.md");
            binding::set(
                c,
                m,
                id,
                "file:///r/t/notes.md",
                Some(SyncMode::Bidirectional),
                Some("document"),
            )?;
            journal(c, m, "file:///r/t/notes.md", "document", "ok", false);
            Ok(id)
        })
        .unwrap();
    let planned = db.read(|c| plan(c)).unwrap();
    assert_eq!(planned.mounts.len(), 1);
    assert_eq!(
        (planned.mounts[0].items, planned.mounts[0].files),
        (1, 1),
        "{planned:?}"
    );
    retire(&db);
    assert_eq!(uri_of(&db, id), "managed:");
    assert!(db
        .read(|c| sync_state::get(c, "file:///r/t/notes.md"))
        .unwrap()
        .is_none());
}

#[test]
fn the_plan_is_exactly_what_apply_does() {
    let db = Db::open_in_memory().unwrap();
    fixture(&db);
    let changes = |db: &Db| {
        db.read(|c| Ok(c.query_row("SELECT count(*) FROM changelog", [], |r| r.get::<_, i64>(0))?))
            .unwrap()
    };
    let logged = changes(&db);
    let planned = db.read(|c| plan(c)).unwrap();
    assert_eq!(changes(&db), logged, "plan writes nothing");
    assert_eq!(planned.mounts.len(), 1, "{planned:?}");
    let m = &planned.mounts[0];
    assert_eq!(
        (m.namespace.as_str(), m.files, m.flagged, m.items),
        ("repos/ct/tasks", 1, 1, 4)
    );
    assert_eq!(retire(&db), planned);
    assert!(db.read(|c| plan(c)).unwrap().is_empty());
}

#[test]
fn retirement_is_one_transaction_that_undo_restores() {
    let db = Db::open_in_memory().unwrap();
    fixture(&db);
    let before = bookkeeping(&db);
    let knew = knowledge(&db);
    retire(&db);
    assert_ne!(bookkeeping(&db), before);
    let txns = db
        .read(|c| {
            Ok(c.query_row(
                "SELECT count(DISTINCT txn_id) FROM changelog WHERE actor = 'doctor'",
                [],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .unwrap();
    assert_eq!(txns, 1, "one transaction");
    db.write_txn("cli", undo::undo_last).unwrap();
    assert_eq!(bookkeeping(&db), before, "undo put every row back");
    assert_eq!(knowledge(&db), knew);
    assert!(!db.read(|c| plan(c)).unwrap().is_empty());
}

#[test]
fn a_recorded_review_round_reads_the_same_findings_after_retirement() {
    const ROUND: &str = "repos/jkb/codereviews/2026-10-01";
    let db = Db::open_in_memory().unwrap();
    let round = ROUND;
    let (target, findings) = db
        .write_txn("t", move |c, m| {
            mount_at(c, m, round, "file:///r/rev/2026-10-01", "tasks", "tasks.md");
            let target = new_task(c, m, "task:target", "repos/jkb/inbox");
            let mut findings = Vec::new();
            for (local, p) in [("f1", 1), ("f2", 3)] {
                let uri = format!("file:///r/rev/2026-10-01/tasks.md#{local}");
                let id = new_task(c, m, &uri, &format!("{round}/tasks.md"));
                task::set_priority(c, m, id, Some(p))?;
                binding::set(c, m, id, &uri, Some(SyncMode::Bidirectional), None)?;
                findings.push(id);
            }
            reviews::record(
                c,
                m,
                target,
                round,
                "abc123",
                "operator",
                reviews::RoundSource::AnyNamespace,
            )?;
            Ok((target, findings))
        })
        .unwrap();
    let read = |db: &Db| {
        db.read(move |c| {
            let rounds = vec![round.to_owned()];
            Ok((
                reviews::rounds_in(c, &rounds)?,
                reviews::must_fix_findings(c, &rounds)?,
                reviews::state(c, target)?,
                reviews::findings_of(c, target)?,
            ))
        })
        .unwrap()
    };
    let before = read(&db);
    assert_eq!(before.1, [findings[0]], "one must-fix finding");
    retire(&db);
    assert_eq!(read(&db), before);
    for id in findings {
        assert_eq!(uri_of(&db, id), "managed:");
    }
}

/// A retirement deletes mounts and journal rows, the two deletes it taught `undo` to invert, and
/// writes nothing it did not plan: no item, placement, tag or edge entry.
#[test]
fn a_retirement_logs_only_bindings_journal_namespaces_and_mounts() {
    let db = Db::open_in_memory().unwrap();
    fixture(&db);
    retire(&db);
    let ops: Vec<(String, String)> = db
        .read(|c| {
            let mut stmt = c.prepare(
                "SELECT DISTINCT op, entity_type FROM changelog
                 WHERE txn_id = (SELECT max(txn_id) FROM changelog) ORDER BY op, entity_type",
            )?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        })
        .unwrap();
    let ops: Vec<(&str, &str)> = ops.iter().map(|(o, t)| (o.as_str(), t.as_str())).collect();
    assert_eq!(
        ops,
        [
            ("delete", "mounts"),
            ("delete", "sync_state"),
            ("update", "bindings"),
            ("update", "namespaces"),
        ]
    );
}
