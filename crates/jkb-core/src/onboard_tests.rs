//! Repo onboarding's store half: every check derived, never stored; the setup plan guarded by the
//! facts that report it; the TODO source key; and the drafting prompt's rules.

use proptest::prelude::*;

use jkb_types::{ConflictPolicy, SyncMode, TaskStatus};

use super::{
    filed, is_todo_line, plan_setup, prompt, root_include, source_key, status, CheckState, Entry,
    FileFact, Inventory, NoteFact, SetupAction, TaskFileChoice, TodoFact,
};
use crate::design::plan;
use crate::task::{self, NewTask, Under};
use crate::{mount, ns, tag, Db};

fn state(db: &Db, repo: &str, check: &str) -> CheckState {
    let repo = repo.to_owned();
    let s = db.read(move |c| status(c, &repo)).unwrap();
    s.check(check)
        .unwrap_or_else(|| panic!("no check {check}"))
        .state
}

fn mount_at(db: &Db, path: &str, dir: &str, serializer: &str, include: Option<&str>) {
    let (path, dir, serializer, include) = (
        path.to_owned(),
        dir.to_owned(),
        serializer.to_owned(),
        include.map(str::to_owned),
    );
    db.write_txn("t", move |c, m| {
        let id = ns::ensure(c, m, &path)?;
        mount::create(
            c,
            m,
            id,
            &format!("file://{dir}"),
            SyncMode::Import,
            &serializer,
            include.as_deref(),
            None,
            ConflictPolicy::Manual,
        )
    })
    .unwrap();
}

fn changelog_len(db: &Db) -> i64 {
    db.read(|c| Ok(c.query_row("SELECT count(*) FROM changelog", [], |r| r.get(0))?))
        .unwrap()
}

fn inventory() -> Inventory {
    Inventory {
        docs: vec![
            FileFact {
                path: "README.md".into(),
                blake3: "0".repeat(64),
                size: 1,
            },
            FileFact {
                path: "docs/backend.md".into(),
                blake3: "1".repeat(64),
                size: 1,
            },
        ],
        design_notes: vec![NoteFact {
            path: "design/design.md".into(),
            blake3: "2".repeat(64),
            size: 1,
            headings: vec!["## D1: Foundations".into()],
        }],
        todos: vec![TodoFact {
            path: "src/a.rs".into(),
            line: 3,
            text: "// TODO: real".into(),
            key: source_key("src/a.rs", "// TODO: real"),
            filed: None,
        }],
        ..Inventory::default()
    }
}

/// Run the not-yet-done actions through their existing write paths, as `jkb onboard --apply` does.
fn apply(db: &Db, actions: &[SetupAction]) {
    let actions = actions.to_vec();
    db.write_txn("t", move |c, m| {
        for a in actions.iter().filter(|a| !a.done()) {
            match a {
                SetupAction::NsMk { paths, .. } => {
                    for p in paths {
                        ns::ensure(c, m, p)?;
                    }
                }
                SetupAction::RootMount {
                    ns: path,
                    dir,
                    include,
                    ..
                }
                | SetupAction::TaskFileMount {
                    ns: path,
                    dir,
                    include,
                    ..
                } => {
                    let serializer = if matches!(a, SetupAction::RootMount { .. }) {
                        "document"
                    } else {
                        "tasks"
                    };
                    let id = ns::ensure(c, m, path)?;
                    mount::create(
                        c,
                        m,
                        id,
                        &format!("file://{dir}"),
                        SyncMode::Import,
                        serializer,
                        Some(include),
                        None,
                        ConflictPolicy::Manual,
                    )?;
                }
                SetupAction::TriageStep { .. } => {
                    plan::triage_step(c, m, "x")?;
                }
            }
        }
        Ok(())
    })
    .unwrap();
}

fn setup_plan(db: &Db, tasks: &[TaskFileChoice]) -> Vec<SetupAction> {
    let tasks = tasks.to_vec();
    db.read(move |c| {
        let s = status(c, "x")?;
        plan_setup(&s, &inventory(), "/r/x", &tasks)
    })
    .unwrap()
}

