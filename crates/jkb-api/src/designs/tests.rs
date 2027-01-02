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

/// Cutting a sprint in two is a designer's write, as adding one is: an implementer is refused, a
/// designer is not, and the split copies the span the old sprint stages.
#[test]
fn a_split_is_refused_to_an_implementer_and_a_designers_split_stages_both_sprints() {
    let Staged {
        kb,
        uid,
        step,
        span,
        task,
        ..
    } = staged();
    let ask = json!({ "op": "design.plan_split_step", "step": step, "text": "scaffold, the rest",
                      "uids": [task] });
    let e = call(&kb.as_role("implementer"), ask.clone()).unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden, "{e:?}");
    let plan = plan_of(ok(&kb.as_role("designer"), ask));
    assert_eq!(plan.steps[1].text, "scaffold, the rest");
    assert_eq!(plan.steps[1].tasks.len(), 1);
    assert!(plan.steps[0].tasks.is_empty());
    let staged_in: Vec<&str> = plan.steps[..2]
        .iter()
        .filter(|s| s.spans.iter().any(|v| v.uid == span))
        .map(|s| s.uid.as_str())
        .collect();
    assert_eq!(staged_in.len(), 2, "both sprints stage the span: {plan:?}");
    let _ = uid;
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
        "--under <sprint uid>",
        "at most 10 open in one sprint",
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
        format!("jkb design milestone ls {uid}"),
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
    assert_eq!(listed(true).open_tasks, Some(0), "no plans, no tasks");
}

fn add_task(kb: &Kb, text: &str, under: Option<&str>) -> String {
    let mut ask = json!({ "op": "task.add", "text": text, "managed": true });
    if let Some(step) = under {
        ask["under"] = json!(step);
    }
    match ok(&kb.op, ask) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    }
}

