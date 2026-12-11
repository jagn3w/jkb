//! The hook's half: what a payload asks of the daemon, who owns a session, where its pids mean
//! something, and the `SessionStart` sweep. The lifecycle table itself is tested beside it, in
//! `jkb_core::notify`.

use std::cell::Cell;
use std::time::Duration;

use jkb_api::{ApiError, Backend, ErrorCode, HookEvent, LocalBackend, Request, Response};
use jkb_core::Db;
use jkb_fsm::Fact;
use serde_json::json;

use super::{
    append_log, ask, handle, instance_from, keep_latest, owner::owner_from, owner_in, verdict, Ask,
    Edge, HOOK_EVENTS, LOG_CAP_BYTES,
};

/// Exactly one hook event drives the sweep, and every entry sends something, so a name in the table
/// is never inert.
#[test]
fn exactly_one_hook_event_drives_the_sweep() {
    let sweepers: Vec<&str> = HOOK_EVENTS
        .iter()
        .filter(|(_, e)| e.is_none())
        .map(|(n, _)| *n)
        .collect();
    assert_eq!(sweepers, ["SessionStart"]);
    for (name, _) in HOOK_EVENTS {
        let raw = json!({ "hook_event_name": name, "session_id": "s1" }).to_string();
        let asked = ask(&raw, "", "", None).unwrap();
        assert!(!asked.requests.is_empty(), "{name} is inert");
        assert_eq!(asked.sweep, *name == "SessionStart", "{name}");
    }
}

/// **The registry's feed.** A session's start and end reach the registry with the process and the
/// payload's own word for why, and the end still withdraws the notification — first, since that is
/// the one a person sees.
#[test]
fn a_session_start_and_end_feed_the_registry() {
    let raw = json!({
        "hook_event_name": "SessionStart", "session_id": "s1", "source": "resume", "cwd": "/w",
    })
    .to_string();
    assert_eq!(
        ask(&raw, "4242", "host", None).unwrap(),
        Ask {
            requests: vec![Request::SessionStarted {
                session: "s1".into(),
                source: "resume".into(),
                pid: "4242".into(),
                instance: "host".into(),
                cwd: "/w".into(),
                inbox: None,
            }],
            sweep: true,
            session: "s1".into(),
            naming: None,
        }
    );
    let raw = json!({ "hook_event_name": "SessionEnd", "session_id": "s1", "reason": "clear" })
        .to_string();
    let asked = ask(&raw, "4242", "host", None).unwrap();
    assert!(!asked.sweep);
    let ops: Vec<&str> = asked.requests.iter().map(Request::op).collect();
    assert_eq!(ops, ["notify.event", "session.ended"]);
    assert_eq!(
        asked.requests[1],
        Request::SessionEnded {
            session: "s1".into(),
            reason: "clear".into(),
            pid: "4242".into(),
            instance: "host".into(),
        }
    );
    // A payload without its word still records the event.
    let raw = json!({ "hook_event_name": "SessionEnd", "session_id": "s1" }).to_string();
    let Request::SessionEnded { reason, .. } = &ask(&raw, "", "", None).unwrap().requests[1] else {
        panic!("expected an end")
    };
    assert_eq!(reason, "unknown");
    // With no session to address, a start still sweeps — the sweep is about other sessions.
    let raw = json!({ "hook_event_name": "SessionStart" }).to_string();
    assert_eq!(
        ask(&raw, "", "", None).unwrap(),
        Ask {
            requests: Vec::new(),
            sweep: true,
            session: String::new(),
            naming: None,
        }
    );
}

/// The payload → request layer: every field the daemon needs, the session sanitized, and the
/// owner and instance handed in rather than read here.
#[test]
fn a_payload_becomes_one_notify_event() {
    let raw = json!({
        "hook_event_name": "Notification",
        "session_id": "../s1",
        "message": "Claude needs your permission to use Bash",
        "cwd": "/w/wt",
    })
    .to_string();
    assert_eq!(
        ask(&raw, "4242", "host#pid:[1]", None).unwrap(),
        Ask {
            requests: vec![Request::NotifyEvent {
                session: "___s1".into(),
                event: HookEvent::Needed,
                tool: String::new(),
                message: "Claude needs your permission to use Bash".into(),
                cwd: "/w/wt".into(),
                owner: "4242".into(),
                instance: "host#pid:[1]".into(),
                inbox: None,
            }],
            sweep: false,
            session: "___s1".into(),
            naming: None,
        }
    );
    let raw = json!({ "hook_event_name": "PostToolUse", "session_id": "s1", "tool_name": "Bash" })
        .to_string();
    let Some(Request::NotifyEvent { event, tool, .. }) =
        ask(&raw, "", "", None).unwrap().requests.pop()
    else {
        panic!("expected an event")
    };
    assert_eq!((event, tool.as_str()), (HookEvent::ToolFinished, "Bash"));
}

/// A payload that names no session, or an event we do not act on, asks nothing — rather than
/// sending an event addressed at an empty id. Malformed input is an error to log, not a panic.
#[test]
fn an_unusable_payload_asks_nothing() {
    for raw in [
        r#"{"hook_event_name":"PostToolUse","session_id":""}"#,
        r#"{"hook_event_name":"PreToolUse","session_id":"s1"}"#,
        r#"{"session_id":"s1"}"#,
        "{}",
    ] {
        assert_eq!(ask(raw, "", "", None).unwrap(), Ask::default(), "{raw}");
    }
    assert!(ask("not json", "", "", None).is_err());
}

/// The owner rule, which was the whole of the fifth notification review's must-fix.
///
/// Recording a pid that dies with this invocation made every record read as *provably dead*, so
/// the next session's sweep withdrew a live session's pending prompt. Everything it cannot tell
/// apart from its own short-lived ancestry must come back empty.
#[test]
fn an_owner_that_dies_with_this_call_is_refused() {
    const PARENT: u32 = 111;
    const ME: u32 = 222;
    assert_eq!(owner_from("999", PARENT, ME), "999");
    for (raw, why) in [
        ("111", "the shim, which exits the moment this call returns"),
        ("222", "this process, which is the shim's child"),
        ("0", "not a process"),
        ("", "nothing was passed"),
        ("-1", "not a pid"),
        ("abc", "not a number"),
        ("4294967296", "beyond u32"),
    ] {
        assert_eq!(owner_from(raw, PARENT, ME), "", "{why}");
    }
}

