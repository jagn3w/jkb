//! `jkb check …`: the check-run record, as a client of the `check.*` ops.
//!
//! `jkb check run [--base <ref>] [--task <uid>] -- <argv…>` wraps whatever check command a repository
//! declares: it reads the checkout's git facts (commit, tree, clean flag, merge-base), runs the argv
//! directly (no shell), streaming its output and keeping its last 8 KB, and records one row. jkb never
//! names a script: the command is the caller's argv, verbatim, so the record serves any onboarded
//! repo. A command may give per-step results by appending JSON lines to the file
//! named by `$JKB_CHECK_STEPS`; one that writes nothing still records pass or fail. The wrapper exits
//! with the command's own status, and a record that fails is one stderr line, never a changed status:
//! the check's verdict matters more than its record.
//!
//! **The record is made in two calls, because the run outlives the credential it started under.** A
//! tool call's harness ticket is released when the harness says the call has ended — which it says
//! when it moves a long foreground call to the background, long before a fast tier finishes — so a
//! record presented with it at the end was refused, and no agent's run was ever recorded. Before the
//! spawn, `check.begin` sends everything known at the start (repo, command, directory, commit, tree,
//! base, task, start, clean flag) while the ticket is live, and is answered a single-use record
//! credential; after it, `check.finish` sends only what the run produced, with that credential as the
//! bearer. The credential is the finish key of the `running` row the begin allocated, its hash on the
//! row, so it survives a `jkb serve` restart and the agent that began the run. It is held in this
//! process's memory: never an environment variable, never printed, and not inherited by the check
//! command. A daemon that does not know `check.begin`, or any begin that fails, falls back to one
//! `check.record` at the end, as before — and the run says so on stderr before its command starts,
//! with the begin's own error, so a run that goes unrecorded has named its cause rather than only the
//! bearer-token refusal at the end.
//!
//! **A result that cannot be posted is not lost.** When the finish fails — refused, unanswered, the
//! daemon gone — the run writes its result with its key to the daemon's drop directory
//! (`~/.jkb/logs/check-results/<port>/<id>.json`, mode 0600, bound into the dev container), which
//! `jkb serve` collects into the row; when that directory cannot be written it keeps the file under
//! `~/.cache/jkb/check-results` and prints the `jkb check record --file` line that records it. A run
//! whose begin failed too keeps its whole report there. The exit status is always the command's.
//!
//! `jkb check reuse [--base <ref>] -- <argv…>` computes the same key and asks `check.reuse` whether a
//! clean, passing run of exactly that command on exactly this tree is recorded (exit 0) or the check
//! must run (exit 1). A reused run replaces a reviewer's re-run, never the landing gate: the merge queue
//! and the land runner always run their own.
//!
//! **A run's tree is not its scope.** A change-scoped check (the fast tier) measures the change from
//! the merge-base with a `--base` ref, and a ref moves: a run that skipped the ui as "ui/ unchanged"
//! was granted for a checkout of the same tree whose change, measured the same way later, reached
//! ui/. So a command may also write its scope — what it runs and skips for this change — to the file
//! named by `$JKB_CHECK_PLAN`, and `jkb check run` records it. `jkb check reuse` then runs the same
//! argv with `$JKB_CHECK_PLAN_ONLY=1` as well, which asks it to write the asking checkout's scope and
//! run nothing, and `jkb_core::check_run::cover` refuses a run that skipped a step that scope needs.
//! The argv is run so only for a run that recorded a scope (that run proves this command, on this very
//! tree, answers one) and only when its program is a `scripts/check.sh` (after an `env` and its
//! assignments), the one check known to run nothing in plan mode. The scope rule is the command's
//! own; jkb never copies it.

use std::collections::VecDeque;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context as _, Result};
use jkb_api::{ErrorCode, Request, Response};
use jkb_types::check::{
    tail, utc_timestamp, CheckDrop, CheckOutcome, CheckRun, CheckRunHead, CheckRunReport,
    CheckRunTail, CheckStep, FinishedVia, Reuse, RunState, UnfinishedRun, DROP_VERSION,
    MAX_EXCERPT,
};

use crate::gitrepo;
use crate::ops_cli::{op_error, unexpected, Ops};
use crate::CheckCmd;

/// The variable naming the file a check command may append its step lines to.
pub const STEPS_VAR: &str = "JKB_CHECK_STEPS";

/// The variable naming the file a check command may write its scope to: one step line per step,
/// whose `pass` means "this change runs it".
pub const PLAN_VAR: &str = "JKB_CHECK_PLAN";

/// Set to `1` beside [`PLAN_VAR`]: write the scope and run nothing.
pub const PLAN_ONLY_VAR: &str = "JKB_CHECK_PLAN_ONLY";

/// Run one `jkb check` subcommand.
///
/// # Errors
/// A git failure, the op's refusal, or an answer of the wrong shape. `run` and `reuse` exit the
/// process themselves with their own status.
pub fn run(ops: &Ops<'_>, cmd: CheckCmd) -> Result<()> {
    match cmd {
        CheckCmd::Run { base, task, argv } => {
            let code = run_check(ops, base.as_deref(), task, &argv)?;
            std::process::exit(code);
        }
        CheckCmd::Reuse { base, argv } => {
            let code = reuse(ops, base.as_deref(), &argv)?;
            std::process::exit(code);
        }
        CheckCmd::Show {
            target,
            repo,
            excerpt,
        } => show(ops, target.as_deref(), repo, excerpt),
        CheckCmd::Record { stdin, file } => {
            let id = if let Some(path) = file {
                record_file(ops, &path)?
            } else {
                if !stdin {
                    bail!(
                        "`jkb check record` reads its report from stdin (--stdin) or a saved \
                         result (--file <path>)"
                    );
                }
                let mut text = String::new();
                std::io::stdin().read_to_string(&mut text)?;
                let report: CheckRunReport = serde_json::from_str(&text)
                    .context("the report on stdin is not a check run")?;
                record(ops, report)?
            };
            if ops.json {
                println!("{}", serde_json::json!({ "id": id }));
            } else {
                println!("check run #{id} recorded");
            }
            Ok(())
        }
        CheckCmd::Waive { id, clear } => {
            let run = match ops.call(Request::CheckWaive { id, clear })? {
                Response::CheckWaived { run } => *run,
                other => return unexpected("check.waive", &other),
            };
            if ops.json {
                println!("{}", serde_json::to_string(&run)?);
            } else if run.waived_by.is_some() {
                println!("check run #{id} waived");
            } else {
                println!("check run #{id} is not waived");
            }
            Ok(())
        }
    }
}

/// The checkout a run is keyed in: the repo key, the checkout's top level, and the run directory
/// relative to it.
struct Here {
    repo: String,
    top: PathBuf,
    cwd: String,
}

