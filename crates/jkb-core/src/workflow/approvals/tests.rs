//! The approvals feed and Revisit, over a real store.

use jkb_types::{EdgeType, ItemId};
use proptest::prelude::*;
use rusqlite::params;

use super::{
    brief_gaps, change_title, decide, diff, digest_of, governing, list, operator_decisions, rows,
    sections, summary_of, DiffKind, Filter, Outcome, BRIEF, BUILD, MAX_DIFF_LINES, SUMMARY_CHARS,
};
use crate::roles::Role;
use crate::task::{create, NewTask};
use crate::workflow::decisions::Reason;
use crate::workflow::store::{current, fire, set_strategy, Actor, Moved};
use crate::workflow::{Phase, WorkflowEvent};
use crate::Db;

const SESSION: &str = "0b5e6a8e-1d2c-4f3a-9b7e-000000000001";

fn coordinator_session(session: &str) -> Actor {
    Actor {
        roles: vec![Role::Coordinator],
        principal: format!("session:{session}"),
        session: None,
    }
}

fn designer() -> Actor {
    Actor {
        roles: vec![Role::Designer],
        principal: "designer@a1".to_owned(),
        session: None,
    }
}

const BODY: &str = "Parse the config\n\nDesign:\n\nRead it once.\n\nOperator decisions:\n- none\n";

/// A task under `coordinated` with `body`, its design submitted declaring none.
fn submitted(db: &Db, uid: &'static str, body: &'static str) -> ItemId {
    db.write_txn("test", move |c, m| {
        let mut spec = NewTask::new(uid, "Parse the config", crate::task::Under::inbox_of("t"));
        spec.body = Some(body.trim_start_matches("Parse the config\n\n").to_owned());
        let id = create(c, m, &spec)?;
        set_strategy(c, m, id, "coordinated", &Actor::operator())?;
        fire(
            c,
            m,
            id,
            WorkflowEvent::SubmitDesign,
            &designer(),
            None,
            None,
            Some(&[]),
        )?;
        Ok(id)
    })
    .unwrap()
}

fn approve(db: &Db, id: ItemId, actor: Actor) {
    let moved = db
        .write_txn("test", move |c, m| {
            fire(
                c,
                m,
                id,
                WorkflowEvent::ApproveDesign,
                &actor,
                None,
                None,
                None,
            )
        })
        .unwrap();
    assert!(matches!(moved, Moved::To { .. }), "{moved:?}");
}

fn append(db: &Db, id: ItemId, text: &'static str) {
    db.write_txn("test", move |c, m| {
        let body = crate::item::get_content(c, id)?.unwrap_or_default();
        crate::item::set_content(c, m, id, &format!("{body}\n{text}"), None)
    })
    .unwrap();
}

fn all(db: &Db, filter: Filter) -> Vec<super::Approval> {
    db.read(move |c| list(c, &filter, &[Role::Operator]))
        .unwrap()
}