/// The instance is the host alone, or the host and the container boot the namespace marker names —
/// cleaned so it can neither break a log line nor forge the `#` that separates the two.
#[test]
fn the_instance_is_the_host_and_the_container_boot() {
    assert_eq!(instance_from("mac", None, None), "mac", "macOS: no /proc");
    assert_eq!(
        instance_from(
            "c7b8",
            Some("pid=pid:[4026532556]\nmnt=mnt:[4026532553]\n"),
            Some("pid:[4026532556]")
        ),
        "c7b8#pid:[4026532556]/pid:[4026532556]"
    );
    assert_eq!(
        instance_from("c7b8", Some("mnt=mnt:[1]\n"), Some("pid:[7]")),
        "c7b8/pid:[7]",
        "a marker without a pid line names no boot"
    );
    assert_eq!(
        instance_from("a#b/\n", Some("pid=x#y/\u{7}"), Some("n/s")),
        "ab#xy/ns"
    );
}

/// **What the running process actually sends carries its own pid namespace.** `instance_from`'s table
/// above passes the namespace in; this pins that `instance()` reads it — reverting that one argument
/// to `None` left every other test green while a `claude` in a nested sandbox would again probe the
/// outer namespace's pids and withdraw every live prompt (stage-5 re-review). Linux only: macOS has
/// no `/proc`, and its instance is the hostname alone.
#[cfg(target_os = "linux")]
#[test]
fn the_instance_sent_ends_with_this_process_s_pid_namespace() {
    let ns = std::fs::read_link("/proc/self/ns/pid").expect("a pid namespace link on Linux");
    let ns = ns.to_string_lossy();
    let mine = super::instance();
    assert!(
        mine.ends_with(&format!("/{ns}")),
        "{mine:?} does not end with this process's namespace {ns:?}"
    );
}

/// **Proving a session gone is the one decision here that can take a live prompt off the screen**,
/// so everything short of proof is `Unknown`.
#[test]
fn only_a_dead_pid_here_or_an_earlier_boot_of_this_container_is_gone() {
    let me = "c7b8#pid:[2]/pid:[2]";
    let dead = |_| Fact::No;
    let alive = |_| Fact::Yes;
    let unknown = |_| Fact::Unknown;

    assert_eq!(verdict("10", me, me, dead), Fact::No, "a dead pid here");
    assert_eq!(verdict("10", me, me, alive), Fact::Unknown);
    assert_eq!(
        verdict("10", me, me, unknown),
        Fact::Unknown,
        "a probe that could not answer proves nothing"
    );
    assert_eq!(
        verdict("10", "c7b8#pid:[1]/pid:[1]", me, alive),
        Fact::No,
        "another boot of this container: its processes are gone, whatever a pid here says"
    );
    assert_eq!(
        verdict("10", "c7b8#pid:[1]/pid:[9]", me, alive),
        Fact::No,
        "...including a nested sandbox of that earlier boot"
    );
    for (other, why) in [
        ("mac", "the host, seen from a container"),
        ("d9e0#pid:[1]/pid:[1]", "another container"),
        ("c7b8/pid:[2]", "this host with no boot recorded"),
        (
            "c7b8#pid:[2]/pid:[9]",
            "a nested sandbox of THIS boot: its pids are not this namespace's (the review's case)",
        ),
    ] {
        assert_eq!(verdict("10", other, me, dead), Fact::Unknown, "{why}");
    }
    assert_eq!(
        verdict("10", "c7b8#pid:[1]/pid:[1]", "c7b8/pid:[3]", dead),
        Fact::Unknown,
        "a process with no boot of its own cannot call another boot earlier"
    );
    assert_eq!(
        verdict("10", me, "c7b8#pid:[2]/pid:[9]", dead),
        Fact::Unknown,
        "and a nested sandbox cannot probe the outer namespace's pids either"
    );
    assert_eq!(
        verdict("10", "Johns-MBP.local", "johns-mbp.lan", dead),
        Fact::No,
        "the macOS host under a new name is still this machine: probe it"
    );
    assert_eq!(
        verdict("10", "Johns-MBP.local", "johns-mbp.lan", alive),
        Fact::Unknown
    );
    assert_eq!(
        verdict("10", "Johns-MBP.local", me, dead),
        Fact::Unknown,
        "but a container never probes the host's pids"
    );
    assert_eq!(
        verdict("10", me, "Johns-MBP.local", dead),
        Fact::Unknown,
        "nor the host a container's"
    );
    assert_eq!(
        verdict("10", "", "Johns-MBP.local", dead),
        Fact::Unknown,
        "a pid recorded with no instance is nobody's to probe"
    );
    assert_eq!(verdict("10", "Johns-MBP.local", "", dead), Fact::Unknown);
    assert_eq!(
        verdict("10", "", "", dead),
        Fact::Unknown,
        "two empty instances are not one machine"
    );
    assert_eq!(
        verdict("", me, me, dead),
        Fact::Unknown,
        "no owner, no probe"
    );
}

/// A daemon-backed database for the sweep, with the topic and a group.
fn backend() -> LocalBackend {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    b.call(Request::MqTopicCreate {
        topic: jkb_core::notify::TOPIC.into(),
        spec: jkb_api::SpecInput::default(),
    })
    .unwrap();
    b.call(Request::MqGroupCreate {
        topic: jkb_core::notify::TOPIC.into(),
        group: "g".into(),
        from_start: true,
    })
    .unwrap();
    b
}

fn post(b: &dyn Backend, session: &str, owner: &str, instance: &str) {
    b.call(Request::NotifyEvent {
        session: session.into(),
        event: HookEvent::Needed,
        tool: String::new(),
        message: "Claude needs your permission to use Bash".into(),
        cwd: "/w".into(),
        owner: owner.into(),
        instance: instance.into(),
        inbox: None,
    })
    .unwrap();
}

fn open(b: &dyn Backend) -> Vec<String> {
    let Response::Sessions { sessions } = b.call(Request::NotifyOpenSessions {}).unwrap() else {
        panic!("expected sessions")
    };
    sessions.into_iter().map(|s| s.session).collect()
}

fn session_start() -> String {
    json!({ "hook_event_name": "SessionStart", "session_id": "new" }).to_string()
}

