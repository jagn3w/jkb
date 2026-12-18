//! `design.*` through the backend: the wire shapes, the version-token edit, and who may approve.

use std::sync::Arc;

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use jkb_core::Db;
use serde_json::{json, Value};

use crate::rbac::{Caller, Tickets};
use crate::{ApiError, Backend, ErrorCode, LocalBackend, Response};

fn call(b: &LocalBackend, r: Value) -> Result<Response, ApiError> {
    b.call(serde_json::from_value(crate::test_repo::in_repo(b, r)).expect("request parses"))
}

#[allow(clippy::needless_pass_by_value)] // every call site builds its request inline
fn ok(b: &LocalBackend, r: Value) -> Response {
    call(b, r.clone()).unwrap_or_else(|e| panic!("{r}: {e:?}"))
}

struct Kb {
    db: Db,
    op: LocalBackend,
    tickets: Arc<Tickets>,
}

impl Kb {
    fn new() -> Self {
        let db = Db::open_in_memory().unwrap();
        let tickets = Arc::new(Tickets::default());
        Self {
            op: LocalBackend::new(db.clone()).with_tickets(Arc::clone(&tickets)),
            db,
            tickets,
        }
    }

    fn as_role(&self, role: &str) -> LocalBackend {
        let token = match ok(
            &self.op,
            json!({ "op": "role.grant", "role": role, "agent": format!("{role}-agent") }),
        ) {
            Response::Granted { token, .. } => token,
            other => panic!("{other:?}"),
        };
        LocalBackend::new(self.db.clone())
            .with_tickets(Arc::clone(&self.tickets))
            .with_caller(Caller::Token(token))
    }
}

fn create(b: &LocalBackend, body: &str) -> String {
    match ok(
        b,
        json!({ "op": "design.create", "repo": "jkb", "title": "Factory", "body": body }),
    ) {
        Response::DesignCreated { design } => {
            assert_eq!(design.namespace.as_deref(), Some("designs/jkb"));
            assert!(design.topic.starts_with("design/"));
            design.uid
        }
        other => panic!("{other:?}"),
    }
}

fn cat(b: &LocalBackend, uid: &str) -> crate::designs::DesignDoc {
    match ok(b, json!({ "op": "design.cat", "uid": uid })) {
        Response::DesignText { design } => *design,
        other => panic!("{other:?}"),
    }
}

fn written(r: Response) -> crate::designs::Written {
    match r {
        Response::DesignWritten { written } => written,
        other => panic!("{other:?}"),
    }
}