#[test]
fn only_approvals_without_the_operator_are_listed_and_a_session_filters() {
    let db = Db::open_in_memory().unwrap();
    let ta = submitted(&db, "task:a", BODY);
    let tb = submitted(&db, "task:b", BODY);
    let tc = submitted(&db, "task:c", BODY);
    let td = submitted(&db, "task:d", BODY);
    approve(&db, ta, coordinator_session(SESSION));
    approve(&db, tb, Actor::operator());
    // A session acting with the operator role is the operator.
    approve(
        &db,
        tc,
        Actor {
            roles: vec![Role::Operator],
            principal: format!("session:{SESSION}"),
            session: None,
        },
    );
    approve(
        &db,
        td,
        coordinator_session("0b5e6a8e-1d2c-4f3a-9b7e-000000000002"),
    );
    let listed = all(&db, Filter::default());
    let uids: Vec<&str> = listed.iter().map(|x| x.task.uid.as_str()).collect();
    assert_eq!(uids, vec!["task:d", "task:a"], "newest first");
    let mine = all(
        &db,
        Filter {
            session: Some(SESSION.to_owned()),
            ..Filter::default()
        },
    );
    assert_eq!(mine.len(), 1);
    let x = &mine[0];
    assert_eq!(x.task.uid, "task:a");
    assert_eq!(x.session.as_deref(), Some(SESSION));
    assert_eq!(x.role, "coordinator");
    assert_eq!(x.strategy.name, "coordinated");
    assert_eq!(x.strategy.version, None);
    assert_eq!(x.phase, Phase::Implement);
    assert!(!x.building);
    assert_eq!(
        x.operator_decisions.as_deref(),
        Some("Operator decisions:\n- none")
    );
    assert!(x.earlier.is_none() && x.diff.is_empty(), "the first design");
    assert_eq!(
        x.revisit,
        super::Verdict {
            allowed: true,
            outcome: Some(Outcome::Returned),
            refusal: None
        }
    );
    // The light rows a session's card counts are the same predicate.
    let light = db
        .read(|c| {
            rows(
                c,
                &Filter {
                    session: Some(SESSION.to_owned()),
                    ..Filter::default()
                },
            )
        })
        .unwrap();
    assert_eq!(light.len(), 1);
    assert_eq!(light[0].row, x.row);
    assert_eq!(light[0].task.title, "Parse the config");
    // A later row only.
    assert!(all(
        &db,
        Filter {
            after_row: Some(x.row),
            session: Some(SESSION.to_owned()),
            ..Filter::default()
        }
    )
    .is_empty());
}

#[test]
fn the_design_is_the_body_as_it_was_at_the_approval() {
    let db = Db::open_in_memory().unwrap();
    let a = submitted(&db, "task:a", BODY);
    // Revised before the approval: the revision is what was approved.
    append(
        &db,
        a,
        "Design (revised; after review):\n\nRead it twice.\n\nOperator decisions:\n- none\n",
    );
    approve(&db, a, coordinator_session(SESSION));
    // Text after the approval is not.
    append(&db, a, "Design:\n\nA later redesign nobody approved.\n");
    append(&db, a, "Coordinator note: started.\n");
    let x = all(&db, Filter::default()).remove(0);
    assert!(
        x.design.starts_with("Design (revised; after review):"),
        "{}",
        x.design
    );
    assert!(x.design.contains("Read it twice."), "{}", x.design);
    assert!(!x.design.contains("later redesign"), "{}", x.design);
    let earlier = x.earlier.as_deref().unwrap();
    assert!(earlier.starts_with("Design:") && earlier.contains("Read it once."));
    assert!(x
        .diff
        .iter()
        .any(|l| l.kind == DiffKind::Removed && l.text == "Read it once."));
    assert!(x
        .diff
        .iter()
        .any(|l| l.kind == DiffKind::Added && l.text == "Read it twice."));
}

#[test]
fn sections_and_operator_decisions_are_read_from_the_text() {
    let body = "T\n\nDesign:\na\nDesign note inline\nDesign (revised; x):\nb\nOperator decisions:\n- flagged\n- cost";
    let s = sections(body);
    assert_eq!(
        s,
        vec![
            "Design:\na\nDesign note inline",
            "Design (revised; x):\nb\nOperator decisions:\n- flagged\n- cost"
        ]
    );
    assert_eq!(
        operator_decisions(s[1]).as_deref(),
        Some("Operator decisions:\n- flagged\n- cost")
    );
    assert_eq!(
        operator_decisions(s[0]),
        None,
        "written before designs carried one"
    );
    assert!(sections("No design here").is_empty());
}

#[test]
fn the_governing_design_is_the_last_section_with_its_summary_decisions_and_digest() {
    let body = "T\n\nDesign: first try\nold\nDesign (revised; x):\n\nRead it once.\n\n\
                Operator decisions:\n- none";
    let g = governing(body).unwrap();
    assert_eq!(
        g.text,
        "Design (revised; x):\n\nRead it once.\n\nOperator decisions:\n- none"
    );
    assert_eq!(
        g.summary, "Read it once.",
        "the first line after the heading"
    );
    assert_eq!(
        g.decisions_text.as_deref(),
        Some("Operator decisions:\n- none")
    );
    assert_eq!(g.digest, digest_of(&g.text));
    assert_eq!(
        g.earlier,
        vec!["Design: first try\nold"],
        "the one it replaced"
    );
    assert_eq!(governing("No design here"), None);
    assert_eq!(governing(""), None);
    // One section: nothing earlier, and no decisions paragraph from a design written before them.
    let one = governing("Design:\nRead it.").unwrap();
    assert!(one.earlier.is_empty());
    assert_eq!(one.decisions_text, None);
}