#[test]
fn a_fresh_key_is_missing_every_store_fact_until_setup_runs() {
    let db = Db::open_in_memory().unwrap();
    for check in ["repo", "triage_step", "overview", "gate"] {
        assert_eq!(state(&db, "x", check), CheckState::Missing, "{check}");
    }
    let actions = setup_plan(&db, &[]);
    assert!(actions.iter().all(|a| !a.done()), "{actions:?}");
    apply(&db, &actions);
    assert_eq!(state(&db, "x", "repo"), CheckState::Done);
    assert_eq!(state(&db, "x", "triage_step"), CheckState::Done);
    // The Open work design the triage step lives in is not the overview.
    assert_eq!(state(&db, "x", "overview"), CheckState::Missing);
    // The gate is never set by setup.
    assert_eq!(state(&db, "x", "gate"), CheckState::Missing);
}

#[test]
fn a_second_apply_does_nothing_and_logs_nothing() {
    let db = Db::open_in_memory().unwrap();
    let choice = [TaskFileChoice {
        path: "design/tasks.md".into(),
        bidirectional: false,
    }];
    apply(&db, &setup_plan(&db, &choice));
    let before = changelog_len(&db);
    let again = setup_plan(&db, &choice);
    assert!(again.iter().all(SetupAction::done), "{again:?}");
    apply(&db, &again);
    assert_eq!(changelog_len(&db), before, "the second apply wrote nothing");
}

#[test]
fn a_partial_repo_gets_only_its_root_mount_and_its_legacy_partition_is_named() {
    let db = Db::open_in_memory().unwrap();
    mount_at(&db, "repos/x/design", "/r/x/design", "document", None);
    mount_at(
        &db,
        "repos/x/tasks",
        "/r/x/design",
        "tasks",
        Some("tasks.md"),
    );
    db.write_txn("t", |c, m| {
        plan::triage_step(c, m, "x")?;
        for (i, status) in [TaskStatus::Open, TaskStatus::Open, TaskStatus::Done]
            .into_iter()
            .enumerate()
        {
            let mut t = NewTask::new(format!("task:legacy-{i}"), "old", Under::inbox_of("x"));
            t.home = "tasks/x/.backlog".into();
            let id = task::create(c, m, &t)?;
            if status != TaskStatus::Open {
                task::set_status(c, m, id, status)?;
            }
        }
        Ok(())
    })
    .unwrap();
    let actions = setup_plan(
        &db,
        &[TaskFileChoice {
            path: "design/tasks.md".into(),
            bidirectional: false,
        }],
    );
    let missing: Vec<&SetupAction> = actions.iter().filter(|a| !a.done()).collect();
    assert_eq!(missing.len(), 1, "{actions:?}");
    assert!(
        matches!(missing[0], SetupAction::RootMount { ns, .. } if ns == "repos/x"),
        "{missing:?}"
    );
    let s = db.read(|c| status(c, "x")).unwrap();
    let legacy = s.check("legacy_partition").unwrap();
    assert_eq!(legacy.state, CheckState::Attention);
    assert!(
        legacy.detail.contains("3 task(s), 2 open"),
        "{}",
        legacy.detail
    );
    assert!(legacy.detail.contains("tasks/x"), "{}", legacy.detail);
}

#[test]
fn a_task_file_mount_namespace_held_by_another_mount_is_refused() {
    let db = Db::open_in_memory().unwrap();
    mount_at(&db, "repos/x/design", "/r/x/design", "document", None);
    let e = db
        .read(|c| {
            let s = status(c, "x")?;
            plan_setup(
                &s,
                &inventory(),
                "/r/x",
                &[TaskFileChoice {
                    path: "design/tasks.md".into(),
                    bidirectional: false,
                }],
            )
        })
        .unwrap_err();
    assert!(e.to_string().contains("repos/x/design"), "{e}");
}

#[test]
fn the_root_include_names_each_top_level_file_and_the_docs_tree() {
    assert_eq!(
        root_include(&["README.md", "CLAUDE.md", "a,b{c}.md"]),
        "{CLAUDE.md,README.md,a[,]b[{]c[}].md,docs/**/*.md}"
    );
}