#[test]
fn claude_edits_by_quote_against_the_token_it_read_and_both_edits_survive() {
    let kb = Kb::new();
    let uid = create(&kb.op, "The app reads. It writes nothing.");
    let read = cat(&kb.op, &uid);
    assert_eq!(read.text, "The app reads. It writes nothing.");
    // The operator's edit lands first…
    let r = ok(
        &kb.op,
        json!({ "op": "design.edit", "uid": uid, "base": read.version,
                "edit": { "how": "insert_after", "find": "The app", "text": " (desktop)" } }),
    );
    assert!(
        r.announces_a_send(),
        "a stored update wakes the design's subscribers"
    );
    // …and Claude's, against the version it read, merges with it.
    let w = written(ok(
        &kb.op,
        json!({ "op": "design.edit", "uid": uid, "base": read.version,
                "edit": { "how": "replace", "find": "writes nothing", "with": "writes via ops" } }),
    ));
    assert_eq!(w.seq, Some(3));
    assert_eq!(
        cat(&kb.op, &uid).text,
        "The app (desktop) reads. It writes via ops."
    );
    let e = call(
        &kb.op,
        json!({ "op": "design.edit", "uid": uid, "base": read.version,
                "edit": { "how": "replace", "find": "nowhere", "with": "x" } }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid);
}

#[test]
fn an_editor_syncs_by_state_and_apply_in_base64() {
    let kb = Kb::new();
    let uid = create(&kb.op, "abc");
    let (update, version) = match ok(&kb.op, json!({ "op": "design.state", "uid": uid })) {
        Response::DesignUpdate {
            update, version, ..
        } => (update, version),
        other => panic!("{other:?}"),
    };
    let peer = jkb_core::design::crdt::Crdt::new();
    peer.apply(&STANDARD.decode(update).unwrap()).unwrap();
    let ((), mine) = peer
        .change(|txn, body, _| {
            yrs::Text::insert(body, txn, 3, "def");
            Ok(())
        })
        .unwrap();
    let w = written(ok(
        &kb.op,
        json!({ "op": "design.apply", "uid": uid, "update": STANDARD.encode(mine.unwrap()) }),
    ));
    assert!(w.seq.is_some());
    assert_ne!(w.version, version);
    assert_eq!(cat(&kb.op, &uid).text, "abcdef");
    let e = call(
        &kb.op,
        json!({ "op": "design.apply", "uid": uid, "update": "%%%" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid);
}

/// D53.5 through D52 RBAC: writing a design is a designer's; a span naming the operator is approved by
/// the operator alone, one naming Claude by a Claude session (recorded by its label).
#[test]
fn a_span_is_approved_only_by_the_reviewer_it_names() {
    let kb = Kb::new();
    let designer = kb.as_role("designer");
    let implementer = kb.as_role("implementer");
    // The operator writes the words, so the designer's approval below is no self-approval (which
    // the default strategy refuses: `a_designer_does_not_approve_words_it_wrote`).
    let uid = create(&kb.op, "one. two.");
    let e = call(
        &implementer,
        json!({ "op": "design.create", "repo": "jkb", "title": "x" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
    let version = cat(&designer, &uid).version;
    let mine = written(ok(
        &designer,
        json!({ "op": "design.span", "uid": uid, "base": version, "find": "one." }),
    ))
    .span
    .unwrap();
    let claudes = written(ok(
        &designer,
        json!({ "op": "design.span", "uid": uid, "base": version, "find": "two.",
                "reviewer": "claude" }),
    ))
    .span
    .unwrap();
    let e = call(
        &designer,
        json!({ "op": "design.approve", "span": mine, "base": cat(&kb.op, &uid).version }),
    )
    .unwrap_err();
    assert!(e.message.contains("only the operator"), "{e:?}");
    match ok(
        &designer,
        json!({ "op": "design.approve", "span": claudes, "base": cat(&kb.op, &uid).version }),
    ) {
        Response::DesignSpan { span, .. } => {
            assert_eq!(span.state, "APPROVED");
            assert!(span.approved_by.unwrap().starts_with("grant:"));
        }
        other => panic!("{other:?}"),
    }
    match ok(
        &kb.op,
        json!({ "op": "design.approve", "span": mine, "base": cat(&kb.op, &uid).version }),
    ) {
        Response::DesignSpan { span, .. } => {
            assert_eq!(span.approved_by.as_deref(), Some("operator"));
        }
        other => panic!("{other:?}"),
    }
    let marked = cat(&kb.op, &uid).marked;
    assert_eq!(
        marked,
        format!("⟦{mine} APPROVED⟧one.⟦/{mine}⟧ ⟦{claudes} APPROVED⟧two.⟦/{claudes}⟧")
    );
    // Compaction is the operator's.
    let e = call(&designer, json!({ "op": "design.compact", "uid": uid })).unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden);
    match ok(&kb.op, json!({ "op": "design.compact", "uid": uid })) {
        Response::DesignCompacted { through, .. } => assert_eq!(through, 3),
        other => panic!("{other:?}"),
    }
}

fn settled(r: Response) -> crate::designs::Settled {
    match r {
        Response::DesignSettled { settled } => settled,
        other => panic!("{other:?}"),
    }
}

/// D53.5 over the wire: an edit inside an approved span answers the change it made — no split, no
/// demotion — and `design.cat` lists it on the span and marks it in the text; a write that changed
/// nothing approved sends no `changes` field, and an answer without one decodes as none.
#[test]
fn an_edit_inside_an_approved_span_answers_its_change() {
    let kb = Kb::new();
    let uid = create(&kb.op, "Head. One two three. Tail.");
    let version = cat(&kb.op, &uid).version;
    let span = written(ok(
        &kb.op,
        json!({ "op": "design.span", "uid": uid, "base": version, "find": "One two three." }),
    ))
    .span
    .unwrap();
    ok(
        &kb.op,
        json!({ "op": "design.approve", "span": span, "base": cat(&kb.op, &uid).version }),
    );
    let quiet = ok(
        &kb.op,
        json!({ "op": "design.edit", "uid": uid, "base": cat(&kb.op, &uid).version,
                "edit": { "how": "replace", "find": "Tail.", "with": "End." } }),
    );
    let quiet = serde_json::to_value(written(quiet)).unwrap();
    assert!(quiet.get("changes").is_none(), "{quiet}");
    let w = written(ok(
        &kb.op,
        json!({ "op": "design.edit", "uid": uid, "base": cat(&kb.op, &uid).version,
                "edit": { "how": "replace", "find": "two", "with": "2" } }),
    ));
    assert!(w.demoted.is_empty(), "{w:?}");
    let [c] = &w.changes[..] else {
        panic!("one change: {w:?}");
    };
    assert_eq!(
        (c.span.as_str(), c.removed.as_str(), c.added.as_str()),
        (span.as_str(), "two", "2")
    );
    let doc = cat(&kb.op, &uid);
    assert_eq!(doc.spans[0].changes, vec![c.clone()]);
    assert_eq!(doc.spans[0].state, "APPROVED");
    assert!(doc.marked.contains("⟦-\"two\"⟧"), "{}", doc.marked);
    assert!(doc.marked.contains("⟦+⟧2⟦/+⟧"), "{}", doc.marked);
    let old: crate::designs::Written = serde_json::from_value(
        json!({ "uid": uid, "seq": 3, "version": doc.version, "demoted": [] }),
    )
    .unwrap();
    assert!(old.changes.is_empty() && old.gone.is_empty() && old.noted.is_empty());
}

/// `design.approve_changes` is the reviewer's (`design_approve`): an implementer is refused, and a
/// coordinator approving a design gives its new text a passage naming Claude as its reviewer. The
/// answer and `design.cat` carry each change's handle, which `change` takes.
#[test]
fn a_design_is_approved_by_its_changes_over_the_wire() {
    let kb = Kb::new();
    let uid = create(&kb.op, "Fresh words.");
    let version = cat(&kb.op, &uid).version;
    let ask = json!({ "op": "design.approve_changes", "uid": uid, "base": version });
    let e = call(&kb.as_role("implementer"), ask.clone()).unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
    let done = settled(ok(&kb.as_role("coordinator"), ask.clone()));
    let [span] = &done.spans[..] else {
        panic!("one span: {done:?}");
    };
    assert_eq!(done.made, vec![span.uid.clone()]);
    assert_eq!(
        (span.reviewer.as_str(), span.state.as_str()),
        ("claude", "APPROVED")
    );
    assert!(settled(ok(&kb.as_role("coordinator"), ask)).already);

    ok(
        &kb.op,
        json!({ "op": "design.edit", "uid": uid, "base": cat(&kb.op, &uid).version,
                "edit": { "how": "replace", "find": "Fresh", "with": "Stale" } }),
    );
    let doc = cat(&kb.op, &uid);
    let c = doc.spans[0].changes[0].clone();
    assert_eq!(
        c.handle,
        format!("{}.{}", c.span.trim_start_matches("span:"), c.word)
    );
    let done = settled(ok(
        &kb.op,
        json!({ "op": "design.approve_changes", "uid": uid, "base": doc.version,
                "change": c.handle }),
    ));
    assert!(
        !done.already && done.spans[0].changes.is_empty(),
        "{done:?}"
    );
}

/// `design.approve_change` is the reviewer's (`design_approve`, held to the reviewer the span
/// names); `design.send_back` is an ordinary text write (`design`). A handle once settled answers
/// `already`, never "not found".
#[test]
fn a_change_is_approved_or_sent_back_by_its_handle() {
    let kb = Kb::new();
    let uid = create(&kb.op, "It must never write. It must never read.");
    let span_over = |find: &str| {
        written(ok(
            &kb.op,
            json!({ "op": "design.span", "uid": uid, "base": cat(&kb.op, &uid).version,
                    "find": find }),
        ))
        .span
        .unwrap()
    };
    let (w1, w2) = (
        span_over("It must never write."),
        span_over("It must never read."),
    );
    for s in [&w1, &w2] {
        ok(
            &kb.op,
            json!({ "op": "design.approve", "span": s, "base": cat(&kb.op, &uid).version }),
        );
    }
    for (find, with) in [
        ("never write", "always write"),
        ("never read", "seldom read"),
    ] {
        ok(
            &kb.op,
            json!({ "op": "design.edit", "uid": uid, "base": cat(&kb.op, &uid).version,
                    "edit": { "how": "replace", "find": find, "with": with } }),
        );
    }
    let doc = cat(&kb.op, &uid);
    let (a, b) = (
        doc.spans[0].changes[0].clone(),
        doc.spans[1].changes[0].clone(),
    );
    let implementer = kb.as_role("implementer");
    let e = call(
        &implementer,
        json!({ "op": "design.approve_change", "span": a.span, "change": a.word,
                "base": doc.version }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
    let done = settled(ok(
        &kb.op,
        json!({ "op": "design.approve_change", "span": a.span, "change": a.word,
                "base": doc.version }),
    ));
    assert!(
        !done.already && done.spans[0].changes.is_empty(),
        "{done:?}"
    );
    let again = settled(ok(
        &kb.op,
        json!({ "op": "design.approve_change", "span": a.span, "change": a.word,
                "base": cat(&kb.op, &uid).version }),
    ));
    assert!(again.already, "{again:?}");
    let back = settled(ok(
        &kb.op,
        json!({ "op": "design.send_back", "span": b.span, "change": b.word,
                "base": cat(&kb.op, &uid).version }),
    ));
    assert_eq!(back.written.map(|w| w.uid), Some(uid.clone()));
    assert_eq!(
        cat(&kb.op, &uid).text,
        "It must always write. It must never read."
    );
}

fn pushed(r: Response) -> crate::designs::Pushed {
    match r {
        Response::DesignPushed { pushed } => pushed,
        other => panic!("{other:?}"),
    }
}

/// D53.5, "Pushing back on a change is a comment, not a revert", over the wire: requesting changes
/// starts a thread and leaves the text pending — the operator's, since starting a thread is — on
/// one change, on new text by its range, or on all of them; an undo is a designer's text write,
/// and its note (a thread) the operator's.
#[test]
fn a_change_is_pushed_back_on_by_a_thread_or_undone() {
    let kb = Kb::new();
    let uid = create(&kb.op, "It must never write.");
    let span = written(ok(
        &kb.op,
        json!({ "op": "design.span", "uid": uid, "base": cat(&kb.op, &uid).version,
                "find": "It must never write." }),
    ))
    .span
    .unwrap();
    ok(
        &kb.op,
        json!({ "op": "design.approve", "span": span, "base": cat(&kb.op, &uid).version }),
    );
    ok(
        &kb.op,
        json!({ "op": "design.edit", "uid": uid, "base": cat(&kb.op, &uid).version,
                "edit": { "how": "replace", "find": "never write", "with": "always write" } }),
    );
    ok(
        &kb.op,
        json!({ "op": "design.edit", "uid": uid, "base": cat(&kb.op, &uid).version,
                "edit": { "how": "insert_after", "find": "write.", "text": " New words." } }),
    );
    let doc = cat(&kb.op, &uid);
    let c = doc.spans[0].changes[0].clone();
    let designer = kb.as_role("designer");

    let one = json!({ "op": "design.request_changes", "uid": uid, "base": doc.version,
                      "change": c.handle, "note": "Why always?" });
    let e = call(&designer, one.clone()).unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
    let p = pushed(ok(&kb.op, one));
    assert_eq!(
        (p.already, p.threads.len(), p.written.is_none()),
        (false, 1, true)
    );
    assert_eq!(
        cat(&kb.op, &uid).text,
        doc.text,
        "the text is left as written"
    );

    // New text by its range, in the version read.
    let start = u32::try_from(doc.text.find("New words.").unwrap()).unwrap();
    let p = pushed(ok(
        &kb.op,
        json!({ "op": "design.request_changes", "uid": uid, "base": doc.version,
                "start": start, "end": start + 10 }),
    ));
    assert_eq!(p.threads.len(), 1);
    // All of them, in one write: both changes read get a thread each.
    let p = pushed(ok(
        &kb.op,
        json!({ "op": "design.request_changes", "uid": uid, "base": doc.version }),
    ));
    assert_eq!(p.threads.len(), 2, "{p:?}");
    // A handle and a range at once names nothing.
    let e = call(
        &kb.op,
        json!({ "op": "design.request_changes", "uid": uid, "base": doc.version,
                "change": c.handle, "start": 0, "end": 1 }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");

    // An undo with a note starts a thread: the operator's. Without one it is a designer's edit.
    let undo = json!({ "op": "design.undo_change", "uid": uid, "base": doc.version,
                       "start": start, "end": start + 10, "note": "Not needed." });
    let e = call(&designer, undo).unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
    let p = pushed(ok(
        &designer,
        json!({ "op": "design.undo_change", "uid": uid, "base": doc.version,
                "start": start, "end": start + 10 }),
    ));
    assert!(p.threads.is_empty() && p.written.is_some(), "{p:?}");
    let p = pushed(ok(
        &kb.op,
        json!({ "op": "design.undo_change", "uid": uid, "base": doc.version,
                "change": c.handle, "note": "Keep never." }),
    ));
    assert_eq!(p.threads.len(), 1);
    assert_eq!(cat(&kb.op, &uid).text, "It must never write. ");
    // There is no undo of every change.
    let e = call(
        &kb.op,
        json!({ "op": "design.undo_change", "uid": uid, "base": doc.version }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
}

/// A push-back on a change edited since the read is refused as `stale`, worded without a span, so a
/// screen can say so plainly and read the list again; `design.cat` says which unapproved text is new.
#[test]
fn a_stale_push_back_is_refused_as_stale_and_names_no_span() {
    let kb = Kb::new();
    let uid = create(&kb.op, "It must never write. Fresh words.");
    let span = written(ok(
        &kb.op,
        json!({ "op": "design.span", "uid": uid, "base": cat(&kb.op, &uid).version,
                "find": "It must never write." }),
    ))
    .span
    .unwrap();
    ok(
        &kb.op,
        json!({ "op": "design.approve", "span": span, "base": cat(&kb.op, &uid).version }),
    );
    let doc = cat(&kb.op, &uid);
    let [fresh] = &doc.unapproved[..] else {
        panic!("one passage: {:?}", doc.unapproved);
    };
    assert_eq!((fresh.text.as_str(), fresh.edited), ("Fresh words.", false));
    for (find, with) in [("never", "always"), ("always", "seldom")] {
        ok(
            &kb.op,
            json!({ "op": "design.edit", "uid": uid, "base": cat(&kb.op, &uid).version,
                    "edit": { "how": "replace", "find": find, "with": with } }),
        );
    }
    let read = cat(&kb.op, &uid);
    let c = read.spans[0].changes[0].clone();
    ok(
        &kb.op,
        json!({ "op": "design.edit", "uid": uid, "base": read.version,
                "edit": { "how": "replace", "find": "seldom", "with": "rarely" } }),
    );
    let e = call(
        &kb.op,
        json!({ "op": "design.request_changes", "uid": uid, "base": read.version,
                "change": c.handle }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Stale, "{e:?}");
    assert!(!e.message.contains("span:"), "{e:?}");
}

/// Move span `span`'s anchors to `[start, end)` as a peer's `design.apply` does: the one way the
/// ops leave a passage edited since its approval (its anchors off its approved words).
fn reanchor(b: &LocalBackend, uid: &str, span: &str, start: u32, end: u32) {
    let update = match ok(b, json!({ "op": "design.state", "uid": uid })) {
        Response::DesignUpdate { update, .. } => update,
        other => panic!("{other:?}"),
    };
    let peer = jkb_core::design::crdt::Crdt::new();
    peer.apply(&STANDARD.decode(update).unwrap()).unwrap();
    let ((), mine) = peer
        .change(|txn, body, spans| {
            jkb_core::design::crdt::Crdt::anchor(txn, body, spans, span, start, end)
        })
        .unwrap();
    ok(
        b,
        json!({ "op": "design.apply", "uid": uid, "update": STANDARD.encode(mine.unwrap()) }),
    );
}

/// Review round 2: an Approve the screen sends for a row read before the passage changed — an
/// "Edited since approval" row (`design.approve` of its span), or a "New text" row under a span
/// never approved (`design.approve_selection`) — is refused as `stale`, naming no span, through the
/// real op path.
#[test]
fn a_stale_approve_of_an_edited_or_span_covered_new_row_is_stale_and_names_no_span() {
    let kb = Kb::new();
    let uid = create(&kb.op, "alpha beta gamma. Fresh words.");
    let span = written(ok(
        &kb.op,
        json!({ "op": "design.span", "uid": uid, "base": cat(&kb.op, &uid).version,
                "find": "alpha beta" }),
    ))
    .span
    .unwrap();
    ok(
        &kb.op,
        json!({ "op": "design.approve", "span": span, "base": cat(&kb.op, &uid).version }),
    );
    reanchor(&kb.op, &uid, &span, 0, 5);
    let read = cat(&kb.op, &uid);
    let edited = read
        .unapproved
        .iter()
        .find(|u| u.edited)
        .unwrap_or_else(|| panic!("an edited row: {:?}", read.unapproved));
    assert_eq!(edited.span.as_deref(), Some(span.as_str()));
    // Edited again after the read: the row on screen is stale.
    reanchor(&kb.op, &uid, &span, 0, 3);
    let e = call(
        &kb.op,
        json!({ "op": "design.approve", "span": span, "base": read.version }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Stale, "{e:?}");
    assert!(!e.message.contains("span:"), "{e:?}");

    // A span never approved is New text; its words edited after the read.
    let fresh = written(ok(
        &kb.op,
        json!({ "op": "design.span", "uid": uid, "base": cat(&kb.op, &uid).version,
                "find": "Fresh words." }),
    ))
    .span
    .unwrap();
    let read = cat(&kb.op, &uid);
    let row = read
        .unapproved
        .iter()
        .find(|u| u.span.as_deref() == Some(fresh.as_str()))
        .unwrap_or_else(|| panic!("a new row: {:?}", read.unapproved));
    assert!(!row.edited);
    ok(
        &kb.op,
        json!({ "op": "design.edit", "uid": uid, "base": read.version,
                "edit": { "how": "replace", "find": "Fresh", "with": "Stale" } }),
    );
    let e = call(
        &kb.op,
        json!({ "op": "design.approve_selection", "uid": uid, "base": read.version,
                "start": row.start, "end": row.end }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Stale, "{e:?}");
    assert!(!e.message.contains("span:"), "{e:?}");
}

/// D53.5, "Undo inverts one change; nothing rewinds a passage": a passage edited since its approval
/// is not new text, so an undo of it by its range is refused and nothing is written; it is approved
/// whole or has changes requested.
#[test]
fn an_edited_passage_is_never_rewound_by_an_undo() {
    let kb = Kb::new();
    let uid = create(&kb.op, "alpha beta gamma.");
    let span = written(ok(
        &kb.op,
        json!({ "op": "design.span", "uid": uid, "base": cat(&kb.op, &uid).version,
                "find": "alpha beta" }),
    ))
    .span
    .unwrap();
    ok(
        &kb.op,
        json!({ "op": "design.approve", "span": span, "base": cat(&kb.op, &uid).version }),
    );
    reanchor(&kb.op, &uid, &span, 0, 5);
    let read = cat(&kb.op, &uid);
    let row = read.unapproved.iter().find(|u| u.edited).unwrap().clone();
    let e = call(
        &kb.op,
        json!({ "op": "design.undo_change", "uid": uid, "base": read.version,
                "start": row.start, "end": row.end, "note": "Back." }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    let after = cat(&kb.op, &uid);
    assert_eq!(after.text, read.text);
    assert_eq!(after.version, read.version, "nothing was written");
    // Request changes and Approve both take it.
    let p = pushed(ok(
        &kb.op,
        json!({ "op": "design.request_changes", "uid": uid, "base": read.version,
                "start": row.start, "end": row.end }),
    ));
    assert_eq!(p.threads.len(), 1);
    ok(
        &kb.op,
        json!({ "op": "design.approve", "span": span, "base": cat(&kb.op, &uid).version }),
    );
    assert!(cat(&kb.op, &uid).unapproved.iter().all(|u| !u.edited));
}

/// D55.5–6 over the wire: a designer records a doc target and sources, the listing carries both,
/// and `design.export` answers the generated file — for one design, or every one with a target.
#[test]
fn a_design_records_its_doc_target_and_sources_and_exports_its_approved_text() {
    let kb = Kb::new();
    let designer = kb.as_role("designer");
    let implementer = kb.as_role("implementer");
    let uid = create(&designer, "Draft. Decided.");
    create(&designer, "no target");
    let e = call(
        &implementer,
        json!({ "op": "design.target", "uid": uid, "path": "docs/f.md" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
    let hash = "a".repeat(64);
    for (r, check_sources) in [
        (
            json!({ "op": "design.target", "uid": uid, "path": "docs/f.md" }),
            false,
        ),
        (
            json!({ "op": "design.sources", "uid": uid,
                    "sources": [{ "path": "openspec/x/design.md", "blake3": hash }] }),
            true,
        ),
    ] {
        match ok(&designer, r) {
            Response::DesignMeta { design } => {
                assert_eq!(design.doc_target.as_deref(), Some("docs/f.md"));
                assert_eq!(design.sources.len(), usize::from(check_sources));
            }
            other => panic!("{other:?}"),
        }
    }
    let e = call(
        &designer,
        json!({ "op": "design.target", "uid": uid, "path": "../f.md" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    match ok(&kb.op, json!({ "op": "design.list", "repo": "jkb" })) {
        Response::Designs { designs } => {
            let d = designs.iter().find(|d| d.uid == uid).unwrap();
            let v = serde_json::to_value(d).unwrap();
            assert_eq!(v["doc_target"], "docs/f.md");
            assert_eq!(v["sources"][0]["path"], "openspec/x/design.md");
            assert_eq!(v["sources"][0]["blake3"], hash);
        }
        other => panic!("{other:?}"),
    }

    let version = cat(&designer, &uid).version;
    let span = written(ok(
        &designer,
        json!({ "op": "design.span", "uid": uid, "base": version, "find": "Decided." }),
    ))
    .span
    .unwrap();
    ok(
        &kb.op,
        json!({ "op": "design.approve", "span": span, "base": cat(&kb.op, &uid).version }),
    );
    let exports = |r: Value| match ok(&implementer, r) {
        Response::DesignExports { exports } => exports,
        other => panic!("{other:?}"),
    };
    let one = exports(json!({ "op": "design.export", "uid": uid }));
    assert_eq!(one.len(), 1);
    let doc = cat(&kb.op, &uid);
    assert_eq!(one[0].version, doc.version);
    assert_eq!(
        one[0].text,
        format!(
            "<!-- generated from jkb design {uid}, edit there (version {}, blake3 {}) -->\nDecided.\n",
            doc.version,
            jkb_core::design::export::body_hash("Decided.\n")
        )
    );
    assert_eq!(
        exports(json!({ "op": "design.export", "repo": "jkb" })),
        one,
        "every design with a target, and only those"
    );
    assert!(exports(json!({ "op": "design.export", "repo": "other" })).is_empty());
}

#[allow(clippy::needless_pass_by_value)] // every call site builds its ask inline
fn prompt_of(b: &LocalBackend, ask: Value) -> crate::designs::Prompt {
    match ok(b, json!({ "op": "design.prompt", "ask": ask })) {
        Response::DesignPrompt { prompt } => *prompt,
        other => panic!("{other:?}"),
    }
}

/// *Discuss* (D53.5): the app sends the selection as offsets into the version it showed, and the
/// prompt names it the way Claude edits — the quote, its occurrence and that version's token — so
/// the edit the prompt describes lands on the selected words even after a later edit.
#[test]
fn a_discuss_prompt_names_the_selection_as_the_edit_that_reaches_it() {
    let kb = Kb::new();
    let uid = create(&kb.op, "one cat, two cat");
    let read = cat(&kb.op, &uid);
    written(ok(
        &kb.op,
        json!({ "op": "design.edit", "uid": uid, "base": read.version,
                "edit": { "how": "insert_after", "find": "one", "text": " small" } }),
    ));
    let designer = kb.as_role("designer");
    let prompt = prompt_of(
        &designer,
        json!({ "kind": "discuss", "uid": uid, "base": read.version, "start": 13, "end": 16 }),
    );
    assert_eq!(prompt.kind, "discuss");
    assert_eq!(prompt.quote, "cat");
    assert_eq!(prompt.occurrence, Some(2));
    assert_eq!(prompt.version, read.version);
    for needle in [
        format!("jkb design cat {uid}"),
        format!(
            "--base {} --find=<the passage above> --occurrence 2`. That occurrence holds only \
             with `--base {}`",
            read.version, read.version
        ),
        "```\ncat\n```".to_owned(),
        "Exactly, as a JSON string: \"cat\"".to_owned(),
        "PROPOSED".to_owned(),
    ] {
        assert!(
            prompt.prompt.contains(&needle),
            "{needle:?} not in:\n{}",
            prompt.prompt
        );
    }
    // The occurrence counts matches in the version selected in, so it is never offered beside
    // another token: a re-read version may hold a new earlier match, and the pairing would edit it.
    assert_eq!(
        prompt.prompt.matches("--occurrence").count(),
        1,
        "{}",
        prompt.prompt
    );
    written(ok(
        &kb.op,
        json!({ "op": "design.edit", "uid": uid, "base": prompt.version,
                "edit": { "how": "replace", "find": prompt.quote, "occurrence": prompt.occurrence, "with": "dog" } }),
    ));
    assert_eq!(cat(&kb.op, &uid).text, "one small cat, two dog");
    // A selection the version cannot hold is the engine's refusal, as `invalid`.
    let e = call(
        &kb.op,
        json!({ "op": "design.prompt", "ask": { "kind": "discuss", "uid": uid, "start": 5, "end": 500 } }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    // An unknown kind is a bad request, not a guess.
    assert!(serde_json::from_value::<crate::Request>(
        json!({ "op": "design.prompt", "ask": { "kind": "summarize", "uid": uid } })
    )
    .is_err());
    // …and so is a known kind with another kind's fields.
    assert!(serde_json::from_value::<crate::Request>(
        json!({ "op": "design.prompt", "ask": { "kind": "play", "uid": uid } })
    )
    .is_err());
}

/// A passage with a line break at its edge: the fence cannot show it, but the quote and its
/// occurrence count it, so the prompt gives the exact quote as a JSON string and says so — copying
/// the visible `foo` would match three times, and occurrence 2 of those is the middle line.
#[test]
fn a_discussed_passage_with_an_edge_line_break_is_quoted_exactly() {
    let kb = Kb::new();
    let uid = create(&kb.op, "foo bar\nfoo\nfoo\n");
    let prompt = prompt_of(
        &kb.op,
        json!({ "kind": "discuss", "uid": uid, "start": 12, "end": 16 }),
    );
    assert_eq!(prompt.quote, "foo\n");
    assert_eq!(prompt.occurrence, Some(2));
    for needle in [
        "Exactly, as a JSON string: \"foo\\n\"",
        "begins or ends with whitespace or a line break",
        "--find=$'foo\\n'",
        "an apostrophe is written `\\'`",
    ] {
        assert!(
            prompt.prompt.contains(needle),
            "{needle:?} not in:\n{}",
            prompt.prompt
        );
    }
    // A passage with no edge whitespace says nothing of it.
    let plain = prompt_of(
        &kb.op,
        json!({ "kind": "discuss", "uid": uid, "start": 4, "end": 7 }),
    );
    assert!(!plain.prompt.contains("begins or ends"), "{}", plain.prompt);
}

/// A quote holding backticks is fenced by a longer run, so the passage cannot close its own fence.
#[test]
fn a_discussed_passage_with_backticks_is_fenced_by_a_longer_run() {
    let kb = Kb::new();
    let uid = create(&kb.op, "run ```cargo``` now");
    let prompt = prompt_of(
        &kb.op,
        json!({ "kind": "discuss", "uid": uid, "start": 4, "end": 15 }),
    );
    assert!(
        prompt.prompt.contains("````\n```cargo```\n````"),
        "{}",
        prompt.prompt
    );
}

// ---- execution plans and *Play* (D53.6) --------------------------------------------------------

fn plan_of(r: Response) -> crate::designs::plans::Plan {
    match r {
        Response::DesignPlan { plan } => *plan,
        other => panic!("{other:?}"),
    }
}

fn plans_of(b: &LocalBackend, uid: &str) -> crate::designs::plans::PlanList {
    match ok(b, json!({ "op": "design.plans", "uid": uid })) {
        Response::DesignPlans { list } => *list,
        other => panic!("{other:?}"),
    }
}

#[allow(clippy::needless_pass_by_value)] // every call site builds its ask inline
fn work_prompt(b: &LocalBackend, ask: Value) -> crate::designs::plans::WorkPrompt {
    match ok(b, json!({ "op": "design.prompt", "ask": ask })) {
        Response::DesignWorkPrompt { prompt } => *prompt,
        other => panic!("{other:?}"),
    }
}

/// A design with a plan whose first step stages an approved span and holds one task.
struct Staged {
    kb: Kb,
    uid: String,
    plan: String,
    step: String,
    span: String,
    task: String,
}

/// A plan is a designer's write (not an implementer's); its steps take spans and tasks.
fn staged() -> Staged {
    let kb = Kb::new();
    let uid = create(&kb.op, "Scaffold the app. Ship it.");
    let ask = json!({ "op": "design.plan_create", "uid": uid, "title": "First cut",
                      "steps": ["scaffold", "deploy"] });
    let e = call(&kb.as_role("implementer"), ask.clone()).unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
    let plan = plan_of(ok(&kb.as_role("designer"), ask));
    assert_eq!(plan.design, uid);
    assert_eq!(plan.steps.len(), 2);
    let step = plan.steps[0].uid.clone();
    let plan = plan_of(ok(
        &kb.op,
        json!({ "op": "design.plan_step", "plan": plan.uid, "text": "monitor" }),
    ));
    assert_eq!(plan.steps[2].text, "monitor");

    let read = cat(&kb.op, &uid);
    let span = written(ok(
        &kb.op,
        json!({ "op": "design.span", "uid": uid, "base": read.version, "find": "Scaffold the app." }),
    ))
    .span
    .unwrap();
    ok(
        &kb.op,
        json!({ "op": "design.approve", "span": span, "base": cat(&kb.op, &uid).version }),
    );
    ok(
        &kb.op,
        json!({ "op": "design.stage", "span": span, "step": step }),
    );
    let task = match ok(
        &kb.op,
        json!({ "op": "task.add", "text": "Build the scaffold", "under": step, "managed": true }),
    ) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    Staged {
        kb,
        uid,
        plan: plan.uid,
        step,
        span,
        task,
    }
}

/// The listing carries each step's staged spans and tasks, in the wire shape the app decodes.
#[test]
fn a_plan_lists_its_steps_spans_and_tasks() {
    let Staged {
        kb,
        uid,
        plan,
        span,
        task,
        ..
    } = staged();
    // The wire shape `@jkb/core`'s `decodePlanList` and `decodeWorkPrompt` read (`ui/core/src/plan.ts`).
    let wire =
        serde_json::to_value(ok(&kb.op, json!({ "op": "design.plans", "uid": uid }))).unwrap();
    assert_eq!(wire["result"], "design_plans");
    let wire_task = &wire["list"]["plans"][0]["steps"][0]["tasks"][0];
    for key in [
        "uid",
        "title",
        "status",
        "priority",
        "depth",
        "claimed_by",
        "strategy",
    ] {
        assert!(wire_task.get(key).is_some(), "{key}: {wire_task}");
    }
    let wire = serde_json::to_value(ok(
        &kb.op,
        json!({ "op": "design.prompt", "ask": { "kind": "task", "uid": task } }),
    ))
    .unwrap();
    assert_eq!(wire["result"], "design_work_prompt");
    assert_eq!(wire["prompt"]["kind"], "task");

    let listed = plans_of(&kb.op, &uid);
    assert_eq!(listed.hidden, 0);
    assert!(
        listed.tasks.is_empty(),
        "the task is the step's, not a one-off"
    );
    let shown = &listed.plans[0];
    assert_eq!(shown.uid, plan);
    assert_eq!(shown.steps[0].spans[0].uid, span);
    assert_eq!(shown.steps[0].spans[0].state, "STAGED");
    assert_eq!(shown.steps[0].tasks[0].uid, task);
    assert_eq!(shown.steps[0].tasks[0].strategy, "default:design-reviewed");
    assert_eq!(
        plan_of(ok(
            &kb.op,
            json!({ "op": "design.plan", "plan": shown.uid })
        )),
        *shown
    );
}

/// *Play* names the plan, its steps, spans and tasks and the strategy the work runs under; a task's
/// own *Play* names where it sits and the strategy it runs.
#[test]
fn play_prompts_name_the_plan_and_the_strategy_its_work_runs_under() {
    let Staged {
        kb,
        uid,
        plan,
        step,
        span,
        task,
    } = staged();
    let prompt = work_prompt(
        &kb.op,
        json!({ "kind": "play", "plan": plan, "strategy": "coordinated" }),
    );
    assert_eq!(prompt.kind, "play");
    assert_eq!(prompt.strategy.as_deref(), Some("coordinated"));
    assert_eq!(prompt.design.as_deref(), Some(uid.as_str()));
    for needle in [
        plan.as_str(),
        step.as_str(),
        span.as_str(),
        task.as_str(),
        "Workflow strategy: coordinated",
        "\"Scaffold the app.\"",
        "Tasks: none yet.",
        "jkb task add",
        "--under <step uid>",
    ] {
        assert!(
            prompt.prompt.contains(needle),
            "{needle}: {}",
            prompt.prompt
        );
    }
    let e = call(
        &kb.op,
        json!({ "op": "design.prompt", "ask": { "kind": "play", "plan": plan, "strategy": "lax" } }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");

    // With no strategy chosen the prompt claims no choice: each task runs its own.
    let unchosen = work_prompt(&kb.op, json!({ "kind": "play", "plan": plan }));
    assert_eq!(
        unchosen.strategy, None,
        "no pick is reported as none, not the default"
    );
    assert!(
        unchosen.prompt.contains("no choice for this plan"),
        "{}",
        unchosen.prompt
    );
    assert!(
        !unchosen.prompt.contains("The operator chose it"),
        "{}",
        unchosen.prompt
    );

    // The strategy a task's *Play* names is the one it runs: pinned by the operator.
    ok(
        &kb.op,
        json!({ "op": "workflow.set", "uid": task, "strategy": "autonomous" }),
    );
    let one = work_prompt(&kb.op, json!({ "kind": "task", "uid": task }));
    assert_eq!(one.kind, "task");
    assert_eq!(one.strategy.as_deref(), Some("autonomous"));
    for needle in [
        task.as_str(),
        uid.as_str(),
        step.as_str(),
        span.as_str(),
        "jkb task work",
        "Workflow strategy: autonomous",
    ] {
        assert!(one.prompt.contains(needle), "{needle}: {}", one.prompt);
    }
    assert_eq!(
        plans_of(&kb.op, &uid).plans[0].steps[0].tasks[0].strategy,
        "autonomous"
    );
    let e = call(
        &kb.op,
        json!({ "op": "design.prompt", "ask": { "kind": "task", "uid": step } }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "a step is not a task: {e:?}");
}

const SESSION: &str = "0f8fad5b-d9cb-469f-a165-70867728950e";

fn recorded(r: Response) -> crate::designs::prompts::DesignPrompt {
    match r {
        Response::DesignPromptRecorded { prompt, .. } => *prompt,
        other => panic!("{other:?}"),
    }
}

/// A launch records its session before Claude starts — a designer's write, which the container's
/// coordinator credential holds and an implementer does not — and the Prompts pane lists them in
/// the wire shape `@jkb/core`'s `decodeDesignPrompts` reads (`ui/core/src/prompts.ts`).
#[test]
fn a_launch_records_its_session_and_the_design_lists_it() {
    let Staged { kb, uid, task, .. } = staged();
    let ask_again = |cwd: &str| {
        json!({ "op": "design.prompt_record", "uid": uid, "session": SESSION, "cwd": cwd,
                "launch": "task", "subject": task, "title": "x" })
    };
    let ask = json!({ "op": "design.prompt_record", "uid": uid, "session": SESSION,
                      "cwd": "/home/vscode/repos/jkb/.jkb/work/build", "launch": "task",
                      "subject": task, "title": "Play · Build the scaffold" });
    let e = call(&kb.as_role("implementer"), ask.clone()).unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
    let wire = serde_json::to_value(ok(&kb.as_role("coordinator"), ask)).unwrap();
    assert_eq!(wire["result"], "design_prompt_recorded");
    for key in [
        "uid",
        "design",
        "session",
        "cwd",
        "launch",
        "subject",
        "title",
        "created_at",
    ] {
        assert!(wire["prompt"].get(key).is_some(), "{key}: {wire}");
    }
    assert_eq!(wire["prompt"]["uid"], format!("prompt:{SESSION}"));
    assert_eq!(wire["prompt"]["launch"], "task");
    assert_eq!(wire["wrote"], true);
    let again = ok(&kb.op, ask_again("/home/vscode/repos/jkb/.jkb/work/build"));
    assert!(
        !again.announces_a_send(),
        "the same place again wrote nothing, so wakes no poller"
    );

    // The same session again, from the other side of the toggle: the same prompt, moved.
    let moved = ok(&kb.op, ask_again("/Users/me/repos/jkb"));
    assert!(moved.announces_a_send(), "a move is announced");
    let moved = recorded(moved);
    assert_eq!(moved.cwd, "/Users/me/repos/jkb");
    assert_eq!(moved.subject.as_deref(), Some(task.as_str()));

    let wire =
        serde_json::to_value(ok(&kb.op, json!({ "op": "design.prompts", "uid": uid }))).unwrap();
    assert_eq!(wire["result"], "design_prompts");
    assert_eq!(wire["uid"], json!(uid));
    assert_eq!(wire["prompts"].as_array().map(Vec::len), Some(1));
    assert_eq!(wire["prompts"][0]["session"], SESSION);
    // Anyone who reads may list them.
    assert!(matches!(
        ok(
            &kb.as_role("implementer"),
            json!({ "op": "design.prompts", "uid": uid })
        ),
        Response::DesignPrompts { .. }
    ));

    let e = call(
        &kb.op,
        json!({ "op": "design.prompt_record", "uid": uid, "session": SESSION, "cwd": "/r",
                "launch": "resume", "title": "x" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    let e = call(
        &kb.op,
        json!({ "op": "design.prompts", "uid": "design:nope" }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound, "{e:?}");

    // A *Discuss* carries the passage it was started on; its start is recorded and read back. A
    // prompt with no quote has no `quote` field, so the wire only ever adds.
    assert!(wire["prompts"][0].get("quote").is_none(), "{wire}");
    let discuss = "0f8fad5b-d9cb-469f-a165-70867728950f";
    let wire = serde_json::to_value(ok(
        &kb.op,
        json!({ "op": "design.prompt_record", "uid": uid, "session": discuss, "cwd": "/r",
                "launch": "discuss", "quote": "The scaffold\nis built first", "title": "x" }),
    ))
    .unwrap();
    assert_eq!(wire["prompt"]["quote"], "The scaffold is built first");

    // A session resolves back to its design (the Sessions tab's *Jump to context*, D53.9), in the
    // wire shape `@jkb/core`'s `decodeSessionPrompt` reads (`ui/core/src/sessions.ts`); a session no
    // launch recorded answers without a prompt, to anyone who reads.
    let wire = serde_json::to_value(ok(
        &kb.as_role("implementer"),
        json!({ "op": "design.prompt_of", "session": SESSION.to_ascii_uppercase() }),
    ))
    .unwrap();
    assert_eq!(wire["result"], "design_prompt_of");
    assert_eq!(wire["prompt"]["design"], json!(uid));
    assert_eq!(wire["prompt"]["cwd"], "/Users/me/repos/jkb");
    let wire = serde_json::to_value(ok(
        &kb.op,
        json!({ "op": "design.prompt_of", "session": "abc" }),
    ))
    .unwrap();
    assert_eq!(
        wire,
        json!({ "result": "design_prompt_of", "session": "abc" })
    );
}

/// *New prompt* starts a session with the operator's words, fenced, after how to read the design.
#[test]
fn a_new_prompt_carries_the_operators_words_and_how_to_read_the_design() {
    let kb = Kb::new();
    let uid = create(&kb.op, "x");
    let new = |text: &str| match ok(
        &kb.op,
        json!({ "op": "design.prompt", "ask": { "kind": "new", "uid": uid, "text": text } }),
    ) {
        Response::DesignNewPrompt { prompt } => *prompt,
        other => panic!("{other:?}"),
    };
    let p = new("  Tighten the ```intro``` please.\n");
    assert_eq!(p.kind, "new");
    assert_eq!(p.uid, uid);
    assert_eq!(p.title, "Factory");
    for needle in [
        format!("jkb design cat {uid}"),
        format!("jkb design plan ls {uid}"),
        "\n````\nTighten the ```intro``` please.\n````\n".to_owned(),
        // The one spelling of an edit every prompt teaches (`edit_usage`), the same as Discuss's.
        format!("jkb design edit {uid} --base <token> --find=<quote> --replace=<text>"),
        "Quote enough of the surrounding text that the quote occurs once".to_owned(),
    ] {
        assert!(p.prompt.contains(&needle), "{needle}: {}", p.prompt);
    }
    assert!(!p.prompt.contains("--find <quote>"), "{}", p.prompt);
    let blank = new("");
    assert!(
        blank.prompt.contains("has not said what they want yet"),
        "{}",
        blank.prompt
    );
    let wire = serde_json::to_value(ok(
        &kb.op,
        json!({ "op": "design.prompt", "ask": { "kind": "new", "uid": uid } }),
    ))
    .unwrap();
    assert_eq!(wire["result"], "design_new_prompt");

    let long = "x".repeat(crate::designs::prompts::MAX_NEW_PROMPT_BYTES + 1);
    let e = call(
        &kb.op,
        json!({ "op": "design.prompt", "ask": { "kind": "new", "uid": uid, "text": long } }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    let e = call(
        &kb.op,
        json!({ "op": "design.prompt", "ask": { "kind": "new", "uid": "design:nope" } }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::NotFound, "{e:?}");
}

/// The plan's *Play* says the pick covers its open tasks only when each is pinned to it — compared
/// by the identity a pinned task reports (`name@version` for a definition) — and names the others.
#[test]
fn a_plan_play_names_the_open_tasks_not_on_the_chosen_strategy() {
    let Staged { kb, plan, task, .. } = staged();
    let claims = |p: &str| p.contains("its open tasks run under it");
    let off = work_prompt(
        &kb.op,
        json!({ "kind": "play", "plan": plan, "strategy": "coordinated" }),
    );
    assert!(!claims(&off.prompt), "{}", off.prompt);
    assert!(
        off.prompt.contains(&format!(
            "not pinned to it and run their own until the operator pins them: {task} \
             (default:design-reviewed)"
        )),
        "{}",
        off.prompt
    );
    ok(
        &kb.op,
        json!({ "op": "workflow.set", "uid": task, "strategy": "coordinated" }),
    );
    let on = work_prompt(
        &kb.op,
        json!({ "kind": "play", "plan": plan, "strategy": "coordinated" }),
    );
    assert!(claims(&on.prompt), "{}", on.prompt);

    // A definition: the pick resolves to its newest version, and a task pinned to an older one is
    // not on it.
    let define = || {
        ok(
            &kb.op,
            json!({ "op": "workflow.define", "name": "mine", "describe": "Mine.",
                    "spec": { "graph": "direct", "toggles": { "lands": ["operator", "coordinator"] } } }),
        )
    };
    define();
    ok(
        &kb.op,
        json!({ "op": "workflow.set", "uid": task, "strategy": "mine" }),
    );
    let pinned = work_prompt(
        &kb.op,
        json!({ "kind": "play", "plan": plan, "strategy": "mine" }),
    );
    assert_eq!(pinned.strategy.as_deref(), Some("mine@1"));
    assert!(claims(&pinned.prompt), "{}", pinned.prompt);
    define();
    let newer = work_prompt(
        &kb.op,
        json!({ "kind": "play", "plan": plan, "strategy": "mine" }),
    );
    assert_eq!(newer.strategy.as_deref(), Some("mine@2"));
    assert!(!claims(&newer.prompt), "{}", newer.prompt);
    assert!(
        newer.prompt.contains(&format!("{task} (mine@1)")),
        "{}",
        newer.prompt
    );
}

/// D53.5 through D52.9: a `reviewer`-typed subagent, attested by a harness ticket, approves a span
/// naming `claude` — the path roles.rs documents for a reviewer. Unbound, so held to one task for
/// shared writes: an approval is not one (the engine holds it to the reviewer the span names), and
/// editing the design still is.
#[test]
fn an_attested_reviewer_subagent_approves_a_span_naming_claude() {
    let kb = Kb::new();
    let uid = create(&kb.op, "one. two.");
    let version = cat(&kb.op, &uid).version;
    let span_of = |find: &str, reviewer: &str| {
        written(ok(
            &kb.op,
            json!({ "op": "design.span", "uid": uid, "base": version, "find": find,
                    "reviewer": reviewer }),
        ))
        .span
        .unwrap()
    };
    let operators = span_of("one.", "operator");
    let claudes = span_of("two.", "claude");
    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    ok(
        &kb.op,
        json!({ "op": "role.map", "agent_type": "reviewer", "role": "reviewer" }),
    );
    let as_token = |token: String| {
        LocalBackend::new(kb.db.clone())
            .with_tickets(Arc::clone(&kb.tickets))
            .with_caller(Caller::Token(token))
    };
    let ticket = match ok(
        &as_token(container),
        json!({ "op": "attest.mint", "session": "s", "agent_id": "r1",
                "agent_type": "reviewer", "tool_use_id": "t" }),
    ) {
        Response::Ticket { token } => token,
        other => panic!("{other:?}"),
    };
    let reviewer = as_token(ticket);
    let base = cat(&kb.op, &uid).version;
    match ok(
        &reviewer,
        json!({ "op": "design.approve", "span": claudes, "base": base }),
    ) {
        Response::DesignSpan { span, .. } => assert_eq!(span.state, "APPROVED"),
        other => panic!("{other:?}"),
    }
    let e = call(
        &reviewer,
        json!({ "op": "design.approve", "span": operators, "base": base }),
    )
    .unwrap_err();
    assert!(e.message.contains("only the operator"), "{e:?}");
    let e = call(
        &reviewer,
        json!({ "op": "design.edit", "uid": uid, "base": base,
                "edit": { "how": "replace", "find": "one.", "with": "1." } }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
}

fn thread_of(r: Response) -> crate::designs::Thread {
    match r {
        Response::DesignThread { thread } => *thread,
        other => panic!("{other:?}"),
    }
}

/// The operator starts and resolves threads and approves selections; a designer (Claude) replies.
#[test]
fn the_operator_starts_threads_and_approves_selections_and_a_designer_replies() {
    let kb = Kb::new();
    let uid = create(&kb.op, "Alpha words. Beta words.");
    let designer = kb.as_role("designer");
    let base = cat(&kb.op, &uid).version;
    let start = json!({ "op": "design.thread_start", "uid": uid, "base": base,
                        "start": 0, "end": 12, "text": "Why alpha?" });
    let refused = call(&designer, start.clone()).unwrap_err();
    assert_eq!(refused.code, ErrorCode::Forbidden, "{refused:?}");
    let t = thread_of(ok(&kb.op, start));
    assert_eq!(
        (t.quote.as_str(), t.comments[0].by.as_str()),
        ("Alpha words.", "operator")
    );
    let replied = thread_of(ok(
        &designer,
        json!({ "op": "design.thread_reply", "thread": t.uid, "text": "Because." }),
    ));
    assert!(
        replied.comments[1].by.starts_with("grant:"),
        "{:?}",
        replied.comments[1]
    );
    let resolve = json!({ "op": "design.thread_resolve", "thread": t.uid });
    assert_eq!(
        call(&designer, resolve.clone()).unwrap_err().code,
        ErrorCode::Forbidden
    );
    assert_eq!(thread_of(ok(&kb.op, resolve)).status, "resolved");
    match ok(&kb.op, json!({ "op": "design.threads", "uid": uid })) {
        Response::DesignThreadList { threads, .. } => assert_eq!(threads.len(), 1),
        other => panic!("{other:?}"),
    }
    let approve = json!({ "op": "design.approve_selection", "uid": uid,
                          "base": cat(&kb.op, &uid).version, "find": "Beta words." });
    assert_eq!(
        call(&designer, approve.clone()).unwrap_err().code,
        ErrorCode::Forbidden
    );
    match ok(&kb.op, approve) {
        Response::DesignSpan { span, .. } => assert_eq!(span.text, "Beta words."),
        other => panic!("{other:?}"),
    }
    let both = json!({ "op": "design.approve_selection", "uid": uid, "base": base,
                       "find": "x", "start": 0, "end": 1 });
    assert_eq!(call(&kb.op, both).unwrap_err().code, ErrorCode::Invalid);
}

#[test]
fn the_listing_carries_review_counts_only_when_asked() {
    let kb = Kb::new();
    let uid = create(&kb.op, "Some words.");
    let listed = |review: bool| match ok(&kb.op, json!({ "op": "design.list", "review": review })) {
        Response::Designs { designs } => designs.into_iter().find(|d| d.uid == uid).unwrap(),
        other => panic!("{other:?}"),
    };
    assert_eq!(listed(false).review, None);
    let r = listed(true).review.unwrap();
    assert_eq!((r.proposed, r.approved), (10, 0));
}

/// A client newer than the daemon still lists: `review` is never sent unless asked, so a daemon
/// that predates it (and refuses unknown fields) reads the same request it always did.
#[test]
fn a_listing_that_asks_no_counts_sends_no_review_field() {
    let plain = serde_json::to_value(crate::Request::DesignList {
        repo: None,
        review: false,
        retired: false,
    })
    .unwrap();
    assert!(plain.get("review").is_none(), "{plain}");
    assert!(plain.get("retired").is_none(), "{plain}");
    let asked = serde_json::to_value(crate::Request::DesignList {
        repo: None,
        review: true,
        retired: true,
    })
    .unwrap();
    assert_eq!(asked["review"], json!(true));
    assert_eq!(asked["retired"], json!(true));
}

fn listed(b: &LocalBackend) -> Vec<crate::designs::Design> {
    match ok(b, json!({ "op": "design.list" })) {
        Response::Designs { designs } => designs,
        other => panic!("{other:?}"),
    }
}

/// `design.create` with `under` nests the new design in the same write, and answers it naming its
/// parent, as the listing then does.
#[test]
fn a_design_created_under_a_parent_is_nested_by_the_same_write() {
    let kb = Kb::new();
    let parent = create(&kb.op, "The parent.");
    let child = match ok(
        &kb.op,
        json!({ "op": "design.create", "repo": "jkb", "title": "Child", "body": "Its words.",
                "under": parent }),
    ) {
        Response::DesignCreated { design } => design,
        other => panic!("{other:?}"),
    };
    assert_eq!(child.parent.as_deref(), Some(parent.as_str()));
    assert_eq!(child.title, "Child");
    assert_eq!(child.namespace.as_deref(), Some("designs/jkb"));
    assert!(
        child.seq > 0,
        "its first text is stored, so it is announced"
    );
    let row = listed(&kb.op)
        .into_iter()
        .find(|d| d.uid == child.uid)
        .unwrap();
    assert_eq!(row.parent.as_deref(), Some(parent.as_str()));
    assert_eq!(cat(&kb.op, &child.uid).text, "Its words.");
}

/// A design cannot be removed once made, so a refused parent must leave nothing behind: the
/// creation and the nesting are one transaction.
#[test]
fn a_refused_parent_creates_no_design() {
    let kb = Kb::new();
    let elsewhere = match ok(
        &kb.op,
        json!({ "op": "design.create", "repo": "other", "title": "Elsewhere" }),
    ) {
        Response::DesignCreated { design } => design.uid,
        other => panic!("{other:?}"),
    };
    let before = listed(&kb.op).len();
    for under in ["design:no-such-design", elsewhere.as_str()] {
        let e = call(
            &kb.op,
            json!({ "op": "design.create", "repo": "jkb", "title": "Orphan", "body": "x",
                    "under": under }),
        )
        .unwrap_err();
        assert_ne!(e.code, ErrorCode::Internal, "{under}: {e:?}");
        let after = listed(&kb.op);
        assert_eq!(after.len(), before, "{under}: a design was left behind");
        assert!(after.iter().all(|d| d.title != "Orphan"), "{under}");
    }
}

/// A client still creates a top-level design against a daemon that predates `under` (and refuses
/// unknown fields): the field is never sent when absent.
#[test]
fn a_create_with_no_parent_sends_no_under_field() {
    let plain = serde_json::to_value(crate::Request::DesignCreate {
        task: None,
        repo: "jkb".into(),
        title: "t".into(),
        body: String::new(),
        under: None,
    })
    .unwrap();
    assert!(plain.get("under").is_none(), "{plain}");
}

/// `design.retire` and `design.restore` are the operator's alone (`Admin`, like `item.rm`): hiding a
/// design from every role is not a designer's call. `design.list` leaves a retired design out unless
/// asked for the retired ones, and each listed design says whether it is retired.
#[test]
fn retiring_and_restoring_a_design_is_the_operators_and_the_listing_follows() {
    let kb = Kb::new();
    let designer = kb.as_role("designer");
    let uid = create(&designer, "Words.");
    for op in ["design.retire", "design.restore"] {
        let e = call(&designer, json!({ "op": op, "uid": uid })).unwrap_err();
        assert_eq!(e.code, ErrorCode::Forbidden, "{op}: {e:?}");
    }
    let uids = |r: Response| match r {
        Response::Designs { designs } => designs
            .into_iter()
            .map(|d| (d.uid, d.retired))
            .collect::<Vec<_>>(),
        other => panic!("{other:?}"),
    };
    assert_eq!(
        uids(ok(&kb.op, json!({ "op": "design.retire", "uid": uid }))),
        vec![(uid.clone(), true)]
    );
    assert!(listed(&kb.op).iter().all(|d| d.uid != uid));
    assert!(listed(&designer).iter().all(|d| d.uid != uid));
    assert_eq!(
        uids(ok(&kb.op, json!({ "op": "design.list", "retired": true }))),
        vec![(uid.clone(), true)]
    );
    // Still read: nothing but the listing moved.
    ok(&designer, json!({ "op": "design.cat", "uid": uid }));
    assert_eq!(
        uids(ok(&kb.op, json!({ "op": "design.restore", "uid": uid }))),
        vec![(uid.clone(), false)]
    );
    assert!(listed(&kb.op).iter().any(|d| d.uid == uid && !d.retired));
    // A design is still never removed, by the operator either: the refusal says to retire it.
    let e = call(
        &kb.op,
        json!({ "op": "item.rm", "uid": uid, "force": true }),
    )
    .unwrap_err();
    assert!(e.message.contains("jkb design retire"), "{e:?}");
}

/// Over the wire too: `inv.write { resolve }` (a `TaskWrite` op) cannot retire or restore a design,
/// and `design.export` refuses a retired one.
#[test]
fn inv_resolve_cannot_retire_a_design_and_export_refuses_a_retired_one() {
    let kb = Kb::new();
    let uid = create(&kb.op, "Words.");
    for to in ["abandoned", "unresolved"] {
        let e = call(
            &kb.op,
            json!({ "op": "inv.write", "write": "resolve", "uid": uid, "resolution": to }),
        )
        .unwrap_err();
        assert!(e.message.contains("jkb design retire"), "{to}: {e:?}");
    }
    assert!(listed(&kb.op).iter().any(|d| d.uid == uid));
    ok(&kb.op, json!({ "op": "design.retire", "uid": uid }));
    let e = call(
        &kb.op,
        json!({ "op": "inv.write", "write": "resolve", "uid": uid, "resolution": "unresolved" }),
    )
    .unwrap_err();
    assert!(e.message.contains("jkb design restore"), "{e:?}");
    let e = call(&kb.op, json!({ "op": "design.export", "uid": uid })).unwrap_err();
    assert!(e.message.contains("retired"), "{e:?}");
}

/// `design.prompts` by repo: every live design's prompts in the repo in one read, each naming its
/// design, newest first across designs; another repo's and a retired design's are left out. The
/// Sessions tab joins the registry with it (`ui/core/src/prompts.ts`).
#[test]
fn a_repos_prompts_are_every_live_designs_in_one_read() {
    let kb = Kb::new();
    let first = create(&kb.op, "First.");
    let second = create(&kb.op, "Second.");
    let retired = create(&kb.op, "Retired.");
    let elsewhere = match ok(
        &kb.op,
        json!({ "op": "design.create", "repo": "other", "title": "Elsewhere" }),
    ) {
        Response::DesignCreated { design } => design.uid,
        other => panic!("{other:?}"),
    };
    let record = |design: &str, session: &str| {
        ok(
            &kb.op,
            json!({ "op": "design.prompt_record", "uid": design, "session": session,
                    "cwd": "/home/vscode/repos/jkb", "launch": "new", "title": session }),
        );
    };
    let sessions = [
        "00000000-0000-4000-8000-000000000001",
        "00000000-0000-4000-8000-000000000002",
        "00000000-0000-4000-8000-000000000003",
        "00000000-0000-4000-8000-000000000004",
        "00000000-0000-4000-8000-000000000005",
    ];
    record(&first, sessions[0]);
    record(&second, sessions[1]);
    record(&first, sessions[2]);
    record(&retired, sessions[3]);
    record(&elsewhere, sessions[4]);
    ok(&kb.op, json!({ "op": "design.retire", "uid": retired }));

    let wire = serde_json::to_value(ok(
        &kb.as_role("implementer"),
        json!({ "op": "design.prompts", "repo": "jkb" }),
    ))
    .unwrap();
    assert_eq!(wire["result"], "design_prompts");
    assert_eq!(wire["repo"], "jkb");
    assert!(wire.get("uid").is_none(), "{wire}");
    let listed: Vec<(String, String)> = wire["prompts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| {
            (
                p["design"].as_str().unwrap().to_owned(),
                p["session"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    let mut got = listed.clone();
    got.sort();
    let mut want = vec![
        (first.clone(), sessions[0].to_owned()),
        (second.clone(), sessions[1].to_owned()),
        (first.clone(), sessions[2].to_owned()),
    ];
    want.sort();
    assert_eq!(got, want, "only the repo's live designs' prompts");
    let created: Vec<&str> = wire["prompts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["created_at"].as_str().unwrap())
        .collect();
    assert!(
        created.windows(2).all(|w| w[0] >= w[1]),
        "newest first: {created:?}"
    );

    // By design, the answer still names the design and not a repo.
    let wire =
        serde_json::to_value(ok(&kb.op, json!({ "op": "design.prompts", "uid": first }))).unwrap();
    assert_eq!(wire["uid"], json!(first));
    assert!(wire.get("repo").is_none(), "{wire}");
    assert_eq!(wire["prompts"].as_array().map(Vec::len), Some(2));

    // A repo with no designs lists nothing; both or neither is refused.
    let wire = serde_json::to_value(ok(
        &kb.op,
        json!({ "op": "design.prompts", "repo": "none" }),
    ))
    .unwrap();
    assert_eq!(wire["prompts"], json!([]));
    for ask in [
        json!({ "op": "design.prompts" }),
        json!({ "op": "design.prompts", "uid": first, "repo": "jkb" }),
    ] {
        let e = call(&kb.op, ask.clone()).unwrap_err();
        assert_eq!(e.code, ErrorCode::Invalid, "{ask}: {e:?}");
    }
}

/// The default strategy refuses a change approved by its own author: a designer that wrote a
/// passage does not approve it, even when the span names Claude; another designer does.
#[test]
fn a_designer_does_not_approve_words_it_wrote() {
    let kb = Kb::new();
    let designer = kb.as_role("designer");
    let uid = create(&designer, "mine.");
    let version = cat(&designer, &uid).version;
    let span = written(ok(
        &designer,
        json!({ "op": "design.span", "uid": uid, "base": version, "find": "mine.",
                "reviewer": "claude" }),
    ))
    .span
    .unwrap();
    let e = call(
        &designer,
        json!({ "op": "design.approve", "span": span, "base": cat(&kb.op, &uid).version }),
    )
    .unwrap_err();
    assert!(e.message.contains("own author"), "{e:?}");
    let other = kb.as_role("designer");
    ok(
        &other,
        json!({ "op": "design.approve", "span": span, "base": cat(&kb.op, &uid).version }),
    );
}
