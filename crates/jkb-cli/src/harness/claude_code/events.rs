//! Claude Code's hook payloads and replies: a payload is a JSON object on stdin, its event named by
//! `hook_event_name`; a reply is a JSON object on stdout under `hookSpecificOutput`, and empty stdout
//! is "no opinion".
//!
//! The bytes a reply renders to are the bytes `jkb attest hook` prints today (`rbac_cli.rs`:
//! `pre_tool_use`, `context_output`, `refuse_background`; the scratch, worktree and edit-hook
//! denials): this module's golden tests hold the two to one another, so moving a hook onto the codec
//! changes no byte the harness reads.

use std::path::PathBuf;

use jkb_types::harness::{
    AgentRef, AttentionKind, Decision, DeliveryTarget, EventCodec, HarnessEvent, Holder, HookEnv,
    HookEnvelope, HookReply, ParseError, SessionRef, StartSource, ToolCall, ToolKind,
};
use serde_json::{json, Map, Value};

use super::delivery::{SOCKET_VAR, TOKEN_VAR};
use super::holder::{claude_ancestor, owner_from, HOOK_OWNER_VAR};

/// The variable Claude Code sets to the session id in every process it starts.
pub const SESSION_VAR: &str = "CLAUDE_CODE_SESSION_ID";

/// The tool that runs a shell command.
const SHELL_TOOL: &str = "Bash";
/// The tools that write a file, and the input field naming it.
const EDIT_TOOLS: &[(&str, &str)] = &[
    ("Edit", "file_path"),
    ("MultiEdit", "file_path"),
    ("Write", "file_path"),
    ("NotebookEdit", "notebook_path"),
];
/// The tools that only read.
const READ_TOOLS: &[&str] = &["Read", "Glob", "Grep", "LS"];
/// The tools that start a subagent.
const SPAWN_TOOLS: &[&str] = &["Task", "Agent"];

/// Claude Code's codec.
pub struct Codec;

impl EventCodec for Codec {
    fn parse(&self, raw: &[u8], env: &HookEnv) -> Result<(HookEnvelope, HarnessEvent), ParseError> {
        let p: Value =
            serde_json::from_slice(raw).map_err(|e| ParseError::Unreadable(e.to_string()))?;
        if !p.is_object() {
            return Err(ParseError::Unreadable("not a JSON object".to_owned()));
        }
        let name = text(&p, "hook_event_name").ok_or(ParseError::NoEvent)?;
        let session = text(&p, "session_id").ok_or(ParseError::NoSession)?;
        let agent = text(&p, "agent_id").map(|id| AgentRef {
            id,
            agent_type: text(&p, "agent_type"),
            parent: None,
        });
        let event = event(&name, &p, agent.as_ref())?;
        let envelope = HookEnvelope {
            session: SessionRef {
                harness: super::id(),
                session,
            },
            agent,
            cwd: text(&p, "cwd").map(PathBuf::from),
            holder: holder(env),
            delivery: delivery(env),
        };
        Ok((envelope, event))
    }

    fn render(&self, event: &HarnessEvent, reply: &HookReply) -> Vec<u8> {
        // `Pass`, and any reply the event did not ask for, fall to the last arm: nothing.
        let out = match (event, reply) {
            (HarnessEvent::ToolBefore(_), HookReply::Decide(d)) => Some(pre_tool_use(d)),
            (HarnessEvent::ToolBefore(call), HookReply::ShellEnv { env, decision }) => {
                shell_env(call, env, decision.as_ref())
            }
            (_, HookReply::Context(c)) => context_event(event).map(|name| {
                json!({ "hookSpecificOutput": { "hookEventName": name, "additionalContext": c } })
            }),
            _ => None,
        };
        out.map_or_else(Vec::new, |v| format!("{v}\n").into_bytes())
    }

    fn caller_session_from_env(&self, env: &HookEnv) -> Option<String> {
        env.vars
            .get(SESSION_VAR)
            .filter(|s| jkb_types::is_session_id(s))
            .cloned()
    }
}