/// The sweep end to end through the daemon's operations: what is provably gone comes down, and
/// nothing else does.
#[test]
fn the_sweep_withdraws_what_is_provably_gone_and_spares_the_rest() {
    let b = backend();
    let me = "c7b8#pid:[2]";
    post(&b, "dead", "10", me);
    post(&b, "live", "20", me);
    post(&b, "earlier-boot", "20", "c7b8#pid:[1]");
    post(&b, "host", "10", "mac");
    post(&b, "no-owner", "", me);

    let probe = |pid| if pid == 10 { Fact::No } else { Fact::Yes };
    let failures = handle(
        &session_start(),
        &Edge {
            began: std::time::Instant::now(),
            resume: None,
            backend: &b,
            owner: "30".into(),
            instance: me.into(),
            probe: &probe,
            inbox: None,
        },
    );
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(open(&b), ["host", "live", "no-owner"]);
}

/// A backend that re-posts a session under a new owner the moment the sweep has read the records —
/// `claude --resume` keeps the session id and runs a new process.
struct ResumedMidSweep {
    inner: LocalBackend,
    fired: Cell<bool>,
}

impl Backend for ResumedMidSweep {
    fn call(&self, request: Request) -> Result<Response, ApiError> {
        let listing = matches!(request, Request::NotifyOpenSessions {});
        let out = self.inner.call(request);
        if listing && !self.fired.replace(true) {
            post(&self.inner, "s1", "99", "host");
        }
        out
    }
}

/// The race the owner in `notify.gone` exists for: a session resumed between the sweep's read and
/// its withdrawal keeps its new prompt.
#[test]
fn the_sweep_spares_a_session_resumed_after_it_looked() {
    let inner = backend();
    post(&inner, "s1", "10", "host");
    let b = ResumedMidSweep {
        inner,
        fired: Cell::new(false),
    };
    let failures = handle(
        &session_start(),
        &Edge {
            began: std::time::Instant::now(),
            resume: None,
            backend: &b,
            owner: "30".into(),
            instance: "host".into(),
            probe: &|_| Fact::No,
            inbox: None,
        },
    );
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(open(&b.inner), ["s1"], "the resumed session's prompt stays");
}

struct Down;

impl Backend for Down {
    fn call(&self, _: Request) -> Result<Response, ApiError> {
        Err(ApiError::with_code(ErrorCode::Unavailable, "no daemon"))
    }
}

/// A daemon that cannot be reached is a line to log, never an error the hook returns.
#[test]
fn an_unreachable_daemon_is_a_logged_failure() {
    let edge = Edge {
        began: std::time::Instant::now(),
        resume: None,
        backend: &Down,
        owner: String::new(),
        instance: "host".into(),
        probe: &|_| Fact::Unknown,
        inbox: None,
    };
    let stop = json!({ "hook_event_name": "Stop", "session_id": "s1" }).to_string();
    assert_eq!(
        handle(&stop, &edge),
        ["notify.event: Unavailable: no daemon"]
    );
    assert_eq!(
        handle(&session_start(), &edge),
        [
            "session.started: Unavailable: no daemon",
            "notify.open_sessions: Unavailable: no daemon",
            "session.list: Unavailable: no daemon",
        ]
    );
    assert_eq!(handle("not json", &edge).len(), 1);
    let ignored = json!({ "hook_event_name": "PreToolUse", "session_id": "s1" }).to_string();
    assert!(
        handle(&ignored, &edge).is_empty(),
        "nothing asked, nothing logged"
    );
}

/// A daemon that stays down logs a line per tool call, so the log is capped: past the cap it is
/// moved aside and a new one started.
#[test]
fn the_log_is_capped() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("logs/notify-hook.log");
    append_log(&log, &["first".into()]);
    assert!(std::fs::read_to_string(&log).unwrap().ends_with(" first\n"));
    std::fs::write(&log, vec![b'x'; usize::try_from(LOG_CAP_BYTES).unwrap()]).unwrap();
    append_log(&log, &["after\nthe cap".into()]);
    assert!(dir.path().join("logs/notify-hook.log.1").exists());
    let fresh = std::fs::read_to_string(&log).unwrap();
    assert!(
        fresh.ends_with(" after the cap\n"),
        "one line per failure: {fresh:?}"
    );
    append_log(&log, &[]);
    assert_eq!(
        std::fs::read_to_string(&log).unwrap(),
        fresh,
        "nothing to log, nothing written"
    );
}

/// The hook's own client, against a real `jkb serve` on loopback, with the hook's deadlines: one
/// round trip puts the post on the queue.
#[test]
fn a_hook_event_reaches_a_real_daemon_within_the_hook_deadlines() {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path().join("jkb.db")).unwrap();
    let local = LocalBackend::new(db.clone());
    local
        .call(Request::MqTopicCreate {
            topic: jkb_core::notify::TOPIC.into(),
            spec: jkb_api::SpecInput::default(),
        })
        .unwrap();
    local
        .call(Request::MqGroupCreate {
            topic: jkb_core::notify::TOPIC.into(),
            group: "g".into(),
            from_start: true,
        })
        .unwrap();
    let token = dir.path().join("daemon/token");
    let cfg = jkb_daemon::server::ServeConfig::new("127.0.0.1:0".parse().unwrap(), token.clone());
    let handle_ = jkb_daemon::server::spawn(db, &cfg).unwrap();
    let remote = jkb_daemon::client::RemoteBackend::new(&format!("http://{}", handle_.addr), token)
        .unwrap()
        .with_deadlines(super::CONNECT, super::TOTAL)
        .unwrap();
    let raw = json!({
        "hook_event_name": "Notification",
        "session_id": "s1",
        "message": "Claude needs your permission to use Bash",
    })
    .to_string();
    let started = std::time::Instant::now();
    let failures = handle(
        &raw,
        &Edge {
            began: std::time::Instant::now(),
            resume: None,
            backend: &remote,
            owner: "4242".into(),
            instance: "host".into(),
            probe: &|_| Fact::Unknown,
            inbox: None,
        },
    );
    assert!(failures.is_empty(), "{failures:?}");
    assert!(started.elapsed() < Duration::from_secs(1));
    let Response::Messages { messages } = local
        .call(Request::MqTail {
            topic: jkb_core::notify::TOPIC.into(),
            limit: 10,
        })
        .unwrap()
    else {
        panic!("expected messages")
    };
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].kind, jkb_core::notify::KIND_POST);
    handle_.shutdown().unwrap();
}

fn register(b: &dyn Backend, session: &str, pid: &str, instance: &str) {
    b.call(Request::SessionStarted {
        session: session.into(),
        source: "startup".into(),
        pid: pid.into(),
        instance: instance.into(),
        cwd: "/w".into(),
        inbox: None,
    })
    .unwrap();
}

