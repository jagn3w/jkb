//! The hook's inbox on every request that can create or refresh its process's registry row, and the
//! wire both ways: an older daemon that refuses the field, an older hook that does not send it.

use std::cell::{Cell, RefCell};

use jkb_api::{ApiError, Backend, HookEvent, Inbox, LocalBackend, Request, Response};
use jkb_core::Db;
use jkb_fsm::Fact;
use serde_json::json;

use super::{ask, call_with_inbox_fallback, handle, Edge, HOOK_EVENTS};

fn an_inbox() -> Inbox {
    Inbox {
        socket: "/tmp/cc-socks/7.sock".into(),
        token: "tok".into(),
    }
}

fn backend() -> LocalBackend {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    b.call(Request::MqTopicCreate {
        topic: jkb_core::notify::TOPIC.into(),
        spec: jkb_api::SpecInput::default(),
    })
    .unwrap();
    b
}

fn edge(backend: &dyn Backend, inbox: Option<Inbox>) -> Edge<'_> {
    Edge {
        began: std::time::Instant::now(),
        resume: None,
        backend,
        owner: "10".into(),
        instance: "h#b/pid:[1]".into(),
        probe: &|_| Fact::Unknown,
        inbox,
    }
}

/// Every registry row, as (session, has an inbox), sorted.
fn rows(b: &dyn Backend) -> Vec<(String, bool)> {
    let Response::ClaudeSessions { sessions, .. } = b
        .call(Request::SessionList {
            all: true,
            after: None,
        })
        .unwrap()
    else {
        panic!("expected sessions")
    };
    let mut rows: Vec<_> = sessions.into_iter().map(|s| (s.session, s.inbox)).collect();
    rows.sort();
    rows
}

/// Claude Code gives every hook the process's inbox, and any event but the end may be what creates
/// its registry row (a lost start, a start sent under another pid): so every event that makes the row
/// live carries it, as the start does. The end's row is about to be ended and carries none.
#[test]
fn every_event_that_makes_the_row_live_carries_the_inbox() {
    let inbox = an_inbox();
    for (name, _) in HOOK_EVENTS {
        let raw = json!({ "hook_event_name": name, "session_id": "s1" }).to_string();
        let ask = ask(&raw, "10", "h#b", Some(&inbox)).unwrap();
        let carried = match &ask.requests[0] {
            Request::NotifyEvent { inbox, .. } | Request::SessionStarted { inbox, .. } => {
                inbox.clone()
            }
            other => panic!("{name}: {other:?}"),
        };
        if *name == "SessionEnd" {
            assert_eq!(carried, None, "{name}");
        } else {
            assert_eq!(carried, Some(inbox.clone()), "{name}");
        }
    }
}

/// **Wire compatibility.** A hook with no inbox sends exactly what an older daemon reads (the field is
/// omitted, not null), and an older hook's event, with no `inbox`, is still read by this daemon.
#[test]
fn an_event_without_an_inbox_is_the_wire_an_older_daemon_reads() {
    let raw = json!({ "hook_event_name": "PostToolUse", "session_id": "s1" }).to_string();
    let event = ask(&raw, "10", "h#b", None).unwrap().requests.remove(0);
    let wire = serde_json::to_value(&event).unwrap();
    assert!(wire.get("inbox").is_none(), "{wire}");
    let back: Request = serde_json::from_value(wire).unwrap();
    assert_eq!(back, event, "an older hook's event is read here");
    let with = ask(&raw, "10", "h#b", Some(&an_inbox()))
        .unwrap()
        .requests
        .remove(0);
    let wire = serde_json::to_value(&with).unwrap();
    assert_eq!(wire["inbox"]["socket"], "/tmp/cc-socks/7.sock");
    assert_eq!(serde_json::from_value::<Request>(wire).unwrap(), with);
}

/// The two ops as a daemon from before inboxes rode on `notify.event` read them: with
/// `deny_unknown_fields`, as the real `Request` does, so its refusal is serde's own words.
#[derive(serde::Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
#[allow(dead_code)]
enum OlderRequest {
    #[serde(rename = "notify.event")]
    NotifyEvent {
        session: String,
        event: serde_json::Value,
        #[serde(default)]
        tool: String,
        #[serde(default)]
        message: String,
        #[serde(default)]
        cwd: String,
        #[serde(default)]
        owner: String,
        #[serde(default)]
        instance: String,
    },
    #[serde(rename = "session.started")]
    SessionStarted {
        session: String,
        source: String,
        #[serde(default)]
        pid: String,
        #[serde(default)]
        instance: String,
        #[serde(default)]
        cwd: String,
    },
}