/// A non-empty string field of `v`.
fn text(v: &Value, k: &str) -> Option<String> {
    v.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The event `name` says, read from the payload `p`.
fn event(name: &str, p: &Value, agent: Option<&AgentRef>) -> Result<HarnessEvent, ParseError> {
    let missing = |field| ParseError::Missing {
        event: name.to_owned(),
        field,
    };
    Ok(match name {
        "SessionStart" => HarnessEvent::SessionStarted {
            source: match text(p, "source").as_deref() {
                Some("startup") => StartSource::Startup,
                Some("resume") => StartSource::Resume,
                Some("clear") => StartSource::Clear,
                Some("compact") => StartSource::Compact,
                Some(other) => StartSource::Other(other.to_owned()),
                None => StartSource::Other("unknown".to_owned()),
            },
        },
        "SessionEnd" => HarnessEvent::SessionEnded {
            reason: text(p, "reason").unwrap_or_else(|| "unknown".to_owned()),
        },
        "UserPromptSubmit" => HarnessEvent::Prompt {
            first_line: text(p, "prompt")
                .and_then(|t| jkb_core::claude_session::names::one_line(&t)),
        },
        "PreToolUse" => HarnessEvent::ToolBefore(tool_call(p)),
        "PostToolUse" => HarnessEvent::ToolAfter {
            call: tool_call(p),
            failed: false,
        },
        "PostToolUseFailure" => HarnessEvent::ToolAfter {
            call: tool_call(p),
            failed: true,
        },
        "PermissionDenied" => HarnessEvent::ToolDenied(tool_call(p)),
        "SubagentStart" => HarnessEvent::AgentStarted(agent.ok_or(missing("agent_id"))?.clone()),
        // A Claude Code subagent that stops has ended: it is never resumed.
        "SubagentStop" => HarnessEvent::AgentStopped {
            agent: agent.ok_or(missing("agent_id"))?.clone(),
            r#final: true,
        },
        // `notification_type` per Claude Code's hooks reference; any other value is kept as said.
        "Notification" => HarnessEvent::Attention {
            kind: match text(p, "notification_type").as_deref() {
                Some("permission_prompt") => AttentionKind::NeedsPermission,
                Some("idle_prompt") => AttentionKind::Idle,
                Some(other) => AttentionKind::Other(other.to_owned()),
                None => AttentionKind::Other("unknown".to_owned()),
            },
            message: text(p, "message"),
        },
        "Stop" => HarnessEvent::TurnEnded,
        other => return Err(ParseError::Unhandled(other.to_owned())),
    })
}

/// The tool call a tool event's payload names.
fn tool_call(p: &Value) -> ToolCall {
    let tool = text(p, "tool_name").unwrap_or_default();
    let input = p.get("tool_input").cloned().unwrap_or(Value::Null);
    let background = input["run_in_background"].as_bool() == Some(true);
    let kind = if tool == SHELL_TOOL {
        ToolKind::Shell {
            command: input["command"].as_str().unwrap_or_default().to_owned(),
            background,
        }
    } else if let Some((_, field)) = EDIT_TOOLS.iter().find(|(t, _)| *t == tool) {
        ToolKind::Edit {
            paths: input[*field]
                .as_str()
                .map(PathBuf::from)
                .into_iter()
                .collect(),
        }
    } else if READ_TOOLS.contains(&tool.as_str()) {
        ToolKind::Read
    } else if SPAWN_TOOLS.contains(&tool.as_str()) {
        ToolKind::Spawn {
            agent_type: text(&input, "subagent_type"),
            background,
        }
    } else {
        ToolKind::Other(tool.clone())
    };
    ToolCall {
        id: text(p, "tool_use_id"),
        tool,
        kind,
        input,
    }
}

/// The `claude` process holding the session, where the instance names a place a pid means
/// something: on Linux the first non-shell above the hook ([`claude_ancestor`]), elsewhere the
/// shim's handed-over owner ([`owner_from`]).
fn holder(env: &HookEnv) -> Option<Holder> {
    if env.instance.is_empty() {
        return None;
    }
    let pid = if cfg!(target_os = "linux") {
        claude_ancestor(env.parent, &|pid| env.procs.get(&pid).cloned())
    } else {
        let raw = env.vars.get(HOOK_OWNER_VAR).map_or("", |v| v.trim());
        owner_from(raw, env.parent, env.pid).parse().ok()
    }?;
    Some(Holder::Process {
        pid,
        instance: env.instance.clone(),
    })
}

/// The session's inbox socket: both variables, or none.
fn delivery(env: &HookEnv) -> Option<DeliveryTarget> {
    let var = |k: &str| env.vars.get(k).filter(|v| !v.is_empty()).cloned();
    Some(DeliveryTarget::new(
        json!({ "socket": var(SOCKET_VAR)?, "token": var(TOKEN_VAR)? }),
    ))
}

/// The hook event a context reply answers, for the events whose reply can carry one.
fn context_event(event: &HarnessEvent) -> Option<&'static str> {
    match event {
        HarnessEvent::SessionStarted { .. } => Some("SessionStart"),
        HarnessEvent::Prompt { .. } => Some("UserPromptSubmit"),
        HarnessEvent::ToolAfter { failed: false, .. } => Some("PostToolUse"),
        HarnessEvent::ToolAfter { failed: true, .. } => Some("PostToolUseFailure"),
        _ => None,
    }
}

