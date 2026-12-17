//! The attest hook's refusal of the two worktree operations that have cost this repository work,
//! in any agent's own Bash command (the main agent's included):
//!
//! - **`git … worktree prune`** drops the registration of every worktree the side running it cannot
//!   see — the container's from the host, the host's from the container. Measured: 88 entries pruned
//!   where 11 were meant, and a live worktree broken. The rule is core's
//!   ([`jkb_core::exec::runs_worktree_prune`]), the one `exec.request` holds a host run to.
//! - **`git … worktree add /tmp/…`**: `/tmp` dies with the container, taking the worktree with it.
//!
//! In the attest hook because that is the managed `PreToolUse` Bash hook: a project setting cannot
//! drop it, and it runs the pinned, root-owned binary rather than a script the sandbox can rewrite.
//! FAILS OPEN, as the hook does: it is defense in depth on every Bash call, and the closed guard for
//! a host run is the op's own refusal.

use serde_json::{json, Value};

/// The commands of a shell line, each as its words with quotes removed — a rough model, which is
/// enough here: it only has to find the command words `git`, `worktree` and the verb, and a word it
/// splits wrongly makes it refuse or allow one line, never run anything. Leading `NAME=value`
/// assignments are dropped from each command.
fn commands(line: &str) -> Vec<Vec<String>> {
    let mut out: Vec<Vec<String>> = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word: Option<String> = None;
    let mut quote: Option<char> = None;
    let mut chars = line.chars();
    let end_command = |words: &mut Vec<String>, out: &mut Vec<Vec<String>>| {
        let first = words
            .iter()
            .position(|w| !is_assignment(w))
            .unwrap_or(words.len());
        let rest: Vec<String> = words.drain(..).skip(first).collect();
        if !rest.is_empty() {
            out.push(rest);
        }
    };
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '\'' | '"') => {
                quote = Some(c);
                word.get_or_insert_with(String::new);
            }
            (None, '\\') => {
                if let Some(next) = chars.next() {
                    word.get_or_insert_with(String::new).push(next);
                }
            }
            (None, ';' | '&' | '|' | '(' | ')' | '{' | '}' | '\n' | '`') => {
                words.extend(word.take());
                end_command(&mut words, &mut out);
            }
            (None, c) if c.is_whitespace() => words.extend(word.take()),
            // Inside quotes everything is part of the word; outside, anything not handled above.
            (_, c) => word.get_or_insert_with(String::new).push(c),
        }
    }
    words.extend(word.take());
    end_command(&mut words, &mut out);
    out
}

fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            && !name.starts_with(|c: char| c.is_ascii_digit())
    })
}

/// Whether `words` is `git … worktree add …` with a path under `/tmp` or `$TMPDIR`.
fn adds_tmp_worktree(words: &[String]) -> bool {
    let is_git = words.first().is_some_and(|p| {
        std::path::Path::new(p)
            .file_name()
            .is_some_and(|n| n == "git")
    });
    let Some(at) = words
        .windows(2)
        .position(|w| w[0] == "worktree" && w[1] == "add")
    else {
        return false;
    };
    is_git
        && words[at + 2..].iter().any(|w| {
            ["/tmp/", "/private/tmp/", "$TMPDIR", "${TMPDIR"]
                .iter()
                .any(|p| w.starts_with(p))
                || w == "/tmp"
        })
}

/// Why a worktree prune is refused.
const PRUNE_REFUSED: &str = "Don't run `git worktree prune`: it drops the registration of every \
     worktree the side running it cannot see — the container's worktrees from the host, the host's \
     from the container (measured: 88 entries pruned where 11 were meant, a live worktree broken). \
     Remove named entries instead: `git worktree remove <path>`, or on the host `rm -rf \
     .git/worktrees/<name>` then `git branch -D <branch>`.";

/// Why a worktree under `/tmp` is refused.
const TMP_WORKTREE_REFUSED: &str = "Don't put a worktree under /tmp: it dies with the container \
     and takes the worktree's work in progress with it. Use ~/.cache/jkb-wt/<name> (or \
     .jkb/work/<name> in the repository) instead.";

/// `PreToolUse` (Bash): the denial of a call that runs `git worktree prune` or adds a worktree
/// under `/tmp`, or `None` — for any agent, the main one included. A payload of another shape
/// refuses nothing.
#[must_use]
pub fn refuse_worktree_ops(p: &Value) -> Option<Value> {
    if p["tool_name"].as_str()? != "Bash" {
        return None;
    }
    let line = p["tool_input"]["command"].as_str()?;
    let why = commands(line).iter().find_map(|words| {
        if jkb_core::exec::runs_worktree_prune(words) {
            Some(PRUNE_REFUSED)
        } else if adds_tmp_worktree(words) {
            Some(TMP_WORKTREE_REFUSED)
        } else {
            None
        }
    })?;
    Some(json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "deny",
            "permissionDecisionReason": why,
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decision(command: &str) -> Option<String> {
        let p = json!({ "hook_event_name": "PreToolUse", "session_id": "s1", "tool_name": "Bash",
                        "tool_input": { "command": command } });
        refuse_worktree_ops(&p).map(|v| {
            let h = &v["hookSpecificOutput"];
            assert_eq!(h["permissionDecision"], "deny");
            h["permissionDecisionReason"].as_str().unwrap().to_owned()
        })
    }

    #[test]
    fn a_worktree_prune_at_a_command_position_is_denied() {
        for command in [
            "git worktree prune",
            "git -C /home/x/repo worktree prune -n",
            "/usr/bin/git -c a=b worktree prune",
            "cd repo && git worktree prune",
            "GIT_DIR=/r/.git git worktree   prune --expire now",
            "echo ok; git worktree prune",
            "echo $(git worktree prune)",
            "timeout 30 git worktree prune",
            "bash -c 'git worktree prune'",
            "git worktree \"prune\"",
        ] {
            let why = decision(command).unwrap_or_else(|| panic!("allowed {command:?}"));
            assert!(why.contains("git worktree remove <path>"), "{why}");
        }
    }

    #[test]
    fn a_worktree_under_tmp_is_denied() {
        for command in [
            "git worktree add /tmp/x",
            "git worktree add -b feat /tmp/wt/feat main",
            "git -C repo worktree add \"/tmp/x\" HEAD",
            "git worktree add \"$TMPDIR/x\"",
        ] {
            let why = decision(command).unwrap_or_else(|| panic!("allowed {command:?}"));
            assert!(why.contains("~/.cache/jkb-wt/<name>"), "{why}");
        }
    }

    #[test]
    fn other_verbs_a_safe_path_and_a_quoted_mention_are_allowed() {
        for command in [
            "git worktree remove ../wt",
            "git worktree list",
            "git worktree add ~/.cache/jkb-wt/x",
            "git worktree add .jkb/work/x main",
            "git commit -m \"worktree prune\"",
            "git commit -m 'never run git worktree prune'",
            "git log --grep 'worktree prune'",
            "echo \"git worktree prune\"",
            "ls /tmp/x",
        ] {
            assert_eq!(decision(command), None, "{command}");
        }
    }

    #[test]
    fn a_payload_of_another_shape_refuses_nothing() {
        for p in [
            json!({ "tool_name": "Bash", "tool_input": { "command": 3 } }),
            json!({ "tool_name": "Bash" }),
            json!({ "tool_name": "Write", "tool_input": { "command": "git worktree prune" } }),
            json!("not a payload"),
        ] {
            assert_eq!(refuse_worktree_ops(&p), None, "{p}");
        }
    }
}