/// Serves what an [`OlderRequest`] daemon would read, and refuses the rest as that daemon's server
/// does (`bad_request` with serde's message, `jkb-daemon`'s `server.rs`). Records every request sent.
struct OlderDaemon(LocalBackend, RefCell<Vec<Request>>);

impl Backend for OlderDaemon {
    fn call(&self, request: Request) -> Result<Response, ApiError> {
        self.1.borrow_mut().push(request.clone());
        let wire = serde_json::to_string(&request).unwrap();
        if let Err(e) = serde_json::from_str::<OlderRequest>(&wire) {
            return Err(ApiError::bad_request(e.to_string()));
        }
        self.0.call(request)
    }
}

/// **Wire compatibility the other way.** An older daemon refuses the field it does not know; the hook
/// then sends the same event or start once more without it, so the event and the row are still
/// recorded: only the inbox, which that daemon could not keep anyway, is lost.
#[test]
fn an_older_daemon_still_records_the_event_and_the_start_without_the_inbox() {
    let b = OlderDaemon(backend(), RefCell::default());
    let e = edge(&b, Some(an_inbox()));
    let raw = json!({ "hook_event_name": "PostToolUse", "session_id": "s1", "tool_name": "Bash" })
        .to_string();
    assert_eq!(handle(&raw, &e), Vec::<String>::new());
    let raw = json!({ "hook_event_name": "SessionStart", "session_id": "s2", "source": "startup" })
        .to_string();
    let failures = handle(&raw, &e);
    assert!(
        !failures.iter().any(|f| f.starts_with("session.started")),
        "{failures:?}"
    );
    let sent: Vec<(&str, bool)> =
        b.1.borrow()
            .iter()
            .filter_map(|r| match r {
                Request::NotifyEvent { inbox, .. } => Some(("notify.event", inbox.is_some())),
                Request::SessionStarted { inbox, .. } => Some(("session.started", inbox.is_some())),
                _ => None,
            })
            .collect();
    assert_eq!(
        sent,
        [
            ("notify.event", true),
            ("notify.event", false),
            ("session.started", true),
            ("session.started", false),
        ]
    );
    assert_eq!(
        rows(&b.0),
        [("s1".to_owned(), false), ("s2".to_owned(), false)],
        "both recorded, neither with an inbox"
    );
}

/// Only an older daemon's refusal of the `inbox` field is retried: a request refused for anything
/// else would be refused again, and one without an inbox has nothing to drop.
#[test]
fn only_a_refused_inbox_field_is_sent_again() {
    struct Refuses(&'static str, Cell<usize>);
    impl Backend for Refuses {
        fn call(&self, _: Request) -> Result<Response, ApiError> {
            self.1.set(self.1.get() + 1);
            Err(ApiError::bad_request(self.0))
        }
    }
    let event = |inbox| Request::NotifyEvent {
        session: "s1".into(),
        event: HookEvent::ToolFinished,
        tool: String::new(),
        message: String::new(),
        cwd: String::new(),
        owner: String::new(),
        instance: String::new(),
        inbox,
    };
    for (message, inbox, calls) in [
        (
            "unknown field `inbox`, expected one of",
            Some(an_inbox()),
            2,
        ),
        ("unknown field `inbox`, expected one of", None, 1),
        ("unknown field `tool`, expected one of", Some(an_inbox()), 1),
    ] {
        let b = Refuses(message, Cell::new(0));
        assert!(call_with_inbox_fallback(&b, event(inbox)).is_err());
        assert_eq!(b.1.get(), calls, "{message}");
    }
}

/// End to end against the daemon's dispatch: a process whose first word to the registry is an
/// ordinary event, with no start, gets a row the forwarder can post to, and its later events without
/// an inbox leave it there.
#[test]
fn a_row_first_made_by_an_event_has_the_hook_s_inbox() {
    let b = backend();
    let raw = json!({ "hook_event_name": "PostToolUse", "session_id": "s1", "tool_name": "Bash" })
        .to_string();
    assert_eq!(
        handle(&raw, &edge(&b, Some(an_inbox()))),
        Vec::<String>::new()
    );
    assert_eq!(rows(&b), [("s1".to_owned(), true)]);
    assert_eq!(handle(&raw, &edge(&b, None)), Vec::<String>::new());
    assert_eq!(
        rows(&b),
        [("s1".to_owned(), true)],
        "an event without one never clears it"
    );
}