fn live_sessions(b: &dyn Backend) -> Vec<String> {
    let Response::ClaudeSessions { sessions, .. } = b
        .call(Request::SessionList {
            all: false,
            after: None,
        })
        .unwrap()
    else {
        panic!("expected sessions")
    };
    let mut ids: Vec<String> = sessions.into_iter().map(|s| s.session).collect();
    ids.sort();
    ids
}

/// The registry half of the sweep: the starting session registers itself, and the live sessions
/// provably gone — a dead pid here, an earlier boot of this container — are ended; nothing else is.
#[test]
fn the_sweep_ends_the_registry_sessions_that_are_provably_gone() {
    let b = backend();
    let me = "c7b8#pid:[2]";
    register(&b, "dead", "10", me);
    register(&b, "live", "20", me);
    register(&b, "earlier-boot", "20", "c7b8#pid:[1]");
    register(&b, "host", "10", "mac");
    register(&b, "no-pid", "", me);

    let probe = |pid| if pid == 10 { Fact::No } else { Fact::Yes };
    let failures = handle(
        &session_start(),
        &Edge {
            began: std::time::Instant::now(),
            resume: None,
            backend: &b,
            owner: "30".into(),
            instance: me.into(),
            probe: &probe,
            inbox: None,
        },
    );
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(live_sessions(&b), ["host", "live", "new", "no-pid"]);
    let Response::ClaudeSessions { sessions, .. } = b
        .call(Request::SessionList {
            all: true,
            after: None,
        })
        .unwrap()
    else {
        panic!("expected sessions")
    };
    let gone: Vec<(&str, Option<&str>)> = sessions
        .iter()
        .filter(|s| s.ended_at.is_some())
        .map(|s| (s.session.as_str(), s.end_reason.as_deref()))
        .collect();
    assert_eq!(gone.len(), 2, "{gone:?}");
    assert!(gone.iter().all(|(_, r)| *r == Some("gone")), "{gone:?}");
}

/// A backend that restarts a session under a new process the moment the sweep has listed the
/// registry — the `claude --resume` race, on the registry's side.
struct RegistryResumedMidSweep {
    inner: LocalBackend,
    fired: Cell<bool>,
}

impl Backend for RegistryResumedMidSweep {
    fn call(&self, request: Request) -> Result<Response, ApiError> {
        let listing = matches!(request, Request::SessionList { .. });
        let out = self.inner.call(request);
        if listing && !self.fired.replace(true) {
            register(&self.inner, "s1", "99", "host");
        }
        out
    }
}

/// A session resumed between the sweep's listing and its verdict stays live.
#[test]
fn the_sweep_spares_a_registry_session_resumed_after_it_looked() {
    let inner = backend();
    register(&inner, "s1", "10", "host");
    let b = RegistryResumedMidSweep {
        inner,
        fired: Cell::new(false),
    };
    let failures = handle(
        &session_start(),
        &Edge {
            began: std::time::Instant::now(),
            resume: None,
            backend: &b,
            owner: "30".into(),
            instance: "host".into(),
            probe: &|pid| if pid == 30 { Fact::Yes } else { Fact::No },
            inbox: None,
        },
    );
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(live_sessions(&b.inner), ["new", "s1"]);
}

/// A backend whose first answer takes `delay`, recording every op it was asked.
struct SlowFirst {
    inner: LocalBackend,
    delay: Duration,
    asked: std::cell::RefCell<Vec<&'static str>>,
}

impl Backend for SlowFirst {
    fn call(&self, request: Request) -> Result<Response, ApiError> {
        let mut asked = self.asked.borrow_mut();
        if asked.is_empty() {
            std::thread::sleep(self.delay);
        }
        asked.push(request.op());
        drop(asked);
        self.inner.call(request)
    }
}

fn slow_first(delay: Duration) -> SlowFirst {
    SlowFirst {
        inner: backend(),
        delay,
        asked: std::cell::RefCell::new(Vec::new()),
    }
}

/// **The hook stays inside its budget.** A slow first request still goes, but nothing starts after
/// the event's last start time: at `SessionEnd`, whose hooks get 1.5 s, the registry end is not sent
/// once [`super::SESSION_END_SECOND_REQUEST`] (300 ms) has gone; at `SessionStart` the sweep is not begun once the full request
/// deadline has.
#[test]
fn a_slow_first_request_leaves_the_rest_unsent() {
    let end = json!({ "hook_event_name": "SessionEnd", "session_id": "s1" }).to_string();
    let b = slow_first(super::SESSION_END_SECOND_REQUEST);
    let edge = |b| Edge {
        began: std::time::Instant::now(),
        resume: None,
        backend: b,
        owner: "1".into(),
        instance: "host".into(),
        probe: &|_| Fact::Unknown,
        inbox: None,
    };
    assert_eq!(
        handle(&end, &edge(&b)),
        ["session.ended: out of time; not sent"]
    );
    assert_eq!(*b.asked.borrow(), ["notify.event"]);

    let b = slow_first(Duration::from_millis(1));
    assert!(handle(&end, &edge(&b)).is_empty());
    assert_eq!(
        *b.asked.borrow(),
        ["notify.event", "session.ended"],
        "in time, both go"
    );

    let b = slow_first(super::TOTAL);
    assert_eq!(
        handle(&session_start(), &edge(&b)),
        [format!("notify.open_sessions: {}", super::OUT_OF_TIME)]
    );
    assert_eq!(*b.asked.borrow(), ["session.started"]);
}

/// **The invoking session is never judged by its own sweep.** It was killed and is now being resumed:
/// its earlier process is provably dead, but ending that row now would record a running session as
/// ended if this start's own `session.started` had been lost. The row is left for a later sweep.
#[test]
fn the_sweep_never_judges_the_session_that_is_starting() {
    let b = backend();
    let me = "host";
    register(&b, "new", "10", me);
    register(&b, "other", "10", me);
    let failures = handle(
        &session_start(),
        &Edge {
            began: std::time::Instant::now(),
            resume: None,
            backend: &b,
            owner: "30".into(),
            instance: me.into(),
            probe: &|pid| if pid == 30 { Fact::Yes } else { Fact::No },
            inbox: None,
        },
    );
    assert!(failures.is_empty(), "{failures:?}");
    let Response::ClaudeSessions { sessions, .. } = b
        .call(Request::SessionList {
            all: false,
            after: None,
        })
        .unwrap()
    else {
        panic!("expected sessions")
    };
    let mut live: Vec<(String, String)> =
        sessions.into_iter().map(|s| (s.session, s.pid)).collect();
    live.sort();
    assert_eq!(
        live,
        [
            ("new".to_owned(), "10".to_owned()),
            ("new".to_owned(), "30".to_owned())
        ],
        "the other session's dead process is ended; this session's is left"
    );
}

