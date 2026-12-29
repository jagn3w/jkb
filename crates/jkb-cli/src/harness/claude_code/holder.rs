//! Which process holds a Claude Code session: the `claude` process above a hook.
//!
//! **Claude Code starts a hook through `/bin/sh -c '<command>'`** (measured in the 2.1.332 native
//! build), so the hook's parent is a shell, and what sits between `claude` and the hook's own process
//! depends on the shell (`notify/owner.rs` has the measured chains). The walk goes past every shell to
//! the first process that is not one, and names it only if it is `claude`. Off Linux there is no
//! `/proc` to walk, and the shim's `JKB_HOOK_OWNER` is handed over instead ([`owner_from`]).

use std::path::Path;

use jkb_types::harness::ProcEntry;

/// How many shells the walk passes before it gives up. Two are measured (dash, then bash); the rest is
/// margin for a wrapper, not a licence to walk to `init`.
const MAX_SHELLS: usize = 8;

/// The variable the notification shim hands the owner over in, off Linux.
pub(crate) const HOOK_OWNER_VAR: &str = "JKB_HOOK_OWNER";

/// The `claude` process above `parent`: walk past shells to the first process that is not one, and
/// name it only if it is `claude` and not pid 1. A process that cannot be read, a walk that reaches
/// pid 1 or runs past [`MAX_SHELLS`], and a first non-shell that is anything else all name none.
pub(crate) fn claude_ancestor(
    parent: u32,
    procs: &dyn Fn(u32) -> Option<ProcEntry>,
) -> Option<u32> {
    let mut pid = parent;
    for _ in 0..=MAX_SHELLS {
        if pid <= 1 {
            return None;
        }
        let p = procs(pid)?;
        if !is_shell(&p.comm) {
            return is_claude(&p).then_some(pid);
        }
        pid = p.ppid;
    }
    None
}

/// Whether a process named `comm` is a shell — a short-lived process between Claude Code and a hook.
pub(crate) fn is_shell(comm: &str) -> bool {
    matches!(
        comm,
        "sh" | "bash" | "dash" | "zsh" | "ash" | "ksh" | "mksh" | "fish" | "busybox" | "env"
    )
}

/// Whether `p` is a Claude Code process. Its `comm` is the name it was executed by — measured on
/// 2.1.332: `claude` when started through the `~/.local/bin/claude` link, as a session is, but the
/// version (`2.1.332`) when started by its real path, because the native binary's `process.title`
/// does not reach `comm`. The executable is the native install's `…/claude/versions/<version>`
/// either way, so either one identifies it.
fn is_claude(p: &ProcEntry) -> bool {
    p.comm == "claude" || p.exe.as_deref().is_some_and(is_native_claude)
}

/// Whether `exe` is a native Claude Code install's binary: `…/claude/versions/<version>`.
fn is_native_claude(exe: &Path) -> bool {
    fn named(dir: Option<&Path>, want: &str) -> bool {
        dir.and_then(Path::file_name).is_some_and(|n| n == want)
    }
    let versions = exe.parent();
    named(versions, "versions") && named(versions.and_then(Path::parent), "claude")
}

/// The handed-over owner (off Linux), with the two pids it must reject handed in, so it can be tested.
pub(crate) fn owner_from(raw: &str, parent: u32, me: u32) -> String {
    let Ok(pid) = raw.parse::<u32>() else {
        return String::new();
    };
    // The shim is our parent and dies with this call; so does anything claiming to be us.
    if pid == 0 || pid == parent || pid == me {
        return String::new();
    }
    pid.to_string()
}
