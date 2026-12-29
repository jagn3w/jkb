//! What a request may ask, beyond its shape: rules [`super::request`] holds every client of
//! `exec.request` to — the CLI, the app, an MCP tool, anything speaking the op — rather than rules
//! one client checks and the others skip.
//!
//! - **The host must reach the directory it runs in.** Only the container's [`CONTAINER_REPOS`] is
//!   shared with the host, so a host run of a container-side directory outside it is a request that
//!   can only fail later, at Run ([`check_reachable`]). A container run of such a directory is not
//!   refused here: Code Factory's runner maps every request's directory to a host path and refuses
//!   it there (`dir_gone`, "not a directory the host can reach"), but the CLI's own remote-mode
//!   suite files container runs from directories outside the mount, which CI has no mount to
//!   provide, so moving that half into the op waits on that suite.
//! - **No `git worktree prune`.** It drops the registration of every worktree the side running it
//!   cannot see: measured, a host prune dropped 88 entries where 11 were meant, and broke a live
//!   worktree, which cannot be undone ([`refuse_worktree_prune`]).
//!
//! Both fail closed: a refused legitimate request costs the operator one command in their own
//! terminal.

use std::borrow::Cow;
use std::path::{Component, Path};

use super::ExecTarget;
use crate::Result;

/// Where the dev container sees the host's `~/repos`: the bind `container.json` declares, and the
/// only container directory the host can see.
pub const CONTAINER_REPOS: &str = "/home/vscode/repos";

/// Refuse a host run (`target`) of a container-side `dir` the host cannot reach: one outside
/// [`CONTAINER_REPOS`], or one that climbs out of it with a `..`. A host-side directory is the
/// host's own, and a container run is the container's, and both pass.
///
/// # Errors
/// A validation error naming the directory and what to ask instead.
pub fn check_reachable(dir: &str, dir_side: ExecTarget, target: ExecTarget) -> Result<()> {
    if dir_side != ExecTarget::Container || target != ExecTarget::Host {
        return Ok(());
    }
    let path = Path::new(dir);
    let climbs = path
        .components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir));
    if climbs || !path.starts_with(CONTAINER_REPOS) {
        return Err(super::validation(format!(
            "{dir} is not under {CONTAINER_REPOS}: the host sees only the container's ~/repos, so \
             it cannot reach this one to run a command in it. Ask for --target container, or file \
             the request from a directory under ~/repos (for a worktree elsewhere, --dir at the \
             repository root and point the program at the worktree)"
        )));
    }
    Ok(())
}

/// Why a `git worktree prune` is refused, and what to run instead.
pub const WORKTREE_PRUNE_REFUSED: &str =
    "`git worktree prune` drops the registration of every worktree the side running it cannot see \
     — the container's worktrees from the host, the host's from the container. Remove named entries \
     instead: `git worktree remove <path>`, or on the host `rm -rf .git/worktrees/<name>` then `git \
     branch -D <branch>`.";

/// Refuse an argv that would run `git worktree prune`: `git` itself after its global options
/// (including a `-c alias.<name>=…` that defines one), the same behind a wrapper program (`env`,
/// `timeout`, `nice`, `nohup`, `command`, `stdbuf`, `xargs`; the walk is [`reached`]'s), or a
/// shell given a script (`-c`, `-lc`, …) whose text names `worktree` followed by `prune` anywhere,
/// quoted or not. A shell string
/// cannot be parsed reliably, so a quoted mention there is refused too: that false refusal is the
/// cheap error.
///
/// **Defense in depth, not a sandbox.** It stops the ways this has actually been asked for, and the
/// obvious spellings of them. It does not follow a program that runs code of its own (`python -c`,
/// `perl -e`, a script file), nor an alias already defined in the running side's git config, which
/// it cannot read: a determined caller gets past it, and the operator's approval of each request is
/// what stands behind it.
///
/// # Errors
/// A validation error carrying [`WORKTREE_PRUNE_REFUSED`].
pub fn refuse_worktree_prune(argv: &[String]) -> Result<()> {
    if runs_worktree_prune(argv) {
        return Err(super::validation(WORKTREE_PRUNE_REFUSED));
    }
    Ok(())
}

/// Whether `argv` runs `git worktree prune` ([`refuse_worktree_prune`]'s rule). Public so the
/// attest hook holds an agent's own Bash commands to the same rule, one copy of it.
#[must_use]
pub fn runs_worktree_prune(argv: &[String]) -> bool {
    reached(argv).iter().any(|r| match r {
        Reached::Program(p) => program_name(p) == "git" && git_runs_prune(&p[1..]),
        Reached::Script(text) => text_names_prune(text),
        Reached::Nothing => false,
    })
}

