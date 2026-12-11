//! Which process a hook names as its session's: the `claude` process that ran it.
//!
//! **Claude Code starts a hook through `/bin/sh -c '<command>'`** (measured in the 2.1.332 native
//! binary: a `command` hook is spawned with `shell: true` and `detached` everywhere but Windows). What
//! sits between `claude` and the hook's own process then depends on the shell:
//!
//! * the macOS host's `/bin/sh` is bash, which `exec`s a `-c` string's one simple command, so a hook's
//!   parent is `claude` itself;
//! * the dev container's `/bin/sh` is dash (0.5.12), which does **not** — measured:
//!   `sh -c 'bash -c "echo \$PPID"'` prints the `sh`'s pid — so the notification shim
//!   (`bash .../notify-sticky.sh`) runs as `claude → sh → bash → jkb`, and the managed attest hook as
//!   `claude → sh → jkb`.
//!
//! The shim's `$PPID` was therefore the `sh`, which exits with the hook: every event recorded a new,
//! already-dead pid, a session gained a registry row per hook event (one session reached 6,804 rows,
//! every pid gone, while its real `claude` was named by none), and a session that had ended still had
//! rows the sweep had not reached yet, so it read as live elsewhere for ever.
//!
//! So on Linux the owner is found, not handed over: [`owner_id`] walks up from this process's parent
//! past every shell to the first process that is not one, and names it only if it is `claude`. Off
//! Linux there is no `/proc` to walk, and the shim's `JKB_HOOK_OWNER` — `claude`, because bash `exec`s
//! — is what there is.

use std::path::{Path, PathBuf};

/// The process whose existence answers "is this session still alive?", or an empty string when there
/// is nothing trustworthy — which the daemon records, and a sweep then reads as `Unknown` and leaves
/// alone. Getting this wrong in the other direction records a pid that dies with this call, and a dead
/// row per event, so the default is to name nothing.
///
/// The one owner function of every hook: the notification hook's and the attest hook's.
pub(crate) fn owner_id() -> String {
    let parent = std::os::unix::process::parent_id();
    if cfg!(target_os = "linux") {
        return claude_ancestor(parent, &read_proc).map_or_else(String::new, |p| p.to_string());
    }
    owner_from(
        std::env::var("JKB_HOOK_OWNER").unwrap_or_default().trim(),
        parent,
        std::process::id(),
    )
}

/// The owner to send from `instance`: none when there is no instance. A pid means nothing without the
/// instance it belongs to, and the daemon refuses the pair, so the hook names no process rather than
/// losing the notification.
pub(crate) fn owner_in(instance: &str, owner: impl FnOnce() -> String) -> String {
    if instance.is_empty() {
        String::new()
    } else {
        owner()
    }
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

/// One process, as much of it as the walk reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Proc {
    /// Its parent's pid.
    pub ppid: u32,
    /// Its `comm`: the name it was executed by, at most 15 bytes.
    pub comm: String,
    /// What `/proc/<pid>/exe` resolves to, when it can be read.
    pub exe: Option<PathBuf>,
}

/// How many shells the walk passes before it gives up. Two are measured (dash, then bash); the rest is
/// margin for a wrapper, not a licence to walk to `init`.
const MAX_SHELLS: usize = 8;

