//! Steering ([`super::suggest_steps`]): a deterministic lexical scorer that ranks the steps a task's
//! words and named files match, and never suggests a step that would only refuse or that no listing
//! shows.

use proptest::prelude::*;

use jkb_types::{ItemId, TaskStatus};

use super::{paths, suggest_for_task, suggest_steps, words, StepMatch, DOC_TASKS, STOPWORDS};
use crate::plan::{self, SPRINT_OPEN_CAP};
use crate::task::{self, NewTask, OverCap, Under};
use crate::{item, ns, Db};

fn db() -> Db {
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| {
        ns::ensure(c, m, "repos/app")?;
        ns::ensure(c, m, "repos/web")?;
        Ok(())
    })
    .unwrap();
    db
}

/// A design in `repo` titled `title`, with one plan whose steps are `steps`: `(design uid, step
/// ids)`.
fn design(db: &Db, repo: &str, title: &str, steps: &[&str]) -> (String, Vec<ItemId>) {
    let (repo, title) = (repo.to_owned(), title.to_owned());
    let steps: Vec<String> = steps.iter().map(|s| (*s).to_owned()).collect();
    db.write_txn("t", move |c, m| {
        let d = crate::design::create(
            c,
            m,
            &repo,
            &title,
            "Body.",
            &crate::design::Author::operator(),
        )?
        .uid;
        let p = plan::create(c, m, &d, "Plan", &steps)?;
        let ids = p
            .steps
            .iter()
            .map(|s| item::id_for_uid(c, &s.uid).map(Option::unwrap))
            .collect::<crate::Result<Vec<_>>>()?;
        Ok((d, ids))
    })
    .unwrap()
}

fn add(db: &Db, uid: &str, text: &str, step: ItemId) -> ItemId {
    let mut spec = NewTask::new(uid, text, Under::Parent(step));
    spec.over_cap = OverCap::Exempt;
    db.write_txn("t", move |c, m| task::create(c, m, &spec))
        .unwrap()
}

fn done(db: &Db, id: ItemId) {
    db.write_txn("t", move |c, m| {
        task::set_status(c, m, id, TaskStatus::Done)
    })
    .unwrap();
}

fn suggest(db: &Db, repo: Option<&str>, text: &str, limit: usize) -> Vec<StepMatch> {
    suggest_all(db, repo, text, limit).steps
}

fn suggest_all(db: &Db, repo: Option<&str>, text: &str, limit: usize) -> super::Suggestions {
    let (repo, text) = (repo.map(str::to_owned), text.to_owned());
    db.read(move |c| suggest_steps(c, repo.as_deref(), &text, limit))
        .unwrap()
}

fn uid_of(db: &Db, id: ItemId) -> String {
    db.read(move |c| Ok(item::get(c, id)?.unwrap().uid))
        .unwrap()
}

#[test]
fn the_stopword_list_is_sorted_for_its_binary_search() {
    let mut sorted = STOPWORDS.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted, STOPWORDS);
}

#[test]
fn terms_are_words_of_three_or_more_and_paths_whole_by_file_and_by_crate() {
    let w = words("Fix the Doctor's `--over-cap` flag in v2 and is_ready");
    assert!(w.contains("doctor") && w.contains("over-cap") && w.contains("is_ready"));
    assert!(!w.contains("the") && !w.contains("v2") && !w.contains("in"));
    let p = paths("see crates/jkb-cli/src/doctor.rs, and scripts/check.sh. Also crates/jkb-api.");
    for t in [
        "crates/jkb-cli/src/doctor.rs",
        "doctor.rs",
        "crates/jkb-cli",
        "scripts/check.sh",
        "check.sh",
        "crates/jkb-api",
    ] {
        assert!(p.contains(t), "{t} in {p:?}");
    }
    assert!(paths("a sentence. With no path").is_empty());
}

#[test]
fn title_words_rank_the_step_they_name_first() {
    let db = db();
    let (_, doctor) = design(&db, "app", "Health", &["doctor reports overloaded steps"]);
    let (_, sessions) = design(&db, "app", "Sessions tab", &["session cards show strategy"]);
    add(&db, "task:a", "cards flicker on reload", sessions[0]);
    let got = suggest(
        &db,
        Some("app"),
        "doctor should warn about overloaded steps",
        3,
    );
    assert_eq!(got.len(), 1, "{got:?}");
    assert_eq!(got[0].uid, uid_of(&db, doctor[0]));
    assert!(got[0].matched.contains(&"overloaded".to_owned()), "{got:?}");
    assert_eq!(got[0].design.text, "Health");
    assert_eq!(got[0].plan.text, "Plan");
    let got = suggest(&db, Some("app"), "session cards look wrong", 3);
    assert_eq!(got[0].uid, uid_of(&db, sessions[0]));
}