/// Written raw: a test sets a status without the workflow's gates.
fn set_status_raw(kb: &Kb, uid: &str, status: &'static str) {
    let uid = uid.to_owned();
    kb.db
        .write_txn("t", move |c, _| {
            let id = jkb_core::item::id_for_uid(c, &uid)?.unwrap();
            c.execute(
                "UPDATE items SET status = ?1 WHERE id = ?2",
                rusqlite::params![status, id.get()],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
}

/// The open-task count rides the review listing only: the step's open task and the one-off count,
/// the done task does not. It matches the open tasks of the design's own `design.plans` answer,
/// which the Tasks tab counts.
#[test]
fn the_listing_carries_the_open_task_count_only_when_asked() {
    let Staged {
        kb,
        uid,
        step,
        task,
        ..
    } = staged();
    let done = add_task(&kb, "Already built", Some(&step));
    set_status_raw(&kb, &done, "done");
    // A one-off, directly under the design: written raw, as only an older build filed one.
    let one_off = add_task(&kb, "A one-off", None);
    let (u, o) = (uid.clone(), one_off.clone());
    kb.db
        .write_txn("t", move |c, m| {
            let d = jkb_core::design::design_id(c, &u)?;
            let t = jkb_core::item::id_for_uid(c, &o)?.unwrap();
            jkb_core::containment::contain(c, m, t, d, 0)?;
            Ok(())
        })
        .unwrap();

    let listed = |review: bool| match ok(&kb.op, json!({ "op": "design.list", "review": review })) {
        Response::Designs { designs } => designs.into_iter().find(|d| d.uid == uid).unwrap(),
        other => panic!("{other:?}"),
    };
    assert_eq!(listed(true).open_tasks, Some(2), "{task} and {one_off}");
    assert_eq!(listed(false).open_tasks, None);
    let wire = serde_json::to_value(listed(false)).unwrap();
    assert!(wire.get("open_tasks").is_none(), "{wire}");

    // Parity with the Tasks tab: the open tasks of `design.plans`.
    let list = plans_of(&kb.op, &uid);
    let open = list
        .plans
        .iter()
        .flat_map(|p| p.steps.iter().flat_map(|s| s.tasks.iter()))
        .chain(list.tasks.iter())
        .filter(|t| !jkb_types::TaskStatus::is_terminal_str(t.status.as_deref()))
        .count();
    assert_eq!(listed(true).open_tasks, Some(u64::try_from(open).unwrap()));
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

// ---- Execute refuses in-flight work ---------------------------------------------------------------

const HOLDER: &str = "11111111-aaaa-4bbb-8ccc-000000000001";

/// `task` claimed by the session `HOLDER`, live or ended.
fn held(kb: &Kb, task: &str, ended: bool) {
    let task = task.to_owned();
    kb.db
        .write_txn("t", move |c, _| {
            c.execute(
                "INSERT INTO claude_sessions (session, pid, instance, cwd, started_at, start_source,
                                              seen_at, process_started_at, ended_at, end_reason)
                 VALUES (?1, '7', 'h', '/w', 1000, 'startup', 1000, 1000, ?2,
                         CASE WHEN ?2 IS NULL THEN NULL ELSE 'other' END)",
                rusqlite::params![HOLDER, ended.then_some(2000_i64)],
            )
            .unwrap();
            let id = jkb_core::item::id_for_uid(c, &task)?.unwrap();
            c.execute(
                "UPDATE items SET claimant_id = ?1, claimed_at = '2026-12-01T00:00:00.000Z'
                  WHERE id = ?2",
                rusqlite::params![format!("claude-session:{HOLDER}"), id.get()],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
}

fn play(kb: &LocalBackend, ask: &Value) -> Result<Response, ApiError> {
    call(kb, json!({ "op": "design.prompt", "ask": ask }))
}

/// A plan whose task a live session holds is refused, naming the holder; nothing is started.
#[test]
fn execute_on_a_plan_a_live_session_holds_is_refused_naming_it() {
    let Staged { kb, plan, task, .. } = staged();
    held(&kb, &task, false);
    let e = play(&kb.op, &json!({ "kind": "play", "plan": plan })).unwrap_err();
    assert_eq!(e.code, ErrorCode::InFlight, "{e:?}");
    let detail = e.in_flight.as_deref().unwrap();
    assert_eq!(detail.claimed.len(), 1);
    assert_eq!(detail.claimed[0].0, task);
    assert!(e.message.contains(&task), "{}", e.message);
    // A live holder cannot be taken over.
    let e = play(
        &kb.op,
        &json!({ "kind": "play", "plan": plan, "take_over": [task] }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    // The task's own Execute is refused the same way.
    let e = play(&kb.op, &json!({ "kind": "task", "uid": task })).unwrap_err();
    assert_eq!(e.code, ErrorCode::InFlight, "{e:?}");
}

/// A task an ended session holds is refused, offering take-over; taking it over reclaims it and
/// builds the prompt, and only the operator may.
#[test]
fn an_ended_holder_s_task_can_be_taken_over_by_the_operator() {
    let Staged { kb, plan, task, .. } = staged();
    held(&kb, &task, true);
    let e = play(&kb.op, &json!({ "kind": "play", "plan": plan })).unwrap_err();
    assert_eq!(e.code, ErrorCode::InFlight, "{e:?}");
    assert!(e.message.contains("can be taken over"), "{}", e.message);

    let ask = json!({ "kind": "play", "plan": plan, "take_over": [task] });
    let e = play(&kb.as_role("designer"), &ask).unwrap_err();
    assert_eq!(
        e.code,
        ErrorCode::Forbidden,
        "a take-over is a reclaim: {e:?}"
    );

    let prompt = work_prompt(&kb.op, ask);
    assert!(prompt.prompt.contains(&task), "{}", prompt.prompt);
    let task_id = task.clone();
    let claimant: Option<String> = kb
        .db
        .read(move |c| {
            let id = jkb_core::item::id_for_uid(c, &task_id)?.unwrap();
            Ok(c.query_row(
                "SELECT claimant_id FROM items WHERE id = ?1",
                [id.get()],
                |r| r.get(0),
            )
            .unwrap())
        })
        .unwrap();
    assert_eq!(claimant, None, "reclaimed in the prompt's transaction");
    // Free now: an ordinary Execute starts it.
    work_prompt(&kb.op, json!({ "kind": "play", "plan": plan }));
}

/// With part of a plan in flight, `only_waiting` names only the waiting tasks; a step's Execute
/// builds that step alone; and the plain ask stays a read anyone may make.
#[test]
fn only_waiting_names_the_waiting_tasks_and_a_step_builds_alone() {
    let Staged {
        kb,
        plan,
        step,
        task,
        ..
    } = staged();
    let other = match ok(
        &kb.op,
        json!({ "op": "task.add", "text": "Write the readme", "under": step, "managed": true }),
    ) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    let step_prompt = work_prompt(
        &kb.as_role("implementer"),
        json!({ "kind": "step", "step": step }),
    );
    assert!(
        step_prompt.prompt.contains("Work only its sprint"),
        "{}",
        step_prompt.prompt
    );
    assert!(
        !step_prompt.prompt.contains("deploy"),
        "{}",
        step_prompt.prompt
    );

    held(&kb, &task, false);
    let waiting = work_prompt(
        &kb.op,
        json!({ "kind": "play", "plan": plan, "only_waiting": true }),
    );
    assert!(waiting.prompt.contains(&other), "{}", waiting.prompt);
    assert!(!waiting.prompt.contains(&task), "{}", waiting.prompt);
    assert!(
        waiting.prompt.contains("already in flight"),
        "{}",
        waiting.prompt
    );
    let e = play(&kb.op, &json!({ "kind": "step", "step": step })).unwrap_err();
    assert_eq!(e.code, ErrorCode::InFlight, "{e:?}");
}

// ---- Execute refuses work a launched session is running ------------------------------------------

const LAUNCHED: &str = "11111111-aaaa-4bbb-8ccc-000000000003";

/// `session`'s launch on `subject` of `design`, recorded as the app records it
/// (`jkb_core::design::prompts::record`), with its registry row the way `held` inserts one: live,
/// ended, or none (`None`: its Claude has not started yet).
fn launched(kb: &Kb, design: &str, session: &str, launch: &str, subject: &str, live: Option<bool>) {
    let (design, session, subject) = (design.to_owned(), session.to_owned(), subject.to_owned());
    let launch = jkb_core::design::Launch::parse(launch).unwrap();
    kb.db
        .write_txn("t", move |c, m| {
            jkb_core::design::prompts::record(
                c,
                m,
                &jkb_core::design::prompts::RecordPrompt {
                    design,
                    session: session.clone(),
                    cwd: "/w".to_owned(),
                    launch,
                    subject: Some(subject),
                    quote: None,
                    title: "Play · First cut".to_owned(),
                },
            )?;
            if let Some(live) = live {
                c.execute(
                    "INSERT INTO claude_sessions (session, pid, instance, cwd, started_at,
                                                  start_source, seen_at, process_started_at,
                                                  ended_at, end_reason)
                     VALUES (?1, '9', 'h', '/w', 1000, 'startup', 1000, 1000, ?2,
                             CASE WHEN ?2 IS NULL THEN NULL ELSE 'other' END)",
                    rusqlite::params![session, (!live).then_some(2000_i64)],
                )
                .unwrap();
            }
            Ok(())
        })
        .unwrap();
}

fn claimant_of(kb: &Kb, task: &str) -> Option<String> {
    let task = task.to_owned();
    kb.db
        .read(move |c| {
            let id = jkb_core::item::id_for_uid(c, &task)?.unwrap();
            Ok(c.query_row(
                "SELECT claimant_id FROM items WHERE id = ?1",
                [id.get()],
                |r| r.get(0),
            )
            .unwrap())
        })
        .unwrap()
}

/// A live session launched on the plan is on it with no claim held and every task waiting: Execute
/// is refused, naming the session and the plan, and nothing is recorded.
#[test]
fn execute_on_a_plan_a_live_session_was_launched_on_is_refused_with_no_claim_held() {
    let Staged {
        kb,
        uid,
        plan,
        task,
        ..
    } = staged();
    launched(&kb, &uid, LAUNCHED, "play", &plan, Some(true));
    let before = kb
        .db
        .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM changelog", [], |r| r.get::<_, i64>(0))?))
        .unwrap();
    let e = play(&kb.op, &json!({ "kind": "play", "plan": plan })).unwrap_err();
    assert_eq!(e.code, ErrorCode::InFlight, "{e:?}");
    let detail = e.in_flight.as_deref().unwrap();
    assert!(
        detail.active.is_empty() && detail.claimed.is_empty(),
        "{detail:?}"
    );
    assert_eq!(detail.waiting, vec![task.clone()]);
    assert_eq!(detail.sessions.len(), 1, "{detail:?}");
    assert_eq!(detail.sessions[0].0, plan);
    assert_eq!(detail.sessions[0].1.session, LAUNCHED);
    assert!(
        e.message.contains(&format!(
            "session 'Play · First cut' is running plan {plan}"
        )),
        "{}",
        e.message
    );
    let after = kb
        .db
        .read(|c| Ok(c.query_row("SELECT COUNT(*) FROM changelog", [], |r| r.get::<_, i64>(0))?))
        .unwrap();
    assert_eq!(before, after, "nothing recorded");
    assert_eq!(claimant_of(&kb, &task), None);
    // On the wire the detail names the session, as `@jkb/core`'s `decodeInFlight` reads it.
    let wire = serde_json::to_value(detail).unwrap();
    assert_eq!(wire["sessions"][0][0], json!(plan));
    assert_eq!(wire["sessions"][0][1]["session"], LAUNCHED);
}

/// A launched session that has ended is on nothing, nor one whose Claude has not started (no
/// registry row: the documented gap, so a launch that never started cannot hold its plan forever).
/// The plain ask stays a read anyone may make.
#[test]
fn a_launched_session_that_ended_or_never_started_does_not_refuse_execute() {
    let Staged { kb, uid, plan, .. } = staged();
    launched(&kb, &uid, LAUNCHED, "play", &plan, Some(false));
    work_prompt(&kb.op, json!({ "kind": "play", "plan": plan }));
    work_prompt(
        &kb.as_role("implementer"),
        json!({ "kind": "play", "plan": plan }),
    );

    let Staged { kb, uid, plan, .. } = staged();
    launched(&kb, &uid, LAUNCHED, "play", &plan, None);
    work_prompt(&kb.op, json!({ "kind": "play", "plan": plan }));
}

/// With a session launched on the plan, `only_waiting` starts the waiting tasks alongside it, and
/// the prompt names every waiting task and the running session.
#[test]
fn only_waiting_starts_alongside_a_launched_session_and_names_it() {
    let Staged {
        kb,
        uid,
        plan,
        step,
        task,
        ..
    } = staged();
    let other = match ok(
        &kb.op,
        json!({ "op": "task.add", "text": "Write the readme", "under": step, "managed": true }),
    ) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    launched(&kb, &uid, LAUNCHED, "play", &plan, Some(true));
    let waiting = work_prompt(
        &kb.op,
        json!({ "kind": "play", "plan": plan, "only_waiting": true }),
    );
    assert!(waiting.prompt.contains(&task), "{}", waiting.prompt);
    assert!(waiting.prompt.contains(&other), "{}", waiting.prompt);
    assert!(
        waiting.prompt.contains("already in flight"),
        "{}",
        waiting.prompt
    );
    assert!(
        waiting.prompt.contains(&format!(
            "Session 'Play · First cut' ({LAUNCHED}) is already running this plan"
        )),
        "{}",
        waiting.prompt
    );
    // The plain ask names no session: it was refused instead.
    let e = play(&kb.op, &json!({ "kind": "play", "plan": plan })).unwrap_err();
    assert_eq!(e.code, ErrorCode::InFlight, "{e:?}");
}

/// A task's Execute is refused while a session runs its plan (the answer is to send it to that
/// session), and while one launched on the task itself runs.
#[test]
fn a_task_execute_is_refused_while_a_session_runs_its_plan() {
    let Staged {
        kb,
        uid,
        plan,
        task,
        ..
    } = staged();
    work_prompt(&kb.op, json!({ "kind": "task", "uid": task }));
    launched(&kb, &uid, LAUNCHED, "play", &plan, Some(true));
    let e = play(&kb.op, &json!({ "kind": "task", "uid": task })).unwrap_err();
    assert_eq!(e.code, ErrorCode::InFlight, "{e:?}");
    assert_eq!(e.in_flight.as_deref().unwrap().sessions[0].0, plan);

    let Staged { kb, uid, task, .. } = staged();
    launched(&kb, &uid, LAUNCHED, "task", &task, Some(true));
    let e = play(&kb.op, &json!({ "kind": "task", "uid": task })).unwrap_err();
    assert_eq!(e.code, ErrorCode::InFlight, "{e:?}");
    let detail = e.in_flight.as_deref().unwrap();
    assert_eq!(detail.sessions[0].0, task);
    assert!(
        e.message.contains(&format!("is running task {task}")),
        "{}",
        e.message
    );
}

/// A step's Execute on a plan with a live *Play* launch is refused: a step's launch names its plan,
/// so a running plan holds every step.
#[test]
fn a_step_execute_is_refused_while_a_session_runs_its_plan() {
    let Staged {
        kb,
        uid,
        plan,
        step,
        ..
    } = staged();
    launched(&kb, &uid, LAUNCHED, "play", &plan, Some(true));
    let e = play(&kb.op, &json!({ "kind": "step", "step": step })).unwrap_err();
    assert_eq!(e.code, ErrorCode::InFlight, "{e:?}");
    assert_eq!(e.in_flight.as_deref().unwrap().sessions[0].0, plan);
}

// ---- Send to a running session ------------------------------------------------------------------

const OTHER: &str = "11111111-aaaa-4bbb-8ccc-000000000002";

/// `session` running, with an inbox in boot `h#b`.
fn running(kb: &Kb, session: &'static str) {
    kb.db
        .write_txn("t", move |c, _| {
            c.execute(
                "INSERT INTO claude_sessions (session, pid, instance, cwd, started_at, start_source,
                                              seen_at, process_started_at, inbox_socket, inbox_token)
                 VALUES (?1, '8', 'h#b/ns', '/w', 1000, 'startup', 1000, 1000, '/s', 'tok')",
                [session],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
}

/// `session` holds a task of its own whose recorded repository is `repo`: where the store reads the
/// repository a session works in.
fn working_in(kb: &Kb, session: &'static str, repo: &'static str) {
    let uid = match ok(
        &kb.op,
        json!({ "op": "task.add", "text": format!("Other work in {repo}"), "managed": true }),
    ) {
        Response::Added { added } => added.uid,
        other => panic!("{other:?}"),
    };
    kb.db
        .write_txn("t", move |c, m| {
            let id = jkb_core::item::id_for_uid(c, &uid)?.unwrap();
            jkb_core::location::set_facet(c, m, id, jkb_core::location::FACET_REPO, repo)?;
            c.execute(
                "UPDATE items SET claimant_id = ?1, claimed_at = '2026-12-01T00:00:00.000Z'
                  WHERE id = ?2",
                rusqlite::params![format!("claude-session:{session}"), id.get()],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
}

fn sent(r: Response) -> crate::send::SendAnswer {
    match r {
        Response::SessionSent { sent } => sent,
        other => panic!("{other:?}"),
    }
}

/// `session`'s main agent, through a harness ticket.
fn ticket(kb: &Kb, session: &str) -> LocalBackend {
    let container = match ok(&kb.op, json!({ "op": "role.rotate_container" })) {
        Response::Granted { token, .. } => token,
        other => panic!("{other:?}"),
    };
    let hook = LocalBackend::new(kb.db.clone())
        .with_tickets(Arc::clone(&kb.tickets))
        .with_caller(Caller::Token(container));
    let token = match ok(
        &hook,
        json!({ "op": "attest.mint", "session": session, "tool_use_id": "toolu_1" }),
    ) {
        Response::Ticket { token } => token,
        other => panic!("{other:?}"),
    };
    LocalBackend::new(kb.db.clone())
        .with_tickets(Arc::clone(&kb.tickets))
        .with_caller(Caller::Token(token))
}

/// Only the operator sends; a send expands a step to its tasks, reads as claimed, and Execute then
/// refuses the work; the session it was sent to declines it, nobody else.
#[test]
fn the_operator_sends_a_step_to_a_running_session_and_only_it_declines() {
    let Staged {
        kb,
        step,
        task,
        plan,
        ..
    } = staged();
    running(&kb, OTHER);
    working_in(&kb, OTHER, "jkb");
    let ask = json!({ "op": "session.send", "session": OTHER, "targets": [step], "note": "first" });
    let e = call(&kb.as_role("designer"), ask.clone()).unwrap_err();
    assert_eq!(e.code, ErrorCode::Forbidden, "the operator's alone: {e:?}");
    let s = sent(ok(&kb.op, ask.clone()));
    assert_eq!(s.tasks, vec![task.clone()]);
    assert!(s.request.starts_with("send-"), "{}", s.request);
    assert!(
        s.text.contains(&task) && s.text.contains("Note: first"),
        "{}",
        s.text
    );

    let e = play(&kb.op, &json!({ "kind": "play", "plan": plan })).unwrap_err();
    assert_eq!(
        e.code,
        ErrorCode::InFlight,
        "sent work is not started again: {e:?}"
    );
    let e = call(&kb.op, ask).unwrap_err();
    assert_eq!(
        e.code,
        ErrorCode::Invalid,
        "already sent and waiting: {e:?}"
    );

    let decline = json!({ "op": "task.decline", "uid": task, "reason": "no time" });
    let e = call(&kb.op, decline.clone()).unwrap_err();
    assert_eq!(
        e.code,
        ErrorCode::Forbidden,
        "the operator speaks for no session: {e:?}"
    );
    match ok(&ticket(&kb, HOLDER), decline.clone()) {
        Response::Declined { declined } => assert!(!declined, "not sent to that session"),
        other => panic!("{other:?}"),
    }
    match ok(&ticket(&kb, OTHER), decline) {
        Response::Declined { declined } => assert!(declined),
        other => panic!("{other:?}"),
    }
    work_prompt(&kb.op, json!({ "kind": "play", "plan": plan }));
}

/// A send to the session launched on the plan still goes through: a send goes to a running session
/// on purpose, and the plan's own session is not in its way.
#[test]
fn a_send_to_the_plan_s_own_launched_session_succeeds() {
    let Staged {
        kb,
        uid,
        plan,
        task,
        ..
    } = staged();
    running(&kb, OTHER);
    working_in(&kb, OTHER, "jkb");
    launched(&kb, &uid, OTHER, "play", &plan, None);
    let e = play(&kb.op, &json!({ "kind": "play", "plan": plan })).unwrap_err();
    assert_eq!(e.code, ErrorCode::InFlight, "the launch is live: {e:?}");
    let s = sent(ok(
        &kb.op,
        json!({ "op": "session.send", "session": OTHER, "targets": [plan] }),
    ));
    assert_eq!(s.tasks, vec![task]);
}

/// A send is refused for a session that is not running, for a task in another repository, and for
/// a task another live session holds — naming it, as Execute does.
#[test]
fn a_send_is_refused_across_repositories_to_a_stopped_session_and_over_another_holder() {
    let Staged { kb, task, .. } = staged();
    let ask = json!({ "op": "session.send", "session": OTHER, "targets": [task] });
    let e = call(&kb.op, ask.clone()).unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "not running: {e:?}");
    assert!(e.message.contains("not running"), "{}", e.message);
    running(&kb, OTHER);
    working_in(&kb, OTHER, "elsewhere");
    let e = call(&kb.op, ask.clone()).unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(
        e.message.contains("repository jkb") && e.message.contains("repository elsewhere"),
        "{}",
        e.message
    );

    let Staged { kb, task, .. } = staged();
    running(&kb, OTHER);
    working_in(&kb, OTHER, "jkb");
    held(&kb, &task, false);
    let ask = json!({ "op": "session.send", "session": OTHER, "targets": [task] });
    let e = call(&kb.op, ask).unwrap_err();
    assert_eq!(e.code, ErrorCode::InFlight, "{e:?}");
    assert_eq!(e.in_flight.as_deref().unwrap().claimed[0].0, task);
}

/// A running session that holds nothing, so the store records no repository for it, is refused —
/// whatever repository a caller says it reads from the session's checkout: the field is not part
/// of the request, and the work's own repository is never taken for the session's.
#[test]
fn a_send_to_a_session_with_no_holds_is_refused_and_no_caller_repo_is_trusted() {
    let Staged { kb, task, .. } = staged();
    running(&kb, OTHER);
    let e = call(
        &kb.op,
        json!({ "op": "session.send", "session": OTHER, "targets": [task] }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(e.message.contains("no single repository"), "{}", e.message);
    let forged = serde_json::from_value::<crate::Request>(
        json!({ "op": "session.send", "session": OTHER, "repo": "jkb", "targets": [task] }),
    );
    assert!(
        forged.is_err(),
        "a caller cannot name the session's repository"
    );
    // Its tasks in another repository do not make it this one's.
    working_in(&kb, OTHER, "elsewhere");
    let e = call(
        &kb.op,
        json!({ "op": "session.send", "session": OTHER, "targets": [task] }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(e.message.contains("repository elsewhere"), "{}", e.message);
    // Tasks in two repositories: no single one, and the refusal names both.
    working_in(&kb, OTHER, "jkb");
    let e = call(
        &kb.op,
        json!({ "op": "session.send", "session": OTHER, "targets": [task] }),
    )
    .unwrap_err();
    assert_eq!(e.code, ErrorCode::Invalid, "{e:?}");
    assert!(
        e.message.contains("no single repository") && e.message.contains("elsewhere and jkb"),
        "{}",
        e.message
    );
}

/// `design.list` with `review` costs one document load and one span analysis per design plus one
/// count query, not the full `design::read` and every plan view it once built per design (19-27 s
/// over 128 designs on the operator's database, op log 2026-12-30). Measured against that old
/// composition in the same process: a ratio holds across machines where an absolute bound would
/// flake.
///
/// What is measured is the CPU time the database thread spends in each composition
/// ([`thread_cpu_time`]), the fastest of five runs, the two taken in turn. Wall-clock time, the
/// fastest of three runs with every new run before every old one, failed on a two-core CI runner
/// (new 440 ms against old 1.6 s, 3.6x) where this machine measures 6.8x: the other tests of the
/// binary run on the same cores, so whichever composition ran while they were busiest was charged
/// their time. A thread's CPU time is not charged for waiting on a core, and taking the two in turn
/// gives both the same share of whatever load remains.
#[test]
fn the_review_listing_is_far_cheaper_than_the_full_read_per_design() {
    use jkb_core::design::{self, Approver, Author, Reviewer};
    // 30, not the 128 of the operator's database: the ratio is per design, and the setup is most of
    // the test's time (100 designs took 164 s in a debug build).
    const DESIGNS: usize = 30;
    const SPANS: usize = 30;
    let db = Db::open_in_memory().unwrap();
    db.write_txn("t", |c, m| {
        for d in 0..DESIGNS {
            let body: Vec<String> = (0..SPANS)
                .map(|s| format!("Sentence {s} of design {d} says a little."))
                .collect();
            let uid = design::create(
                c,
                m,
                "jkb",
                &format!("D{d}"),
                &body.join(" "),
                &Author::operator(),
            )?
            .uid;
            let plan = jkb_core::plan::create(
                c,
                m,
                &uid,
                "Ship it",
                &["first".to_owned(), "second".to_owned()],
            )?;
            let mut token = design::read(&jkb_core::Conn::of(c, m), &uid)?
                .version
                .token();
            for (s, sentence) in body.iter().enumerate() {
                let w = design::add_span(
                    c,
                    m,
                    &uid,
                    &token,
                    sentence,
                    None,
                    Reviewer::Operator,
                    &Author::operator(),
                )?;
                token = w.version.token();
                let span = w.span.unwrap_or_default();
                // Two in three approved, and of those every other staged.
                if s % 3 != 2 {
                    design::approve(c, m, &span, &token, &Approver::Operator)?;
                    if s % 2 == 0 {
                        jkb_core::plan::stage(c, m, &span, &plan.steps[s % 2].uid)?;
                    }
                }
            }
        }
        Ok(())
    })
    .unwrap();
    // The cost of one run of `f`, measured on the thread that runs it, around `f` alone. A clock
    // that did not move is no clock: both runs read as zero would pass the bound below whatever
    // the listing cost.
    let cost = |f: fn(&jkb_core::Conn<'_>)| {
        db.read(move |c| {
            let before = thread_cpu_time();
            f(c);
            Ok(before
                .and_then(|b| thread_cpu_time().map(|a| a.saturating_sub(b)))
                .filter(|d| !d.is_zero()))
        })
        .unwrap()
    };
    // The CPU time where the thread has a clock, else the wall-clock time around the read.
    let measure = |f: fn(&jkb_core::Conn<'_>)| {
        let started = std::time::Instant::now();
        cost(f).unwrap_or_else(|| started.elapsed())
    };
    let new_listing: fn(&jkb_core::Conn<'_>) = |c| {
        let listed = super::list(c, None, true, false).unwrap();
        assert_eq!(listed.len(), DESIGNS);
    };
    let old_listing: fn(&jkb_core::Conn<'_>) = |c| {
        for row in design::list(c, None, false).unwrap() {
            let _ = jkb_core::plan::list(c, &row.uid, false)
                .unwrap()
                .open_tasks();
            let _ = design::read(c, &row.uid).unwrap().state_counts();
        }
    };
    let (mut new, mut old) = (std::time::Duration::MAX, std::time::Duration::MAX);
    for _ in 0..5 {
        new = new.min(measure(new_listing));
        old = old.min(measure(old_listing));
    }
    let clock = if thread_cpu_time().is_some() {
        "the database thread's CPU time"
    } else {
        "wall-clock time (no thread CPU clock here)"
    };
    println!(
        "design.list review over {DESIGNS} designs x {SPANS} spans, {clock}: new {new:?}, old {old:?}"
    );
    assert!(new <= old / 4, "new {new:?} against old {old:?}");
}

/// The calling thread's CPU time so far: the first field of Linux's `/proc/thread-self/schedstat`,
/// nanoseconds spent running. `None` where that file is missing or unreadable (another OS, or a
/// kernel without scheduler statistics), and the caller falls back to wall-clock time.
fn thread_cpu_time() -> Option<std::time::Duration> {
    let stat = std::fs::read_to_string("/proc/thread-self/schedstat").ok()?;
    let ns: u64 = stat.split_whitespace().next()?.parse().ok()?;
    Some(std::time::Duration::from_nanos(ns))
}

/// New text no span covers carries its handle on the wire, and `design.request_changes` takes it;
/// a passage a span covers carries none.
#[test]
fn new_text_s_handle_is_on_the_wire_and_names_it_to_a_push_back() {
    let kb = Kb::new();
    let uid = create(&kb.op, "Kept words. Fresh words. Loose words.");
    for (find, approve) in [("Kept words.", true), ("Loose words.", false)] {
        let span = written(ok(
            &kb.op,
            json!({ "op": "design.span", "uid": uid, "base": cat(&kb.op, &uid).version,
                    "find": find }),
        ))
        .span
        .unwrap();
        if approve {
            ok(
                &kb.op,
                json!({ "op": "design.approve", "span": span, "base": cat(&kb.op, &uid).version }),
            );
        }
    }
    let doc = cat(&kb.op, &uid);
    let wire = serde_json::to_value(&doc).unwrap();
    let rows = wire["unapproved"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    let fresh = rows.iter().find(|r| r["text"] == "Fresh words.").unwrap();
    let handle = fresh["handle"].as_str().unwrap().to_owned();
    assert!(handle.starts_with("new."), "{fresh}");
    let loose = rows.iter().find(|r| r["text"] == "Loose words.").unwrap();
    assert!(loose.get("handle").is_none(), "{loose}");
    assert!(loose["span"].is_string(), "{loose}");

    assert_eq!(
        super::push_target(Some(&handle), None, None).unwrap(),
        Some(jkb_core::design::pushback::Target::NewWord {
            word: handle["new.".len()..].to_owned()
        })
    );
    let p = pushed(ok(
        &kb.op,
        json!({ "op": "design.request_changes", "uid": uid, "base": doc.version,
                "change": handle, "note": "Why?" }),
    ));
    assert_eq!((p.already, p.threads.len()), (false, 1), "{p:?}");
    assert_eq!(cat(&kb.op, &uid).text, doc.text);
}