/// **The sweep reaches every row it can judge.** A full page of rows it never can — another
/// container's — sorts first; the dead process of this host behind them is still found and ended.
#[test]
fn the_sweep_pages_past_rows_it_cannot_judge() {
    let b = LocalBackend::new(Db::open_in_memory().unwrap());
    for i in 0..jkb_core::claude_session::LIST_CAP {
        register(
            &b,
            &format!("elsewhere-{i:04}"),
            "10",
            "d9e0#pid:[1]/pid:[1]",
        );
    }
    register(&b, "zzz-dead-here", "10", "host");
    let failures = handle(
        &json!({ "hook_event_name": "SessionStart" }).to_string(),
        &Edge {
            began: std::time::Instant::now(),
            resume: None,
            backend: &b,
            owner: "30".into(),
            instance: "host".into(),
            probe: &|_| Fact::No,
            inbox: None,
        },
    );
    assert!(failures.is_empty(), "{failures:?}");
    let Response::ClaudeSessions { sessions, .. } = b
        .call(Request::SessionList {
            all: true,
            after: None,
        })
        .unwrap()
    else {
        panic!("expected sessions")
    };
    let dead = sessions
        .iter()
        .find(|s| s.session == "zzz-dead-here")
        .expect("listed");
    assert_eq!(dead.end_reason.as_deref(), Some("gone"));
}

/// A backend that holds its first `op` call for `delay`, recording every op it was asked.
struct SlowAt {
    inner: LocalBackend,
    op: &'static str,
    delay: Duration,
    asked: std::cell::RefCell<Vec<&'static str>>,
}

impl Backend for SlowAt {
    fn call(&self, request: Request) -> Result<Response, ApiError> {
        let op = request.op();
        let first = !self.asked.borrow().contains(&op);
        self.asked.borrow_mut().push(op);
        if op == self.op && first {
            std::thread::sleep(self.delay);
        }
        self.inner.call(request)
    }
}

/// **The sweep's own time limit, inside its loops.** A listing page or a verdict that runs past the
/// request deadline stops the sweep there: no further page is read and no further verdict sent, and the
/// log names where it stopped — so a slow daemon cannot carry `SessionStart` much past 2 s.
#[test]
fn a_slow_sweep_step_stops_the_sweep_there() {
    let edge = |b| Edge {
        began: std::time::Instant::now(),
        resume: None,
        backend: b,
        owner: "30".into(),
        instance: "host".into(),
        probe: &|pid| if pid == 30 { Fact::Yes } else { Fact::No },
        inbox: None,
    };
    let no_session = json!({ "hook_event_name": "SessionStart" }).to_string();

    // A first page with more behind it.
    let inner = LocalBackend::new(Db::open_in_memory().unwrap());
    for i in 0..=jkb_core::claude_session::LIST_CAP {
        register(
            &inner,
            &format!("elsewhere-{i:04}"),
            "10",
            "d9e0#pid:[1]/pid:[1]",
        );
    }
    let b = SlowAt {
        inner,
        op: "session.list",
        delay: super::TOTAL,
        asked: std::cell::RefCell::new(Vec::new()),
    };
    assert_eq!(
        handle(&no_session, &edge(&b)),
        [format!("session.list: {}", super::OUT_OF_TIME)]
    );
    let lists = b
        .asked
        .borrow()
        .iter()
        .filter(|o| **o == "session.list")
        .count();
    assert_eq!(lists, 1, "the second page is not read");

    // Two pages of provably gone processes: the first page's verdicts are slow, so the second page is
    // not read and its verdicts not sent.
    let db = Db::open_in_memory().unwrap();
    let cap = i64::try_from(jkb_core::claude_session::LIST_CAP).unwrap();
    seed(
        &db,
        (0..=cap).map(|i| (format!("dead-{i:05}"), "10", "host", 1 + i)),
    );
    let b = SlowAt {
        inner: LocalBackend::new(db),
        op: "session.gone_many",
        delay: super::TOTAL,
        asked: std::cell::RefCell::new(Vec::new()),
    };
    assert_eq!(
        handle(&no_session, &edge(&b)),
        [format!("session.list: {}", super::OUT_OF_TIME)]
    );
    let gones = b
        .asked
        .borrow()
        .iter()
        .filter(|o| **o == "session.gone_many")
        .count();
    assert_eq!(gones, 1);
}

/// With no instance to send, the hook names no process: the daemon refuses a pid without one, and the
/// notification must not be lost to that refusal.
#[test]
fn a_hook_with_no_instance_sends_no_pid() {
    let b = backend();
    let raw = json!({
        "hook_event_name": "Notification",
        "session_id": "s1",
        "message": "Claude needs your permission to use Bash",
    })
    .to_string();
    let failures = handle(
        &raw,
        &Edge {
            began: std::time::Instant::now(),
            resume: None,
            backend: &b,
            owner: String::new(),
            instance: String::new(),
            probe: &|_| Fact::Unknown,
            inbox: None,
        },
    );
    assert!(failures.is_empty(), "{failures:?}");
    assert_eq!(open(&b), ["s1"]);
    let failures = handle(
        &raw,
        &Edge {
            began: std::time::Instant::now(),
            resume: None,
            backend: &b,
            owner: "4242".into(),
            instance: String::new(),
            probe: &|_| Fact::Unknown,
            inbox: None,
        },
    );
    assert_eq!(
        failures.len(),
        1,
        "the daemon refuses the pair: {failures:?}"
    );
    assert!(
        failures[0].starts_with("notify.event: Invalid"),
        "{failures:?}"
    );
    assert_eq!(owner_in("", || "4242".into()), "", "so the hook sends none");
    assert_eq!(owner_in("host", || "4242".into()), "4242");
}