#[test]
fn filed_finds_a_key_on_a_cancelled_task() {
    let db = Db::open_in_memory().unwrap();
    let key = source_key("src/a.rs", "// TODO: real");
    let k = key.clone();
    db.write_txn("t", move |c, m| {
        ns::ensure(c, m, "repos/x")?;
        let step = plan::triage_step(c, m, "x")?;
        let mut t = NewTask::new("task:from-todo", "real", Under::Parent(step));
        t.home = "tasks/repos/x/inbox".into();
        let id = task::create(c, m, &t)?;
        tag::apply(c, m, id, super::SOURCE_TAG, &k)?;
        task::set_status(c, m, id, TaskStatus::Cancelled)?;
        Ok(())
    })
    .unwrap();
    let k = key.clone();
    let found = db.read(move |c| filed(c, "x", &k)).unwrap();
    assert_eq!(found.as_deref(), Some("task:from-todo"));
    // Another repo's key space is its own.
    let k = key.clone();
    assert_eq!(db.read(move |c| filed(c, "y", &k)).unwrap(), None);
    let s = db.read(|c| status(c, "x")).unwrap();
    assert_eq!(
        s.filed.get(&key).map(String::as_str),
        Some("task:from-todo")
    );
}

#[test]
fn todo_markers_need_a_colon_or_a_paren() {
    for yes in [
        "// TODO: real",
        "# FIXME(alice) x",
        "XXX: here",
        "/* HACK: */",
    ] {
        assert!(is_todo_line(yes), "{yes}");
    }
    for no in [
        r#"let s = "\uXXXX";"#,
        "TODOS: plural",
        "a TODO list",
        "XXXX: four",
        "MYTODO: suffix",
    ] {
        assert!(!is_todo_line(no), "{no}");
    }
}

#[test]
fn the_prompt_carries_the_repo_its_sources_and_its_rules() {
    let db = Db::open_in_memory().unwrap();
    let s = db.read(|c| status(c, "x")).unwrap();
    let inv = inventory();
    let p = prompt(&s, &inv, &Entry::Existing);
    for needle in [
        "step:inbox@x",
        "`x`",
        "designs/x",
        "README.md",
        "docs/backend.md",
        "design/design.md",
        "src/a.rs",
        "Never approve",
        "Never commit",
        "Never edit, move or delete a source file",
        "Budget",
        "at most 3",
        "onboard_source=",
    ] {
        assert!(p.contains(needle), "the prompt lacks {needle:?}:\n{p}");
    }
    assert!(!p.contains("options with their tradeoffs"));
    let new = prompt(
        &s,
        &inv,
        &Entry::New {
            brief: "a translator".into(),
        },
    );
    assert!(new.contains("a translator"));
    assert!(new.contains("options with their tradeoffs"));
    assert!(new.contains("never as a default"));
}

#[test]
fn a_folder_name_and_its_key_read_the_same_repo() {
    for (name, key) in [
        ("contextual-translate", "contextual-translate"),
        ("MyApp", "myapp"),
        ("My Repo!", "my-repo"),
        ("..x..", "x"),
    ] {
        assert_eq!(super::repo_key(name).unwrap(), key, "{name}");
    }
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| plan::triage_step(c, m, "myapp").map(|_| ()))
        .unwrap();
    let by_folder = db.read(|c| status(c, "MyApp")).unwrap();
    assert_eq!(by_folder.repo, "myapp");
    assert!(
        by_folder.triage_exists,
        "the folder name reads the key's repo"
    );
    assert_eq!(by_folder, db.read(|c| status(c, "myapp")).unwrap());
}

#[test]
fn a_key_that_is_not_one_segment_is_refused() {
    let db = Db::open_in_memory().unwrap();
    for bad in ["", "a/b", "..", "."] {
        let bad = bad.to_owned();
        assert!(db.read(move |c| status(c, &bad)).is_err());
    }
}

proptest! {
    #[test]
    fn the_source_key_ignores_whitespace_runs_and_differs_by_text(
        words in prop::collection::vec("[a-zA-Z0-9:()]{1,8}", 1..6),
        pads in prop::collection::vec(" {1,4}|\t", 7),
        other in "[a-zA-Z0-9]{1,8}",
    ) {
        let plain = words.join(" ");
        let mut padded = pads[0].clone();
        for (i, w) in words.iter().enumerate() {
            padded.push_str(w);
            padded.push_str(&pads[i + 1]);
        }
        prop_assert_eq!(source_key("a.rs", &plain), source_key("a.rs", &padded));
        let changed = format!("{plain} {other}");
        prop_assert_ne!(source_key("a.rs", &plain), source_key("a.rs", &changed));
        prop_assert_ne!(source_key("a.rs", &plain), source_key("b.rs", &plain));
        prop_assert!(source_key("a.rs", &plain).starts_with("todo:a.rs#"));
    }
}