#[test]
fn a_summary_is_the_summary_line_else_the_heading_text_else_the_first_line() {
    assert_eq!(summary_of("Design: Read it once.\nMore."), "Read it once.");
    assert_eq!(
        summary_of("Design (revised; after review): Read it twice.\nMore."),
        "Read it twice."
    );
    assert_eq!(
        summary_of("Design:\n\n  First line.  \nSecond."),
        "First line."
    );
    assert_eq!(
        summary_of("Design:\n\nSummary: the one line.\nMore."),
        "the one line.",
        "a body opening with `Summary:` uses that line, without the word"
    );
    assert_eq!(
        summary_of("Design: heading text\nSummary: wins.\n"),
        "wins.",
        "the Summary line outranks the heading's text"
    );
    assert_eq!(
        summary_of("Design:\nFirst.\nSummary: not the opening line."),
        "First."
    );
    assert_eq!(summary_of("Design:"), "", "a heading alone");
    assert_eq!(
        summary_of("Design (no close"),
        "",
        "a heading with nothing after it"
    );
}

#[test]
fn a_summary_is_cut_at_a_word_boundary() {
    let fits = "a".repeat(SUMMARY_CHARS);
    assert_eq!(
        summary_of(&format!("Design: {fits}")),
        fits,
        "exactly the limit fits"
    );
    let words = "word ".repeat(60);
    let cut = summary_of(&format!("Design: {words}"));
    assert!(cut.chars().count() <= SUMMARY_CHARS, "{cut}");
    assert!(cut.ends_with("word…"), "cut after a whole word: {cut}");
    let long = "é".repeat(SUMMARY_CHARS + 10);
    let cut = summary_of(&format!("Design: {long}"));
    assert_eq!(
        cut.chars().count(),
        SUMMARY_CHARS,
        "one long word is cut mid-word"
    );
    assert!(cut.ends_with('…'));
}

const ASK: &str = "Approve: read the config once, at start-up.";

/// A design section headed `heading` whose parts are `labels`, in the order given, each with a line
/// of prose under it, then its build detail.
fn briefed_with(heading: &str, labels: &[&str]) -> String {
    let mut text = format!("{heading}\n\n");
    for label in labels {
        text.push_str(label);
        text.push_str("\nWhat the part says.\n\n");
    }
    text.push_str(BUILD);
    text.push_str("\nThe files.\n\nOperator decisions:\n- flagged: x\n");
    text
}

fn briefed() -> String {
    briefed_with(&format!("Design: {ASK}"), BRIEF)
}

#[test]
fn a_design_with_every_brief_part_in_order_has_no_gaps() {
    assert_eq!(brief_gaps(&briefed()), Vec::<String>::new());
    // A revised heading carries its ask the same way, and a part's text may follow its label.
    let revised = briefed_with(&format!("Design (revised; after review): {ASK}"), BRIEF).replace(
        "Background:\n",
        "Background: the problem, on the label's line.\n",
    );
    assert_eq!(brief_gaps(&revised), Vec::<String>::new());
    // A design with no build detail has nothing for its parts to come before.
    let no_build = briefed().replace(BUILD, "The files:");
    assert_eq!(brief_gaps(&no_build), Vec::<String>::new());
}

