//! The Claude Code adapter behind the seam: its codec's payloads and reply bytes, its places, its
//! delivery and liveness, and the fake that drives the same vocabulary.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use jkb_fsm::Fact;
use jkb_types::harness::{
    AgentRef, AttentionKind, Decision, Delivery as _, DeliveryOutcome, EventCodec, Harness,
    HarnessEvent, HarnessId, Holder, HookEnv, HookReply, ParseError, ProcEntry, SessionLiveness,
    StartSource, ToolCall, ToolKind,
};
use proptest::prelude::*;
use serde_json::{json, Value};

use super::delivery::{self, InboxSocket, SOCKET_VAR, TOKEN_VAR};
use super::events::{Codec, SESSION_VAR};
use super::liveness::ProcessProbe;
use super::CLAUDE_CODE;
use crate::harness::fake::{FakeCodec, FakeHarness, FakePayload, Recorder, FAKE};

const SESSION: &str = "5f0c2a1e-7b7d-4c4e-9a63-2d1f0e8b9c11";

fn parse(p: &Value) -> Result<(jkb_types::harness::HookEnvelope, HarnessEvent), ParseError> {
    Codec.parse(p.to_string().as_bytes(), &HookEnv::default())
}

fn event(p: &Value) -> HarnessEvent {
    parse(p).unwrap().1
}

fn bash(command: &str) -> Value {
    json!({ "hook_event_name": "PreToolUse", "session_id": SESSION, "tool_name": "Bash",
            "tool_use_id": "tu1", "tool_input": { "command": command, "description": "d" } })
}

fn call(p: &Value) -> ToolCall {
    match event(p) {
        HarnessEvent::ToolBefore(c) | HarnessEvent::ToolDenied(c) => c,
        HarnessEvent::ToolAfter { call, .. } => call,
        other => panic!("not a tool event: {other:?}"),
    }
}

fn rendered(event: &HarnessEvent, reply: &HookReply) -> String {
    String::from_utf8(Codec.render(event, reply)).unwrap()
}

/// Every event jkb's hooks act on parses to its neutral event.
#[test]
fn each_payload_parses_to_its_event() {
    let base = |name: &str, extra: Value| {
        let mut p = json!({ "hook_event_name": name, "session_id": SESSION });
        for (k, v) in extra.as_object().unwrap() {
            p[k] = v.clone();
        }
        p
    };
    let agent = AgentRef {
        id: "ag1".into(),
        agent_type: Some("jkb-reviewer".into()),
        parent: None,
    };
    let cases = [
        (
            base("SessionStart", json!({ "source": "compact" })),
            HarnessEvent::SessionStarted {
                source: StartSource::Compact,
            },
        ),
        (
            base("SessionStart", json!({})),
            HarnessEvent::SessionStarted {
                source: StartSource::Other("unknown".into()),
            },
        ),
        (
            base("SessionEnd", json!({ "reason": "logout" })),
            HarnessEvent::SessionEnded {
                reason: "logout".into(),
            },
        ),
        (
            base("SessionEnd", json!({})),
            HarnessEvent::SessionEnded {
                reason: "unknown".into(),
            },
        ),
        (
            base(
                "UserPromptSubmit",
                json!({ "prompt": "\n  fix the build\nthen land" }),
            ),
            HarnessEvent::Prompt {
                first_line: Some("fix the build".into()),
            },
        ),
        (
            base(
                "SubagentStart",
                json!({ "agent_id": "ag1", "agent_type": "jkb-reviewer" }),
            ),
            HarnessEvent::AgentStarted(agent.clone()),
        ),
        (
            base(
                "SubagentStop",
                json!({ "agent_id": "ag1", "agent_type": "jkb-reviewer" }),
            ),
            HarnessEvent::AgentStopped {
                agent,
                r#final: true,
            },
        ),
        (
            base(
                "Notification",
                json!({ "notification_type": "permission_prompt", "message": "m" }),
            ),
            HarnessEvent::Attention {
                kind: AttentionKind::NeedsPermission,
                message: Some("m".into()),
            },
        ),
        (
            base(
                "Notification",
                json!({ "notification_type": "idle_prompt" }),
            ),
            HarnessEvent::Attention {
                kind: AttentionKind::Idle,
                message: None,
            },
        ),
        (base("Stop", json!({})), HarnessEvent::TurnEnded),
    ];
    for (payload, want) in cases {
        assert_eq!(event(&payload), want, "{payload}");
    }
}