/// `jkb notify sessions` joins pages keeping one copy of a row that moved between them — the later one.
#[test]
fn a_row_repeated_across_pages_is_listed_once() {
    let row = |session: &str, pid: &str, seen_at: i64| jkb_api::ClaudeSession {
        session: session.into(),
        pid: pid.into(),
        instance: "h".into(),
        cwd: String::new(),
        started_at: None,
        start_source: None,
        seen_at,
        ended_at: None,
        end_reason: None,
        inbox: false,
    };
    let rows = keep_latest(vec![
        row("a", "1", 1),
        row("b", "1", 2),
        row("c", "1", 3),
        row("a", "1", 4),
        row("a", "2", 4),
    ]);
    let got: Vec<(&str, &str, i64)> = rows
        .iter()
        .map(|r| (r.session.as_str(), r.pid.as_str(), r.seen_at))
        .collect();
    assert_eq!(
        got,
        [("b", "1", 2), ("c", "1", 3), ("a", "1", 4), ("a", "2", 4)]
    );
}

/// An edge for an asked-for sweep (`jkb notify sweep`): no owner, no inbox, began now.
fn asked<'a>(backend: &'a dyn Backend, instance: &str, probe: &'a dyn Fn(u32) -> Fact) -> Edge<'a> {
    Edge {
        began: std::time::Instant::now(),
        resume: None,
        backend,
        owner: String::new(),
        instance: instance.into(),
        inbox: None,
        probe,
    }
}

/// Every row of the registry, as (session, pid, end reason), sorted.
fn registry(b: &dyn Backend) -> Vec<(String, String, Option<String>)> {
    let Response::ClaudeSessions { sessions, .. } = b
        .call(Request::SessionList {
            all: true,
            after: None,
        })
        .unwrap()
    else {
        panic!("expected sessions")
    };
    let mut rows: Vec<_> = sessions
        .into_iter()
        .map(|s| (s.session, s.pid, s.end_reason))
        .collect();
    rows.sort();
    rows
}

/// **The asked-for sweep** (`jkb notify sweep`, the session registry design): with no session
/// starting it exempts none, so a dead process of this instance is ended whatever its session — even
/// the one id the hook's own sweep would have spared — and it reports each session it ended. A live
/// process of this instance, another container's row and a pid-less row are never touched, and their
/// notifications stay up.
#[test]
fn an_asked_for_sweep_ends_this_instance_s_dead_rows_and_reports_them() {
    let b = backend();
    let me = "c7b8#pid:[2]/pid:[9]";
    register(&b, "dead", "10", me);
    register(&b, "new", "11", me);
    register(&b, "live", "20", me);
    register(&b, "elsewhere", "10", "d9e0#pid:[1]/pid:[1]");
    register(&b, "no-pid", "", me);
    post(&b, "dead", "10", me);
    post(&b, "live", "20", me);

    let probe = |pid| if pid == 20 { Fact::Yes } else { Fact::No };
    let swept = super::sweep(&asked(&b, me, &probe), None);
    assert!(swept.failures.is_empty(), "{:?}", swept.failures);
    let mut ended = swept.ended.clone();
    ended.sort();
    assert_eq!(
        ended,
        ["dead", "new"],
        "the dead rows of this instance, none exempt"
    );
    let gone = Some("gone".to_owned());
    assert_eq!(
        registry(&b),
        [
            ("dead".into(), "10".into(), gone.clone()),
            ("elsewhere".into(), "10".into(), None),
            ("live".into(), "20".into(), None),
            ("new".into(), "11".into(), gone),
            ("no-pid".into(), String::new(), None),
        ]
    );
    assert_eq!(
        open(&b),
        ["live"],
        "the dead session's notification comes down"
    );

    // The hook's sweep, at the start of "new", spares that one session: the exemption is the hook's.
    let b = backend();
    register(&b, "new", "11", me);
    let failures = handle(
        &session_start(),
        &Edge {
            began: std::time::Instant::now(),
            resume: None,
            backend: &b,
            owner: "30".into(),
            instance: me.into(),
            probe: &probe,
            inbox: None,
        },
    );
    assert!(failures.is_empty(), "{failures:?}");
    assert!(
        registry(&b).iter().all(|(_, _, r)| r.is_none()),
        "{:?}",
        registry(&b)
    );
}

/// A backend whose listed row ends by its own `SessionEnd` the moment the sweep has listed it: the
/// sweep's `session.gone` then finds no live row to end.
struct EndedMidSweep {
    inner: LocalBackend,
    fired: Cell<bool>,
}

impl Backend for EndedMidSweep {
    fn call(&self, request: Request) -> Result<Response, ApiError> {
        let listing = matches!(request, Request::SessionList { .. });
        let out = self.inner.call(request);
        if listing && !self.fired.replace(true) {
            self.inner
                .call(Request::SessionEnded {
                    session: "s1".into(),
                    reason: "prompt_input_exit".into(),
                    pid: "10".into(),
                    instance: "host".into(),
                })
                .unwrap();
        }
        out
    }
}

/// What the sweep reports is what the daemon ended, not what it asked: a row the compare-and-set
/// refuses — ended by its own process between the listing and the verdict — is not reported, and
/// keeps its own end reason. A row resumed under a new process in that window stays live, through
/// the new process's row.
#[test]
fn an_asked_for_sweep_reports_only_what_the_daemon_ended() {
    let inner = backend();
    register(&inner, "s1", "10", "host");
    let b = EndedMidSweep {
        inner,
        fired: Cell::new(false),
    };
    let swept = super::sweep(&asked(&b, "host", &|_| Fact::No), None);
    assert!(swept.failures.is_empty(), "{:?}", swept.failures);
    assert!(swept.ended.is_empty(), "{:?}", swept.ended);
    assert_eq!(
        registry(&b.inner),
        [(
            "s1".into(),
            "10".into(),
            Some("prompt_input_exit".to_owned())
        )]
    );

    let inner = backend();
    register(&inner, "s1", "10", "host");
    let b = RegistryResumedMidSweep {
        inner,
        fired: Cell::new(false),
    };
    let probe = |pid| if pid == 10 { Fact::No } else { Fact::Yes };
    let swept = super::sweep(&asked(&b, "host", &probe), None);
    assert!(swept.failures.is_empty(), "{:?}", swept.failures);
    assert_eq!(
        live_sessions(&b.inner),
        ["s1"],
        "the resumed process holds it"
    );
}