#[test]
fn brief_gaps_names_each_missing_part_in_order() {
    let without =
        |gone: &str| -> Vec<&str> { BRIEF.iter().copied().filter(|l| *l != gone).collect() };
    let mut cases: Vec<(String, Vec<String>)> = vec![
        (
            briefed_with("Design:", BRIEF),
            vec!["the ask on the `Design:` line: the decision and your recommendation (`Approve: …`, \
                  `Reject: …` or `Pick A: …`)"
                .to_owned()],
        ),
        (
            briefed_with(&format!("Design: {}", "a".repeat(212)), BRIEF),
            vec![format!(
                "the ask on the `Design:` line, at most {SUMMARY_CHARS} characters (it has 212)"
            )],
        ),
        (
            briefed_with(&format!("Design: {}", "é".repeat(SUMMARY_CHARS)), BRIEF),
            vec![],
        ),
    ];
    for label in BRIEF {
        cases.push((
            briefed_with(&format!("Design: {ASK}"), &without(label)),
            vec![format!("`{label}` at the start of a line")],
        ));
    }
    // Two parts swapped: the one found out of order is named, once.
    let mut swapped = BRIEF.to_vec();
    swapped.swap(2, 3);
    cases.push((
        briefed_with(&format!("Design: {ASK}"), &swapped),
        vec!["`Options considered:` after `What changes for you:`".to_owned()],
    ));
    // A part under the build detail is not part of the brief.
    let after_build = format!(
        "{}\nOptions considered:\nLate.\n",
        briefed_with(&format!("Design: {ASK}"), &without("Options considered:"))
    );
    cases.push((
        after_build,
        vec![format!("`Options considered:` before `{BUILD}`")],
    ));
    // A label indented, in a list item or inside a fence is not a part.
    for hidden in [
        "  Background:\n",
        "- Background:\n",
        "```\nBackground:\n```\n",
        "  ```text\nBackground:\n  ```\n",
    ] {
        cases.push((
            briefed().replace("Background:\n", hidden),
            vec!["`Background:` at the start of a line".to_owned()],
        ));
    }
    // A build line inside a fence is not the build detail: parts after it still count.
    let fenced_build = briefed_with(&format!("Design: {ASK}\n```\n{BUILD}\n```"), BRIEF);
    cases.push((fenced_build, vec![]));
    for (section, want) in cases {
        assert_eq!(brief_gaps(&section), want, "{section}");
    }
    // Nothing at all: the ask and every part.
    assert_eq!(brief_gaps("Design:").len(), BRIEF.len() + 1);
}

#[test]
fn a_briefed_designs_ask_is_its_card_summary_whole() {
    assert_eq!(summary_of(&briefed()), ASK);
    let longest = format!("Approve: {}", "word ".repeat(40));
    let longest: String = longest.chars().take(SUMMARY_CHARS).collect();
    let longest = longest.trim_end();
    let section = briefed_with(&format!("Design: {longest}"), BRIEF);
    assert!(brief_gaps(&section).is_empty());
    let summary = summary_of(&section);
    assert_eq!(summary, longest);
    assert!(!summary.contains('…'), "{summary}");
}

#[test]
fn a_digest_is_stable_and_changes_with_one_byte() {
    let a = governing("Design:\nRead it once.").unwrap().digest;
    assert_eq!(a, governing("Design:\nRead it once.").unwrap().digest);
    assert_eq!(a.len(), 64, "blake3, in hex");
    assert_ne!(a, governing("Design:\nRead it once!").unwrap().digest);
    assert_eq!(
        a,
        governing("Design:\nRead it once.\n\n").unwrap().digest,
        "trailing blank lines are not part of the section"
    );
}

#[test]
fn a_diff_aligns_lines_and_gives_up_above_the_limit() {
    let kinds = |a: &str, b: &str| -> Vec<(DiffKind, String)> {
        diff(a, b).into_iter().map(|l| (l.kind, l.text)).collect()
    };
    assert!(kinds("a\nb", "a\nb")
        .iter()
        .all(|(k, _)| *k == DiffKind::Same));
    assert_eq!(
        kinds("a\nc", "a\nb\nc"),
        vec![
            (DiffKind::Same, "a".into()),
            (DiffKind::Added, "b".into()),
            (DiffKind::Same, "c".into())
        ]
    );
    assert_eq!(
        kinds("a\nb\nc", "a\nc"),
        vec![
            (DiffKind::Same, "a".into()),
            (DiffKind::Removed, "b".into()),
            (DiffKind::Same, "c".into())
        ]
    );
    let big = "x\n".repeat(MAX_DIFF_LINES + 1);
    let d = diff(&big, "x");
    assert_eq!(d.len(), MAX_DIFF_LINES + 2);
    assert!(d[..=MAX_DIFF_LINES]
        .iter()
        .all(|l| l.kind == DiffKind::Removed));
    assert_eq!(d.last().unwrap().kind, DiffKind::Added);
}