/// What an argv finally runs, once the programs that only run another one are seen through
/// ([`reached`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reached<'a> {
    /// The argv of the program run, its name first: never a wrapper, `env`, `eval`, or a shell
    /// given a script.
    Program(&'a [String]),
    /// A shell's text: an argument of a shell given `-c` (or `-lc`, `-ec`, …), an `env
    /// -S`/`--split-string` string, or `eval`'s arguments joined by spaces, as `eval` joins them
    /// (the one owned text). Every argument of such a shell is one, its script and its `$0`
    /// alike, so a reader of it never has to choose which is run.
    Script(Cow<'a, str>),
    /// No program at all: an empty argv, or a wrapper with nothing after its options.
    Nothing,
}

/// What `argv` reaches: through any chain of `env` (its options and `NAME=VALUE` words), `sudo`
/// (its options and `NAME=VALUE` words) and the wrapper programs `timeout`, `nice`, `nohup`,
/// `command`, `builtin`, `exec`, `stdbuf` and `xargs`, the program it ends at
/// ([`Reached::Program`]), or the shell texts it hands over — a shell's `-c`, `env -S`, `eval` —
/// ([`Reached::Script`]), or
/// [`Reached::Nothing`]. One walk, shared by every rule that judges what an argv runs: the prune
/// rule here and the attest hook's `/tmp` worktree rule.
#[must_use]
pub fn reached(argv: &[String]) -> Vec<Reached<'_>> {
    let mut argv = argv;
    // A loop rather than recursion, so a line of ten thousand `env`s cannot exhaust the stack.
    loop {
        if argv.is_empty() {
            return vec![Reached::Nothing];
        }
        let rest = &argv[1..];
        match program_name(argv) {
            "env" => match env_split(rest) {
                EnvRuns::Script(text) => return vec![Reached::Script(Cow::Borrowed(text))],
                EnvRuns::Argv(inner) => argv = inner,
            },
            "eval" => {
                let words = rest.strip_prefix(&["--".to_owned()][..]).unwrap_or(rest);
                if words.is_empty() {
                    return vec![Reached::Nothing];
                }
                return vec![Reached::Script(Cow::Owned(words.join(" ")))];
            }
            "sh" | "bash" | "zsh" | "dash" | "ksh" => {
                let script = rest
                    .iter()
                    .any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('c'));
                if !script {
                    return vec![Reached::Program(argv)];
                }
                return rest
                    .iter()
                    .map(|a| Reached::Script(Cow::Borrowed(a)))
                    .collect();
            }
            wrapper => match wrapped(wrapper, rest) {
                Some(inner) => argv = inner,
                None => return vec![Reached::Program(argv)],
            },
        }
    }
}

/// The file name of `argv`'s program, or `""` for an empty argv or a name that is not UTF-8.
fn program_name(argv: &[String]) -> &str {
    argv.first()
        .and_then(|p| Path::new(p).file_name())
        .and_then(|n| n.to_str())
        .unwrap_or_default()
}

/// The command a wrapper program runs, after its own options: `timeout [opts] <duration> cmd`,
/// `nice [-n N] cmd`, `nohup cmd`, `command [-p] cmd`, `builtin cmd`, `exec [-cl] [-a name] cmd`,
/// `sudo [opts] [NAME=VALUE…] cmd`, `stdbuf -o L cmd`, `xargs [opts] cmd`. `None` for a program
/// that is not one of them.
fn wrapped<'a>(wrapper: &str, args: &'a [String]) -> Option<&'a [String]> {
    // Each wrapper's options that take their value as the next argument.
    let valued: &[&str] = match wrapper {
        "timeout" => &["-k", "--kill-after", "-s", "--signal"],
        "nice" => &["-n", "--adjustment"],
        "nohup" | "command" | "builtin" => &[],
        "exec" => &["-a"],
        "sudo" => &[
            "-u",
            "-g",
            "-C",
            "-D",
            "-h",
            "-p",
            "-r",
            "-t",
            "-T",
            "-U",
            "--user",
            "--group",
            "--close-from",
            "--chdir",
            "--host",
            "--prompt",
            "--role",
            "--type",
            "--command-timeout",
            "--other-user",
        ],
        "stdbuf" => &["-i", "-o", "-e", "--input", "--output", "--error"],
        "xargs" => &[
            "-a",
            "-d",
            "-E",
            "-I",
            "-L",
            "-n",
            "-P",
            "-s",
            "--arg-file",
            "--delimiter",
            "--max-args",
            "--max-lines",
            "--max-procs",
            "--max-chars",
            "--replace",
            "--eof",
        ],
        _ => return None,
    };
    let mut i = 0;
    while let Some(a) = args.get(i) {
        if a == "--" {
            i += 1;
            break;
        }
        if valued.contains(&a.as_str()) {
            i += 2;
        } else if a.starts_with('-') && a.len() > 1 {
            i += 1;
        } else {
            break;
        }
    }
    // `timeout`'s duration is a positional argument before the command.
    if wrapper == "timeout" {
        i += 1;
    }
    // `sudo` takes `NAME=VALUE` words before the command, as `env` does.
    if wrapper == "sudo" {
        while args.get(i).is_some_and(|a| a.contains('=')) {
            i += 1;
        }
    }
    Some(&args[i.min(args.len())..])
}

