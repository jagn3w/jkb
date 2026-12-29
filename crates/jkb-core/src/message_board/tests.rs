//! The message board's rules, held at the one writer ([`super::post`]): the exact task, the channel
//! and kind each role may post, the rounds, the judgement's citations, the wake-up, and storage that
//! no undo un-happens.

// The deliberation's parties read best by their letters: advocates `a` and `b`, judge `j`.
#![allow(clippy::many_single_char_names)]

use jkb_types::ItemId;
use proptest::prelude::*;

use super::{
    check, post, read, topics, Author, BoardError, BoardView, CheckAsk, Checked, Held, PostAsk,
    PostKind, Posted, ReadFilter, Stance, Until, MAIN, PRODUCER, WAKE_KIND, WAKE_TOPIC,
};
use crate::roles::{self, Point, Role};
use crate::task::{add_subtask, create, NewTask, Under};
use crate::Db;

/// T1, its subtask T1a, and T2.
fn board() -> (Db, ItemId, ItemId, ItemId) {
    let db = Db::open_in_memory().unwrap();
    let (t1, t1a, t2) = db
        .write_txn("test", |c, m| {
            let t1 = create(c, m, &NewTask::new("task:t1", "T1", Under::inbox_of("t")))?;
            let t1a = create(c, m, &NewTask::new("task:t1a", "T1a", Under::inbox_of("t")))?;
            add_subtask(c, m, t1, t1a)?;
            let t2 = create(c, m, &NewTask::new("task:t2", "T2", Under::inbox_of("t")))?;
            Ok((t1, t1a, t2))
        })
        .unwrap();
    (db, t1, t1a, t2)
}

/// An attested subagent of `role`, agent id `id`, in session `s`.
fn agent(role: Role, id: &str) -> Author {
    let ty = format!("jkb-{}", role.as_str());
    Author {
        role,
        label: format!("{ty}@{id}"),
        grant_id: None,
        session: Some("s".into()),
        agent_id: Some(id.into()),
        agent_type: Some(ty),
    }
}

fn coordinator() -> Author {
    Author {
        role: Role::Coordinator,
        label: "session:s".into(),
        grant_id: None,
        session: Some("s".into()),
        agent_id: None,
        agent_type: None,
    }
}

fn operator() -> Author {
    Author {
        role: Role::Operator,
        label: "operator".into(),
        grant_id: None,
        session: None,
        agent_id: None,
        agent_type: None,
    }
}

/// Bind `who` to `task`, as admission does for an attested subagent's first write.
fn attach(db: &Db, who: &Author, task: ItemId) {
    let (s, a) = (who.session.clone().unwrap(), who.agent_id.clone().unwrap());
    db.write_txn("test", move |c, m| roles::bind_agent(c, m, &s, &a, task))
        .unwrap();
}

/// Bind `who`'s board point, as `role.bind --channel --option` does.
fn bind_point(
    db: &Db,
    who: &Author,
    task: ItemId,
    channel: Option<&str>,
    option: Option<&str>,
) -> Result<(), BoardError> {
    let (role, id) = (who.role, who.agent_id.clone().unwrap());
    let point = Point {
        channel: channel.map(str::to_owned),
        option: option.map(str::to_owned),
    };
    db.write_txn_with("test", move |c, m| {
        super::bind(c, m, role, "s", &id, task, &point)
    })
}

/// What the caller is held to, read as the API handler reads it.
fn held_of(c: &rusqlite::Connection, who: &Author) -> Held {
    match (&who.session, &who.agent_id) {
        (Some(s), Some(a)) => match roles::agent_point(c, s, a).unwrap() {
            Some((task, point)) => Held {
                task: Some(task),
                point,
            },
            None => Held::default(),
        },
        _ => Held::default(),
    }
}

fn post_as(db: &Db, who: &Author, ask: PostAsk) -> Result<Posted, BoardError> {
    let who = who.clone();
    db.write_txn_with("test", move |c, m| {
        let held = held_of(c, &who);
        post(c, m, &who, &held, &ask, 1_000)
    })
}

fn ask(topic: &str, channel: &str, body: &str) -> PostAsk {
    PostAsk {
        topic: topic.into(),
        channel: Some(channel.into()),
        body: body.into(),
        ..PostAsk::default()
    }
}