proptest! {
    /// Applying a diff to the earlier text gives the approved one, and reading it backwards gives
    /// the earlier one again.
    #[test]
    fn a_diff_applied_to_the_earlier_design_gives_the_approved_one(
        a in prop::collection::vec("[abc]{0,2}", 0..12),
        b in prop::collection::vec("[abc]{0,2}", 0..12),
    ) {
        let (a, b) = (a.join("\n"), b.join("\n"));
        let d = diff(&a, &b);
        let side = |keep: DiffKind| -> Vec<String> {
            d.iter().filter(|l| l.kind == DiffKind::Same || l.kind == keep).map(|l| l.text.clone()).collect()
        };
        prop_assert_eq!(side(DiffKind::Added), b.lines().map(str::to_owned).collect::<Vec<_>>());
        prop_assert_eq!(side(DiffKind::Removed), a.lines().map(str::to_owned).collect::<Vec<_>>());
    }
}

/// Bind a subagent of a type mapped to `implementer` to `id`.
fn bind_implementer(db: &Db, id: ItemId) {
    db.write_txn("test", move |c, m| {
        crate::roles::map_agent_type(c, m, "jkb-implementer", Some(Role::Implementer))?;
        c.execute(
            "INSERT INTO claude_subagent_activity (session, agent_id, agent_type, started_at, last_active)
             VALUES (?1, 'impl1', 'jkb-implementer', 0, 0)",
            params![SESSION],
        )?;
        crate::roles::bind_agent(c, m, SESSION, "impl1", id)?;
        Ok(())
    })
    .unwrap();
}

#[test]
fn revisit_before_building_returns_the_design_to_the_operator() {
    let db = Db::open_in_memory().unwrap();
    let a = submitted(&db, "task:a", BODY);
    approve(&db, a, coordinator_session(SESSION));
    let row = all(&db, Filter::default())[0].row;
    // Not the coordinator's to take back.
    let v = db
        .read(move |c| decide(c, a, row, &[Role::Coordinator]))
        .unwrap();
    assert!(!v.allowed && v.outcome == Some(Outcome::Returned), "{v:?}");
    assert!(db
        .write_txn("test", move |c, m| super::revisit(
            c,
            m,
            a,
            row,
            None,
            &coordinator_session(SESSION)
        ))
        .is_err());

    let done = db
        .write_txn("test", move |c, m| {
            super::revisit(c, m, a, row, Some("look again"), &Actor::operator())
        })
        .unwrap();
    assert_eq!(done.outcome, Outcome::Returned);
    assert_eq!(done.uid, "task:a");
    assert_eq!(done.phase, Phase::DesignReview);
    let cur = db.read(move |c| current(c, a)).unwrap();
    let last = cur.history.last().unwrap();
    assert_eq!(last.event, "revisit_design");
    assert_eq!(last.reason.as_deref(), Some("look again"));
    assert_eq!(last.decisions, Some(vec!["revisit".to_owned()]));
    assert_eq!(cur.operator_only(), vec![Reason::Revisit]);
    // The coordinator cannot approve it again; the operator can. The coordinator may still send it
    // back, but only with a reason the operator reads.
    let fire_coord = |event, reason: Option<&'static str>| {
        db.write_txn("test", move |c, m| {
            fire(
                c,
                m,
                a,
                event,
                &coordinator_session(SESSION),
                reason,
                None,
                None,
            )
        })
    };
    let Moved::Refused(why) = fire_coord(WorkflowEvent::ApproveDesign, None).unwrap() else {
        panic!()
    };
    assert!(why.contains("asked to see this design again"), "{why}");
    let e = fire_coord(WorkflowEvent::RejectDesign, None).unwrap_err();
    assert!(e.to_string().contains("--reason"), "{e}");
    approve(&db, a, Actor::operator());
    // A revisit of an approval that is no longer the newest is refused as stale.
    let e = db
        .write_txn("test", move |c, m| {
            super::revisit(c, m, a, row, None, &Actor::operator())
        })
        .unwrap_err();
    assert!(matches!(e, crate::Error::Stale(_)), "{e}");
}