/// `git <global options> worktree prune …`, or any `-c alias.<name>=…` naming one.
fn git_runs_prune(args: &[String]) -> bool {
    // The global options that take their value as the next argument.
    const VALUED: &[&str] = &[
        "-C",
        "-c",
        "--git-dir",
        "--work-tree",
        "--namespace",
        "--config-env",
        "--attr-source",
    ];
    let mut i = 0;
    while let Some(a) = args.get(i) {
        if a == "-c" && args.get(i + 1).is_some_and(|v| alias_names_prune(v)) {
            return true;
        }
        if VALUED.contains(&a.as_str()) {
            i += 2;
        } else if a.starts_with('-') {
            i += 1;
        } else {
            break;
        }
    }
    args.get(i).map(String::as_str) == Some("worktree")
        && args.get(i + 1).map(String::as_str) == Some("prune")
}

/// Whether a `-c` value defines an alias that runs `worktree prune` (`alias.p=worktree prune`,
/// `alias.p=!git worktree prune`). The key is case-insensitive, as git reads it.
fn alias_names_prune(value: &str) -> bool {
    value.split_once('=').is_some_and(|(key, body)| {
        key.to_ascii_lowercase().starts_with("alias.") && text_names_prune(body)
    })
}

/// What `env` hands on: a `-S`/`--split-string` string, which it splits as a shell's words, or
/// the argv after its options and `NAME=VALUE` words.
enum EnvRuns<'a> {
    Script(&'a str),
    Argv(&'a [String]),
}

/// `env [options] [NAME=VALUE…] <program> …`: the program it runs, to be judged as if run directly,
/// or a `-S`/`--split-string` string, to be judged as a shell's text.
fn env_split(args: &[String]) -> EnvRuns<'_> {
    let mut i = 0;
    while let Some(a) = args.get(i) {
        if a == "-S" || a == "--split-string" {
            return match args.get(i + 1) {
                Some(s) => EnvRuns::Script(s),
                None => EnvRuns::Argv(&[]),
            };
        }
        if let Some(s) = a.strip_prefix("--split-string=") {
            return EnvRuns::Script(s);
        }
        if a == "-u" || a == "--unset" || a == "-C" || a == "--chdir" {
            i += 2;
        } else if a == "--" {
            i += 1;
            break;
        } else if a.starts_with('-') || a.contains('=') {
            i += 1;
        } else {
            break;
        }
    }
    EnvRuns::Argv(&args[i.min(args.len())..])
}