/// A tool event carries the call: its id, its tool, what it does, and its input untouched.
#[test]
fn a_tool_payload_carries_its_call() {
    let c = call(&bash("jkb task show"));
    assert_eq!(c.id.as_deref(), Some("tu1"));
    assert_eq!(c.tool, "Bash");
    assert_eq!(
        c.kind,
        ToolKind::Shell {
            command: "jkb task show".into(),
            background: false
        }
    );
    assert_eq!(
        c.input,
        json!({ "command": "jkb task show", "description": "d" })
    );

    let mut bg = bash("sleep 1");
    bg["tool_input"]["run_in_background"] = json!(true);
    let background =
        |p: &Value| matches!(call(p).kind, ToolKind::Shell { background, .. } if background);
    assert!(background(&bg));
    // Only a literal `true` asks for the background.
    bg["tool_input"]["run_in_background"] = json!("true");
    assert!(!background(&bg));

    let tool = |name: &str, input: Value| {
        let p = json!({ "hook_event_name": "PostToolUse", "session_id": SESSION,
                        "tool_name": name, "tool_input": input });
        call(&p).kind
    };
    assert_eq!(
        tool("Write", json!({ "file_path": "/a/b.rs" })),
        ToolKind::Edit {
            paths: vec![PathBuf::from("/a/b.rs")]
        }
    );
    assert_eq!(
        tool("NotebookEdit", json!({ "notebook_path": "/n.ipynb" })),
        ToolKind::Edit {
            paths: vec![PathBuf::from("/n.ipynb")]
        }
    );
    assert_eq!(tool("Read", json!({ "file_path": "/a" })), ToolKind::Read);
    assert_eq!(
        tool(
            "Task",
            json!({ "subagent_type": "jkb-implementer", "run_in_background": true })
        ),
        ToolKind::Spawn {
            agent_type: Some("jkb-implementer".into()),
            background: true
        }
    );
    assert_eq!(
        tool("WebFetch", json!({})),
        ToolKind::Other("WebFetch".into())
    );

    let failed = json!({ "hook_event_name": "PostToolUseFailure", "session_id": SESSION,
                         "tool_name": "Edit" });
    assert!(matches!(
        event(&failed),
        HarnessEvent::ToolAfter { failed: true, .. }
    ));
    let denied = json!({ "hook_event_name": "PermissionDenied", "session_id": SESSION,
                         "tool_name": "Bash", "tool_input": { "command": "ls" } });
    assert!(matches!(event(&denied), HarnessEvent::ToolDenied(_)));
}

/// What a payload cannot say is an error naming what is missing, never a guess.
#[test]
fn an_unreadable_payload_is_an_error_that_says_why() {
    let raw = |b: &[u8]| Codec.parse(b, &HookEnv::default()).unwrap_err();
    assert!(matches!(raw(b"not json"), ParseError::Unreadable(_)));
    assert!(matches!(raw(b"[1]"), ParseError::Unreadable(_)));
    assert_eq!(
        parse(&json!({ "session_id": SESSION })).unwrap_err(),
        ParseError::NoEvent
    );
    // The file-edit hook's session-less payload: the caller handles it, not the codec.
    assert_eq!(
        parse(&json!({ "hook_event_name": "PreToolUse", "session_id": "" })).unwrap_err(),
        ParseError::NoSession
    );
    assert_eq!(
        parse(&json!({ "hook_event_name": "SubagentStop", "session_id": SESSION })).unwrap_err(),
        ParseError::Missing {
            event: "SubagentStop".into(),
            field: "agent_id"
        }
    );
    assert_eq!(
        parse(&json!({ "hook_event_name": "PreCompact", "session_id": SESSION })).unwrap_err(),
        ParseError::Unhandled("PreCompact".into())
    );
}

fn procs(rows: &[(u32, u32, &str)]) -> BTreeMap<u32, ProcEntry> {
    rows.iter()
        .map(|&(pid, ppid, comm)| {
            (
                pid,
                ProcEntry {
                    ppid,
                    comm: comm.to_owned(),
                    exe: None,
                },
            )
        })
        .collect()
}