#[test]
fn the_revisit_guard_refuses_once_building_has_begun() {
    for lifecycle in [false, true] {
        let db = Db::open_in_memory().unwrap();
        let a = submitted(&db, "task:a", BODY);
        approve(&db, a, coordinator_session(SESSION));
        if lifecycle {
            db.write_txn("test", move |c, m| {
                let facts = crate::task::observe(c, a)?;
                crate::transition::note(c, m, a, &facts, &crate::transition::Labels::default())?;
                Ok(())
            })
            .unwrap();
        } else {
            bind_implementer(&db, a);
        }
        // The event itself is guarded: fired directly, it is refused.
        let moved = db
            .write_txn("test", move |c, m| {
                fire(
                    c,
                    m,
                    a,
                    WorkflowEvent::RevisitDesign,
                    &Actor::operator(),
                    None,
                    None,
                    None,
                )
            })
            .unwrap();
        let Moved::Refused(why) = moved else {
            panic!("{moved:?}")
        };
        assert!(why.contains("Building has begun"), "{why}");
        let x = all(&db, Filter::default()).remove(0);
        assert!(x.building && x.building_since.is_some());
        assert_eq!(x.revisit.outcome, Some(Outcome::ChangeTask));
    }
}

#[test]
fn revisit_after_building_files_a_change_task_and_leaves_the_original() {
    let db = Db::open_in_memory().unwrap();
    let a = submitted(&db, "task:a", BODY);
    db.write_txn("test", move |c, m| {
        crate::tag::apply(c, m, a, crate::location::FACET_REPO, "t")
    })
    .unwrap();
    approve(&db, a, coordinator_session(SESSION));
    bind_implementer(&db, a);
    let row = all(&db, Filter::default())[0].row;
    let done = db
        .write_txn("test", move |c, m| {
            super::revisit(c, m, a, row, Some("cost"), &Actor::operator())
        })
        .unwrap();
    assert_eq!(done.outcome, Outcome::ChangeTask);
    assert_eq!(done.phase, Phase::Design);
    let uid = done.uid.clone();
    let (change, step_of_a, step_of_change, derived, tags, ns_a, ns_c, body) = db
        .read(move |c| {
            let change = crate::item::id_for_uid(c, &uid)?.unwrap();
            Ok((
                change,
                crate::plan::step_of(c, a)?,
                crate::plan::step_of(c, change)?,
                crate::edge::edges_from(c, change, EdgeType::DerivedFrom)?,
                crate::tag::applications(c, change)?,
                crate::item::primary_namespace(c, a)?,
                crate::item::primary_namespace(c, change)?,
                crate::item::get_content(c, change)?.unwrap(),
            ))
        })
        .unwrap();
    assert_eq!(step_of_change, step_of_a);
    assert_eq!(derived, vec![a]);
    assert!(
        tags.contains(&("repo".to_owned(), "t".to_owned())),
        "{tags:?}"
    );
    assert_eq!(ns_c, ns_a);
    assert!(
        body.starts_with("Revisit the design of: Parse the config"),
        "{body}"
    );
    assert!(body.contains("task:a") && body.contains("cost"), "{body}");
    // Its design comes to the operator, whatever it declares when submitted.
    let cur = db.read(move |c| current(c, change)).unwrap();
    assert_eq!(cur.operator_only(), vec![Reason::Revisit]);
    // The original is untouched.
    assert_eq!(
        db.read(move |c| current(c, a)).unwrap().phase,
        Phase::Implement
    );
}

#[test]
fn revisit_is_refused_for_a_cancelled_task_and_one_waiting_on_a_design() {
    let db = Db::open_in_memory().unwrap();
    let a = submitted(&db, "task:a", BODY);
    approve(&db, a, coordinator_session(SESSION));
    let row = all(&db, Filter::default())[0].row;
    db.write_txn("test", move |c, m| {
        fire(
            c,
            m,
            a,
            WorkflowEvent::Override,
            &Actor::operator(),
            Some("back"),
            Some(Phase::Design),
            None,
        )
    })
    .unwrap();
    let v = db
        .read(move |c| decide(c, a, row, &[Role::Operator]))
        .unwrap();
    assert!(!v.allowed && v.outcome.is_none());
    assert!(v.refusal.unwrap().contains("already waiting on a design"));
    db.write_txn("test", move |c, m| {
        crate::task::set_status(c, m, a, jkb_types::TaskStatus::Cancelled)
    })
    .unwrap();
    let v = db
        .read(move |c| decide(c, a, row, &[Role::Operator]))
        .unwrap();
    assert!(v.refusal.unwrap().contains("cancelled"));
}