/// What `jkb notify sweep` prints: each session once, one per line, or `{"ended": [...]}`; nothing,
/// or an empty list, when it ended none.
#[test]
fn the_asked_for_sweep_prints_each_session_it_ended_once() {
    let swept = super::Swept {
        ended: vec!["a".into(), "b".into(), "a".into()],
        failures: Vec::new(),
    };
    assert_eq!(super::swept_text(&swept, false).unwrap(), "a\nb\n");
    assert_eq!(
        super::swept_text(&swept, true).unwrap(),
        "{\"ended\":[\"a\",\"b\"]}\n"
    );
    let none = super::Swept::default();
    assert_eq!(super::swept_text(&none, false).unwrap(), "");
    assert_eq!(super::swept_text(&none, true).unwrap(), "{\"ended\":[]}\n");
}

/// **What a session is called.** The main agent's prompt sends its first line, and its title — the
/// payload's `/rename` over the transcript's — after the event itself; a turn's end sends the title;
/// a subagent's prompt names nothing, and neither does a payload with nothing to say.
#[test]
fn a_prompt_sends_its_first_line_and_claudes_title_after_the_event() {
    let dir = tempfile::tempdir().unwrap();
    let transcript = dir.path().join("t.jsonl");
    std::fs::write(
        &transcript,
        "{\"type\":\"ai-title\",\"aiTitle\":\"Generated\",\"sessionId\":\"s1\"}\n",
    )
    .unwrap();
    let edge = |b: &'static Recorder| Edge {
        began: std::time::Instant::now(),
        resume: None,
        backend: b,
        owner: String::new(),
        instance: "host".into(),
        probe: &|_| Fact::Unknown,
        inbox: None,
    };
    let sent = |payload: serde_json::Value| {
        let b: &'static Recorder = Box::leak(Box::default());
        assert!(handle(&payload.to_string(), &edge(b)).is_empty());
        b.0.take()
    };
    let path = transcript.to_string_lossy().into_owned();

    let ops = sent(json!({
        "hook_event_name": "UserPromptSubmit", "session_id": "s1",
        "prompt": "\n  fix the lexer \nthen the parser", "transcript_path": path,
    }));
    assert_eq!(ops[0].op(), "notify.event", "the event goes first");
    assert_eq!(
        ops[1],
        Request::SessionObserve {
            session: "s1".into(),
            first_message: Some("fix the lexer".into()),
            claude_title: Some("Generated".into()),
        }
    );
    let ops = sent(json!({
        "hook_event_name": "UserPromptSubmit", "session_id": "s1", "prompt": "x",
        "session_title": "Renamed", "transcript_path": path,
    }));
    assert!(
        matches!(&ops[1], Request::SessionObserve { claude_title: Some(t), .. } if t == "Renamed"),
        "the payload's /rename wins: {ops:?}"
    );
    let ops = sent(json!({
        "hook_event_name": "Stop", "session_id": "s1", "transcript_path": path,
    }));
    assert!(
        matches!(
            &ops[1],
            Request::SessionObserve {
                first_message: None,
                claude_title: Some(_),
                ..
            }
        ),
        "{ops:?}"
    );
    let ops = sent(json!({
        "hook_event_name": "UserPromptSubmit", "session_id": "s1", "prompt": "sub work",
        "agent_id": "ag1", "transcript_path": path,
    }));
    assert_eq!(ops.len(), 1, "a subagent's prompt names nothing: {ops:?}");
    let ops = sent(json!({
        "hook_event_name": "Stop", "session_id": "s1",
        "transcript_path": dir.path().join("absent").to_string_lossy(),
    }));
    assert_eq!(ops.len(), 1, "nothing to say, nothing sent: {ops:?}");
    let ops = sent(json!({
        "hook_event_name": "PostToolUse", "session_id": "s1", "transcript_path": path,
    }));
    assert_eq!(ops.len(), 1, "a tool call is not about the name: {ops:?}");
}

/// The hook's naming reaches the store through the daemon's op: the first message once, the title
/// replaced.
#[test]
fn the_hook_records_the_first_message_once() {
    let db = Db::open_in_memory().unwrap();
    let b = LocalBackend::new(db.clone());
    let prompt = |text: &str| {
        json!({ "hook_event_name": "UserPromptSubmit", "session_id": "s1", "prompt": text })
            .to_string()
    };
    for text in ["the first", "the second"] {
        let failures = handle(
            &prompt(text),
            &Edge {
                began: std::time::Instant::now(),
                resume: None,
                backend: &b,
                owner: String::new(),
                instance: "host".into(),
                probe: &|_| Fact::Unknown,
                inbox: None,
            },
        );
        assert!(failures.is_empty(), "{failures:?}");
    }
    let names = db
        .read(|c| jkb_core::claude_session::names::get(c, "s1"))
        .unwrap();
    assert_eq!(names.first_message.as_deref(), Some("the first"));
}

/// Every request a hook sends, answered as an older daemon would answer anything: applied.
#[derive(Default)]
struct Recorder(std::cell::RefCell<Vec<Request>>);

impl Backend for Recorder {
    fn call(&self, request: Request) -> Result<Response, ApiError> {
        self.0.borrow_mut().push(request);
        Ok(Response::Applied {})
    }
}

/// A backend every call of which takes `delay`: a daemon far enough away that a sweep's budget covers
/// only a handful of round trips. Records each op, and each `session.list`'s `after`.
struct EveryCallSlow {
    inner: LocalBackend,
    delay: Duration,
    ops: std::cell::RefCell<Vec<&'static str>>,
    afters: std::cell::RefCell<Vec<Option<String>>>,
}

impl EveryCallSlow {
    fn new(inner: LocalBackend, delay: Duration) -> Self {
        Self {
            inner,
            delay,
            ops: std::cell::RefCell::default(),
            afters: std::cell::RefCell::default(),
        }
    }
}

impl Backend for EveryCallSlow {
    fn call(&self, request: Request) -> Result<Response, ApiError> {
        self.ops.borrow_mut().push(request.op());
        if let Request::SessionList { after, .. } = &request {
            self.afters.borrow_mut().push(after.clone());
        }
        std::thread::sleep(self.delay);
        self.inner.call(request)
    }
}

/// Registry rows written straight into `db`, each `(session, pid, instance, seen_at)`, in one
/// transaction — `session.started` would prune the whole table at every one of thousands.
fn seed(db: &Db, rows: impl Iterator<Item = (String, &'static str, &'static str, i64)>) {
    let rows: Vec<_> = rows.collect();
    db.write_txn("test", move |c, m| {
        for (session, pid, instance, seen_at) in &rows {
            let p = jkb_core::claude_session::Process {
                session,
                pid,
                instance,
            };
            jkb_core::claude_session::seen(c, m, &p, "/w", None, *seen_at)?;
        }
        Ok(())
    })
    .unwrap();
}