/// Whether `text` names `worktree` followed, after whitespace, by `prune` — the shell pattern
/// `worktree[[:space:]]+prune`, matched anywhere — once its quote characters are removed, so
/// `git worktree "prune"` and `git 'worktree' prune` are seen as the shell will run them.
fn text_names_prune(text: &str) -> bool {
    let unquoted: String = text.chars().filter(|c| !matches!(c, '"' | '\'')).collect();
    let words: Vec<&str> = unquoted.split_whitespace().collect();
    words
        .windows(2)
        .any(|w| w[0].ends_with("worktree") && w[1].starts_with("prune"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn a_worktree_prune_is_refused_however_git_is_spelled() {
        for refused in [
            &["git", "worktree", "prune"][..],
            &["/usr/bin/git", "-C", "/x", "worktree", "prune", "-n"],
            &["git", "-c", "a=b", "worktree", "prune"],
            &[
                "git",
                "--git-dir",
                "/r/.git",
                "--no-pager",
                "worktree",
                "prune",
            ],
            &[
                "git",
                "--work-tree=/w",
                "worktree",
                "prune",
                "--expire",
                "now",
            ],
            &["/bin/zsh", "-lc", "cd x && git worktree prune"],
            &["bash", "-c", "git -C /r worktree   prune -v"],
            &["sh", "-ec", "echo; git worktree prune"],
            &["/usr/bin/env", "GIT_DIR=/r", "git", "worktree", "prune"],
            &[
                "env",
                "-i",
                "-u",
                "HOME",
                "/usr/bin/git",
                "worktree",
                "prune",
            ],
            &["env", "bash", "-lc", "git worktree prune"],
            &["env", "-S", "git worktree prune"],
            // Behind the common wrapper programs.
            &["timeout", "30", "git", "worktree", "prune"],
            &[
                "timeout",
                "-k",
                "5",
                "--signal=KILL",
                "1m",
                "git",
                "worktree",
                "prune",
            ],
            &["nice", "-n", "10", "git", "worktree", "prune"],
            &["nohup", "git", "worktree", "prune"],
            &["command", "-p", "git", "worktree", "prune"],
            &["stdbuf", "-o", "L", "git", "worktree", "prune"],
            &["xargs", "-n", "1", "git", "worktree", "prune"],
            &["nice", "timeout", "5", "env", "git", "worktree", "prune"],
            // An alias defined on the command line.
            &["git", "-c", "alias.p=worktree prune", "p"],
            &["git", "-c", "Alias.p=!git worktree prune", "p"],
            // A quoted word in a shell's script.
            &["bash", "-c", "git worktree \"prune\""],
            &["sh", "-c", "git 'worktree' 'prune'"],
        ] {
            let e = refuse_worktree_prune(&argv(refused))
                .err()
                .unwrap_or_else(|| panic!("passed {refused:?}"));
            assert!(e.to_string().contains("git worktree remove <path>"), "{e}");
        }
    }

    #[test]
    fn other_git_and_mentions_outside_a_shell_pass() {
        for passed in [
            &["git", "worktree", "remove", "p"][..],
            &["git", "worktree", "list"],
            &["echo", "prune"],
            &["git", "log", "--grep", "worktree prune"],
            &["git", "commit", "-m", "worktree prune"],
            &["bash", "scripts/x.sh", "worktree prune"],
            &["git", "-C", "worktree", "prune"],
            &["cargo", "test"],
            &["timeout", "30", "git", "worktree", "list"],
            &["xargs", "-n", "1", "echo", "worktree", "prune"],
            &["git", "-c", "alias.l=log", "worktree", "list"],
            &["git", "-c", "core.x=worktree prune", "status"],
            &["nohup", "cargo", "test"],
        ] {
            refuse_worktree_prune(&argv(passed)).unwrap_or_else(|e| panic!("{passed:?}: {e}"));
        }
    }

    #[test]
    fn reached_sees_through_every_wrapper_env_and_shell() {
        use Reached::{Nothing, Program};
        let script = |s: &'static str| Reached::Script(Cow::Borrowed(s));
        let git = argv(&["git", "worktree", "add", "/tmp/x"]);
        for (given, want) in [
            (
                &["git", "worktree", "add", "/tmp/x"][..],
                vec![Program(&git[..])],
            ),
            (
                &["timeout", "9", "git", "worktree", "add", "/tmp/x"],
                vec![Program(&git[..])],
            ),
            (
                &[
                    "timeout",
                    "-k",
                    "5",
                    "--signal=KILL",
                    "1m",
                    "git",
                    "worktree",
                    "add",
                    "/tmp/x",
                ],
                vec![Program(&git[..])],
            ),
            (
                &["nice", "-n", "10", "git", "worktree", "add", "/tmp/x"],
                vec![Program(&git[..])],
            ),
            (
                &["nohup", "git", "worktree", "add", "/tmp/x"],
                vec![Program(&git[..])],
            ),
            (
                &["command", "-p", "git", "worktree", "add", "/tmp/x"],
                vec![Program(&git[..])],
            ),
            (
                &["stdbuf", "-o", "L", "git", "worktree", "add", "/tmp/x"],
                vec![Program(&git[..])],
            ),
            (
                &["xargs", "-n", "1", "git", "worktree", "add", "/tmp/x"],
                vec![Program(&git[..])],
            ),
            (
                &["env", "git", "worktree", "add", "/tmp/x"],
                vec![Program(&git[..])],
            ),
            (
                &[
                    "/usr/bin/env",
                    "-i",
                    "-u",
                    "HOME",
                    "A=b",
                    "git",
                    "worktree",
                    "add",
                    "/tmp/x",
                ],
                vec![Program(&git[..])],
            ),
            (
                &[
                    "nice", "timeout", "5", "env", "git", "worktree", "add", "/tmp/x",
                ],
                vec![Program(&git[..])],
            ),
            (
                &["env", "-S", "git worktree add /tmp/x"],
                vec![script("git worktree add /tmp/x")],
            ),
            (
                &["env", "--split-string=git worktree add /tmp/x"],
                vec![script("git worktree add /tmp/x")],
            ),
            (
                &["bash", "-c", "git worktree add /tmp/x"],
                vec![script("-c"), script("git worktree add /tmp/x")],
            ),
            (
                &["timeout", "5", "sh", "-lc", "x", "name"],
                vec![script("-lc"), script("x"), script("name")],
            ),
            (&[], vec![Nothing]),
            (&["env"], vec![Nothing]),
            (&["timeout", "5"], vec![Nothing]),
            (&["env", "-S"], vec![Nothing]),
        ] {
            let given = argv(given);
            assert_eq!(reached(&given), want, "{given:?}");
        }
    }

    #[test]
    fn reached_sees_through_exec_eval_sudo_and_builtin() {
        use Reached::{Nothing, Program};
        let script = |s: &'static str| Reached::Script(Cow::Borrowed(s));
        let git = argv(&["git", "worktree", "prune"]);
        for (given, want) in [
            (
                &["exec", "git", "worktree", "prune"][..],
                vec![Program(&git[..])],
            ),
            (
                &["exec", "-c", "-a", "name", "git", "worktree", "prune"],
                vec![Program(&git[..])],
            ),
            (
                &["builtin", "exec", "git", "worktree", "prune"],
                vec![Program(&git[..])],
            ),
            (
                &["sudo", "git", "worktree", "prune"],
                vec![Program(&git[..])],
            ),
            (
                &[
                    "sudo", "-u", "root", "-E", "A=b", "git", "worktree", "prune",
                ],
                vec![Program(&git[..])],
            ),
            (
                &["sudo", "--", "nohup", "exec", "git", "worktree", "prune"],
                vec![Program(&git[..])],
            ),
            (
                &["eval", "git worktree prune"],
                vec![script("git worktree prune")],
            ),
            (
                &["eval", "git", "worktree", "prune"],
                vec![script("git worktree prune")],
            ),
            (
                &["eval", "--", "git", "worktree"],
                vec![script("git worktree")],
            ),
            (&["sudo", "eval", "x"], vec![script("x")]),
            (&["eval"], vec![Nothing]),
            (&["exec"], vec![Nothing]),
            (&["sudo", "-u", "root"], vec![Nothing]),
        ] {
            let given = argv(given);
            assert_eq!(reached(&given), want, "{given:?}");
        }
        // And both rules see the prune through them.
        for refused in [
            &["exec", "git", "worktree", "prune"][..],
            &["eval", "git", "worktree", "prune"],
            &["sudo", "-u", "root", "git", "worktree", "prune"],
            &["builtin", "eval", "git worktree prune"],
        ] {
            assert!(runs_worktree_prune(&argv(refused)), "{refused:?}");
        }
    }

    #[test]
    fn a_shell_without_a_script_and_any_other_program_is_reached_as_itself() {
        use Reached::Program;
        for itself in [
            &["bash", "scripts/x.sh"][..],
            &["cargo", "test"],
            &["/usr/bin/git", "status"],
        ] {
            let itself = argv(itself);
            assert_eq!(reached(&itself), vec![Program(&itself[..])], "{itself:?}");
        }
    }

    #[test]
    fn the_host_runs_only_in_the_container_s_repos() {
        use ExecTarget::{Container, Host};
        let repos = Path::new(CONTAINER_REPOS);
        for side in ExecTarget::ALL {
            for target in ExecTarget::ALL {
                check_reachable(CONTAINER_REPOS, *side, *target).unwrap();
                check_reachable(repos.join("jkb/crates").to_str().unwrap(), *side, *target)
                    .unwrap();
            }
        }
        for outside in [
            "/home/vscode/.cargo",
            "/tmp/x",
            "/home/vscode/reposx",
            "/home/vscode/repos/../.ssh",
        ] {
            let e = check_reachable(outside, Container, Host).unwrap_err();
            assert!(
                e.to_string().contains("cannot reach this one"),
                "{outside}: {e}"
            );
            check_reachable(outside, Container, Container).unwrap();
            check_reachable(outside, Host, Host).unwrap();
            check_reachable(outside, Host, Container).unwrap();
        }
    }
}