#[test]
fn only_the_operator_may_fire_revisit_design_under_every_preset() {
    for p in crate::workflow::strategy::PRESETS {
        let spec = (p.spec)();
        for &role in <Role as jkb_rbac::Role>::ALL {
            assert_eq!(
                spec.authorize(&[role], WorkflowEvent::RevisitDesign)
                    .is_allowed(),
                role == Role::Operator,
                "{} {}",
                p.name,
                role.as_str()
            );
        }
    }
}

/// A Revisit's change task goes under the original's step even when that step is at its open-task
/// cap: the step is derived, not chosen, and refusing would lose the revisit. It still counts.
#[test]
fn a_change_task_files_into_a_full_step() {
    use crate::plan::{self, SPRINT_OPEN_CAP};
    let db = Db::open_in_memory().unwrap();
    let a = submitted(&db, "task:a", BODY);
    let step = db
        .write_txn("test", move |c, m| {
            crate::ns::ensure(c, m, "repos/t")?;
            let d = crate::design::create(
                c,
                m,
                "t",
                "Area",
                "Body.",
                &crate::design::Author::operator(),
            )?
            .uid;
            let p = plan::create(c, m, &d, "Plan", &["full".to_owned()])?;
            let step = crate::item::id_for_uid(c, &p.steps[0].uid)?.unwrap();
            crate::task::move_under(c, m, a, step, &crate::task::OverCap::Refuse)?;
            for i in 1..SPRINT_OPEN_CAP {
                let spec = NewTask::new(
                    format!("task:f{i}"),
                    format!("f{i}"),
                    crate::task::Under::Parent(step),
                );
                create(c, m, &spec)?;
            }
            crate::tag::apply(c, m, a, crate::location::FACET_REPO, "t")?;
            Ok(step)
        })
        .unwrap();
    assert_eq!(
        db.read(move |c| plan::open_tasks_of_step(c, step)).unwrap(),
        SPRINT_OPEN_CAP
    );
    approve(&db, a, coordinator_session(SESSION));
    bind_implementer(&db, a);
    let row = all(&db, Filter::default())[0].row;
    let done = db
        .write_txn("test", move |c, m| {
            super::revisit(c, m, a, row, None, &Actor::operator())
        })
        .unwrap();
    assert_eq!(done.outcome, Outcome::ChangeTask);
    let uid = done.uid.clone();
    let (at, open) = db
        .read(move |c| {
            let change = crate::item::id_for_uid(c, &uid)?.unwrap();
            Ok((
                plan::step_of(c, change)?,
                plan::open_tasks_of_step(c, step)?,
            ))
        })
        .unwrap();
    assert_eq!(at, Some(step));
    assert_eq!(open, SPRINT_OPEN_CAP + 1);
}

#[test]
fn a_change_task_title_is_held_to_the_limit() {
    let t = change_title(&"x".repeat(200));
    assert_eq!(t.chars().count(), crate::task::MAX_TITLE_CHARS);
    assert!(t.ends_with('…'));
    assert_eq!(change_title("Short"), "Revisit the design of: Short");
}