#[test]
fn a_path_in_the_body_finds_the_step_whose_tasks_name_that_file() {
    let db = db();
    let (_, alpha) = design(&db, "app", "Alpha", &["first stage"]);
    let (_, beta) = design(&db, "app", "Beta", &["second stage"]);
    add(
        &db,
        "task:a",
        "tidy crates/jkb-cli/src/doctor.rs output",
        alpha[0],
    );
    add(&db, "task:b", "tidy the output of land", beta[0]);
    let got = suggest(
        &db,
        None,
        "a broken report\n\nsee crates/jkb-cli/src/doctor.rs:120 and tidy output",
        3,
    );
    assert_eq!(got[0].uid, uid_of(&db, alpha[0]), "{got:?}");
    assert!(
        got[0].matched[..3].contains(&"crates/jkb-cli/src/doctor.rs".to_owned()),
        "the path terms score most: {got:?}"
    );
}

#[test]
fn triage_full_archived_and_retired_steps_are_never_suggested() {
    let db = db();
    let (_, live) = design(&db, "app", "Live", &["widget work"]);
    let (_, full) = design(&db, "app", "Full", &["widget work"]);
    for i in 0..SPRINT_OPEN_CAP {
        add(&db, &format!("task:full{i}"), "widget", full[0]);
    }
    let (_, archived) = design(&db, "app", "Archived", &["widget work"]);
    let t = add(&db, "task:arch", "widget", archived[0]);
    done(&db, t);
    let (retired_uid, retired) = design(&db, "app", "Retired", &["widget work"]);
    db.write_txn("t", move |c, m| crate::design::retire(c, m, &retired_uid))
        .unwrap();
    let inbox = db
        .write_txn("t", |c, m| plan::triage_step(c, m, "app"))
        .unwrap();
    add(&db, "task:triage", "widget work", inbox);

    let got = suggest(&db, None, "widget work", 10);
    let uids: Vec<&str> = got.iter().map(|m| m.uid.as_str()).collect();
    assert_eq!(uids, vec![uid_of(&db, live[0])], "{got:?}");
    for excluded in [full[0], archived[0], retired[0], inbox] {
        assert!(!uids.contains(&uid_of(&db, excluded).as_str()));
    }
}

#[test]
fn only_the_oldest_tasks_build_a_steps_document() {
    let db = db();
    let (_, steps) = design(&db, "app", "Drift", &["stage"]);
    for i in 0..DOC_TASKS {
        let t = add(&db, &format!("task:old{i}"), "founding work", steps[0]);
        done(&db, t);
    }
    // Keep the plan live.
    add(&db, "task:open", "founding work", steps[0]);
    // The 32nd task, past the founding ones: its words do not describe the step.
    add(&db, "task:drift", "zebra", steps[0]);
    assert!(suggest(&db, None, "zebra", 3).is_empty());
    assert_eq!(suggest(&db, None, "founding", 3).len(), 1);
}

#[test]
fn ties_break_by_uid() {
    let db = db();
    let (_, steps) = design(&db, "app", "Twins", &["widget", "widget"]);
    let got = suggest(&db, None, "widget", 3);
    assert_eq!(got.len(), 2);
    assert!(
        (got[0].score - got[1].score).abs() < f64::EPSILON,
        "{got:?}"
    );
    assert!(got[0].uid < got[1].uid, "{got:?}");
    let mut both = vec![uid_of(&db, steps[0]), uid_of(&db, steps[1])];
    both.sort();
    assert_eq!(vec![got[0].uid.clone(), got[1].uid.clone()], both);
}

#[test]
fn no_shared_term_suggests_nothing() {
    let db = db();
    design(&db, "app", "Health", &["doctor reports"]);
    assert!(suggest(&db, None, "completely unrelated words", 3).is_empty());
    assert!(
        suggest(&db, None, "the and of", 3).is_empty(),
        "stopwords only"
    );
    assert!(
        suggest(&db, None, "doctor", 0).is_empty(),
        "a limit of none"
    );
}

#[test]
fn a_repo_limits_the_candidates_to_its_designs() {
    let db = db();
    let (_, app) = design(&db, "app", "Health", &["doctor reports"]);
    let (_, web) = design(&db, "web", "Health", &["doctor reports"]);
    let got = suggest(&db, Some("web"), "doctor", 3);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].uid, uid_of(&db, web[0]));
    assert_eq!(suggest(&db, None, "doctor", 3).len(), 2);
    let _ = app;
}