/// A `PreToolUse` answer that is a verdict alone.
fn pre_tool_use(d: &Decision) -> Value {
    let mut out = Map::new();
    out.insert("hookEventName".into(), json!("PreToolUse"));
    add_decision(&mut out, Some(d));
    json!({ "hookSpecificOutput": out })
}

fn add_decision(out: &mut Map<String, Value>, d: Option<&Decision>) {
    let (word, reason) = match d {
        None => return,
        Some(Decision::Allow) => ("allow", None),
        Some(Decision::Deny { reason }) => ("deny", Some(reason.as_str())),
        Some(Decision::Ask { reason }) => ("ask", reason.as_deref()),
    };
    out.insert("permissionDecision".into(), json!(word));
    if let Some(r) = reason {
        out.insert("permissionDecisionReason".into(), json!(r));
    }
}

/// The `PreToolUse` answer that adds `env` to a shell call: its command prefixed with one
/// `export K=V …; `, every other input field kept. Nothing for a call that is not a shell command,
/// or a name that is not a shell variable's (a line jkb could not vouch for is not written); a
/// value outside the plain set is single-quoted.
fn shell_env(call: &ToolCall, env: &[(String, String)], d: Option<&Decision>) -> Option<Value> {
    let ToolKind::Shell { command, .. } = &call.kind else {
        return None;
    };
    if env.is_empty() {
        return d.map(pre_tool_use);
    }
    let mut assigns = Vec::with_capacity(env.len());
    for (k, v) in env {
        if !is_var_name(k) {
            return None;
        }
        assigns.push(format!("{k}={}", quoted(v)));
    }
    let mut input = call.input.clone();
    if !input.is_object() {
        input = json!({});
    }
    input["command"] = json!(format!("export {}; {command}", assigns.join(" ")));
    let mut out = Map::new();
    out.insert("hookEventName".into(), json!("PreToolUse"));
    out.insert("updatedInput".into(), input);
    add_decision(&mut out, d);
    Some(json!({ "hookSpecificOutput": out }))
}

fn is_var_name(k: &str) -> bool {
    let mut chars = k.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `v` as one shell word: as it is when every character is plain, else single-quoted.
fn quoted(v: &str) -> String {
    let plain = !v.is_empty()
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || "_-./:@%+,".contains(c));
    if plain {
        v.to_owned()
    } else {
        format!("'{}'", v.replace('\'', r"'\''"))
    }
}