/// The envelope: the session under Claude Code's id, the subagent, the cwd, the `claude` process
/// above the hook's shells, and the inbox from the two variables.
#[test]
fn the_envelope_names_the_session_its_holder_and_its_inbox() {
    let p = json!({ "hook_event_name": "PostToolUse", "session_id": SESSION, "agent_id": "ag1",
                    "agent_type": "t", "cwd": "/w", "tool_name": "Read" });
    let env = HookEnv {
        vars: [
            (SOCKET_VAR.to_owned(), "/s.sock".to_owned()),
            (TOKEN_VAR.to_owned(), "tok".to_owned()),
            ("JKB_HOOK_OWNER".to_owned(), "100".to_owned()),
        ]
        .into(),
        instance: "h#b/pid:[1]".into(),
        container: true,
        pid: 300,
        parent: 200,
        // claude → sh → jkb: the managed attest hook's chain in the dev container.
        procs: procs(&[(100, 1, "claude"), (200, 100, "sh")]),
    };
    let (e, _) = Codec.parse(p.to_string().as_bytes(), &env).unwrap();
    assert_eq!(e.session.harness, HarnessId::new("claude-code"));
    assert_eq!(e.session.session, SESSION);
    assert_eq!(e.agent.as_ref().map(|a| a.id.as_str()), Some("ag1"));
    assert_eq!(e.cwd, Some(PathBuf::from("/w")));
    assert_eq!(
        e.holder,
        Some(Holder::Process {
            pid: 100,
            instance: "h#b/pid:[1]".into()
        })
    );
    let inbox = delivery::inbox_target(&e.delivery.unwrap()).unwrap();
    assert_eq!(
        (inbox.socket.as_str(), inbox.token.as_str()),
        ("/s.sock", "tok")
    );
    let envelope = |env: &HookEnv| Codec.parse(p.to_string().as_bytes(), env).unwrap().0;

    // No instance names no holder: a pid means nothing without where it is.
    let nowhere = HookEnv {
        instance: String::new(),
        ..env.clone()
    };
    assert_eq!(envelope(&nowhere).holder, None);
    // One variable without the other is no inbox.
    let mut half = env.clone();
    half.vars.remove(TOKEN_VAR);
    assert_eq!(envelope(&half).delivery, None);
    // Not claude above the shells: no holder (on Linux, where the walk is what names one).
    if cfg!(target_os = "linux") {
        let other = HookEnv {
            procs: procs(&[(100, 1, "node"), (200, 100, "sh")]),
            ..env
        };
        assert_eq!(envelope(&other).holder, None);
    }
}

/// `jkb attest hook`'s answers, byte for byte (`rbac_cli.rs`: `pre_tool_use`, `refuse_background`,
/// `context_output`, printed by `emit` with one newline): the codec renders the same bytes.
#[test]
fn a_reply_renders_the_bytes_the_attest_hook_prints() {
    let before = event(&bash("jkb task show"));
    let token = format!("{}abc-1_2", jkb_api::rbac::TICKET_PREFIX);
    let env = vec![(crate::remote::ATTEST_VAR.to_owned(), token.clone())];
    let rewritten = format!(
        "export {}={token}; jkb task show",
        crate::remote::ATTEST_VAR
    );
    let with = |decision: Option<Decision>| {
        rendered(
            &before,
            &HookReply::ShellEnv {
                env: env.clone(),
                decision,
            },
        )
    };
    let expect = |decision: Option<&str>| {
        let mut out = json!({
            "hookEventName": "PreToolUse",
            "updatedInput": { "command": rewritten, "description": "d" },
        });
        if let Some(d) = decision {
            out["permissionDecision"] = json!(d);
        }
        format!("{}\n", json!({ "hookSpecificOutput": out }))
    };
    assert_eq!(with(Some(Decision::Allow)), expect(Some("allow")));
    assert_eq!(
        with(Some(Decision::Ask { reason: None })),
        expect(Some("ask"))
    );
    assert_eq!(with(None), expect(None));

    let why = "A subagent may not run a command in the background";
    assert_eq!(
        rendered(
            &before,
            &HookReply::Decide(Decision::Deny { reason: why.into() })
        ),
        format!(
            "{}\n",
            json!({ "hookSpecificOutput": { "hookEventName": "PreToolUse",
                    "permissionDecision": "deny", "permissionDecisionReason": why } })
        )
    );

    for (payload, name) in [
        (
            json!({ "hook_event_name": "SessionStart", "session_id": SESSION }),
            "SessionStart",
        ),
        (
            json!({ "hook_event_name": "UserPromptSubmit", "session_id": SESSION }),
            "UserPromptSubmit",
        ),
        (
            json!({ "hook_event_name": "PostToolUse", "session_id": SESSION, "tool_name": "Read" }),
            "PostToolUse",
        ),
        (
            json!({ "hook_event_name": "PostToolUseFailure", "session_id": SESSION,
                    "tool_name": "Edit" }),
            "PostToolUseFailure",
        ),
    ] {
        assert_eq!(
            rendered(&event(&payload), &HookReply::Context("results".into())),
            format!(
                "{}\n",
                json!({ "hookSpecificOutput": { "hookEventName": name,
                        "additionalContext": "results" } })
            ),
            "{name}"
        );
    }
}

