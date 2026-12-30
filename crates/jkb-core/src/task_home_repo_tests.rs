//! A task filed under a step or task of one repository is never homed in another's namespace:
//! `task::create` refuses the home (measured 2026-12-30: a coordinator in one repo's worktree filed
//! another repo's tasks into its own inbox).

use jkb_types::{Error as TypeError, ItemId};

use super::{create, NewTask, Under};
use crate::{item, plan, Db, Error};

/// A design in repo `repo-b` with a one-step plan; the step's id.
fn repo_b_step(db: &Db) -> ItemId {
    db.write_txn("t", |c, m| {
        let d = crate::design::create(
            c,
            m,
            "repo-b",
            "Work",
            "",
            &crate::design::Author::operator(),
        )?
        .uid;
        let p = plan::create(c, m, &d, "Plan", &["one".to_owned()])?;
        Ok(item::id_for_uid(c, &p.steps[0].uid)?.unwrap())
    })
    .unwrap()
}

fn add(db: &Db, uid: &str, home: &str, parent: ItemId) -> crate::Result<ItemId> {
    let (uid, home) = (uid.to_owned(), home.to_owned());
    db.write_txn("t", move |c, m| {
        let mut t = NewTask::new(uid.clone(), uid.clone(), Under::Parent(parent));
        t.home = home;
        create(c, m, &t)
    })
}

fn exists(db: &Db, uid: &str) -> bool {
    let uid = uid.to_owned();
    db.read(move |c| item::id_for_uid(c, &uid))
        .unwrap()
        .is_some()
}

#[test]
fn a_home_in_another_repo_than_the_steps_is_refused_and_writes_nothing() {
    let db = Db::open_in_memory().unwrap();
    let step = repo_b_step(&db);
    let e = add(&db, "task:wrong", "tasks/repos/repo-a/inbox", step).unwrap_err();
    match &e {
        Error::Types(TypeError::Validation(why)) => {
            assert!(why.contains("repo `repo-b`'s plan"), "{why}");
            assert!(why.contains("tasks/repos/repo-a/inbox"), "{why}");
            assert!(why.contains("tasks/repos/repo-b/inbox"), "{why}");
        }
        other => panic!("{other:?}"),
    }
    assert!(!exists(&db, "task:wrong"), "rolled back");
}

#[test]
fn a_home_naming_no_repo_or_the_steps_own_repo_is_accepted() {
    let db = Db::open_in_memory().unwrap();
    let step = repo_b_step(&db);
    add(&db, "task:global", "tasks/inbox", step).unwrap();
    add(&db, "task:own", "tasks/repos/repo-b/x", step).unwrap();
    add(&db, "task:mount", "repos/repo-b/notes", step).unwrap();
}

#[test]
fn a_subtask_under_another_repos_task_is_refused_through_the_tasks_design() {
    let db = Db::open_in_memory().unwrap();
    let step = repo_b_step(&db);
    let parent = add(&db, "task:parent", "tasks/repos/repo-b/inbox", step).unwrap();
    let e = add(&db, "task:child", "tasks/repos/repo-a/inbox", parent).unwrap_err();
    assert!(
        matches!(&e, Error::Types(TypeError::Validation(why)) if why.contains("`task:parent`")),
        "{e:?}"
    );
    assert!(!exists(&db, "task:child"));
    add(&db, "task:beside", "tasks/repos/repo-b/inbox", parent).unwrap();
}
