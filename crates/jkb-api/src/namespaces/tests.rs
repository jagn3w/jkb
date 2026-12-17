//! Namespaces through the backend, and the file roots a move is held to.

use jkb_core::task::{NewTask, Under};
use serde_json::json;

use crate::{ApiError, Backend, ErrorCode, LocalBackend, Response};

fn call(b: &LocalBackend, r: serde_json::Value) -> Result<Response, ApiError> {
    b.call(serde_json::from_value(crate::test_repo::in_repo(b, r)).expect("request parses"))
}

fn list(b: &LocalBackend, scope: Option<&str>) -> Vec<String> {
    match call(b, json!({ "op": "ns.list", "scope": scope })).unwrap() {
        Response::Namespaces { paths, .. } => paths,
        other => panic!("{other:?}"),
    }
}

/// A client moves what lies wholly inside its roots, and nothing that would have the host rewrite a
/// file outside them: a mount outside them in the subtree, or a task filed there placed under it.
#[test]
fn a_rooted_move_stays_inside_its_roots() {
    let (db, _inside, _outside, _managed) = crate::tests::mutate_fixture();
    let rooted = crate::tests::rooted(&db);
    assert!(list(&rooted, None).contains(&"docs".to_owned()));
    assert_eq!(list(&rooted, Some("docs")), vec!["docs/out".to_owned()]);

    for (from, to) in [
        ("docs", "papers"),
        ("docs/out", "repos/out"),
        ("tasks/docs", "tasks/elsewhere"),
    ] {
        let e = call(&rooted, json!({ "op": "ns.mv", "from": from, "to": to })).unwrap_err();
        assert_eq!(e.code, ErrorCode::Forbidden, "{from}: {e:?}");
    }
    assert!(list(&rooted, Some("docs")).contains(&"docs/out".to_owned()));

    // Nor onto a mount outside the roots, nor a reserved namespace.
    call(
        &rooted,
        json!({ "op": "task.add", "text": "m +scratch/a", "managed": true }),
    )
    .unwrap();
    for (from, to) in [
        ("scratch", "docs/out/scratch"),
        ("tasks", "old-tasks"),
        ("_sys/views", "junk"),
        ("scratch", "_sys/scratch"),
    ] {
        let e = call(&rooted, json!({ "op": "ns.mv", "from": from, "to": to })).unwrap_err();
        assert_eq!(e.code, ErrorCode::Forbidden, "{from} -> {to}: {e:?}");
    }
    assert!(list(&rooted, None).contains(&"scratch".to_owned()));

    match call(
        &rooted,
        json!({ "op": "ns.mv", "from": "repos/in", "to": "repos/in2" }),
    )
    .unwrap()
    {
        Response::Moved { count } => assert_eq!(count, 1),
        other => panic!("{other:?}"),
    }
    // The host is held to none of it.
    let host = LocalBackend::new(db);
    call(
        &host,
        json!({ "op": "ns.mv", "from": "docs", "to": "papers" }),
    )
    .unwrap();
    assert!(list(&host, None).contains(&"papers".to_owned()));
}

