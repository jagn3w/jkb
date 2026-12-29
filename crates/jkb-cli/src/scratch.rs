//! Per-agent scratch directories: **a subagent's own files live in `$TMPDIR/agents/<agent_id>/`.**
//!
//! Every sandboxed command of every agent in the dev container gets the same `TMPDIR`
//! (`/tmp/claude-<uid>`, which Claude Code's Linux sandbox sets), and the harness's scratchpad is per
//! SESSION, so a coordinator's subagents share that too. Agents writing fixed names there overwrote
//! each other's files. So the rule has one function, [`scratch_dir`], which three places read:
//!
//! - the attest hook denies a subagent's call that names the shared directory anywhere but its own
//!   ([`refuse_shared_tmp`]): a Bash command naming `$TMPDIR`, `${TMPDIR}` or the directory itself,
//!   or a file tool writing under it;
//! - `jkb role whoami` prints the caller's `scratch:` directory and creates it;
//! - the worker templates tell each agent to run it and keep its files there.
//!
//! The main agent is exempt, as for the background refusal: its scratch directory is the shared one.
//! Implicit users of `TMPDIR` (`mktemp`, cargo, a test harness) never name it and are untouched, and
//! nothing overrides `TMPDIR` itself.

use std::path::{Component, Path, PathBuf};

use serde_json::{json, Value};

/// `/tmp/claude-<uid>`: the `TMPDIR` Claude Code's Linux sandbox gives every sandboxed command, for
/// this process's uid — read from `/proc/self`'s owner, so no libc call (and no `unsafe`) is needed.
/// `None` where there is no `/proc` (macOS, whose sandbox puts `TMPDIR` elsewhere): the rule then
/// has nothing to name, and the hook fails open.
#[must_use]
pub fn tmp_root() -> Option<PathBuf> {
    use std::os::unix::fs::MetadataExt as _;
    let uid = std::fs::metadata("/proc/self").ok()?.uid();
    Some(PathBuf::from(format!("/tmp/claude-{uid}")))
}

/// The agent's own directory under `tmp_root`: `<tmp_root>/agents/<agent_id>`, the id kept to
/// `[A-Za-z0-9_-]` (anything else becomes `_`), so no id names a path outside it.
#[must_use]
pub fn scratch_dir(tmp_root: &Path, agent_id: &str) -> PathBuf {
    let mut name: String = agent_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if name.is_empty() {
        name.push('_');
    }
    tmp_root.join("agents").join(name)
}

/// Whether `c` can continue a path segment's name, so text ending before it does not end a name.
fn continues_name(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
}