/// `SESSION_FACTS` absent: an approval a session made is listed with no session name, which
/// sessions supplies.
#[test]
fn without_sessions_an_approval_has_no_session_name() {
    let db = Db::open_in_memory().unwrap();
    let ta = submitted(&db, "task:a", BODY);
    approve(&db, ta, coordinator_session(SESSION));
    db.write_txn("t", |c, _| {
        c.execute(
            "INSERT INTO claude_session_names (session, operator_name, updated_at) \
             VALUES (?1, 'builder', 1)",
            [SESSION],
        )?;
        Ok(())
    })
    .unwrap();
    let names = |below: bool| {
        db.read(move |c| {
            let registry = if below {
                crate::Registry::new(&[&crate::task::EXTENSION])?
            } else {
                crate::Registry::new(crate::EXTENSIONS)?
            };
            Ok(list(
                &crate::Conn::new(c, &registry),
                &Filter::default(),
                &[Role::Operator],
            )?
            .into_iter()
            .map(|a| a.session_name)
            .collect::<Vec<_>>())
        })
        .unwrap()
    };
    assert_eq!(names(false), [Some("builder".to_owned())]);
    assert_eq!(names(true), [None]);
}

/// A task homed in the inbox, its design submitted by `designer@<agent>` declaring `declared`, under
/// `strategy` (the default when `None`).
fn submitted_by(
    db: &Db,
    uid: &'static str,
    strategy: Option<&'static str>,
    agent: &'static str,
    declared: Option<&'static [Reason]>,
) -> ItemId {
    db.write_txn("test", move |c, m| {
        let id = create(
            c,
            m,
            &NewTask {
                body: Some(super::briefed("Design: Approve: read it once.")),
                ..NewTask::new(uid, uid, crate::task::Under::inbox_of("t"))
            },
        )?;
        if let Some(s) = strategy {
            set_strategy(c, m, id, s, &Actor::operator())?;
        }
        let who = Actor {
            roles: vec![Role::Designer],
            principal: format!("designer@{agent}"),
            session: None,
        };
        fire(
            c,
            m,
            id,
            WorkflowEvent::SubmitDesign,
            &who,
            None,
            None,
            declared,
        )?;
        Ok(id)
    })
    .unwrap()
}

/// **Every design waiting on the operator, in any session or none** (`waiting`): a design that
/// touches an operator decision under a strategy whose `approves_design` names the coordinator too is
/// listed, with its designer's session; one declaring none under that strategy is not; one under the
/// operator-only default is, with no kinds; an approved one drops out; newest submission first; and
/// a designer bound in no session lists none.
#[test]
fn waiting_lists_every_design_whose_next_actor_is_the_operator() {
    let db = Db::open_in_memory().unwrap();
    let default_only = submitted_by(&db, "task:default", None, "w0", Some(&[]));
    let touches = submitted_by(
        &db,
        "task:touches",
        Some("coordinated"),
        "w1",
        Some(&[Reason::Security, Reason::Cost]),
    );
    let _none = submitted_by(&db, "task:none", Some("coordinated"), "w2", Some(&[]));
    let undeclared = submitted_by(&db, "task:undeclared", Some("coordinated"), "w3", None);
    let approved = submitted_by(
        &db,
        "task:approved",
        Some("coordinated"),
        "w4",
        Some(&[Reason::Flagged]),
    );
    approve(&db, approved, Actor::operator());
    db.write_txn("test", move |c, _| {
        c.execute(
            "INSERT INTO agent_bindings (session, agent_id, item_id, bound_at) VALUES (?1, 'w1', ?2, 'x')",
            params![SESSION, touches.get()],
        )?;
        Ok(())
    })
    .unwrap();

    let found = db.read(super::waiting).unwrap();
    let got: Vec<(&str, Option<&str>, Vec<&str>)> = found
        .iter()
        .map(|w| {
            (
                w.task.uid.as_str(),
                w.session.as_deref(),
                w.operator_only.iter().map(String::as_str).collect(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("task:undeclared", None, vec!["undeclared"]),
            ("task:touches", Some(SESSION), vec!["security", "cost"]),
            ("task:default", None, vec![]),
        ],
        "newest submission first; the none-declaring and the approved ones are not waiting on you"
    );
    let touches_row = found.iter().find(|w| w.task.uid == "task:touches").unwrap();
    assert_eq!(touches_row.submitted_by, "designer@w1");
    assert!(!touches_row.submitted_at.is_empty());
    // The rule is `next_actor`'s, the one `jkb workflow show` prints: each listed task's says operator.
    for id in [default_only, touches, undeclared] {
        let cur = db.read(move |c| current(c, id)).unwrap();
        assert_eq!(cur.next_actor(None).0, Role::Operator);
    }
}