#[test]
fn a_refusal_into_full_sprints_names_the_milestone_to_extend() {
    let db = db();
    let (_, full) = design(&db, "app", "Widgets", &["widget polish"]);
    for i in 0..SPRINT_OPEN_CAP {
        add(&db, &format!("task:w{i}"), "widget polish", full[0]);
    }
    let (_, other) = design(&db, "app", "Sessions", &["session cards"]);
    let got = suggest_all(&db, None, "widget polish for session cards", 3);
    let ranked: Vec<String> = got.steps.iter().map(|m| m.uid.clone()).collect();
    assert_eq!(
        ranked,
        vec![uid_of(&db, other[0])],
        "the full sprint is never ranked"
    );
    assert_eq!(got.full.len(), 1, "{got:?}");
    assert_eq!(got.full[0].uid, uid_of(&db, full[0]));
    assert_eq!(got.full[0].open, SPRINT_OPEN_CAP);
    assert!(
        got.full[0].plan.uid.starts_with("plan:"),
        "it names the milestone to add a sprint to: {:?}",
        got.full[0].plan
    );
    // A text matching no full sprint names none.
    assert!(suggest_all(&db, None, "session cards", 3).full.is_empty());
}

#[test]
fn scoring_an_existing_task_leaves_its_own_step_out() {
    let db = db();
    let (_, steps) = design(&db, "app", "Widgets", &["widget polish", "widget polish"]);
    let t = add(&db, "task:w", "widget polish", steps[0]);
    let got = db
        .read(move |c| suggest_for_task(c, None, t, 3))
        .unwrap()
        .steps;
    let uids: Vec<String> = got.iter().map(|m| m.uid.clone()).collect();
    assert_eq!(uids, vec![uid_of(&db, steps[1])]);
}

const VOCAB: &[&str] = &[
    "doctor",
    "widget",
    "session",
    "cards",
    "land",
    "gate",
    "the",
    "src/doctor.rs",
    "review",
    "sync",
];

fn phrase() -> impl Strategy<Value = String> {
    proptest::collection::vec(proptest::sample::select(VOCAB), 0..6).prop_map(|w| w.join(" "))
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Same input, same output; never more than the limit; scores non-increasing (uid ascending on
    /// a tie); and never a triage step or a full one.
    #[test]
    fn suggest_is_deterministic_bounded_and_ordered(
        steps in proptest::collection::vec(phrase(), 1..6),
        tasks in proptest::collection::vec((0_usize..6, phrase()), 0..12),
        query in phrase(),
        limit in 0_usize..12,
    ) {
        let db = db();
        let texts: Vec<String> = steps
            .iter()
            .map(|s| if s.is_empty() { "stage".to_owned() } else { s.clone() })
            .collect();
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let (_, ids) = design(&db, "app", "Area", &refs);
        for (i, (at, text)) in tasks.iter().enumerate() {
            let text = if text.is_empty() { "x" } else { text };
            add(&db, &format!("task:p{i}"), text, ids[at % ids.len()]);
        }
        // A full step and the triage step, both worded exactly as the query.
        let worded = if query.is_empty() { "q" } else { query.as_str() };
        let (_, full) = design(&db, "app", "Full", &[worded]);
        for i in 0..SPRINT_OPEN_CAP {
            add(&db, &format!("task:f{i}"), "filler", full[0]);
        }
        let inbox = db.write_txn("t", |c, m| plan::triage_step(c, m, "app")).unwrap();
        add(&db, "task:inbox", worded, inbox);
        let excluded = [uid_of(&db, full[0]), uid_of(&db, inbox)];

        let a = suggest(&db, Some("app"), &query, limit);
        let b = suggest(&db, Some("app"), &query, limit);
        prop_assert_eq!(&a, &b);
        prop_assert!(a.len() <= limit.min(super::MAX_LIMIT));
        for pair in a.windows(2) {
            prop_assert!(
                pair[0].score > pair[1].score
                    || ((pair[0].score - pair[1].score).abs() < f64::EPSILON && pair[0].uid < pair[1].uid),
                "{:?}", pair
            );
        }
        for m in &a {
            prop_assert!(!excluded.contains(&m.uid), "{:?}", m);
            prop_assert!(m.score > 0.0 && !m.matched.is_empty());
        }
    }
}