/// Where the reference to the shared directory that starts at `at` in `command` ends, or `None`
/// when what starts there is not one: `$TMPDIR` (not `$TMPDIR_X`, another variable), `${TMPDIR}`
/// and every form of it that operates on its value — `${TMPDIR:-…}`, `${TMPDIR%/}`, `${TMPDIR#…}`,
/// `${TMPDIR/a/b}`, `${TMPDIR^^}`, `${TMPDIR[0]}`, any next character that cannot continue the name
/// (not `${TMPDIR_X}`) — up to the matching `}`, or `root`'s text (not `/tmp/claude-10001`, another
/// uid's directory). A transformed value is read as the shared directory itself, which over-refuses
/// a `${TMPDIR/claude/x}`: the cheap direction, as for a `${TMPDIR:+…}`.
fn reference_end(command: &str, at: usize, root: &str) -> Option<usize> {
    let rest = &command[at..];
    if let Some(after) = rest.strip_prefix("${TMPDIR") {
        let next = after.chars().next()?;
        if next.is_ascii_alphanumeric() || next == '_' {
            return None;
        }
        // The matching `}`, counting nested `${…}` in a default value.
        let mut depth = 0_usize;
        for (i, c) in after.char_indices() {
            match c {
                '{' => depth += 1,
                '}' if depth == 0 => return Some(at + "${TMPDIR".len() + i + 1),
                '}' => depth -= 1,
                _ => {}
            }
        }
        return None;
    }
    if let Some(after) = rest.strip_prefix("$TMPDIR") {
        return (!after
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_'))
        .then_some(at + "$TMPDIR".len());
    }
    let after = rest.strip_prefix(root)?;
    (!after.chars().next().is_some_and(continues_name)).then_some(at + root.len())
}

/// Whether `command` names a path under the shared directory `root` that is not inside `own`.
///
/// Each reference to the shared directory ([`reference_end`]) is read with the path text that
/// follows it — past a closing quote, so `"$TMPDIR"/agents/<id>/x` is the path the shell builds —
/// up to the first character that cannot be part of a path word, and that path is resolved by text
/// (`..` included, as the file tools' paths are) before it is held to `own`. A reference with no
/// path after it names the shared directory itself.
fn names_shared_tmp(command: &str, root: &Path, own: &Path) -> bool {
    let Some(root_text) = root.to_str() else {
        return false;
    };
    let starts = command
        .char_indices()
        .filter(|(_, c)| matches!(c, '$') || root_text.starts_with(*c))
        .map(|(i, _)| i);
    // A reference inside one already read (`root` in a `${TMPDIR:-…}` default) is part of it.
    let mut read_to = 0;
    for at in starts {
        if at < read_to {
            continue;
        }
        let Some(end) = reference_end(command, at, root_text) else {
            continue;
        };
        read_to = end;
        let after = command[end..].trim_start_matches(['"', '\'']);
        let tail: String = after
            .chars()
            .take_while(|c| continues_name(*c) || *c == '/')
            .collect();
        let path = lexical(&root.join(tail.trim_start_matches('/')));
        if !path.starts_with(own) {
            return true;
        }
    }
    false
}

/// `path` with `.` and `..` resolved by text alone, as the file it names would be found.
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// Why a subagent's call is refused, naming its own directory so one refusal teaches the fix.
fn refused_reason(root: &Path, own: &Path) -> String {
    format!(
        "A subagent writes only its own scratch directory, {own}: every agent in this container \
         shares $TMPDIR ({root}), and agents writing fixed names there overwrote each other's files. \
         Put your files under {own}/ (`jkb role whoami` prints it as `scratch:` and creates it, or \
         `mkdir -p {own}`). Tools that use $TMPDIR without naming it (mktemp, cargo) are unaffected.",
        own = own.display(),
        root = root.display(),
    )
}

/// `PreToolUse`: the denial of a SUBAGENT's call that names the shared `$TMPDIR` outside its own
/// scratch directory, or `None`.
///
/// A subagent is a payload with a non-empty `agent_id`; the main agent is never refused. A Bash
/// command is refused for naming, through `$TMPDIR`, `${TMPDIR}`, `${TMPDIR:-…}` or `tmp_root`'s
/// text, a path that does not resolve inside its own directory ([`names_shared_tmp`]); a `Write`, `Edit`, `MultiEdit` or
/// `NotebookEdit` for a file under `tmp_root` but outside the agent's directory. FAILS OPEN: no
/// `tmp_root`, or a payload of another shape, refuses nothing — this is a hygiene guard on a hook
/// every call passes, and a bug that failed closed would wedge every subagent.
#[must_use]
pub fn refuse_shared_tmp(p: &Value, tmp_root: Option<&Path>) -> Option<Value> {
    let root = tmp_root?;
    let agent = p["agent_id"].as_str().filter(|a| !a.is_empty())?;
    let own = scratch_dir(root, agent);
    let denied = match p["tool_name"].as_str()? {
        "Bash" => {
            let command = p["tool_input"]["command"].as_str()?;
            names_shared_tmp(command, root, &own)
        }
        "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => {
            let input = &p["tool_input"];
            let path = input["file_path"]
                .as_str()
                .or_else(|| input["notebook_path"].as_str())?;
            let path = lexical(Path::new(path));
            path.starts_with(root) && !path.starts_with(&own)
        }
        _ => false,
    };
    denied.then(|| {
        json!({
            "hookSpecificOutput": {
                "hookEventName": "PreToolUse",
                "permissionDecision": "deny",
                "permissionDecisionReason": refused_reason(root, &own),
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "/tmp/claude-1000";

    fn bash(agent: Option<&str>, command: &str) -> Value {
        let mut p = json!({ "hook_event_name": "PreToolUse", "session_id": "s1",
                            "tool_name": "Bash", "tool_input": { "command": command } });
        if let Some(a) = agent {
            p["agent_id"] = json!(a);
        }
        p
    }

    fn file_tool(agent: Option<&str>, tool: &str, key: &str, path: &str) -> Value {
        let mut p = json!({ "hook_event_name": "PreToolUse", "session_id": "s1",
                            "tool_name": tool, "tool_input": { key: path } });
        if let Some(a) = agent {
            p["agent_id"] = json!(a);
        }
        p
    }

    fn refused(p: &Value) -> Option<String> {
        refuse_shared_tmp(p, Some(Path::new(ROOT))).map(|v| {
            let h = &v["hookSpecificOutput"];
            assert_eq!(h["hookEventName"], "PreToolUse");
            assert_eq!(h["permissionDecision"], "deny");
            h["permissionDecisionReason"].as_str().unwrap().to_owned()
        })
    }

    #[test]
    fn the_scratch_dir_is_the_agent_s_own_and_its_id_cannot_climb_out() {
        let root = Path::new(ROOT);
        assert_eq!(
            scratch_dir(root, "ag1"),
            Path::new("/tmp/claude-1000/agents/ag1")
        );
        assert_eq!(
            scratch_dir(root, "../x/y"),
            Path::new("/tmp/claude-1000/agents/___x_y")
        );
        assert_eq!(
            scratch_dir(root, ""),
            Path::new("/tmp/claude-1000/agents/_")
        );
        // `/proc` is Linux's; elsewhere there is no shared directory to name, and the hook fails open.
        if cfg!(target_os = "linux") {
            let uid = tmp_root().expect("Linux has /proc");
            assert!(uid.to_str().unwrap().starts_with("/tmp/claude-"), "{uid:?}");
        }
    }

    #[test]
    fn a_subagent_naming_the_shared_tmpdir_is_refused_with_its_own_directory() {
        for command in [
            "cat > $TMPDIR/x",
            "cat > \"$TMPDIR/review.json\"",
            "ls ${TMPDIR}/x",
            "echo \"$TMPDIR\"",
            "cp a /tmp/claude-1000/x",
            "cat $TMPDIR/agents/ag10/x",
            "cat $TMPDIR/agents/ag1.txt",
            "cat $TMPDIR/agents/ag1/x $TMPDIR/shared",
            "rm -rf /tmp/claude-1000",
            "cat $TMPDIR/agents/ag1/../ag2/x",
            "cp a /tmp/claude-1000/agents/ag1/../../x",
            "cat ${TMPDIR:-/tmp}/x",
            "cat \"${TMPDIR:-/tmp}\"/shared.json",
            "ls ${TMPDIR-}",
            "cat x > ${TMPDIR%/}/shared.json",
            "cp a ${TMPDIR#}/x",
            "cat ${TMPDIR/a/b}/x",
            "cat ${TMPDIR^^}/x",
            "cat ${TMPDIR[0]}/x",
        ] {
            let why = refused(&bash(Some("ag1"), command))
                .unwrap_or_else(|| panic!("allowed {command:?}"));
            assert!(why.contains("/tmp/claude-1000/agents/ag1"), "{why}");
        }
    }

    #[test]
    fn its_own_directory_another_variable_and_the_main_agent_pass() {
        for command in [
            "cat > $TMPDIR/agents/ag1/x",
            "mkdir -p \"${TMPDIR}/agents/ag1\"",
            "cd /tmp/claude-1000/agents/ag1 && ls",
            "jq . \"$TMPDIR/agents/ag1/review.json\"",
            "echo $TMPDIR_OTHER",
            "ls /tmp/claude-10001/x",
            "./scripts/test.sh -p jkb-core",
            "mktemp -d",
            "cat \"$TMPDIR\"/agents/ag1/x",
            "cat \"${TMPDIR}\"/agents/ag1/x",
            "cat ${TMPDIR:-/tmp}/agents/ag1/x",
            "cat ${TMPDIR:-/tmp/claude-1000}/agents/ag1/x",
            "cat $TMPDIR/agents/ag1/sub/../x",
            "cat ${TMPDIR%/}/agents/ag1/x",
            "echo ${TMPDIR_X}/y",
        ] {
            assert_eq!(refused(&bash(Some("ag1"), command)), None, "{command}");
        }
        for command in ["cat > $TMPDIR/x", "cp a /tmp/claude-1000/x"] {
            assert_eq!(
                refused(&bash(None, command)),
                None,
                "the main agent: {command}"
            );
            assert_eq!(
                refused(&bash(Some(""), command)),
                None,
                "an empty id: {command}"
            );
        }
    }

    #[test]
    fn a_subagent_s_file_tool_is_held_to_its_own_directory() {
        let scratchpad = "/tmp/claude-1000/-home-x/session/scratchpad/notes.md";
        for tool in ["Write", "Edit", "MultiEdit"] {
            assert!(refused(&file_tool(Some("ag1"), tool, "file_path", scratchpad)).is_some());
            assert!(refused(&file_tool(
                Some("ag1"),
                tool,
                "file_path",
                "/tmp/claude-1000/x"
            ))
            .is_some());
            assert!(refused(&file_tool(
                Some("ag1"),
                tool,
                "file_path",
                "/tmp/claude-1000/agents/ag1/../ag2/x"
            ))
            .is_some());
            assert_eq!(
                refused(&file_tool(
                    Some("ag1"),
                    tool,
                    "file_path",
                    "/tmp/claude-1000/agents/ag1/x"
                )),
                None
            );
            assert_eq!(
                refused(&file_tool(
                    Some("ag1"),
                    tool,
                    "file_path",
                    "/w/repo/src/lib.rs"
                )),
                None,
                "a write into the worktree"
            );
            assert_eq!(
                refused(&file_tool(None, tool, "file_path", scratchpad)),
                None
            );
        }
        assert!(refused(&file_tool(
            Some("ag1"),
            "NotebookEdit",
            "notebook_path",
            "/tmp/claude-1000/n.ipynb"
        ))
        .is_some());
        assert_eq!(
            refused(&file_tool(
                Some("ag1"),
                "Read",
                "file_path",
                "/tmp/claude-1000/x"
            )),
            None,
            "reading is not writing"
        );
    }

    #[test]
    fn a_payload_of_another_shape_or_no_tmp_root_refuses_nothing() {
        for p in [
            json!({ "tool_name": "Bash", "agent_id": "ag1", "tool_input": "cat $TMPDIR/x" }),
            json!({ "tool_name": "Bash", "agent_id": "ag1" }),
            json!({ "tool_name": "Write", "agent_id": "ag1", "tool_input": { "file_path": 3 } }),
            json!({ "agent_id": "ag1", "tool_input": { "command": "cat $TMPDIR/x" } }),
            json!("not an object"),
        ] {
            assert_eq!(refused(&p), None, "{p}");
        }
        assert_eq!(
            refuse_shared_tmp(&bash(Some("ag1"), "cat $TMPDIR/x"), None),
            None,
            "no tmp root: nothing to name"
        );
    }
}