/// `Pass` is empty stdout, which Claude Code reads as no opinion; so is a reply the event did not
/// ask for, and a rewrite jkb could not write soundly.
#[test]
fn pass_and_a_reply_the_event_did_not_ask_for_render_nothing() {
    let before = event(&bash("ls"));
    let events = [
        before.clone(),
        HarnessEvent::TurnEnded,
        HarnessEvent::SessionEnded { reason: "x".into() },
        HarnessEvent::AgentStarted(AgentRef {
            id: "a".into(),
            agent_type: None,
            parent: None,
        }),
    ];
    for e in &events {
        assert!(Codec.render(e, &HookReply::Pass).is_empty(), "{e:?}");
    }
    let deny = HookReply::Decide(Decision::Deny { reason: "r".into() });
    assert!(Codec.render(&HarnessEvent::TurnEnded, &deny).is_empty());
    assert!(Codec
        .render(&HarnessEvent::TurnEnded, &HookReply::Context("c".into()))
        .is_empty());
    // A rewrite of a call that is not a shell command, or with a name that is not a variable's.
    let write = json!({ "hook_event_name": "PreToolUse", "session_id": SESSION,
                        "tool_name": "Write", "tool_input": { "file_path": "/a" } });
    let write = event(&write);
    let env = |k: &str| HookReply::ShellEnv {
        env: vec![(k.to_owned(), "v".to_owned())],
        decision: Some(Decision::Allow),
    };
    assert!(Codec.render(&write, &env("K")).is_empty());
    for bad in ["", "1A", "A-B", "A B", "A;rm"] {
        assert!(Codec.render(&before, &env(bad)).is_empty(), "{bad:?}");
    }
}

/// A value that is not one plain word is single-quoted, so the line runs what jkb vouched for.
#[test]
fn a_shell_env_value_is_one_shell_word() {
    let before = event(&bash("ls"));
    let out = rendered(
        &before,
        &HookReply::ShellEnv {
            env: vec![("A".into(), "x y'z".into()), ("B".into(), "t_1".into())],
            decision: None,
        },
    );
    let v: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(
        v["hookSpecificOutput"]["updatedInput"]["command"],
        r"export A='x y'\''z' B=t_1; ls"
    );
}

/// A `jkb` command finds its session in the variable Claude Code sets, when it is a session id.
#[test]
fn the_caller_s_session_is_the_session_variable() {
    let env = |v: &str| HookEnv {
        vars: [(SESSION_VAR.to_owned(), v.to_owned())].into(),
        ..HookEnv::default()
    };
    assert_eq!(
        Codec.caller_session_from_env(&env(SESSION)).as_deref(),
        Some(SESSION)
    );
    assert_eq!(Codec.caller_session_from_env(&env("")), None);
    assert_eq!(Codec.caller_session_from_env(&env("a b")), None);
    assert_eq!(Codec.caller_session_from_env(&HookEnv::default()), None);
}

