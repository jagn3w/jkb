//! Repo onboarding's store half: every check derived, never stored; the setup plan guarded by the
//! facts that report it; the task-list check; the TODO and task-list source keys; and the drafting
//! prompt's rules.

use proptest::prelude::*;

use jkb_types::{ConflictPolicy, SyncMode, TaskStatus};

use super::{
    filed, is_todo_line, plan_setup, prompt, root_include, source_key, status, task_files_check,
    tasklist_key, CheckState, Entry, FileFact, Inventory, NoteFact, SetupAction, TaskFileFact,
    TodoFact,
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
                    exclude,
                    ..
                } => {
                    let id = ns::ensure(c, m, path)?;
                    mount::create(
                        c,
                        m,
                        id,
                        &format!("file://{dir}"),
                        SyncMode::Import,
                        "document",
                        Some(include),
                        exclude.as_deref(),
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

fn setup_plan(db: &Db) -> Vec<SetupAction> {
    db.read(|c| {
        Ok(plan_setup(
            &status(c, "x")?,
            &inventory(),
            "/r/x",
            &super::file_mounts(c)?,
        ))
    })
    .unwrap()
}

/// The root mount the plan proposes.
fn root_mount(actions: &[SetupAction]) -> &SetupAction {
    actions
        .iter()
        .find(|a| matches!(a, SetupAction::RootMount { .. }))
        .unwrap()
}

#[test]
fn a_fresh_key_is_missing_every_store_fact_until_setup_runs() {
    let db = Db::open_in_memory().unwrap();
    for check in ["repo", "triage_step", "overview", "gate"] {
        assert_eq!(state(&db, "x", check), CheckState::Missing, "{check}");
    }
    let actions = setup_plan(&db);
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
    mount_at(&db, "repos/x/design", "/r/x/design", "document", None);
    apply(&db, &setup_plan(&db));
    let before = changelog_len(&db);
    let again = setup_plan(&db);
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
    let actions = setup_plan(&db);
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

/// contextual-translate's shape: mounts at `repos/x/design` over `<root>/design` and at
/// `repos/x/codereviews` over `<root>/.codereviews`. The plan is exactly one root mount, excluding
/// both directories; with no nested mount there is no exclude; and a mount whose directory is the
/// root already covers it.
#[test]
fn the_root_mount_excludes_every_mount_already_under_the_checkout() {
    let db = Db::open_in_memory().unwrap();
    assert!(
        matches!(
            root_mount(&setup_plan(&db)),
            SetupAction::RootMount { exclude: None, .. }
        ),
        "no nested mount, no exclude"
    );
    mount_at(&db, "repos/x/design", "/r/x/design", "document", None);
    mount_at(
        &db,
        "repos/x/codereviews",
        "/r/x/.codereviews",
        "tasks",
        Some("tasks.md"),
    );
    let actions = setup_plan(&db);
    let mounts: Vec<&SetupAction> = actions
        .iter()
        .filter(|a| matches!(a, SetupAction::RootMount { .. }))
        .collect();
    assert_eq!(mounts.len(), 1, "{actions:?}");
    match mounts[0] {
        SetupAction::RootMount { exclude, done, .. } => {
            assert!(!done);
            assert_eq!(exclude.as_deref(), Some("{.codereviews/**,design/**}"));
        }
        _ => unreachable!(),
    }
    let db = Db::open_in_memory().unwrap();
    mount_at(&db, "repos/x/all", "/r/x", "document", None);
    assert!(
        root_mount(&setup_plan(&db)).done(),
        "a mount on the root covers it"
    );
}

/// Check 2 reads each task list against the design sources: unrecorded is Missing, recorded with the
/// current blake3 is Done, recorded and since edited is Attention, and with no checkout it is Unknown.
#[test]
fn the_task_files_check_reads_each_list_against_the_design_sources() {
    let db = Db::open_in_memory().unwrap();
    let design = db
        .write_txn("t", |c, m| {
            ns::ensure(c, m, "repos/x")?;
            Ok(crate::design::create(
                c,
                m,
                "x",
                "X",
                "Overview.",
                &crate::design::Author::operator(),
            )?
            .uid)
        })
        .unwrap();
    assert_eq!(state(&db, "x", "task_files"), CheckState::Unknown);
    let list = |hash: &str| Inventory {
        task_files: vec![TaskFileFact {
            path: "tasks.md".into(),
            blake3: hash.repeat(64),
            items: Vec::new(),
            has_ids: false,
        }],
        ..Inventory::default()
    };
    let check = |inv: &Inventory| {
        let mut s = db.read(|c| status(c, "x")).unwrap();
        task_files_check(&mut s, inv);
        s.check("task_files").unwrap().state
    };
    assert_eq!(check(&list("a")), CheckState::Missing);
    let d = design.clone();
    db.write_txn("t", move |c, m| {
        crate::design::export::add_sources(
            c,
            m,
            &d,
            &[crate::design::Source {
                path: "tasks.md".into(),
                blake3: "a".repeat(64),
            }],
        )
    })
    .unwrap();
    assert_eq!(check(&list("a")), CheckState::Done);
    assert_eq!(check(&list("b")), CheckState::Attention, "edited since");
    assert_eq!(check(&Inventory::default()), CheckState::Done, "no list");
}

/// A mount under the checkout in another namespace (`references/x` over `docs/vendor`) is excluded
/// too, and one on the root in another namespace covers it.
#[test]
fn the_root_mount_excludes_a_mount_under_the_checkout_whatever_its_namespace() {
    let db = Db::open_in_memory().unwrap();
    mount_at(&db, "references/x", "/r/x/docs/vendor", "document", None);
    mount_at(&db, "references/elsewhere", "/r/other", "document", None);
    match root_mount(&setup_plan(&db)) {
        SetupAction::RootMount { exclude, done, .. } => {
            assert!(!done);
            assert_eq!(exclude.as_deref(), Some("{docs/vendor/**}"));
        }
        _ => unreachable!(),
    }
    mount_at(&db, "notes/x", "/r/x", "document", None);
    assert!(
        root_mount(&setup_plan(&db)).done(),
        "a mount on the root covers it"
    );
}

/// Every character `glob_literal` escapes compiles as the literal it stands for, with the matcher
/// sync uses: an escape globset cannot read breaks every sync of the repo.
#[test]
fn every_escaped_glob_character_compiles_and_matches_only_itself() {
    for c in ['*', '?', '[', ']', '{', '}', ',', '\\', '!', '-', '^'] {
        let name = format!("a{c}b");
        let one = super::glob_literal(&name);
        for glob in [
            one.clone(),
            format!("{{{one}/**}}"),
            root_include(&[name.as_str()]),
        ] {
            let m = globset::Glob::new(&glob)
                .unwrap_or_else(|e| panic!("{glob:?} does not compile: {e}"))
                .compile_matcher();
            if glob == one {
                assert!(m.is_match(&name), "{glob:?} does not match {name:?}");
                assert!(!m.is_match("axb"), "{glob:?} matches more than {name:?}");
            }
        }
        let excluded = super::root_exclude(
            "/r",
            &[super::MountFact {
                namespace: "n".into(),
                dir: format!("/r/{name}"),
                serializer: "document".into(),
                sync_mode: "import".into(),
                include: None,
            }],
        )
        .unwrap();
        let m = globset::Glob::new(&excluded).unwrap().compile_matcher();
        assert!(m.is_match(format!("{name}/x.md")), "{excluded:?}");
        assert!(!m.is_match("axb/x.md"), "{excluded:?}");
    }
}

/// Prose that only looks like a modifier stays in the title, by the `tasks` serializer's own rule:
/// `#12` and `#13` are two different items, never one key.
#[test]
fn prose_that_looks_like_a_modifier_keeps_two_items_apart() {
    assert_ne!(
        tasklist_key("t.md", "- [ ] Fix crash #12"),
        tasklist_key("t.md", "- [ ] Fix crash #13")
    );
    assert_eq!(
        super::tasklist_title("- [ ] Fix crash #12"),
        "Fix crash #12"
    );
    assert_eq!(super::tasklist_title("- [ ] Fix !pnow"), "Fix !pnow");
    assert_eq!(super::tasklist_title("- [ ] Fix it ^🎉"), "Fix it ^🎉");
    // Well-formed ones are modifiers, as the serializer reads them.
    assert_eq!(
        super::tasklist_title("- [x] Fix crash #area=ui !p1 ^fix-crash"),
        "Fix crash"
    );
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
    for key in [
        source_key("src/a.rs", "// TODO: real"),
        tasklist_key("tasks.md", "- [ ] Build the API"),
    ] {
        filed_finds_on_a_cancelled_task(&key);
    }
}

fn filed_finds_on_a_cancelled_task(key: &str) {
    let key = key.to_owned();
    let db = Db::open_in_memory().unwrap();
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
        "jkb design source",
        "never runs jkb mount rm",
    ] {
        assert!(p.contains(needle), "the prompt lacks {needle:?}:\n{p}");
    }
    assert!(!p.contains("options with their tradeoffs"));
    assert!(
        !p.contains("--tasks"),
        "task lists are migrated, never mounted"
    );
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

    #[test]
    fn a_task_list_key_ignores_the_checkbox_modifiers_and_whitespace_and_differs_by_title(
        words in prop::collection::vec("[a-zA-Z0-9:()]{1,8}", 1..6),
        pad in " {1,4}",
        mark in "[ xX~-]",
        modifiers in prop::collection::vec("(!p[0-3]|@2026-0[1-9]-1[0-9]|#area=[a-z]{1,5}|\\+ns/[a-z]{1,4}|\\^[a-z]{1,6}|needs:\\^[a-z]{1,4})", 0..3),
        indent in " {0,4}",
        other in "[a-zA-Z0-9]{1,8}",
        n in 0u32..10_000,
    ) {
        let title = words.join(" ");
        let plain = format!("- [ ] {title}");
        let dressed = format!(
            "{indent}-{pad}[{mark}]{pad}{}{pad}{}",
            words.join(&pad),
            modifiers.join(" ")
        );
        prop_assert_eq!(tasklist_key("t.md", &plain), tasklist_key("t.md", &dressed));
        let retitled = format!("- [ ] {title} {other}");
        prop_assert_ne!(tasklist_key("t.md", &plain), tasklist_key("t.md", &retitled));
        // Prose endings the serializer keeps in the title (`#n`, `!px`, `^` with no id) are title.
        for (a, b) in [
            (format!("#{n}"), format!("#{}", n + 1)),
            (format!("!p{other}x"), format!("!p{other}y")),
            (format!("{other}#"), format!("{other}#x")),
        ] {
            prop_assert_ne!(
                tasklist_key("t.md", &format!("- [ ] {title} {a}")),
                tasklist_key("t.md", &format!("- [ ] {title} {b}"))
            );
        }
        prop_assert!(tasklist_key("t.md", &plain).starts_with("tasklist:t.md#"));
    }
}