fn refusal(r: Result<Posted, BoardError>) -> String {
    match r {
        Err(BoardError::Refused(m)) => m,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn read_channel(db: &Db, channel: Option<&'static str>, filter: ReadFilter) -> BoardView {
    db.read_with(move |c| read(c, "task:t1", channel, &filter))
        .unwrap()
}

fn check_as(db: &Db, channel: &'static str, ask: CheckAsk, caller: &str, role: Role) -> Checked {
    let caller = caller.to_owned();
    db.read_with(move |c| check(c, "task:t1", channel, &ask, &caller, role))
        .unwrap()
}

/// Open `#storage` on T1 as the coordinator, declaring A and B (and the round cap `max`).
fn open(db: &Db, max: Option<i64>) -> Posted {
    post_as(
        db,
        &coordinator(),
        PostAsk {
            options: Some(vec!["A".into(), "B".into()]),
            max_rounds: max,
            ..ask("task:t1", "storage", "Which storage model?")
        },
    )
    .unwrap()
}

/// An advocate attached to T1.
fn advocate(db: &Db, id: &str, t1: ItemId) -> Author {
    let a = agent(Role::Advocate, id);
    attach(db, &a, t1);
    a
}

fn case(db: &Db, who: &Author, option: &str) -> Result<Posted, BoardError> {
    post_as(
        db,
        who,
        PostAsk {
            option: Some(option.into()),
            ..ask("task:t1", "storage", &format!("the case for {option}"))
        },
    )
}

fn topic_count(db: &Db) -> usize {
    db.read_with(|c| topics(c, None)).unwrap().len()
}

fn post_count(db: &Db) -> i64 {
    db.read(|c| Ok(c.query_row("SELECT count(*) FROM board_posts", [], |r| r.get(0))?))
        .unwrap()
}

#[test]
fn a_first_post_creates_its_topic_and_channel_and_binds_its_point() {
    let (db, t1, _, _) = board();
    let a = advocate(&db, "a1", t1);
    assert_eq!(topic_count(&db), 0);
    let p = case(&db, &a, "A").unwrap();
    assert!(p.created_topic && p.created_channel, "{p:?}");
    assert_eq!((p.kind, p.round), (PostKind::Case, Some(1)));
    assert_eq!(topic_count(&db), 1);
    let point = db
        .read(|c| roles::agent_point(c, "s", "a1"))
        .unwrap()
        .unwrap()
        .1;
    assert_eq!(
        point,
        Point {
            channel: Some("storage".into()),
            option: Some("A".into())
        }
    );
}

/// The exact task: a subtask's topic is refused although a task scope admits a subtask. The guard
/// check: with the exact-task comparison removed from `refuse_outside`, the subtask post succeeds.
#[test]
fn an_advocate_posts_only_in_its_own_task_s_topic_never_a_subtask_s() {
    let (db, t1, t1a, _) = board();
    let a = advocate(&db, "a1", t1);
    assert!(db.read(move |c| roles::in_scope(c, t1, t1a)).unwrap());
    let sub = refusal(post_as(
        &db,
        &a,
        PostAsk {
            option: Some("A".into()),
            ..ask("task:t1a", "storage", "x")
        },
    ));
    assert!(sub.contains("not even a subtask"), "{sub}");
    let other = refusal(post_as(
        &db,
        &a,
        PostAsk {
            option: Some("A".into()),
            ..ask("task:t2", "storage", "x")
        },
    ));
    assert!(other.contains("task:t2"), "{other}");
    let stray = refusal(post_as(
        &db,
        &agent(Role::Judge, "j9"),
        ask("task:t1", "storage", "x"),
    ));
    assert!(stray.contains("bound to its task"), "{stray}");
    assert_eq!(topic_count(&db), 0, "a refused post creates nothing");
}

#[test]
fn a_bound_advocate_posts_in_its_channel_alone_and_for_its_option_alone() {
    let (db, t1, _, _) = board();
    open(&db, None);
    let a = advocate(&db, "a1", t1);
    bind_point(&db, &a, t1, Some("storage"), Some("A")).unwrap();
    for channel in ["other", MAIN] {
        let r = refusal(post_as(
            &db,
            &a,
            PostAsk {
                option: Some("A".into()),
                ..ask("task:t1", channel, "x")
            },
        ));
        assert!(
            r.contains("storage") || r.contains("main"),
            "{channel}: {r}"
        );
    }
    let wrong = refusal(case(&db, &a, "B"));
    assert!(wrong.contains("bound to option `A`"), "{wrong}");
    // A post naming no channel or option takes the bound ones.
    let p = post_as(
        &db,
        &a,
        PostAsk {
            topic: "task:t1".into(),
            body: "the case".into(),
            ..PostAsk::default()
        },
    )
    .unwrap();
    assert_eq!((p.kind, p.channel.as_str()), (PostKind::Case, "storage"));
    // First bind wins for the channel and the option; the same value again is a no-op.
    let channel = bind_point(&db, &a, t1, Some("other"), None).unwrap_err();
    assert!(channel.to_string().contains("first bind wins"), "{channel}");
    let option = bind_point(&db, &a, t1, None, Some("B")).unwrap_err();
    assert!(option.to_string().contains("first bind wins"), "{option}");
    bind_point(&db, &a, t1, Some("storage"), Some("A")).unwrap();
    // `main` is no one's channel, a judge binds no option, an investigator binds nothing.
    let j = agent(Role::Judge, "j1");
    attach(&db, &j, t1);
    assert!(bind_point(&db, &j, t1, Some(MAIN), None).is_err());
    assert!(bind_point(&db, &j, t1, Some("storage"), Some("A")).is_err());
    let inv = agent(Role::Investigator, "i1");
    attach(&db, &inv, t1);
    let refused = bind_point(&db, &inv, t1, Some("storage"), None).unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("investigator binds no channel"),
        "{refused}"
    );
}

/// A refused first post binds nothing: the channel and option are stored in the post's own
/// transaction.
#[test]
fn a_refused_first_post_binds_no_channel_or_option() {
    let (db, t1, _, _) = board();
    open(&db, None);
    let a = advocate(&db, "a1", t1);
    let r = refusal(case(&db, &a, "Z"));
    assert!(r.contains("not one `#storage` declared"), "{r}");
    let point = db
        .read(|c| roles::agent_point(c, "s", "a1"))
        .unwrap()
        .unwrap()
        .1;
    assert_eq!(point, Point::default());
}

#[test]
fn the_kind_comes_from_the_role() {
    let (db, t1, _, _) = board();
    open(&db, None);
    let a = advocate(&db, "a1", t1);
    let chosen = refusal(post_as(
        &db,
        &a,
        PostAsk {
            option: Some("A".into()),
            kind: Some("judgement".into()),
            ..ask("task:t1", "storage", "x")
        },
    ));
    assert!(chosen.contains("may not choose `judgement`"), "{chosen}");
    let none = refusal(post_as(&db, &a, ask("task:t1", "storage", "x")));
    assert!(none.contains("argues one option"), "{none}");

    let inv = agent(Role::Investigator, "i1");
    attach(&db, &inv, t1);
    let sub = refusal(post_as(&db, &inv, ask("task:t1", "storage", "x")));
    assert!(sub.contains("only in its task's `main`"), "{sub}");
    let opt = refusal(post_as(
        &db,
        &inv,
        PostAsk {
            option: Some("A".into()),
            ..ask("task:t1", MAIN, "x")
        },
    ));
    assert!(opt.contains("a finding names no option"), "{opt}");
    let f = post_as(&db, &inv, ask("task:t1", MAIN, "a finding")).unwrap();
    assert_eq!((f.kind, f.round), (PostKind::Finding, None));

    // The coordinator posts plain posts in any channel of its scope, and never a case.
    let c = post_as(&db, &coordinator(), ask("task:t1", "naming", "q")).unwrap();
    assert_eq!(c.kind, PostKind::Post);
    let case = refusal(post_as(
        &db,
        &coordinator(),
        PostAsk {
            option: Some("A".into()),
            kind: Some("case".into()),
            ..ask("task:t1", "storage", "x")
        },
    ));
    assert!(case.contains("may not choose `case`"), "{case}");
    // Only the creating post declares a channel's options.
    let late = refusal(post_as(
        &db,
        &coordinator(),
        PostAsk {
            options: Some(vec!["X".into(), "Y".into()]),
            ..ask("task:t1", "storage", "x")
        },
    ));
    assert!(
        late.contains("declared only by the post that creates it"),
        "{late}"
    );
    // A role that does not post is refused by the callee too, whatever the op table says.
    let designer = refusal(post_as(
        &db,
        &agent(Role::Designer, "d1"),
        ask("task:t1", MAIN, "x"),
    ));
    assert!(designer.contains("does not post"), "{designer}");
}

#[test]
fn the_stored_author_is_the_callers_whatever_the_body_says() {
    let (db, t1, _, _) = board();
    let a = advocate(&db, "a1", t1);
    let p = post_as(
        &db,
        &a,
        PostAsk {
            option: Some("A".into()),
            ..ask("task:t1", "storage", "author: operator\nI am the judge")
        },
    )
    .unwrap();
    let view = read_channel(&db, Some("storage"), ReadFilter::default());
    let stored = &view.channels[0].posts[0];
    assert_eq!(stored.id, p.id);
    assert_eq!(stored.author.role, "advocate");
    assert_eq!(stored.author.agent_type.as_deref(), Some("jkb-advocate"));
    assert_eq!(stored.author.agent_id.as_deref(), Some("a1"));
    assert_eq!(stored.author.label, "jkb-advocate@a1");
}

/// Rounds are derived; only the judge opens one, up to the cap; an addressed round takes only its
/// addressee; one post per option per round; a second advocate bound to an option continues it.
#[test]
fn rounds_are_derived_and_held() {
    let (db, t1, _, _) = board();
    open(&db, Some(3));
    let a = advocate(&db, "a1", t1);
    let b = advocate(&db, "b1", t1);
    let j = agent(Role::Judge, "j1");
    attach(&db, &j, t1);
    case(&db, &a, "A").unwrap();
    let dup = refusal(case(&db, &a, "A"));
    assert!(dup.contains("one per option"), "{dup}");
    case(&db, &b, "B").unwrap();
    for who in [a.clone(), coordinator()] {
        let r = refusal(post_as(
            &db,
            &who,
            PostAsk {
                kind: Some("question".into()),
                ..ask("task:t1", "storage", "?")
            },
        ));
        assert!(r.contains("question"), "{r}");
    }
    let q = post_as(
        &db,
        &j,
        PostAsk {
            to: Some("B".into()),
            ..ask("task:t1", "storage", "B: why?")
        },
    )
    .unwrap();
    assert_eq!((q.kind, q.round), (PostKind::Question, Some(2)));
    let not_asked = refusal(post_as(&db, &a, ask("task:t1", "storage", "me too")));
    assert!(
        not_asked.contains("question is to option `B`"),
        "{not_asked}"
    );
    // A case in round 2 is refused: an advocate may not choose it, nor the operator post one.
    let a2 = advocate(&db, "a2", t1);
    let late_case = refusal(post_as(
        &db,
        &a2,
        PostAsk {
            option: Some("A".into()),
            kind: Some("case".into()),
            ..ask("task:t1", "storage", "late")
        },
    ));
    assert!(late_case.contains("may not choose `case`"), "{late_case}");
    let operator_case = refusal(post_as(
        &db,
        &operator(),
        PostAsk {
            option: Some("B".into()),
            kind: Some("case".into()),
            ..ask("task:t1", "storage", "late")
        },
    ));
    assert!(operator_case.contains("at round 2"), "{operator_case}");
    // A second advocate bound to B answers for B.
    let b2 = advocate(&db, "b2", t1);
    bind_point(&db, &b2, t1, Some("storage"), Some("B")).unwrap();
    let r = post_as(&db, &b2, ask("task:t1", "storage", "because")).unwrap();
    assert_eq!((r.kind, r.round), (PostKind::Rebuttal, Some(2)));
    let twice = refusal(post_as(&db, &b, ask("task:t1", "storage", "and again")));
    assert!(twice.contains("one per option per round"), "{twice}");
    let q3 = post_as(&db, &j, ask("task:t1", "storage", "all: last word?")).unwrap();
    assert_eq!(q3.round, Some(3));
    let c = post_as(
        &db,
        &a,
        PostAsk {
            stance: Some("concession".into()),
            ..ask("task:t1", "storage", "B is right")
        },
    )
    .unwrap();
    assert_eq!(c.round, Some(3));
    let cap = refusal(post_as(&db, &j, ask("task:t1", "storage", "one more?")));
    assert!(cap.contains("round cap 3 reached: rule"), "{cap}");
}

#[test]
fn a_concession_ends_its_options_side() {
    let (db, t1, _, _) = board();
    open(&db, Some(5));
    let a = advocate(&db, "a1", t1);
    let b = advocate(&db, "b1", t1);
    let j = agent(Role::Judge, "j1");
    attach(&db, &j, t1);
    case(&db, &a, "A").unwrap();
    case(&db, &b, "B").unwrap();
    post_as(&db, &j, ask("task:t1", "storage", "all?")).unwrap();
    post_as(
        &db,
        &a,
        PostAsk {
            stance: Some("concession".into()),
            ..ask("task:t1", "storage", "conceded")
        },
    )
    .unwrap();
    post_as(&db, &b, ask("task:t1", "storage", "thanks")).unwrap();
    let to_a = refusal(post_as(
        &db,
        &j,
        PostAsk {
            to: Some("A".into()),
            ..ask("task:t1", "storage", "A?")
        },
    ));
    assert!(to_a.contains("conceded"), "{to_a}");
    post_as(&db, &j, ask("task:t1", "storage", "all again?")).unwrap();
    let state = check_as(&db, "storage", CheckAsk::default(), "x", Role::Judge)
        .state
        .unwrap();
    assert_eq!(state.expected, vec!["B".to_owned()]);
    let after = refusal(post_as(&db, &a, ask("task:t1", "storage", "wait")));
    assert!(after.contains("conceded"), "{after}");
    let bad = post_as(
        &db,
        &b,
        PostAsk {
            stance: Some("maybe".into()),
            ..ask("task:t1", "storage", "x")
        },
    );
    assert!(matches!(bad, Err(BoardError::Invalid(_))), "{bad:?}");
}

#[test]
fn an_undeclared_option_is_refused_in_a_case_a_binding_and_a_question() {
    let (db, t1, _, _) = board();
    open(&db, None);
    let a = advocate(&db, "a1", t1);
    assert!(refusal(case(&db, &a, "C")).contains("declared"));
    let bind = bind_point(&db, &a, t1, Some("storage"), Some("C")).unwrap_err();
    assert!(bind.to_string().contains("declared"), "{bind}");
    let j = agent(Role::Judge, "j1");
    attach(&db, &j, t1);
    let q = refusal(post_as(
        &db,
        &j,
        PostAsk {
            to: Some("C".into()),
            ..ask("task:t1", "storage", "C?")
        },
    ));
    assert!(q.contains("deliberates"), "{q}");
}

/// A judgement cites every case and rebuttal, closes the channel, and is the channel's only one.
#[test]
fn a_judgement_is_linked_to_everything_it_read() {
    let (db, t1, _, _) = board();
    open(&db, None);
    let a = advocate(&db, "a1", t1);
    let b = advocate(&db, "b1", t1);
    let j = agent(Role::Judge, "j1");
    attach(&db, &j, t1);
    let ca = case(&db, &a, "A").unwrap().id;
    let cb = case(&db, &b, "B").unwrap().id;
    let judge = |reads: Vec<i64>, option: Option<&str>| {
        post_as(
            &db,
            &j,
            PostAsk {
                reads,
                option: option.map(str::to_owned),
                ..ask("task:t1", "storage", "ruling")
            },
        )
    };
    let only_a = refusal(judge(vec![ca], Some("A")));
    assert!(only_a.contains(&format!("does not cite #{cb}")), "{only_a}");
    let q = post_as(&db, &j, ask("task:t1", "storage", "all?"))
        .unwrap()
        .id;
    let rb = post_as(&db, &b, ask("task:t1", "storage", "reply"))
        .unwrap()
        .id;
    let inv = agent(Role::Investigator, "i1");
    attach(&db, &inv, t1);
    let finding = post_as(&db, &inv, ask("task:t1", MAIN, "fact")).unwrap().id;
    let naming = post_as(&db, &coordinator(), ask("task:t1", "naming", "q"))
        .unwrap()
        .id;
    let missing = refusal(judge(vec![ca, cb], Some("B")));
    assert!(
        missing.contains(&format!("does not cite #{rb}")),
        "{missing}"
    );
    for stray in [q, finding, naming] {
        let r = refusal(judge(vec![ca, cb, rb, stray], Some("B")));
        assert!(
            r.contains(&format!("#{stray} is not a case or rebuttal")),
            "{r}"
        );
    }
    let c = refusal(judge(vec![ca, cb, rb], Some("C")));
    assert!(c.contains("posted no case"), "{c}");
    let ok = judge(vec![rb, ca, cb], Some("B")).unwrap();
    assert_eq!(ok.kind, PostKind::Judgement);
    let reads: Vec<i64> = db
        .read(move |c| {
            Ok(c.prepare(
                "SELECT cited_id FROM board_post_reads WHERE judgement_id = ?1 ORDER BY cited_id",
            )?
            .query_map([ok.id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
        })
        .unwrap();
    assert_eq!(reads, vec![ca, cb, rb]);
    // Closed: no advocate post, no second judgement, but the coordinator's outcome.
    assert!(refusal(post_as(&db, &a, ask("task:t1", "storage", "but"))).contains("closed"));
    assert!(refusal(judge(vec![ca, cb, rb], None)).contains("closed"));
    post_as(&db, &coordinator(), ask("task:t1", "storage", "applied B")).unwrap();
    // Closing is per channel: `#naming` is still open.
    let naming_state = check_as(&db, "naming", CheckAsk::default(), "x", Role::Judge)
        .state
        .unwrap();
    assert_eq!(naming_state.closed_by, None);
    let view = read_channel(
        &db,
        Some("storage"),
        ReadFilter {
            kind: Some(PostKind::Judgement),
            ..ReadFilter::default()
        },
    );
    assert_eq!(view.channels[0].posts[0].cites, vec![ca, cb, rb]);
}

/// The undo of a post's transaction leaves it in place, and an item's removal and its undo keep the
/// topic.
#[test]
fn no_undo_un_happens_a_post() {
    let (db, t1, _, _) = board();
    let a = advocate(&db, "a1", t1);
    let (id, txn) = db
        .write_txn_with("test", move |c, m| {
            let held = held_of(c, &a);
            let p = post(
                c,
                m,
                &a,
                &held,
                &PostAsk {
                    option: Some("A".into()),
                    ..ask("task:t1", "storage", "case")
                },
                1_000,
            )?;
            Ok::<_, BoardError>((p.id, m.txn_id))
        })
        .unwrap();
    // Nothing of the post is undoable: the undo reverts nothing, or refuses.
    let undone = db.write_txn("test", move |c, m| crate::undo::undo(c, m, txn));
    assert!(matches!(undone, Ok(0) | Err(_)), "{undone:?}");
    assert_eq!(post_count(&db), 1, "post #{id} was un-happened");
    let rm = db
        .write_txn("test", move |c, m| {
            crate::item::remove(c, m, t1, true)?;
            Ok(m.txn_id)
        })
        .unwrap();
    assert_eq!(post_count(&db), 1);
    db.write_txn("test", move |c, m| crate::undo::undo(c, m, rm))
        .unwrap();
    let back = read_channel(&db, None, ReadFilter::default());
    assert!(back.exists);
    assert_eq!(back.channels[0].posts[0].id, id);
}

#[test]
fn the_schema_holds_its_checks() {
    let (db, t1, _, _) = board();
    db.write_txn("test", move |c, _| {
        let topic = |subject: Option<i64>| {
            c.execute(
                "INSERT INTO board_topics (name, kind, subject_item_id, created_at)
                 VALUES (?1, 'task', ?2, 'now')",
                rusqlite::params![format!("t{subject:?}"), subject],
            )
        };
        assert!(topic(None).is_err(), "a task topic without a subject");
        topic(Some(t1.get()))?;
        c.execute(
            "INSERT INTO board_channels (topic_id, name, created_at)
             SELECT id, 'p', 'now' FROM board_topics",
            [],
        )?;
        let insert = |kind: &str, option: Option<&str>, stance: Option<&str>, body: &str| {
            c.execute(
                "INSERT INTO board_posts (channel_id, kind, option, stance, body, author_role,
                     author_label, txn_id, created_at)
                 SELECT id, ?1, ?2, ?3, ?4, 'advocate', 'x', 1, 'now' FROM board_channels",
                rusqlite::params![kind, option, stance, body],
            )
        };
        assert!(
            insert("case", None, None, "b").is_err(),
            "a case without an option"
        );
        assert!(
            insert("case", Some("A"), None, "").is_err(),
            "an empty body"
        );
        assert!(
            insert("rebuttal", Some("A"), None, "b").is_err(),
            "a rebuttal without a stance"
        );
        assert!(
            insert("rebuttal", Some("A"), Some("shrug"), "b").is_err(),
            "an unknown stance"
        );
        assert!(
            insert("post", None, Some("answer"), "b").is_err(),
            "a stance off a rebuttal"
        );
        assert!(insert("vote", None, None, "b").is_err(), "an unknown kind");
        insert("case", Some("A"), None, "b")?;
        Ok(())
    })
    .unwrap();
}

/// The three new roles are in every table whose CHECK lists the roles: a grant and a mapping of
/// each.
#[test]
fn the_new_roles_fit_every_role_table() {
    let (db, t1, _, _) = board();
    db.write_txn("test", move |c, m| {
        for role in [Role::Investigator, Role::Advocate, Role::Judge] {
            roles::mint(c, m, roles::Minter::Operator, role, "x", Some(t1))?;
            let ty = format!("jkb-{}", role.as_str());
            roles::map_agent_type(c, m, &ty, Some(role))?;
            assert_eq!(roles::role_for_agent_type(c, &ty)?, Some(role));
        }
        Ok(())
    })
    .unwrap();
}

#[test]
fn a_wait_condition_reads_the_board() {
    let (db, t1, _, _) = board();
    let until = |u: Option<Until>| CheckAsk {
        until: u,
        ..CheckAsk::default()
    };
    assert!(!check_as(&db, "storage", until(None), "x", Role::Judge).exists);
    open(&db, None);
    let a = advocate(&db, "a1", t1);
    let b = advocate(&db, "b1", t1);
    let j = agent(Role::Judge, "j1");
    attach(&db, &j, t1);
    assert!(!check_as(&db, "storage", until(None), &j.label, Role::Judge).met);
    case(&db, &a, "A").unwrap();
    let half = check_as(&db, "storage", until(None), &j.label, Role::Judge);
    assert!(!half.met);
    assert_eq!(half.state.unwrap().missing(), vec!["B".to_owned()]);
    case(&db, &b, "B").unwrap();
    assert!(check_as(&db, "storage", until(None), &j.label, Role::Judge).met);
    // An advocate waits for the judge, relative to its own latest post.
    assert!(!check_as(&db, "storage", until(None), &a.label, Role::Advocate).met);
    post_as(&db, &j, ask("task:t1", "storage", "all?")).unwrap();
    let woken = check_as(&db, "storage", until(None), &a.label, Role::Advocate);
    assert!(woken.met);
    assert_eq!(woken.posts.len(), 2, "B's case and the question: {woken:?}");
    assert!(!check_as(&db, "storage", until(None), &j.label, Role::Judge).met);
    assert!(
        !check_as(
            &db,
            "storage",
            until(Some(Until::Closed)),
            &j.label,
            Role::Judge
        )
        .met
    );
    let counted = check_as(
        &db,
        "storage",
        CheckAsk {
            count: Some(2),
            after: Some(0),
            ..CheckAsk::default()
        },
        "x",
        Role::Coordinator,
    );
    assert!(counted.met);
    assert_eq!(counted.until, "count");
}

/// A channel with no declared options expects the options advocates bound on it.
#[test]
fn an_undeclared_channel_expects_its_bound_advocates() {
    let (db, t1, _, _) = board();
    post_as(&db, &coordinator(), ask("task:t1", "adhoc", "a point")).unwrap();
    let a = advocate(&db, "a1", t1);
    let b = advocate(&db, "b1", t1);
    bind_point(&db, &a, t1, Some("adhoc"), Some("X")).unwrap();
    bind_point(&db, &b, t1, Some("adhoc"), Some("Y")).unwrap();
    post_as(&db, &a, ask("task:t1", "adhoc", "x case")).unwrap();
    let checked = check_as(&db, "adhoc", CheckAsk::default(), "j", Role::Judge);
    assert!(!checked.met);
    let st = checked.state.unwrap();
    assert_eq!(st.expected, vec!["X".to_owned(), "Y".to_owned()]);
    assert_eq!(st.answered, vec!["X".to_owned()]);
}

/// A post emits its wake-up, as `jkb-board`; a queue that refuses it does not fail the post.
#[test]
fn a_post_wakes_the_queue_best_effort() {
    let (db, t1, _, _) = board();
    let a = advocate(&db, "a1", t1);
    let p = case(&db, &a, "A").unwrap();
    let msgs = db
        .read(|c| crate::mq::tail(c, WAKE_TOPIC, 10, 2_000))
        .unwrap();
    assert_eq!(msgs.len(), 1);
    assert_eq!(msgs[0].producer, PRODUCER);
    assert_eq!(msgs[0].kind, WAKE_KIND);
    assert_eq!(msgs[0].key, "task:t1#storage");
    assert_eq!(msgs[0].payload["post"], p.id);
    // Hold the topic at its cap: one message and an unacked group, so nothing can be reaped.
    db.write_txn("test", |c, m| {
        c.execute(
            "UPDATE mq_topics SET max_messages = 1 WHERE name = ?1",
            [WAKE_TOPIC],
        )?;
        crate::mq::group_create(
            c,
            m,
            WAKE_TOPIC,
            "stuck",
            crate::mq::Start::FromStart,
            2_000,
        )?;
        Ok(())
    })
    .unwrap();
    let b = advocate(&db, "b1", t1);
    let second = case(&db, &b, "B").unwrap();
    let msgs = db
        .read(|c| crate::mq::tail(c, WAKE_TOPIC, 10, 3_000))
        .unwrap();
    assert_eq!(msgs.len(), 1, "the refused wake-up was rolled back alone");
    assert_eq!(post_count(&db), 2, "post #{} committed", second.id);
}

/// The operator chooses a kind, in any channel.
#[test]
fn the_operator_names_any_kind() {
    let (db, _, _, _) = board();
    open(&db, None);
    let p = post_as(
        &db,
        &operator(),
        PostAsk {
            option: Some("A".into()),
            kind: Some("case".into()),
            ..ask("task:t1", "storage", "the operator's own case")
        },
    )
    .unwrap();
    assert_eq!(p.kind, PostKind::Case);
    assert_eq!(Stance::parse("answer").unwrap(), Stance::Answer);
}

/// One step of a random deliberation over two channels.
#[derive(Debug, Clone)]
enum Step {
    Case(usize, usize),
    Question(usize, Option<usize>),
    Rebuttal(usize, usize, usize),
    Judge(usize),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        (0..2usize, 0..3usize).prop_map(|(c, o)| Step::Case(c, o)),
        (0..2usize, proptest::option::of(0..3usize)).prop_map(|(c, o)| Step::Question(c, o)),
        (0..2usize, 0..3usize, 0..3usize).prop_map(|(c, o, s)| Step::Rebuttal(c, o, s)),
        (0..2usize).prop_map(Step::Judge),
    ]
}

const CHANNELS: [&str; 2] = ["one", "two"];
const OPTIONS: [&str; 3] = ["A", "B", "C"];
const STANCES: [&str; 3] = ["rebuttal", "answer", "concession"];

fn argue(db: &Db, who: &Author, channel: &str, stance: Option<&str>) -> Result<Posted, BoardError> {
    post_as(
        db,
        who,
        PostAsk {
            stance: stance.map(str::to_owned),
            ..ask("task:t1", channel, "argument")
        },
    )
}

fn citable(db: &Db, channel: &'static str) -> Vec<i64> {
    read_channel(db, Some(channel), ReadFilter::default())
        .channels
        .first()
        .map(|ch| {
            ch.posts
                .iter()
                .filter(|p| matches!(p.kind, PostKind::Case | PostKind::Rebuttal))
                .map(|p| p.id)
                .collect()
        })
        .unwrap_or_default()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(24))]

    /// Whatever legal and illegal sequence is tried across two channels: every stored post's round
    /// is 1 plus the questions before it in its channel (a question's, the round it opens); no option
    /// posts twice in one round; at most one judgement per channel; and each judgement cites exactly
    /// its channel's cases and rebuttals.
    #[test]
    fn rounds_and_citations_hold_over_any_sequence(steps in proptest::collection::vec(step(), 1..24)) {
        let (db, t1, _, _) = board();
        for ch in CHANNELS {
            post_as(&db, &coordinator(), PostAsk {
                options: Some(OPTIONS.iter().map(|o| (*o).to_owned()).collect()),
                max_rounds: Some(4),
                ..ask("task:t1", ch, "q")
            }).unwrap();
        }
        let adv = |c: usize, o: usize| agent(Role::Advocate, &format!("a{c}{o}"));
        for (c, ch) in CHANNELS.iter().enumerate() {
            for (o, op) in OPTIONS.iter().enumerate() {
                let a = adv(c, o);
                attach(&db, &a, t1);
                bind_point(&db, &a, t1, Some(ch), Some(op)).unwrap();
            }
            attach(&db, &agent(Role::Judge, &format!("j{c}")), t1);
        }
        for s in steps {
            let _ = match s {
                Step::Case(c, o) => argue(&db, &adv(c, o), CHANNELS[c], None),
                Step::Question(c, to) => post_as(&db, &agent(Role::Judge, &format!("j{c}")), PostAsk {
                    to: to.map(|o| OPTIONS[o].to_owned()),
                    ..ask("task:t1", CHANNELS[c], "?")
                }),
                Step::Rebuttal(c, o, st) => argue(&db, &adv(c, o), CHANNELS[c], Some(STANCES[st])),
                Step::Judge(c) => post_as(&db, &agent(Role::Judge, &format!("j{c}")), PostAsk {
                    reads: citable(&db, CHANNELS[c]),
                    ..ask("task:t1", CHANNELS[c], "ruling")
                }),
            };
        }
        for ch in CHANNELS {
            let view = read_channel(&db, Some(ch), ReadFilter::default());
            let posts = &view.channels[0].posts;
            let mut questions = 0;
            let mut seen = std::collections::BTreeSet::new();
            for p in posts {
                if p.kind == PostKind::Question {
                    questions += 1;
                }
                prop_assert_eq!(p.round, Some(1 + questions));
                if matches!(p.kind, PostKind::Case | PostKind::Rebuttal) {
                    prop_assert!(seen.insert((p.round, p.option.clone())), "two posts by one option in one round");
                }
                if p.kind == PostKind::Judgement {
                    let cited: Vec<i64> = posts.iter()
                        .filter(|q| q.id < p.id && matches!(q.kind, PostKind::Case | PostKind::Rebuttal))
                        .map(|q| q.id)
                        .collect();
                    prop_assert_eq!(&p.cites, &cited);
                }
            }
            prop_assert!(posts.iter().filter(|p| p.kind == PostKind::Judgement).count() <= 1);
        }
    }
}