fn json_value() -> impl Strategy<Value = Value> {
    let leaf = prop_oneof![
        Just(Value::Null),
        any::<bool>().prop_map(Value::Bool),
        any::<i64>().prop_map(|n| json!(n)),
        "[a-zA-Z_]{0,12}".prop_map(Value::String),
        prop_oneof![
            Just("PreToolUse"),
            Just("PostToolUse"),
            Just("SubagentStop"),
            Just("SessionStart"),
            Just("Bash"),
        ]
        .prop_map(|s| Value::String(s.to_owned())),
    ];
    leaf.prop_recursive(4, 32, 6, |inner| {
        prop_oneof![
            prop::collection::vec(inner.clone(), 0..4).prop_map(Value::Array),
            prop::collection::btree_map(
                prop_oneof![
                    Just("hook_event_name".to_owned()),
                    Just("session_id".to_owned()),
                    Just("tool_name".to_owned()),
                    Just("tool_input".to_owned()),
                    Just("command".to_owned()),
                    Just("agent_id".to_owned()),
                    "[a-z_]{1,8}",
                ],
                inner,
                0..6
            )
            .prop_map(|m| Value::Object(m.into_iter().collect())),
        ]
    })
}

proptest! {
    /// Whatever arrives on stdin, parsing answers; it never panics.
    #[test]
    fn parse_never_panics(v in json_value(), bytes in prop::collection::vec(any::<u8>(), 0..64)) {
        let _ = Codec.parse(v.to_string().as_bytes(), &HookEnv::default());
        let _ = Codec.parse(&bytes, &HookEnv::default());
        if let Ok((_, e)) = Codec.parse(v.to_string().as_bytes(), &HookEnv::default()) {
            let _ = Codec.render(&e, &HookReply::Context("c".into()));
            let _ = Codec.render(&e, &HookReply::ShellEnv {
                env: vec![("K".into(), "v".into())],
                decision: Some(Decision::Allow),
            });
        }
    }
}

/// Claude Code's places are the paths jkb's hooks and sweeps use today.
#[test]
fn the_places_are_claude_code_s() {
    let w = CLAUDE_CODE.workspace();
    assert_eq!(
        w.agent_worktree_root(Path::new("/r")),
        Some(PathBuf::from("/r/.claude/worktrees"))
    );
    assert_eq!(
        w.edit_allow_roots(Path::new("/h")),
        vec![
            PathBuf::from("/h/.jkb/claude-memory"),
            PathBuf::from("/h/.claude/plans")
        ]
    );
    // The scratch root is the one the shared-TMPDIR rule names (scratch.rs `tmp_root`).
    if let Some(root) = crate::scratch::tmp_root() {
        use std::os::unix::fs::MetadataExt as _;
        let uid = std::fs::metadata("/proc/self").unwrap().uid();
        assert_eq!(w.scratch_root(uid), Some(root));
    }
}

/// A delivery target round-trips an inbox, and a post reaches the socket as the forwarder's does.
#[test]
fn the_inbox_socket_delivers_the_auth_line_and_the_body() {
    use std::io::Read as _;
    let dir = tempfile::tempdir().unwrap();
    let sock = dir.path().join("s.sock");
    // Where Unix sockets cannot be made (some sandboxes), there is nothing to post to.
    let Ok(listener) = std::os::unix::net::UnixListener::bind(&sock) else {
        return;
    };
    let t = jkb_api::exec::InboxTarget {
        socket: sock.to_string_lossy().into_owned(),
        token: "tok".into(),
    };
    let target = delivery::target(&t);
    assert_eq!(delivery::inbox_target(&target).unwrap().socket, t.socket);
    assert_eq!(
        InboxSocket.deliver(&target, "hello"),
        DeliveryOutcome::Delivered
    );
    let mut got = Vec::new();
    listener.accept().unwrap().0.read_to_end(&mut got).unwrap();
    let mut want = delivery::auth_line("tok");
    want.extend(delivery::inbox_body("hello"));
    assert_eq!(got, want);

    // Nothing listening, and a target of the wrong shape: unreachable, the token never named.
    drop(listener);
    std::fs::remove_file(&sock).unwrap();
    match InboxSocket.deliver(&target, "hello") {
        DeliveryOutcome::Unreachable(why) => assert!(!why.contains("tok"), "{why}"),
        other => panic!("{other:?}"),
    }
    let bad = jkb_types::harness::DeliveryTarget::new(json!({ "socket": "/s" }));
    assert!(matches!(
        InboxSocket.deliver(&bad, "hello"),
        DeliveryOutcome::Unreachable(_)
    ));
}