fn live_count(b: &dyn Backend) -> usize {
    let mut after = None;
    let mut n = 0;
    loop {
        let Response::ClaudeSessions { sessions, next } =
            b.call(Request::SessionList { all: false, after }).unwrap()
        else {
            panic!("expected sessions")
        };
        n += sessions.len();
        match next {
            Some(next) => after = Some(next),
            None => return n,
        }
    }
}

/// **The sweep finishes what it starts** — the registry the container was measured with: ten thousand
/// rows of earlier containers, which no sweep here can judge, sorted ahead of ten thousand provably
/// gone rows of this one, behind a daemon slow enough that one sweep's budget covers about ten round
/// trips. Every sweep that runs out of time leaves its place, the next resumes there, and the dead
/// rows are all ended in a bounded number of sweeps, a page per round trip. A sweep that began at the
/// first page every time spent its budget on the rows it cannot judge and never reached one it could.
#[test]
fn repeated_sweeps_over_ten_thousand_dead_rows_resume_and_converge() {
    let db = Db::open_in_memory().unwrap();
    let me = "c7b8#pid:[2]/pid:[2]";
    seed(
        &db,
        (0..10_000).map(|i| {
            (
                format!("elsewhere-{i:05}"),
                "10",
                "d9e0#pid:[1]/pid:[1]",
                1_000 + i,
            )
        }),
    );
    seed(
        &db,
        (0..10_000).map(|i| (format!("dead-{i:05}"), "10", me, 100_000 + i)),
    );
    let b = EveryCallSlow::new(LocalBackend::new(db), Duration::from_millis(100));
    let dir = tempfile::TempDir::new().unwrap();
    let cursor = dir.path().join("sweep.cursor");
    let mut ended = 0;
    let mut runs = 0;
    while ended < 10_000 {
        runs += 1;
        assert!(
            runs <= 12,
            "{ended} of 10000 ended after {} sweeps",
            runs - 1
        );
        let before = b.afters.borrow().len();
        let swept = super::sweep(
            &Edge {
                began: std::time::Instant::now(),
                resume: Some(cursor.clone()),
                ..asked(&b, me, &|_| Fact::No)
            },
            None,
        );
        for f in &swept.failures {
            assert!(
                f.ends_with(super::OUT_OF_TIME),
                "only the budget stops it: {f}"
            );
        }
        // A sweep that stopped early left its place, and the next lists from there first.
        if runs > 1 {
            assert!(
                b.afters.borrow()[before].is_some(),
                "sweep {runs} resumed, not from the first page"
            );
        }
        ended += swept.ended.len();
    }
    assert_eq!(ended, 10_000);
    assert_eq!(
        live_count(&b.inner),
        10_000,
        "only the rows it cannot judge are left"
    );
    assert!(
        !b.ops.borrow().contains(&"session.gone"),
        "a page's dead rows go in one session.gone_many"
    );
}

/// The listing is a circle: a sweep that resumed goes round to the first page at the last, and stops
/// at the page where it came in — so a sweep with the time for it judges every row, a dead row sorted
/// before the kept place included, and then leaves no place behind.
#[test]
fn a_resumed_sweep_goes_round_to_where_it_came_in() {
    let db = Db::open_in_memory().unwrap();
    let me = "c7b8#pid:[2]/pid:[2]";
    let cap = i64::try_from(jkb_core::claude_session::LIST_CAP).unwrap();
    // Three pages: the first holds a dead row; the sweep is told to resume after the first page.
    seed(&db, std::iter::once(("dead-early".to_owned(), "10", me, 1)));
    seed(
        &db,
        (2..=3 * cap).map(|i| (format!("elsewhere-{i:05}"), "10", "d9e0#pid:[1]/pid:[1]", i)),
    );
    let b = LocalBackend::new(db);
    let Response::ClaudeSessions {
        next: Some(first), ..
    } = b
        .call(Request::SessionList {
            all: false,
            after: None,
        })
        .unwrap()
    else {
        panic!("expected a page with more behind it")
    };
    let dir = tempfile::TempDir::new().unwrap();
    let cursor = dir.path().join("sweep.cursor");
    std::fs::write(&cursor, &first).unwrap();
    let slow = EveryCallSlow::new(b, Duration::ZERO);
    let swept = super::sweep(
        &Edge {
            resume: Some(cursor.clone()),
            ..asked(&slow, me, &|_| Fact::No)
        },
        None,
    );
    assert!(swept.failures.is_empty(), "{:?}", swept.failures);
    assert_eq!(swept.ended, ["dead-early"]);
    let afters = slow.afters.borrow();
    assert_eq!(
        afters.first(),
        Some(&Some(first.clone())),
        "it came in at the kept place"
    );
    assert_eq!(
        afters.len(),
        4,
        "pages 2 and 3, round to page 1, then page 2 again where it came in — and no further"
    );
    assert!(
        !cursor.exists(),
        "a sweep that went all the way round leaves no place"
    );
}

/// An older daemon refuses `session.gone_many` as a request it cannot read; the sweep then ends the
/// same rows one `session.gone` each, and goes on doing so for the rest of the sweep.
#[test]
fn a_daemon_without_session_gone_many_gets_one_session_gone_per_row() {
    struct Older(LocalBackend, std::cell::RefCell<Vec<&'static str>>);
    impl Backend for Older {
        fn call(&self, request: Request) -> Result<Response, ApiError> {
            self.1.borrow_mut().push(request.op());
            if matches!(request, Request::SessionGoneMany { .. }) {
                return Err(ApiError::with_code(
                    ErrorCode::BadRequest,
                    "unknown variant `session.gone_many`",
                ));
            }
            self.0.call(request)
        }
    }
    let b = Older(backend(), std::cell::RefCell::default());
    register(&b.0, "dead-1", "10", "host");
    register(&b.0, "dead-2", "11", "host");
    let swept = super::sweep(&asked(&b, "host", &|_| Fact::No), None);
    assert!(swept.failures.is_empty(), "{:?}", swept.failures);
    let mut ended = swept.ended.clone();
    ended.sort();
    assert_eq!(ended, ["dead-1", "dead-2"]);
    let ops = b.1.borrow();
    assert_eq!(ops.iter().filter(|o| **o == "session.gone_many").count(), 1);
    assert_eq!(ops.iter().filter(|o| **o == "session.gone").count(), 2);
}