/// The `claude` process above `parent`: walk past shells to the first process that is not one, and
/// name it only if it is `claude` and not pid 1. A process that cannot be read, a walk that reaches
/// pid 1 or runs past [`MAX_SHELLS`], and a first non-shell that is anything else all name none.
pub(crate) fn claude_ancestor(parent: u32, procs: &dyn Fn(u32) -> Option<Proc>) -> Option<u32> {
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
fn is_claude(p: &Proc) -> bool {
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

/// `pid` as `/proc` describes it.
fn read_proc(pid: u32) -> Option<Proc> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (comm, parent) = parse_stat(&stat)?;
    Some(Proc {
        ppid: parent,
        comm,
        exe: std::fs::read_link(format!("/proc/{pid}/exe")).ok(),
    })
}

/// A `/proc/<pid>/stat` line's `comm` and parent pid. The `comm` is parenthesised and may itself hold
/// spaces and parentheses, so the fields after it are read from its **last** `)`.
fn parse_stat(stat: &str) -> Option<(String, u32)> {
    let open = stat.find('(')?;
    let close = stat.rfind(')')?;
    let comm = stat.get(open + 1..close)?.to_owned();
    let mut rest = stat.get(close + 1..)?.split_whitespace();
    let _state = rest.next()?;
    let ppid = rest.next()?.parse().ok()?;
    Some((comm, ppid))
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::path::PathBuf;

    use super::{claude_ancestor, is_shell, parse_stat, Proc};

    /// A process table: pid → (parent, comm, exe).
    fn table(rows: &[(u32, u32, &str, Option<&str>)]) -> impl Fn(u32) -> Option<Proc> {
        let map: HashMap<u32, Proc> = rows
            .iter()
            .map(|&(pid, ppid, comm, exe)| {
                (
                    pid,
                    Proc {
                        ppid,
                        comm: comm.to_owned(),
                        exe: exe.map(PathBuf::from),
                    },
                )
            })
            .collect();
        move |pid| map.get(&pid).cloned()
    }

    const CLAUDE_EXE: &str = "/home/vscode/.local/share/claude/versions/2.1.332";

    /// The chains measured and the ones a shell change would make: the owner is the `claude` above
    /// every shell, never a shell itself.
    #[test]
    fn the_owner_is_the_claude_above_the_shells() {
        // The notification shim in the dev container: claude → sh (dash) → bash → jkb.
        let procs = table(&[
            (100, 1, "claude", Some(CLAUDE_EXE)),
            (200, 100, "sh", Some("/usr/bin/dash")),
            (300, 200, "bash", Some("/usr/bin/bash")),
        ]);
        assert_eq!(
            claude_ancestor(300, &procs),
            Some(100),
            "claude → sh → bash"
        );
        // The managed attest hook there: claude → sh → jkb.
        assert_eq!(claude_ancestor(200, &procs), Some(100), "claude → sh");
        // A shell that execs its command (the macOS host's bash): claude → jkb.
        assert_eq!(claude_ancestor(100, &procs), Some(100), "claude → jkb");

        let zsh = table(&[(100, 1, "claude", None), (200, 100, "zsh", None)]);
        assert_eq!(claude_ancestor(200, &zsh), Some(100), "claude → zsh");

        // Started by its real path, `comm` is the version: the executable still says claude.
        let by_path = table(&[
            (100, 1, "2.1.332", Some(CLAUDE_EXE)),
            (200, 100, "sh", None),
        ]);
        assert_eq!(claude_ancestor(200, &by_path), Some(100), "comm 2.1.332");
    }

    /// Anything but a `claude` above the shells names no process: recording one that is not the
    /// session's would make the row read as ended — or as live — for the wrong reason.
    #[test]
    fn no_claude_above_the_shells_names_no_process() {
        // Shells all the way up to init.
        let no_claude = table(&[(200, 1, "sh", None), (300, 200, "bash", None)]);
        assert_eq!(
            claude_ancestor(300, &no_claude),
            None,
            "sh → jkb, no claude"
        );
        // A parent of pid 1.
        assert_eq!(claude_ancestor(1, &no_claude), None, "pid 1");
        // claude is init itself (pid 1): never named.
        let claude_init = table(&[(1, 0, "claude", None), (200, 1, "sh", None)]);
        assert_eq!(claude_ancestor(200, &claude_init), None, "claude as pid 1");
        // The first non-shell is something else: a terminal, a script runner.
        let other = table(&[
            (50, 1, "claude", None),
            (100, 50, "node", Some("/usr/bin/node")),
            (200, 100, "sh", None),
        ]);
        assert_eq!(
            claude_ancestor(200, &other),
            None,
            "the first non-shell is node"
        );
        // A process that cannot be read.
        let unreadable = table(&[(200, 100, "sh", None)]);
        assert_eq!(claude_ancestor(200, &unreadable), None, "parent unreadable");
        // A versions directory that is not claude's.
        let lookalike = table(&[(100, 1, "2.1.332", Some("/opt/other/versions/2.1.332"))]);
        assert_eq!(
            claude_ancestor(100, &lookalike),
            None,
            "not claude's versions"
        );
    }

    /// The walk is bounded: a chain of shells longer than any wrapper names nothing, even with a
    /// `claude` above it, and a cycle cannot hold the hook.
    #[test]
    fn the_walk_is_bounded() {
        let mut rows: Vec<(u32, u32, &str, Option<&str>)> = vec![(10, 1, "claude", None)];
        for pid in 11..40 {
            rows.push((pid, pid - 1, "sh", None));
        }
        assert_eq!(claude_ancestor(39, &table(&rows)), None, "too many shells");
        let cycle = table(&[(200, 300, "sh", None), (300, 200, "sh", None)]);
        assert_eq!(claude_ancestor(200, &cycle), None, "a cycle");
    }

    #[test]
    fn only_shells_are_walked_past() {
        for shell in ["sh", "bash", "dash", "zsh", "env"] {
            assert!(is_shell(shell));
        }
        assert!(!is_shell("claude"));
    }

    /// `comm` is parenthesised and may hold spaces and parentheses itself.
    #[test]
    fn a_stat_line_s_comm_and_parent_are_read() {
        assert_eq!(
            parse_stat("4 (claude) S 1 4 4 0 -1"),
            Some(("claude".into(), 1))
        );
        assert_eq!(
            parse_stat("9 (a b) (c)) R 77 9 9"),
            Some(("a b) (c)".into(), 77))
        );
        assert_eq!(parse_stat("garbage"), None);
    }

    /// The real reader on this machine: this test's parent is readable and its stat parses.
    #[cfg(target_os = "linux")]
    #[test]
    fn this_process_reads_through_proc() {
        let me = super::read_proc(std::process::id()).expect("/proc/<pid>/stat");
        assert_eq!(me.ppid, std::os::unix::process::parent_id());
        assert!(!me.comm.is_empty());
    }
}