/// A process holder is judged as the sweep judges a registry row; a server holder never is.
#[test]
fn liveness_proves_only_what_the_sweep_proves() {
    let p = |instance: &str| Holder::Process {
        pid: 4_000_000,
        instance: instance.into(),
    };
    // Another boot of this container: every process of it is gone.
    assert_eq!(ProcessProbe.probe(&p("h#b1/ns1"), "h#b2/ns2"), Fact::No);
    // Another host, or a record with no instance: nothing here can say.
    assert_eq!(ProcessProbe.probe(&p("other#b1"), "h#b2"), Fact::Unknown);
    assert_eq!(ProcessProbe.probe(&p(""), "h#b2"), Fact::Unknown);
    let server = Holder::Server {
        endpoint: "http://x".into(),
        instance: "h#b2".into(),
    };
    assert_eq!(ProcessProbe.probe(&server, "h#b2"), Fact::Unknown);
}

#[test]
fn claude_code_is_found_by_its_id_and_has_its_capabilities() {
    let h = crate::harness::by_id(&HarnessId::new("claude-code")).unwrap();
    assert_eq!(h.id(), HarnessId::new("claude-code"));
    assert_eq!(h.display_name(), "Claude Code");
    assert!(h.liveness().is_some());
    assert!(h.delivery().is_some());
    assert!(h.activity_feed().is_some());
    assert!(crate::harness::by_id(&HarnessId::new("other")).is_none());
}

/// The same logical events reach the same neutral vocabulary through either codec: a Claude Code
/// payload and the fake's payload for it parse to one event and envelope (bar the harness id), and
/// a reply the fake renders reads back as the reply it was. This is what keeps flows written
/// against the vocabulary from depending on Claude Code's formats.
#[test]
fn claude_code_and_the_fake_land_on_the_same_vocabulary() {
    let payloads = [
        json!({ "hook_event_name": "SessionStart", "session_id": SESSION, "source": "resume",
                "cwd": "/w" }),
        json!({ "hook_event_name": "UserPromptSubmit", "session_id": SESSION, "prompt": "hi" }),
        bash("jkb task show"),
        json!({ "hook_event_name": "PostToolUse", "session_id": SESSION, "agent_id": "ag1",
                "tool_name": "SubagentHandback", "tool_input": {} }),
        json!({ "hook_event_name": "SubagentStop", "session_id": SESSION, "agent_id": "ag1" }),
        json!({ "hook_event_name": "SessionEnd", "session_id": SESSION, "reason": "exit" }),
    ];
    for p in payloads {
        let (claude, e) = parse(&p).unwrap();
        let fake_payload = FakePayload {
            session: claude.session.session.clone(),
            agent: claude.agent.clone(),
            cwd: claude.cwd.clone(),
            server: None,
            delivery: None,
            event: e.clone(),
        };
        let raw = serde_json::to_vec(&fake_payload).unwrap();
        let (fake, fe) = FakeCodec.parse(&raw, &HookEnv::default()).unwrap();
        assert_eq!(fe, e, "{p}");
        assert_eq!(fake.session.harness, HarnessId::new(FAKE));
        assert_eq!(fake.session.session, claude.session.session);
        assert_eq!((fake.agent, fake.cwd), (claude.agent, claude.cwd));
    }
    let reply = HookReply::Context("c".into());
    let bytes = FakeCodec.render(&HarnessEvent::TurnEnded, &reply);
    assert_eq!(serde_json::from_slice::<HookReply>(&bytes).unwrap(), reply);
    assert!(FakeCodec
        .render(&HarnessEvent::TurnEnded, &HookReply::Pass)
        .is_empty());
}

/// Without a capability the fake says so, and with one it is the one it was given.
#[test]
fn the_fake_s_capabilities_are_the_ones_it_was_given() {
    let bare = FakeHarness::default();
    assert!(bare.delivery().is_none() && bare.liveness().is_none());
    let root = bare.workspace().agent_worktree_root(Path::new("/r"));
    assert!(root.is_none());
    let full = FakeHarness::full();
    assert_eq!(
        full.workspace().agent_worktree_root(Path::new("/r")),
        Some(PathBuf::from("/r/.fake/worktrees"))
    );
    let refusing = FakeHarness {
        delivery: Some(Recorder {
            refuse: Some("busy".into()),
            ..Recorder::default()
        }),
        ..FakeHarness::default()
    };
    let t = jkb_types::harness::DeliveryTarget::new(json!({}));
    assert_eq!(
        refusing.delivery().unwrap().deliver(&t, "m"),
        DeliveryOutcome::Refused("busy".into())
    );
}