fn here() -> Result<Here> {
    let dir = std::env::current_dir()?;
    let top = gitrepo::root(&dir)?
        .context("not inside a git checkout — a check run is recorded against one")?;
    let repo = crate::repo::repo_ctx()?.key;
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let rel = canon(&dir)
        .strip_prefix(canon(&top))
        .map(|r| r.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(Here {
        repo,
        top,
        cwd: rel,
    })
}

/// HEAD's commit and tree, and the merge-base with `base` when one is given.
fn facts(top: &Path, base: Option<&str>) -> Result<(String, String, Option<String>)> {
    let commit = gitrepo::commit_of(top, "HEAD")?.context("this checkout has no commit yet")?;
    let tree = gitrepo::tree_of(top, &commit)?.context("git did not answer HEAD's tree")?;
    let base = match base {
        None => None,
        Some(b) => Some(
            gitrepo::merge_base(top, "HEAD", b)?
                .with_context(|| format!("HEAD and `{b}` have no merge-base here"))?,
        ),
    };
    Ok((commit, tree, base))
}

fn clean(top: &Path) -> Result<bool> {
    Ok(gitrepo::status_porcelain(top)?.is_some_and(|s| s.is_empty()))
}

/// The argv as one string a shell would read back as the same words: each word kept as it is when
/// it holds only characters no shell treats specially, single-quoted otherwise.
#[must_use]
pub fn shell_join(argv: &[String]) -> String {
    argv.iter()
        .map(|w| {
            let plain = !w.is_empty()
                && w.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-./=:,+@%^".contains(&b));
            if plain {
                w.clone()
            } else {
                format!("'{}'", w.replace('\'', r"'\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The process that runs the check: the argv itself, no shell, in `dir`, with the steps and scope
/// files named. Repository selection is scrubbed as for every spawn in this crate, so the check and
/// jkb's own git read the same checkout.
fn check_command(argv: &[String], dir: &Path, steps: &Path, plan: &Path) -> Command {
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .current_dir(dir)
        .env(STEPS_VAR, steps)
        .env(PLAN_VAR, plan)
        .env_remove(PLAN_ONLY_VAR)
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    gitrepo::scrub_repo_selection(&mut cmd);
    cmd
}

/// The process that asks the check for this checkout's scope and nothing else: [`check_command`]'s
/// spawn — the same argv, directory and scrub — with [`PLAN_ONLY_VAR`] set, no steps file, no
/// stdin, and its output kept rather than streamed.
fn plan_command(argv: &[String], dir: &Path, plan: &Path) -> Command {
    let mut cmd = check_command(argv, dir, plan, plan);
    cmd.env(PLAN_ONLY_VAR, "1")
        .env_remove(STEPS_VAR)
        .stdin(Stdio::null());
    cmd
}

/// The program an argv runs once a leading `env` and its `NAME=value` words are set aside:
/// `env CARGO_TARGET_DIR=… ./scripts/check.sh --fast` runs `./scripts/check.sh`. `None` for an argv
/// of only those, or one whose `env` takes a flag (`env -i …`), which this does not read.
fn program_of(argv: &[String]) -> Option<&str> {
    let mut words = argv.iter().map(String::as_str);
    let mut first = words.next()?;
    if Path::new(first).file_name().is_some_and(|n| n == "env") {
        first = words.find(|w| !is_assignment(w))?;
        if first.starts_with('-') {
            return None;
        }
    }
    Some(first)
}

/// Whether `word` is an `env` assignment, `NAME=value` with a shell-variable name.
fn is_assignment(word: &str) -> bool {
    word.split_once('=').is_some_and(|(name, _)| {
        !name.is_empty()
            && !name.starts_with(|c: char| c.is_ascii_digit())
            && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

/// Whether `argv` runs a `scripts/check.sh`, the one check jkb asks for a plan-only run.
fn runs_the_check_script(argv: &[String]) -> bool {
    program_of(argv).is_some_and(|p| {
        let p = Path::new(p);
        p.file_name().is_some_and(|n| n == "check.sh")
            && p.parent()
                .and_then(Path::file_name)
                .is_some_and(|d| d == "scripts")
    })
}

/// Ask the check for this checkout's scope (`$JKB_CHECK_PLAN_ONLY`): the step lines it wrote, or why
/// there are none.
///
/// **Only of a `scripts/check.sh`.** Asking for a scope RUNS the argv, trusting its program to
/// honour `$JKB_CHECK_PLAN_ONLY` all the way through, and only check.sh is known to (it decides
/// plan-only before the build pool's guard, and runs no step). An argv that only reaches check.sh —
/// `sh -c './scripts/check.sh … && ./scripts/test.sh'` — would run the rest for real in what reads
/// as a lookup, so it is refused unrun, and the reuse is a [`Reuse::Rerun`] for an unknown scope.
fn plan_scope(argv: &[String], dir: &Path) -> std::result::Result<Vec<CheckStep>, String> {
    if !runs_the_check_script(argv) {
        return Err(format!(
            "jkb asks only a scripts/check.sh for its scope, and `{}` is not one",
            program_of(argv).unwrap_or(argv.first().map_or("", String::as_str))
        ));
    }
    let (scratch, file) = steps_file().map_err(|e| format!("{e:#}"))?;
    let out = plan_command(argv, dir, &file).output();
    let steps = std::fs::read_to_string(&file).unwrap_or_default();
    let _ = std::fs::remove_dir_all(&scratch);
    let out = out.map_err(|e| format!("cannot run `{}` for its scope: {e}", argv[0]))?;
    if !out.status.success() {
        let mut said = String::from_utf8_lossy(&out.stdout).into_owned();
        said.push_str(&String::from_utf8_lossy(&out.stderr));
        return Err(format!(
            "asked for this checkout's scope, the check exited {}: {}",
            out.status
                .code()
                .map_or_else(|| "on a signal".to_owned(), |c| c.to_string()),
            tail(said.trim(), 600)
        ));
    }
    parse_steps(&steps).map_err(|(n, e)| format!("its scope line {n} is not a step ({e})"))
}

/// Copy `from` to `to` as it arrives, keeping the last [`MAX_EXCERPT`] bytes in `ring`.
fn tee(
    mut from: impl Read + Send + 'static,
    mut to: impl std::io::Write + Send + 'static,
    ring: Arc<Mutex<VecDeque<u8>>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buf = [0u8; 8192];
        while let Ok(n) = from.read(&mut buf) {
            if n == 0 {
                break;
            }
            let _ = to.write_all(&buf[..n]);
            let _ = to.flush();
            if let Ok(mut r) = ring.lock() {
                r.extend(&buf[..n]);
                let over = r.len().saturating_sub(MAX_EXCERPT);
                r.drain(..over);
            }
        }
    })
}

/// The step lines of `text`, or the first line (1-based) that is not one, with why.
fn parse_steps(text: &str) -> std::result::Result<Vec<CheckStep>, (usize, serde_json::Error)> {
    text.lines()
        .enumerate()
        .filter(|(_, line)| !line.trim().is_empty())
        .map(|(n, line)| serde_json::from_str::<CheckStep>(line).map_err(|e| (n + 1, e)))
        .collect()
}

/// The steps the command wrote to the file `var` names, or `None` (with one warning) when it wrote a
/// line that is not one.
fn read_steps(path: &Path, var: &str) -> Option<Vec<CheckStep>> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    match parse_steps(&text) {
        Ok(steps) => (!steps.is_empty()).then_some(steps),
        Err((n, e)) => {
            eprintln!(
                "jkb check: ${var} line {n} is not a step ({e}); recording the run without it"
            );
            None
        }
    }
}

/// A file of our own for the command's steps, in a fresh directory under the system temp directory.
fn steps_file() -> Result<(PathBuf, PathBuf)> {
    let (dir, mut files) = scratch_files(&["steps.jsonl"])?;
    Ok((dir, files.remove(0)))
}

/// Empty files of our own named `names`, in a fresh directory under the system temp directory.
fn scratch_files(names: &[&str]) -> Result<(PathBuf, Vec<PathBuf>)> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("jkb-check-{}-{}-{n}", std::process::id(), now_ms()));
    std::fs::create_dir(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let mut files = Vec::new();
    for name in names {
        let file = dir.join(name);
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&file)
            .with_context(|| format!("creating {}", file.display()))?;
        files.push(file);
    }
    Ok((dir, files))
}

fn record(ops: &Ops<'_>, report: CheckRunReport) -> Result<i64> {
    let answer = match ops.call(Request::CheckRecord(report.clone())) {
        Err(e) if report.scope.is_some() && refuses_scope(&format!("{e:#}")) => {
            eprintln!("{OLDER_DAEMON}");
            ops.call(Request::CheckRecord(CheckRunReport {
                scope: None,
                ..report
            }))
        }
        other => other,
    };
    match answer? {
        Response::CheckRecorded { id } => Ok(id),
        other => unexpected("check.record", &other),
    }
}

/// What a run says when the daemon predates the recorded scope and records the run without it.
const OLDER_DAEMON: &str = "jkb check: the daemon does not know a run's scope (it predates it); \
                            recording the run without one, so `jkb check reuse` will not grant it \
                            if it skipped a step";

/// Whether a refusal is a daemon that predates [`CheckRunTail::scope`]: serde names the field it
/// does not know, as "unknown field" followed by `scope` in backticks. A parse refusal, so the
/// request did nothing and the record credential is still live.
fn refuses_scope(message: &str) -> bool {
    message.contains("unknown field `scope`")
}

/// How the run will be recorded: through the record credential `check.begin` answered, or — when
/// the begin failed — by one `check.record` at the end, with the reason the begin gave.
#[derive(Debug, PartialEq, Eq)]
enum RecordPath {
    /// `check.begin` answered this credential; `check.finish` presents it.
    Credential(String),
    /// `check.begin` failed with this reason: one `check.record` at the end, which needs the
    /// call's own credential to still be live then.
    Fallback(String),
}

impl RecordPath {
    fn credential(&self) -> Option<&str> {
        match self {
            Self::Credential(token) => Some(token),
            Self::Fallback(_) => None,
        }
    }

    /// The stderr line saying which path the run takes, printed before the command runs so a run
    /// that later goes unrecorded has already said why.
    fn announcement(&self) -> String {
        match self {
            Self::Credential(_) => {
                "jkb check: recording through a record credential (check.begin answered one)"
                    .to_owned()
            }
            Self::Fallback(why) => format!(
                "jkb check: check.begin failed: {why}\njkb check: falling back to one check.record \
                 at the end, which is refused if this call's credential has been released by then \
                 (a harness moves a long call to the background and releases its ticket)"
            ),
        }
    }

    /// The stderr line for a recorded run: `check run #<id> recorded`, then the path.
    fn recorded(&self, id: i64) -> String {
        let how = match self {
            Self::Credential(_) => "through its record credential",
            Self::Fallback(_) => "by one check.record",
        };
        format!("check run #{id} recorded ({how})")
    }
}

/// Begin the run `head` names (`check.begin`), answering the record credential that finishes it — or
/// the fallback to one `check.record` at the end, with the begin's own error, when the daemon does
/// not know the op or the begin failed for any other reason.
fn begin(ops: &Ops<'_>, head: &CheckRunHead) -> RecordPath {
    match ops.call(Request::CheckBegin(head.clone())) {
        Ok(Response::CheckBegun { token }) => RecordPath::Credential(token),
        Ok(other) => RecordPath::Fallback(format!(
            "the daemon answered {other:?} where a record credential belongs"
        )),
        Err(e) => RecordPath::Fallback(format!("{e:#}")),
    }
}

/// Record the run: through the record credential `begin` answered when there is one, else as one
/// `check.record` of the whole report. A finish refused `busy` or `internal` is tried once more: a
/// fill that did not write spent nothing.
fn finish(
    ops: &Ops<'_>,
    credential: Option<&str>,
    head: CheckRunHead,
    tail: CheckRunTail,
) -> Result<i64> {
    let Some(token) = credential else {
        return record(ops, CheckRunReport::from_parts(head, tail));
    };
    let mut tail = tail;
    let send =
        |tail: &CheckRunTail| ops.call_with_bearer(token, Request::CheckFinish(tail.clone()));
    let mut answer = send(&tail);
    if matches!(&answer, Err(e) if e.code == ErrorCode::BadRequest && tail.scope.is_some() && refuses_scope(&e.message))
    {
        eprintln!("{OLDER_DAEMON}");
        tail.scope = None;
        answer = send(&tail);
    }
    let answer = match answer {
        Err(e) if matches!(e.code, ErrorCode::Busy | ErrorCode::Internal) => send(&tail),
        other => other,
    };
    match answer.map_err(|e| op_error(e, ops.remote, "check.finish"))? {
        Response::CheckRecorded { id } => Ok(id),
        other => unexpected("check.finish", &other),
    }
}

/// Where a result that could not be recorded was saved.
#[derive(Debug, PartialEq, Eq)]
enum Saved {
    /// In the drop directory, for `jkb serve` to collect: run `id`'s.
    Dropped { id: i64, path: PathBuf },
    /// Where no daemon collects it, for `jkb check record --file`: run `id`'s drop, or (with no id)
    /// a whole report for a run that was never allocated.
    Kept { id: Option<i64>, path: PathBuf },
}

impl Saved {
    /// The stderr line saying what to do, if anything.
    fn line(&self, commit: &str) -> String {
        match self {
            Self::Dropped { id, .. } => format!(
                "jkb check: dropped run #{id}'s result for jkb serve to collect; confirm with jkb \
                 check show {commit}"
            ),
            Self::Kept { id, path } => format!(
                "jkb check: saved {}; record it from a new foreground call with: jkb check record \
                 --file {}",
                id.map_or_else(
                    || "the run's report".to_owned(),
                    |id| format!("run #{id}'s result")
                ),
                path.display()
            ),
        }
    }
}

/// The drop directory of the daemon this command talks to: `<results root>/<its port>`, and only
/// when it exists — the daemon creates it, so a directory that is missing here is one no daemon
/// reads (`~/.jkb/logs` not bound into this container, or a host with no such directory). `None`
/// in this process's own mode, where no daemon collects anything.
fn drop_dir(ops: &Ops<'_>) -> Option<PathBuf> {
    if !ops.is_remote() {
        return None;
    }
    let port = crate::remote::port_of(&crate::remote::daemon_url());
    let dir = jkb_core::check_run::results_root()?.join(port.to_string());
    std::fs::symlink_metadata(&dir)
        .is_ok_and(|m| m.is_dir())
        .then_some(dir)
}

/// The variable that moves where a result no daemon collects is kept.
pub const SAVED_DIR_VAR: &str = "JKB_CHECK_SAVED_DIR";

/// Where a result no daemon collects is kept: `$JKB_CHECK_SAVED_DIR`, else
/// `$HOME/.cache/jkb/check-results`, created mode 0700.
fn saved_dir() -> Result<PathBuf> {
    use std::os::unix::fs::DirBuilderExt as _;
    let dir = match std::env::var_os(SAVED_DIR_VAR).filter(|d| !d.is_empty()) {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(
            std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .context("no $HOME to keep the run's result under")?,
        )
        .join(".cache/jkb/check-results"),
    };
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

/// Write `bytes` to `dir/name`, mode 0600: to `.<name>.tmp-<pid>` beside it first, then renamed into
/// place, so a reader never sees half a file.
fn write_private(dir: &Path, name: &str, bytes: &[u8]) -> Result<PathBuf> {
    use std::io::Write as _;
    use std::os::unix::fs::OpenOptionsExt as _;
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    let path = dir.join(name);
    let written = (|| -> std::io::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        std::fs::rename(&tmp, &path)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(e).with_context(|| format!("writing {}", path.display()));
    }
    Ok(path)
}

/// Save the result of the allocated run whose finish key is `key`, after its post failed with
/// `why`: dropped for `jkb serve` to collect, or kept where `jkb check record --file` reads it when
/// the drop directory cannot be written. A key that names no run (never seen from a daemon) keeps
/// the whole `report` instead.
fn save_result(
    ops: &Ops<'_>,
    key: &str,
    tail: CheckRunTail,
    why: &str,
    report: &CheckRunReport,
) -> Result<Saved> {
    save_drop(drop_dir(ops).as_deref(), saved_dir, key, tail, why, report)
}

/// [`save_result`], into the drop directory `drop` when there is one and it can be written, else
/// into `saved()`.
fn save_drop(
    drop: Option<&Path>,
    saved: impl Fn() -> Result<PathBuf>,
    key: &str,
    tail: CheckRunTail,
    why: &str,
    report: &CheckRunReport,
) -> Result<Saved> {
    let Some(id) = jkb_core::check_run::parse_finish_key(key) else {
        return save_report(&saved()?, report);
    };
    let dropped = CheckDrop {
        version: DROP_VERSION,
        run_id: id,
        finish_key: key.to_owned(),
        tail,
        dropped_at: utc_timestamp(now_ms()),
        why: why.to_owned(),
    };
    let bytes = serde_json::to_vec(&dropped)?;
    let name = format!("{id}.json");
    if let Some(dir) = drop {
        if let Ok(path) = write_private(dir, &name, &bytes) {
            return Ok(Saved::Dropped { id, path });
        }
    }
    let path = write_private(&saved()?, &name, &bytes)?;
    Ok(Saved::Kept { id: Some(id), path })
}

/// Keep the whole report of a run that was never allocated (its `check.begin` failed) and whose
/// `check.record` failed too, for `jkb check record --file`.
fn save_unallocated(report: &CheckRunReport) -> Result<Saved> {
    save_report(&saved_dir()?, report)
}

/// [`save_unallocated`], into `dir`.
fn save_report(dir: &Path, report: &CheckRunReport) -> Result<Saved> {
    let name = format!("unallocated-{}-{}.json", now_ms(), std::process::id());
    let path = write_private(dir, &name, &serde_json::to_vec(report)?)?;
    Ok(Saved::Kept { id: None, path })
}

/// `jkb check record --file <path>`: record what `jkb check run` saved — a drop, posted with its
/// own finish key and no other credential, or an unallocated report, recorded under this call's —
/// and delete the file once it is recorded. The path never leaves this process.
fn record_file(ops: &Ops<'_>, path: &Path) -> Result<i64> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let value: serde_json::Value = serde_json::from_slice(&bytes)
        .with_context(|| format!("{} is not a saved check result", path.display()))?;
    let id = if value.get("finish_key").is_some() {
        let drop: CheckDrop = serde_json::from_value(value)
            .with_context(|| format!("{} is not a check run's drop file", path.display()))?;
        if drop.version != DROP_VERSION {
            bail!(
                "{} is a version {} drop file; this jkb reads version {DROP_VERSION}",
                path.display(),
                drop.version
            );
        }
        let tail = CheckRunTail {
            from_file: true,
            ..drop.tail
        };
        let send = || ops.call_with_bearer(&drop.finish_key, Request::CheckFinish(tail.clone()));
        let answer = match send() {
            Err(e) if matches!(e.code, ErrorCode::Busy | ErrorCode::Internal) => send(),
            other => other,
        };
        match answer.map_err(|e| op_error(e, ops.remote, "check.finish"))? {
            Response::CheckRecorded { id } => id,
            other => return unexpected("check.finish", &other),
        }
    } else {
        let report: CheckRunReport = serde_json::from_value(value)
            .with_context(|| format!("{} is not a check run's report", path.display()))?;
        record(ops, report)?
    };
    let _ = std::fs::remove_file(path);
    Ok(id)
}

/// Record the finished run along `path`, saying so on stderr — or, when that fails, save its result
/// (dropped for `jkb serve`, or kept for `jkb check record --file`) and say what to do. The run's
/// id when it was recorded.
fn record_run(
    ops: &Ops<'_>,
    path: &RecordPath,
    head: CheckRunHead,
    tail: CheckRunTail,
) -> Option<i64> {
    let commit = head.commit_sha.clone();
    let report = CheckRunReport::from_parts(head.clone(), tail.clone());
    match finish(ops, path.credential(), head, tail.clone()) {
        Ok(id) => {
            eprintln!("{}", path.recorded(id));
            Some(id)
        }
        Err(e) => {
            let via = match path {
                RecordPath::Credential(_) => "check.finish",
                RecordPath::Fallback(_) => "check.record, after check.begin failed",
            };
            eprintln!("jkb check: the run was not recorded ({via}): {e:#}");
            let saved = match path.credential() {
                Some(key) => save_result(ops, key, tail, &format!("{e:#}"), &report),
                None => save_unallocated(&report),
            };
            match saved {
                Ok(saved) => eprintln!("{}", saved.line(&commit)),
                Err(e) => {
                    eprintln!("jkb check: the run's result could not be saved either: {e:#}");
                }
            }
            None
        }
    }
}

/// `jkb check run`: run the check, record it, and answer the command's exit status.
fn run_check(
    ops: &Ops<'_>,
    base: Option<&str>,
    task: Option<String>,
    argv: &[String],
) -> Result<i32> {
    if argv.is_empty() {
        bail!("name the check to run after `--`");
    }
    let here = here()?;
    let (commit, tree, base) = facts(&here.top, base)?;
    let clean_before = clean(&here.top)?;
    let (steps_dir, files) = scratch_files(&["steps.jsonl", "plan.jsonl"])?;
    let (steps_path, plan_path) = (&files[0], &files[1]);
    let head = CheckRunHead {
        repo: here.repo,
        command: shell_join(argv),
        cwd: here.cwd,
        commit_sha: commit,
        tree,
        base,
        task,
        started_at: utc_timestamp(now_ms()),
        clean_before,
    };
    // While this tool call's ticket is still live: by the end it may not be.
    let path = begin(ops, &head);
    eprintln!("{}", path.announcement());
    let started = Instant::now();
    let ring = Arc::new(Mutex::new(VecDeque::with_capacity(MAX_EXCERPT)));
    let dir = std::env::current_dir()?;
    let status = match check_command(argv, &dir, steps_path, plan_path).spawn() {
        Ok(mut child) => {
            let out = child
                .stdout
                .take()
                .map(|o| tee(o, std::io::stdout(), Arc::clone(&ring)));
            let err = child
                .stderr
                .take()
                .map(|e| tee(e, std::io::stderr(), Arc::clone(&ring)));
            let status = child.wait();
            for t in [out, err].into_iter().flatten() {
                let _ = t.join();
            }
            Some(status?)
        }
        Err(e) => {
            let line = format!("jkb check: cannot run `{}`: {e}\n", argv[0]);
            eprint!("{line}");
            if let Ok(mut r) = ring.lock() {
                r.extend(line.as_bytes());
            }
            None
        }
    };
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let (code, outcome) = match status {
        // Not found, or not executable: the shell's own number.
        None => (127, CheckOutcome::Fail),
        Some(s) => match (s.code(), signal_of(s)) {
            (Some(0), _) => (0, CheckOutcome::Pass),
            (Some(c), _) => (c, CheckOutcome::Fail),
            (None, Some(sig)) => (128 + sig, CheckOutcome::Cancelled),
            (None, None) => (1, CheckOutcome::Fail),
        },
    };
    let clean_after = clean(&here.top)?;
    let steps = read_steps(steps_path, STEPS_VAR);
    let scope = read_steps(plan_path, PLAN_VAR);
    let _ = std::fs::remove_dir_all(&steps_dir);
    let excerpt = (outcome != CheckOutcome::Pass).then(|| {
        let bytes: Vec<u8> = ring
            .lock()
            .map(|r| r.iter().copied().collect())
            .unwrap_or_default();
        tail(&String::from_utf8_lossy(&bytes), MAX_EXCERPT).to_owned()
    });
    let tail = CheckRunTail {
        outcome,
        exit_code: Some(code),
        duration_ms: Some(duration_ms),
        steps,
        scope,
        excerpt,
        clean_after,
        from_file: false,
    };
    let recorded = record_run(ops, &path, head, tail);
    if ops.json {
        println!(
            "{}",
            serde_json::json!({ "id": recorded, "exit_code": code, "outcome": outcome })
        );
    }
    Ok(code)
}

#[cfg(unix)]
fn signal_of(status: std::process::ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt as _;
    status.signal()
}

#[cfg(not(unix))]
fn signal_of(_status: std::process::ExitStatus) -> Option<i32> {
    None
}

/// `jkb check reuse`: exit 0 when a recorded run may be reused, 1 when the check must run.
fn reuse(ops: &Ops<'_>, base: Option<&str>, argv: &[String]) -> Result<i32> {
    if argv.is_empty() {
        bail!("name the check after `--`, exactly as it was run");
    }
    let here = here()?;
    let (_, tree, base) = facts(&here.top, base)?;
    // A checkout with changes git did not commit is not the tree a run was recorded on.
    if !clean(&here.top)? {
        if ops.json {
            println!(
                "{}",
                serde_json::json!({ "verdict": "rerun", "reason": "dirty_checkout" })
            );
        } else {
            println!(
                "run it: this checkout has changes git has not committed, so it is not the tree \
                 any recorded run was made on"
            );
        }
        return Ok(1);
    }
    let reuse = match ops.call(Request::CheckReuse {
        repo: here.repo,
        tree,
        command: shell_join(argv),
        cwd: here.cwd,
        base,
    })? {
        Response::CheckReuse { reuse } => reuse,
        other => return unexpected("check.reuse", &other),
    };
    // Held to what THIS checkout's change reaches, asked of the command itself.
    let dir = std::env::current_dir()?;
    let reuse = jkb_core::check_run::cover(reuse, || plan_scope(argv, &dir));
    if ops.json {
        println!("{}", serde_json::to_string(&reuse)?);
    } else {
        match &reuse {
            Reuse::Reusable { run, skipped } => {
                println!(
                    "reuse check run #{}: it passed on this tree (recorded by {}, {})",
                    run.id,
                    run.recorder,
                    run.recorder_role.as_str()
                );
                print_steps("  it skipped:", skipped);
                println!(
                    "  a reused run replaces your re-run, never the landing gate; cover any skip \
                     your probes need yourself"
                );
            }
            Reuse::Rerun {
                reason,
                newest,
                uncovered,
                detail,
            } => {
                let run = newest
                    .as_ref()
                    .map(|r| format!(" (newest matching run #{})", r.id))
                    .unwrap_or_default();
                if uncovered.is_empty() {
                    print!("run it: {}", reason.as_str().replace('_', " "));
                    if let Some(d) = detail {
                        print!(": {d}");
                    }
                    println!("{run}");
                } else {
                    for u in uncovered {
                        println!("run it: {}{run}", u.sentence());
                    }
                }
            }
        }
    }
    Ok(i32::from(matches!(reuse, Reuse::Rerun { .. })))
}

fn print_steps(title: &str, steps: &[CheckStep]) {
    if steps.is_empty() {
        return;
    }
    println!("{title}");
    for s in steps {
        let secs = s.secs.map(|n| format!(" ({n}s)")).unwrap_or_default();
        let detail = s
            .detail
            .as_deref()
            .map(|d| format!(": {d}"))
            .unwrap_or_default();
        println!("    {} {}{secs}{detail}", s.status.as_str(), s.name);
    }
}

/// `jkb check show`: the runs on a commit and its tree (HEAD's by default), newest first.
fn show(ops: &Ops<'_>, target: Option<&str>, repo: Option<String>, excerpt: bool) -> Result<()> {
    let dir = std::env::current_dir()?;
    let top = gitrepo::root(&dir)?;
    let repo = match repo {
        Some(r) => r,
        None => crate::repo::repo_ctx()?.key,
    };
    let reference = target.unwrap_or("HEAD");
    let (commit, tree) = match &top {
        Some(top) => match gitrepo::commit_of(top, reference)? {
            Some(c) => {
                let t = gitrepo::tree_of(top, &c)?;
                (Some(c), t)
            }
            None => (None, gitrepo::tree_of(top, reference)?),
        },
        None => (None, None),
    };
    // A full object id this checkout cannot resolve (a CI commit the host never fetched) is asked
    // as both.
    let (commit, tree) = match (commit, tree) {
        (None, None) if is_object_id(reference) => {
            (Some(reference.to_owned()), Some(reference.to_owned()))
        }
        (None, None) => bail!("`{reference}` names no commit or tree here"),
        other => other,
    };
    let (runs, unfinished) = match ops.call(Request::CheckShow {
        repo,
        commit: commit.clone(),
        tree: tree.clone(),
    })? {
        Response::CheckRuns { runs, unfinished } => (runs, unfinished),
        other => return unexpected("check.show", &other),
    };
    let mut listed: Vec<Listed<'_>> = runs
        .iter()
        .map(Listed::Finished)
        .chain(unfinished.iter().map(Listed::Unfinished))
        .collect();
    listed.sort_by_key(|l| std::cmp::Reverse(l.id()));
    if ops.json {
        let rows = listed
            .iter()
            .map(|l| match l {
                Listed::Finished(r) => serde_json::to_value(r),
                Listed::Unfinished(r) => serde_json::to_value(r),
            })
            .collect::<std::result::Result<Vec<_>, _>>()?;
        println!("{}", serde_json::Value::Array(rows));
        return Ok(());
    }
    if listed.is_empty() {
        println!(
            "no check run recorded for {}",
            commit.or(tree).unwrap_or_default()
        );
        return Ok(());
    }
    let now = now_ms();
    for l in &listed {
        match l {
            Listed::Finished(run) => print_run(run, excerpt),
            Listed::Unfinished(run) => println!("{}", unfinished_line(run, now)),
        }
    }
    Ok(())
}

/// One row `check show` lists, finished or not.
enum Listed<'a> {
    Finished(&'a CheckRun),
    Unfinished(&'a UnfinishedRun),
}

impl Listed<'_> {
    const fn id(&self) -> i64 {
        match self {
            Self::Finished(r) => r.id,
            Self::Unfinished(r) => r.id,
        }
    }
}

/// An unfinished row's line: `#412  running    since 12:31:07Z (14 min)  implementer@a1b2  <cmd>`,
/// or `#398  abandoned  begun 2026-12-24 11:02Z, never finished  reviewer@c3d4  <cmd>`.
fn unfinished_line(run: &UnfinishedRun, now_ms: u64) -> String {
    let when = if run.state == RunState::Abandoned {
        format!(
            "begun {}, never finished",
            run.started_at.get(..16).map_or_else(
                || run.started_at.clone(),
                |m| format!("{}Z", m.replacen('T', " ", 1))
            )
        )
    } else {
        let clock = run
            .started_at
            .get(11..19)
            .map_or_else(|| run.started_at.clone(), |t| format!("{t}Z"));
        let mins = jkb_types::check::parse_utc_ms(&run.started_at)
            .map(|at| now_ms.saturating_sub(at) / 60_000);
        match mins {
            Some(m) => format!("since {clock} ({m} min)"),
            None => format!("since {clock}"),
        }
    };
    format!(
        "#{}  {:<9}  {when}  {}  {}",
        run.id,
        run.state.as_str(),
        run.recorder,
        run.command
    )
}

fn is_object_id(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn print_run(run: &CheckRun, excerpt: bool) {
    let r = &run.report;
    let secs = r
        .duration_ms
        .map(|ms| format!(", {}s", ms / 1000))
        .unwrap_or_default();
    let dirty = if r.clean { "" } else { ", dirty" };
    let cwd = if r.cwd.is_empty() {
        String::new()
    } else {
        format!(" (in {})", r.cwd)
    };
    println!(
        "#{} {} {} {}{cwd}",
        run.id,
        r.source.as_str(),
        r.outcome.as_str(),
        r.command
    );
    let via = match run.finished_via {
        Some(FinishedVia::Drop) => " (collected from its drop file)",
        Some(FinishedVia::File) => " (recorded from --file)",
        Some(FinishedVia::Post) | None => "",
    };
    println!(
        "    by {} ({}), {}{via}{secs}{dirty}; commit {}",
        run.recorder,
        run.recorder_role.as_str(),
        run.recorded_at,
        &r.commit_sha[..r.commit_sha.len().min(12)]
    );
    if let Some(task) = &r.task {
        println!("    for {task}");
    }
    if let Some(url) = &r.url {
        println!("    {url}");
    }
    if let Some(by) = &run.waived_by {
        println!("    waived by {by}");
    }
    print_steps("    not passed:", &run.not_passed());
    if excerpt {
        if let Some(text) = &r.excerpt {
            println!("    ---");
            for line in text.lines() {
                println!("    {line}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        begin, finish, shell_join, CheckOutcome, CheckRunHead, CheckRunReport, CheckRunTail, Ops,
        RecordPath, Request, Response,
    };

    #[test]
    fn a_joined_argv_reads_back_as_the_same_words() {
        let words = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(
            shell_join(&words(&[
                "./scripts/check.sh",
                "--fast",
                "--base",
                "fleet/x"
            ])),
            "./scripts/check.sh --fast --base fleet/x"
        );
        assert_eq!(
            shell_join(&words(&["sh", "-c", "exit 3"])),
            "sh -c 'exit 3'"
        );
        assert_eq!(
            shell_join(&words(&["echo", "it's", ""])),
            r"echo 'it'\''s' ''"
        );
    }

    #[test]
    fn the_check_spawn_does_not_inherit_a_repository_selection() {
        let argv = vec!["true".to_owned()];
        crate::gitrepo::assert_scrubbed(
            "check run",
            &super::check_command(
                &argv,
                std::path::Path::new("/somewhere"),
                std::path::Path::new("/somewhere/steps"),
                std::path::Path::new("/somewhere/plan"),
            ),
            // Its own: an inherited request to plan only would make the real run run nothing.
            &[super::PLAN_ONLY_VAR],
        );
        crate::gitrepo::assert_scrubbed(
            "check scope",
            &super::plan_command(
                &argv,
                std::path::Path::new("/somewhere"),
                std::path::Path::new("/somewhere/plan"),
            ),
            // Its own: a scope request writes no steps.
            &[super::STEPS_VAR],
        );
        // The record credential lives in this process's memory alone: nothing the spawn sets
        // carries one.
        let cmd = super::check_command(
            &argv,
            std::path::Path::new("/somewhere"),
            std::path::Path::new("/somewhere/steps"),
            std::path::Path::new("/somewhere/plan"),
        );
        for (k, v) in cmd.get_envs() {
            let v = v
                .map(|v| v.to_string_lossy().into_owned())
                .unwrap_or_default();
            assert!(
                !v.starts_with(jkb_api::rbac::CHECK_RECORD_PREFIX),
                "{k:?} carries a record credential"
            );
        }
    }

    /// One head, the same on every call: its start is stamped once per process, so two heads a
    /// millisecond apart still compare equal.
    fn head() -> CheckRunHead {
        static STARTED_AT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        CheckRunHead {
            repo: "r".into(),
            command: "true".into(),
            cwd: String::new(),
            commit_sha: "ab".repeat(20),
            tree: "cd".repeat(20),
            base: None,
            task: Some("task:x".into()),
            // Recent: an allocated row's finish key lives a day from its start.
            started_at: STARTED_AT
                .get_or_init(|| super::utc_timestamp(super::now_ms() - 1000))
                .clone(),
            clean_before: true,
        }
    }

    fn tail() -> CheckRunTail {
        CheckRunTail {
            outcome: CheckOutcome::Pass,
            exit_code: Some(0),
            duration_ms: Some(5),
            steps: None,
            scope: None,
            excerpt: None,
            clean_after: true,
            from_file: false,
        }
    }

    /// A daemon from before `check.begin`: it refuses the op as serde does an unknown variant, and
    /// records a one-shot `check.record`.
    struct OlderDaemon(std::cell::RefCell<Vec<CheckRunReport>>);

    impl jkb_api::Backend for OlderDaemon {
        fn call(&self, request: Request) -> Result<Response, jkb_api::ApiError> {
            match request {
                Request::CheckRecord(report) => {
                    self.0.borrow_mut().push(report);
                    Ok(Response::CheckRecorded { id: 7 })
                }
                other => Err(jkb_api::ApiError::bad_request(format!(
                    "unknown variant `{}`, expected one of `check.record`",
                    other.op()
                ))),
            }
        }
    }

    #[test]
    fn a_daemon_that_does_not_know_check_begin_still_records_the_run() {
        let daemon = OlderDaemon(std::cell::RefCell::default());
        let ops = Ops::new(&daemon, false, false, true);
        let h = head();
        let path = begin(&ops, &h);
        assert_eq!(
            path.credential(),
            None,
            "no credential from an older daemon"
        );
        let RecordPath::Fallback(why) = &path else {
            panic!("{path:?}");
        };
        assert!(why.contains("does not know `check.begin`"), "{why}");
        let said = path.announcement();
        assert!(
            said.contains("check.begin failed: the daemon does not know"),
            "{said}"
        );
        assert!(said.contains("falling back to one check.record"), "{said}");
        let id = finish(&ops, path.credential(), h.clone(), tail()).unwrap();
        assert_eq!(id, 7);
        assert_eq!(
            path.recorded(id),
            "check run #7 recorded (by one check.record)"
        );
        assert_eq!(
            daemon.0.borrow().as_slice(),
            &[CheckRunReport::from_parts(h, tail())],
            "the whole run, in one record"
        );
    }

    /// A daemon that refuses the begin: the refusal is the reason the run says it fell back, word
    /// for word, before the command runs — not only a bearer-token error at the end.
    struct RefusingDaemon;

    impl jkb_api::Backend for RefusingDaemon {
        fn call(&self, request: Request) -> Result<Response, jkb_api::ApiError> {
            Err(jkb_api::ApiError::with_code(
                jkb_api::ErrorCode::Forbidden,
                format!(
                    "`{}` refused: implementer@i1 is held to one task",
                    request.op()
                ),
            ))
        }
    }

    #[test]
    fn a_refused_begin_says_why_and_which_path_the_run_takes() {
        let ops = Ops::new(&RefusingDaemon, false, false, true);
        let path = begin(&ops, &head());
        assert_eq!(
            path,
            RecordPath::Fallback(
                "`check.begin` refused: implementer@i1 is held to one task".to_owned()
            )
        );
        let said = path.announcement();
        assert!(
            said.starts_with(
                "jkb check: check.begin failed: `check.begin` refused: implementer@i1 is held \
                 to one task\n"
            ),
            "{said}"
        );
        assert!(
            said.contains("falling back to one check.record at the end"),
            "{said}"
        );
    }

    /// In this process the run is begun and finished on the same backend: the finish presents the
    /// credential, not the operator, and a second finish with it is refused.
    #[test]
    fn an_in_process_run_finishes_through_its_record_credential() {
        let db = jkb_core::Db::open_in_memory().unwrap();
        let backend = jkb_api::LocalBackend::new(db.clone());
        let ops = Ops::new(&backend, false, false, false);
        let mut h = head();
        h.task = None;
        h.repo = "t".into();
        db.write_txn("t", |c, m| {
            jkb_core::ns::ensure(c, m, "repos/t").map(|_| ())
        })
        .unwrap();
        let path = begin(&ops, &h);
        assert_eq!(
            path.announcement(),
            "jkb check: recording through a record credential (check.begin answered one)"
        );
        let token = path.credential().expect("begun").to_owned();
        assert!(token.starts_with(jkb_api::rbac::CHECK_RECORD_PREFIX));
        assert_eq!(
            path.recorded(3),
            "check run #3 recorded (through its record credential)"
        );
        let id = finish(&ops, Some(&token), h.clone(), tail()).unwrap();
        assert!(id > 0);
        let again = finish(&ops, Some(&token), h, tail()).unwrap_err();
        assert!(
            again.to_string().contains("spent, expired or wrong"),
            "{again:#}"
        );
    }

    /// A fresh directory of the test's own, through no link.
    fn scratch() -> std::path::PathBuf {
        let (dir, _) = super::scratch_files(&[]).unwrap();
        std::fs::canonicalize(dir).unwrap()
    }

    fn mode_of(path: &std::path::Path) -> u32 {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// A post that failed drops the result where `jkb serve` collects it: `<id>.json`, mode 0600,
    /// parsing back to what the run produced under its own key, and a line that says so.
    #[test]
    fn a_failed_post_drops_its_result_for_jkb_serve() {
        let (drop, saved) = (scratch(), scratch());
        let key = format!("c_41_{}", "ab".repeat(32));
        let report = CheckRunReport::from_parts(head(), tail());
        let got = super::save_drop(
            Some(&drop),
            || Ok(saved.clone()),
            &key,
            tail(),
            "unauthorized: spent",
            &report,
        )
        .unwrap();
        let path = drop.join("41.json");
        assert_eq!(
            got,
            super::Saved::Dropped {
                id: 41,
                path: path.clone()
            }
        );
        assert_eq!(mode_of(&path), 0o600);
        let back: jkb_types::check::CheckDrop =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(
            (
                back.version,
                back.run_id,
                back.finish_key.as_str(),
                back.tail
            ),
            (1, 41, key.as_str(), tail())
        );
        assert_eq!(back.why, "unauthorized: spent");
        assert_eq!(
            got.line("abc"),
            "jkb check: dropped run #41's result for jkb serve to collect; confirm with jkb \
             check show abc"
        );
        assert_eq!(
            std::fs::read_dir(&drop).unwrap().count(),
            1,
            "no temp file left"
        );
        assert_eq!(std::fs::read_dir(&saved).unwrap().count(), 0);
    }

    /// With no drop directory to write — none bound, or this process's own mode — the result is
    /// kept where `jkb check record --file` reads it, and the line says how.
    #[test]
    fn a_result_no_daemon_collects_is_kept_for_record_file() {
        let saved = scratch();
        let missing = saved.join("no-such-dir");
        let key = format!("c_7_{}", "cd".repeat(32));
        let report = CheckRunReport::from_parts(head(), tail());
        for drop in [None, Some(missing.as_path())] {
            let got =
                super::save_drop(drop, || Ok(saved.clone()), &key, tail(), "x", &report).unwrap();
            let path = saved.join("7.json");
            assert_eq!(
                got,
                super::Saved::Kept {
                    id: Some(7),
                    path: path.clone()
                }
            );
            assert_eq!(mode_of(&path), 0o600);
            assert_eq!(
                got.line("abc"),
                format!(
                    "jkb check: saved run #7's result; record it from a new foreground call \
                     with: jkb check record --file {}",
                    path.display()
                )
            );
        }
        let got = super::save_report(&saved, &report).unwrap();
        let super::Saved::Kept { id: None, path } = &got else {
            panic!("{got:?}")
        };
        assert!(path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("unallocated-"));
        let back: CheckRunReport = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(back, report);
        assert!(
            got.line("abc").contains("saved the run's report"),
            "{}",
            got.line("abc")
        );
    }

    /// `--file` posts a drop with its own key, recording the row as filled from a file, and
    /// records an unallocated report through `check.record`; each file goes once recorded.
    #[test]
    fn record_file_posts_a_drop_with_its_own_key_and_records_a_report() {
        let db = jkb_core::Db::open_in_memory().unwrap();
        let backend = jkb_api::LocalBackend::new(db.clone());
        let ops = Ops::new(&backend, false, false, false);
        db.write_txn("t", |c, m| {
            jkb_core::ns::ensure(c, m, "repos/t").map(|_| ())
        })
        .unwrap();
        let mut h = head();
        h.task = None;
        h.repo = "t".into();
        let key = begin(&ops, &h).credential().unwrap().to_owned();
        let report = CheckRunReport::from_parts(h.clone(), tail());
        let saved = scratch();
        let super::Saved::Kept { path, .. } =
            super::save_drop(None, || Ok(saved.clone()), &key, tail(), "x", &report).unwrap()
        else {
            panic!()
        };
        let id = super::record_file(&ops, &path).unwrap();
        assert!(!path.exists());
        let run = db
            .read(move |c| jkb_core::check_run::get(c, id))
            .unwrap()
            .unwrap();
        assert_eq!(run.finished_via, Some(jkb_types::check::FinishedVia::File));
        let super::Saved::Kept { path, .. } = super::save_report(&saved, &report).unwrap() else {
            panic!()
        };
        let other = super::record_file(&ops, &path).unwrap();
        assert_ne!(other, id);
        assert!(!path.exists());
        assert_eq!(
            db.read(move |c| jkb_core::check_run::get(c, other))
                .unwrap()
                .unwrap()
                .finished_via,
            None
        );
    }

    #[test]
    fn record_takes_a_file_or_stdin_never_both() {
        let parse = |args: &[&str]| {
            <crate::Cli as clap::Parser>::try_parse_from(
                std::iter::once("jkb").chain(args.iter().copied()),
            )
        };
        assert!(parse(&["check", "record", "--file", "/x", "--stdin"]).is_err());
        assert!(parse(&["check", "record", "--file", "/x"]).is_ok());
        assert!(parse(&["check", "record", "--stdin"]).is_ok());
    }

    #[test]
    fn an_unfinished_row_reads_as_running_or_abandoned() {
        let run = |state, started_at: &str| jkb_types::check::UnfinishedRun {
            id: 412,
            state,
            repo: "jkb".into(),
            command: "./scripts/check.sh --fast".into(),
            cwd: String::new(),
            commit_sha: "1".repeat(40),
            tree: "a".repeat(40),
            base: None,
            task: None,
            recorder: "implementer@a1b2".into(),
            recorder_role: jkb_types::check::RecorderRole::Implementer,
            started_at: started_at.into(),
        };
        let at = "2026-12-24T12:31:07.000Z";
        let now = jkb_types::check::parse_utc_ms(at).unwrap() + 14 * 60_000 + 5;
        assert_eq!(
            super::unfinished_line(&run(jkb_types::check::RunState::Running, at), now),
            "#412  running    since 12:31:07Z (14 min)  implementer@a1b2  ./scripts/check.sh --fast"
        );
        assert_eq!(
            super::unfinished_line(&run(jkb_types::check::RunState::Abandoned, at), now),
            "#412  abandoned  begun 2026-12-24 12:31Z, never finished  implementer@a1b2  \
             ./scripts/check.sh --fast"
        );
    }

    /// A `scripts/check.sh` of its own that answers `$JKB_CHECK_PLAN_ONLY` with `plan` (JSON lines)
    /// and, run for real, prints `RAN` and fails — so a test sees at once whether the scope request
    /// ran it.
    fn planning_check(plan: &str) -> Vec<String> {
        script_check(&format!(
            "if [ \"$JKB_CHECK_PLAN_ONLY\" = 1 ]; then printf '%s\\n' '{plan}' >\"$JKB_CHECK_PLAN\"; exit 0; fi; echo RAN; exit 1"
        ))
    }

    /// [`super::plan_scope`], tried again while the exec fails with "text file busy": a script a
    /// test has just written can be held open for writing, for an instant, by a sibling test
    /// thread's fork that has not yet reached its exec.
    fn plan_scope(
        argv: &[String],
        dir: &std::path::Path,
    ) -> Result<Vec<jkb_types::check::CheckStep>, String> {
        let mut tries = 0;
        loop {
            match super::plan_scope(argv, dir) {
                Err(e) if e.contains("os error 26") && tries < 50 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                other => return other,
            }
        }
    }

    /// `body` as an executable `scripts/check.sh` in a fresh directory, and the argv that runs it.
    fn script_check(body: &str) -> Vec<String> {
        use std::os::unix::fs::PermissionsExt as _;
        let (dir, _) = super::scratch_files(&[]).unwrap();
        let path = dir.join("scripts").join("check.sh");
        std::fs::create_dir(dir.join("scripts")).unwrap();
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        vec![path.display().to_string()]
    }

    #[test]
    fn only_a_check_script_is_asked_for_its_scope() {
        let dir = std::env::temp_dir();
        let words = |w: &[&str]| w.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        for (argv, runs) in [
            (&["./scripts/check.sh", "--fast"][..], true),
            (&["scripts/check.sh"][..], true),
            (
                &["env", "CARGO_TARGET_DIR=/p", "./scripts/check.sh", "--fast"][..],
                true,
            ),
            (
                &["/usr/bin/env", "A=1", "B_2=x=y", "/r/scripts/check.sh"][..],
                true,
            ),
            (
                &["sh", "-c", "./scripts/check.sh --fast && ./scripts/test.sh"][..],
                false,
            ),
            (&["env", "-i", "./scripts/check.sh"][..], false),
            (&["env", "A=1"][..], false),
            (&["./check.sh"][..], false),
            (&["./scripts/test.sh"][..], false),
            (&["./other/check.sh"][..], false),
        ] {
            assert_eq!(super::runs_the_check_script(&words(argv)), runs, "{argv:?}");
        }
        // Refused unrun: the shell line's second command would otherwise run for real.
        let marker = super::scratch_files(&[]).unwrap().0.join("ran");
        let argv = words(&[
            "sh",
            "-c",
            &format!("touch '{}'; ./scripts/check.sh", marker.display()),
        ]);
        let err = super::plan_scope(&argv, &dir).unwrap_err();
        assert!(
            err.contains("only a scripts/check.sh") && err.contains("`sh`"),
            "{err}"
        );
        assert!(!marker.exists(), "the refused argv ran");
    }

    #[test]
    fn the_scope_request_names_the_plan_and_runs_nothing_else() {
        let dir = std::env::temp_dir();
        let argv = planning_check(r#"{"name":"ui","status":"pass","detail":"changes ui/x.ts"}"#);
        let steps = plan_scope(&argv, &dir).unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].name, "ui");
        assert_eq!(steps[0].detail.as_deref(), Some("changes ui/x.ts"));
        // A line in check.sh's shape with a reach reads back with it.
        let reaching = planning_check(
            r#"{"name":"tests","status":"pass","secs":null,"detail":"changes crates/jkb-cli/a.rs","reach":["jkb-cli","jkb-core"]}"#,
        );
        let steps = plan_scope(&reaching, &dir).unwrap();
        assert_eq!(
            steps[0].reach.as_deref(),
            Some(&["jkb-cli".to_owned(), "jkb-core".to_owned()][..])
        );
        // The spawn a real run makes names the plan file but never asks for planning only, and the
        // scope request names no steps file.
        let run = super::check_command(
            &argv,
            &dir,
            std::path::Path::new("/s/steps"),
            std::path::Path::new("/s/plan"),
        );
        let envs: Vec<_> = run.get_envs().collect();
        assert!(envs.contains(&(
            std::ffi::OsStr::new(super::PLAN_VAR),
            Some(std::ffi::OsStr::new("/s/plan"))
        )));
        assert!(envs.contains(&(std::ffi::OsStr::new(super::PLAN_ONLY_VAR), None)));
        let plan = super::plan_command(&argv, &dir, std::path::Path::new("/s/plan"));
        let envs: Vec<_> = plan.get_envs().collect();
        assert!(envs.contains(&(
            std::ffi::OsStr::new(super::PLAN_ONLY_VAR),
            Some(std::ffi::OsStr::new("1"))
        )));
        assert!(envs.contains(&(std::ffi::OsStr::new(super::STEPS_VAR), None)));
    }

    #[test]
    fn a_scope_request_that_fails_or_writes_junk_is_an_error() {
        let dir = std::env::temp_dir();
        let failing = script_check("echo nope >&2; exit 3");
        let err = plan_scope(&failing, &dir).unwrap_err();
        assert!(err.contains("exited 3") && err.contains("nope"), "{err}");
        let junk = planning_check("not json");
        let err = plan_scope(&junk, &dir).unwrap_err();
        assert!(err.contains("line 1 is not a step"), "{err}");
        let missing = vec!["/no/such/scripts/check.sh".to_owned()];
        assert!(plan_scope(&missing, &dir).is_err());
    }

    /// The review that found this, end to end through the op: a recorded run whose scope skipped
    /// the ui is granted by `check.reuse` on its key, and refused once held to a checkout whose
    /// scope, asked of the command itself, runs the ui.
    #[test]
    fn a_run_that_skipped_the_ui_is_refused_for_a_checkout_that_changes_ui() {
        use jkb_types::check::{CheckStep, RerunReason, Reuse, StepStatus};
        let db = jkb_core::Db::open_in_memory().unwrap();
        let backend = jkb_api::LocalBackend::new(db.clone());
        let ops = Ops::new(&backend, false, false, false);
        let mut h = head();
        h.task = None;
        h.repo = "t".into();
        db.write_txn("t", |c, m| {
            jkb_core::ns::ensure(c, m, "repos/t").map(|_| ())
        })
        .unwrap();
        let skip_ui = |detail: &str| CheckStep {
            name: "ui".into(),
            status: StepStatus::Skip,
            secs: None,
            detail: Some(detail.into()),
            reach: None,
        };
        let mut t = tail();
        t.steps = Some(vec![skip_ui("ui/ unchanged")]);
        t.scope = Some(vec![skip_ui("ui/ unchanged")]);
        finish(&ops, None, h.clone(), t).unwrap();
        let ask = || match ops
            .call(Request::CheckReuse {
                repo: h.repo.clone(),
                tree: h.tree.clone(),
                command: h.command.clone(),
                cwd: String::new(),
                base: None,
            })
            .unwrap()
        {
            Response::CheckReuse { reuse } => reuse,
            other => panic!("{other:?}"),
        };
        assert!(matches!(ask(), Reuse::Reusable { .. }));
        let dir = std::env::temp_dir();
        let changes_ui =
            planning_check(r#"{"name":"ui","status":"pass","detail":"changes ui/app/x.ts"}"#);
        match jkb_core::check_run::cover(ask(), || plan_scope(&changes_ui, &dir)) {
            Reuse::Rerun {
                reason: RerunReason::Uncovered,
                uncovered,
                ..
            } => assert_eq!(
                uncovered[0].sentence(),
                "the recorded run skipped ui (ui/ unchanged) but this tree changes ui/app/x.ts"
            ),
            other => panic!("{other:?}"),
        }
        let unchanged = planning_check(r#"{"name":"ui","status":"skip","detail":"ui/ unchanged"}"#);
        assert!(matches!(
            jkb_core::check_run::cover(ask(), || plan_scope(&unchanged, &dir)),
            Reuse::Reusable { .. }
        ));
    }

    /// A daemon from before the recorded scope: it refuses a tail naming one as serde does an
    /// unknown field, and the run is recorded without it.
    struct NoScopeDaemon(std::cell::RefCell<Vec<CheckRunReport>>);

    impl jkb_api::Backend for NoScopeDaemon {
        fn call(&self, request: Request) -> Result<Response, jkb_api::ApiError> {
            match request {
                Request::CheckRecord(report) if report.scope.is_none() => {
                    self.0.borrow_mut().push(report);
                    Ok(Response::CheckRecorded { id: 9 })
                }
                _ => Err(jkb_api::ApiError::bad_request(
                    "unknown field `scope`, expected one of `outcome`, `exit_code`",
                )),
            }
        }

        fn call_with_bearer(
            &self,
            _token: &str,
            request: Request,
        ) -> Result<Response, jkb_api::ApiError> {
            match request {
                Request::CheckFinish(t) if t.scope.is_none() => {
                    Ok(Response::CheckRecorded { id: 10 })
                }
                _ => Err(jkb_api::ApiError::bad_request(
                    "unknown field `scope`, expected one of `outcome`, `exit_code`",
                )),
            }
        }
    }

    #[test]
    fn a_daemon_that_predates_the_scope_still_records_the_run() {
        let daemon = NoScopeDaemon(std::cell::RefCell::default());
        let ops = Ops::new(&daemon, false, false, false);
        let mut t = tail();
        t.scope = Some(Vec::new());
        assert_eq!(finish(&ops, None, head(), t.clone()).unwrap(), 9);
        assert_eq!(daemon.0.borrow()[0].scope, None);
        assert_eq!(finish(&ops, Some("tok"), head(), t).unwrap(), 10);
    }
}