/// A client moves at most so many items at once; the host is not bounded.
#[test]
fn a_rooted_move_is_bounded() {
    let (db, ..) = crate::tests::mutate_fixture();
    db.write_txn("t", |c, m| {
        for i in 0..=super::MAX_MOVED_ITEMS {
            let mut t = NewTask::new(format!("task:b{i}"), "b", Under::inbox_of("t"));
            t.home = "bulk/x".into();
            jkb_core::task::create(c, m, &t)?;
        }
        Ok(())
    })
    .unwrap();
    let e = call(
        &crate::tests::rooted(&db),
        json!({ "op": "ns.mv", "from": "bulk", "to": "bulk2" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    let host = LocalBackend::new(db.clone());
    call(
        &host,
        json!({ "op": "ns.mv", "from": "bulk", "to": "bulk2" }),
    )
    .unwrap();

    // Nor a subtree of too many namespaces, however few items.
    db.write_txn("t", |c, m| {
        for i in 0..=super::MAX_MOVED_NAMESPACES {
            jkb_core::ns::ensure(c, m, &format!("wide/n{i}"))?;
        }
        Ok(())
    })
    .unwrap();
    let e = call(
        &crate::tests::rooted(&db),
        json!({ "op": "ns.mv", "from": "wide", "to": "wide2" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    // Nor more filed tasks than it checks the lines of.
    for i in 0..=super::MAX_MOVED_FILED {
        call(
            &host,
            json!({ "op": "task.add", "text": format!("filed {i} +repos/in/many") }),
        )
        .unwrap();
    }
    let e = call(
        &crate::tests::rooted(&db),
        json!({ "op": "ns.mv", "from": "repos/in/many", "to": "repos/in/more" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(e.message.contains("filed in a tasks.md"), "{e:?}");
    // Items filed in a document mount have no line to check, so they do not count toward it.
    db.write_txn("t", |c, m| {
        let id = jkb_core::ns::ensure(c, m, "repos/in/docs")?;
        jkb_core::mount::create(
            c,
            m,
            id,
            "file:///Users/u/repos/in/docs",
            jkb_types::SyncMode::Bidirectional,
            "document",
            None,
            None,
            jkb_types::ConflictPolicy::Manual,
        )?;
        for i in 0..=super::MAX_MOVED_FILED {
            let item = jkb_core::item::upsert(
                c,
                m,
                &jkb_core::item::NewItem {
                    uid: format!("file:///Users/u/repos/in/docs/d{i}.md"),
                    kind: "document".into(),
                    content: Some("d".into()),
                    content_hash: None,
                    mime: None,
                },
            )?;
            jkb_core::placement::place(c, m, item, id, jkb_types::PlacementRole::Primary, 0)?;
            jkb_core::binding::set(
                c,
                m,
                item,
                &format!("file:///Users/u/repos/in/docs/d{i}.md"),
                None,
                None,
            )?;
        }
        Ok(())
    })
    .unwrap();
    call(
        &crate::tests::rooted(&db),
        json!({ "op": "ns.mv", "from": "repos/in/docs", "to": "repos/in/notes" }),
    )
    .unwrap();
    // Nor a root the layout reserves.
    for root in jkb_core::ns::RESERVED_ROOTS {
        let e = call(
            &crate::tests::rooted(&db),
            json!({ "op": "ns.mv", "from": root, "to": "elsewhere" }),
        )
        .unwrap_err();
        assert_eq!(e.code, ErrorCode::Forbidden, "{root}: {e:?}");
    }
}

/// A client's move that would leave a filed task's line unreadable is refused and moves nothing; a line
/// that was already unreadable does not block it.
#[test]
fn a_rooted_move_is_held_to_the_lines_it_rewrites() {
    let (db, _inside, ..) = crate::tests::mutate_fixture();
    let host = LocalBackend::new(db.clone());
    let rooted = crate::tests::rooted(&db);
    // Filed in repos/in's tasks.md, and also placed under `scratch`, which its line carries.
    let placed = match call(
        &host,
        json!({ "op": "task.add", "text": "placed +repos/in" }),
    )
    .unwrap()
    {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    call(
        &host,
        json!({ "op": "task.place", "uid": placed, "ns": "scratch" }),
    )
    .unwrap();
    let e = call(
        &rooted,
        json!({ "op": "ns.mv", "from": "scratch", "to": "scr atch" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(e.message.contains("would not come back"), "{e:?}");
    assert!(list(&rooted, None).contains(&"scratch".to_owned()));
    // A move that keeps the line readable goes through.
    call(
        &rooted,
        json!({ "op": "ns.mv", "from": "scratch", "to": "scratch2" }),
    )
    .unwrap();
}

/// `ns.step` maps a namespace to a plan step for the tasks homed under it, refuses what is no step,
/// clears, and answers what the mapping was.
#[test]
fn ns_step_maps_a_namespace_to_a_step_and_clears() {
    let db = jkb_core::Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    let step = db
        .write_txn("t", |c, m| {
            jkb_core::ns::ensure(c, m, "proj/notes")?;
            let d = jkb_core::design::create(
                c,
                m,
                "t",
                "Work",
                "",
                &jkb_core::design::Author::operator(),
            )?
            .uid;
            let p = jkb_core::design::plan::create(c, m, &d, "Plan", &["one".to_owned()])?;
            Ok(p.steps[0].uid.clone())
        })
        .unwrap();
    let mapped = |r: serde_json::Value| match call(&b, r).unwrap() {
        Response::Mapped { before } => before,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        mapped(json!({ "op": "ns.step", "path": "proj/notes", "step": step })),
        None
    );
    let Response::Added { added } = call(
        &b,
        json!({ "op": "task.add", "text": "x", "home": "proj/notes/deep", "cwd": "/nowhere" }),
    )
    .unwrap() else {
        panic!("added")
    };
    let parent = db
        .read(move |c| {
            let id = jkb_core::item::id_for_uid(c, &added.uid)?.unwrap();
            let p = jkb_core::containment::parent(c, id)?.unwrap();
            Ok(jkb_core::item::get(c, p)?.unwrap().uid)
        })
        .unwrap();
    assert_eq!(parent, step, "mapped, it needs no repo");
    let e = call(
        &b,
        json!({ "op": "ns.step", "path": "proj/notes", "step": "design:nope" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound, "{e:?}");
    assert_eq!(
        mapped(json!({ "op": "ns.step", "path": "proj/notes" })),
        Some(step)
    );
}
