//! The personal-identifier scan on the host: `jkb scrub pre-push` (the push, the one trust boundary),
//! the advisory landing scan `staging.land` asks ([`HostLandScan`]), and `jkb repo scrub`, which
//! switches the latter on.
//!
//! **One scanner, compiled in.** [`SCRUB_SCAN_SCRIPT`] is main's `scripts/scrub-scan.sh`, embedded in
//! the binary the operator installed; the checkout's copy is container-written and never runs here.
//! It runs as `/bin/bash <view>/scan.sh` over a [`View`]: a fresh repository under the host user's
//! temp dir whose `objects/info/alternates` names the real object store, so the repository's config,
//! hooks, fsmonitor, `info/attributes`, grafts, replace refs and work-tree `.gitattributes` reach none
//! of it (its config is audited first, besides). Only full object ids reach the view, which has no
//! refs. A committed `.gitattributes` is neutralized by the scanner's own `--attr-source`.
//!
//! **No caller input on the publishing path.** `jkb scrub pre-push` takes the two arguments git gives
//! a pre-push hook, the ref lines git writes on its stdin, and the server's own `ls-remote` answer —
//! no range, branch, checkout or tip. It needs no verification of its caller: it is a filter, not a
//! credential. Its verdict is its exit status to the hook git runs inside the push; nothing records it
//! or grants anything on it, and a forged pass publishes nothing, because the real push runs the hook
//! again on git's real lines.
//!
//! **No value and no denylist entry number in any output**: the scanner is always run with
//! `--redact-entries`, and run-request and daemon output both reach `~/.jkb/logs`, which the dev
//! container reads. No absolute path under `$HOME` is printed either.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{Read, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};
use jkb_api::scrub::{LandScan, LandScanAsk, ScanVerdict};
use jkb_api::{Backend, Request, Response};

/// The scanner, as main shipped it in the binary the operator installed.
pub(crate) const SCRUB_SCAN_SCRIPT: &str = include_str!("../../../scripts/scrub-scan.sh");

/// The longest a landing's scan may run before it refuses the landing.
pub(crate) const LAND_SCAN_BOUND: Duration = Duration::from_mins(5);

/// The denylist, under the host user's home. Named only this way in any output.
const DENYLIST: &str = ".jkb/scrub-denylist";

/// The exemptions file, read as a blob of the commit being published.
const ALLOW_PATH: &str = "scripts/scrub-scan.allow";

/// The graft file the scanner's git reads: under a file, so nothing can create it (as
/// `gitrepo::git_cmd_unreplaced` names its own).
const NO_GRAFT_FILE: &str = "/dev/null/jkb-no-grafts";

/// The most ref-line bytes `jkb scrub pre-push` reads from git.
const MAX_REFS_BYTES: u64 = 4 * 1024 * 1024;

/// `jkb scrub`.
#[derive(clap::Subcommand)]
pub(crate) enum ScrubCmd {
    /// The pre-push hook's scan (`scripts/hooks/pre-push` runs it on every push): the tree of every
    /// pushed tip, and the added lines, new paths and messages of every commit the server's own
    /// `ls-remote` does not hold, with the scanner compiled into jkb and the operator's
    /// `~/.jkb/scrub-denylist`. Its only inputs are git's: the remote and URL git passes the hook,
    /// and the ref lines git writes on its stdin. Exits 1 on a finding and 2 when it cannot scan;
    /// both refuse the push. Prints no value and no denylist entry number. Opens no database. To ask
    /// it by hand, `git push --dry-run`, which runs the hook.
    PrePush {
        /// The remote's name, as git gives the hook (`$1`).
        remote: String,
        /// The URL git is pushing to, as git gives the hook (`$2`).
        url: String,
    },
}

/// Who the scan runs as: the host user's home, which holds the denylist, and — in tests only — git
/// settings that keep a fixture from reading the developer's own config.
#[derive(Debug, Clone)]
pub(crate) struct Host {
    home: Option<PathBuf>,
    git_env: Vec<(OsString, OsString)>,
}

impl Host {
    /// This process's: `$HOME`.
    pub(crate) fn from_env() -> Self {
        Self {
            home: std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(PathBuf::from),
            git_env: Vec::new(),
        }
    }

    /// A host whose home is `home`, its git settings `git_env` (fixtures).
    #[cfg(test)]
    pub(crate) fn fixture(home: Option<PathBuf>, git_env: Vec<(OsString, OsString)>) -> Self {
        Self { home, git_env }
    }

    /// `$HOME/.jkb/scrub-denylist`, forced over any inherited `JKB_SCRUB_DENYLIST`.
    fn denylist(&self) -> Result<PathBuf> {
        let path = match &self.home {
            Some(h) if h.is_absolute() => h.join(DENYLIST),
            _ => bail!("HOME is unset or not absolute, so there is no ~/{DENYLIST} to read"),
        };
        // Only whether it is there: the scanner reads it, and says so when it is empty.
        anyhow::ensure!(
            path.is_file(),
            "no denylist at ~/{DENYLIST}, so the operator's values cannot be checked (in the dev \
             container there is none: push from the host)"
        );
        Ok(path)
    }

    /// `text` with the home directory spelled `~`, so no output names it.
    fn redact(&self, text: &str) -> String {
        match self.home.as_deref().and_then(Path::to_str) {
            Some(h) if h.len() > 1 => text.replace(h, "~"),
            _ => text.to_owned(),
        }
    }
}

/// One scanner run's result.
#[derive(Debug)]
struct ScanRun {
    status: Option<i32>,
    stdout: String,
    stderr: String,
}

impl ScanRun {
    /// The scanner's own reason for an exit 2: its `scrub-scan:` lines.
    fn reason(&self) -> String {
        let said: Vec<&str> = self
            .stderr
            .lines()
            .filter_map(|l| l.strip_prefix("scrub-scan: "))
            .collect();
        if said.is_empty() {
            match self.status {
                Some(n) => format!("the scanner exited {n}"),
                None => "the scanner was stopped".to_owned(),
            }
        } else {
            said.join("; ")
        }
    }

    fn findings(&self) -> Vec<String> {
        self.stdout
            .lines()
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect()
    }
}

/// The throwaway repository the scanner reads: its own config, no hooks, no refs, no attributes, and
/// the real repository's objects through `objects/info/alternates`. Removed on drop.
pub(crate) struct View {
    dir: PathBuf,
}

impl View {
    /// A view of the repository containing `repo_dir`, after auditing its config.
    ///
    /// # Errors
    /// The audit's refusal, no repository there, or the view could not be made.
    pub(crate) fn open(repo_dir: &Path) -> Result<Self> {
        crate::gitrepo::audit_repo_config(repo_dir)?;
        let Some((_, common)) = crate::gitrepo::git_dirs(repo_dir)? else {
            bail!("{} is not in a git repository", repo_dir.display());
        };
        let objects = common.join("objects");
        let objects_line = objects
            .to_str()
            .filter(|s| !s.contains('\n'))
            .context("the repository's object directory has a path the view cannot name")?
            .to_owned();
        let token = jkb_core::roles::fresh_token().map_err(|e| anyhow::anyhow!("{e}"))?;
        let name: String = token
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(24)
            .collect();
        let dir = std::env::temp_dir().join(format!("jkb-scrub-{name}"));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .context("making the scan's view")?;
        let view = Self { dir };
        crate::gitrepo::scrub_view_init(&view.dir)?;
        std::fs::write(
            view.dir.join(".git/objects/info/alternates"),
            format!("{objects_line}\n"),
        )
        .context("writing the view's alternates")?;
        let script = view.dir.join("scan.sh");
        std::fs::write(&script, SCRUB_SCAN_SCRIPT).context("writing the scanner")?;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o500))
            .context("writing the scanner")?;
        Ok(view)
    }

    /// `git <args>` in the view, its stdout trimmed; `None` when git exits non-zero.
    fn ask(&self, args: &[&str]) -> Result<Option<String>> {
        let out = crate::gitrepo::scrub_view_cmd(&self.dir, args)?
            .stdin(Stdio::null())
            .output()
            .with_context(|| format!("running `git {}`", args.join(" ")))?;
        Ok(out
            .status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned()))
    }

    /// The type of `oid` (`commit`, `tag`, `tree`, `blob`), or `None` when it is not here.
    fn object_type(&self, oid: &str) -> Result<Option<String>> {
        self.ask(&["cat-file", "-t", oid])
    }

    /// `rev-list <tips> --not <not>` (with `-- <path>`, only the commits that change it): commit ids.
    ///
    /// # Errors
    /// git failing, which a shallow or partial repository's missing parents make it do.
    fn rev_list(&self, tips: &[&str], not: &[String], path: Option<&str>) -> Result<Vec<String>> {
        let mut args = vec!["rev-list", "--stdin"];
        if let Some(p) = path {
            args.extend(["--", p]);
        }
        let mut child = crate::gitrepo::scrub_view_cmd(&self.dir, &args)?
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("running `git rev-list`")?;
        let mut input = String::new();
        for t in tips {
            input.push_str(t);
            input.push('\n');
        }
        for n in not {
            input.push('^');
            input.push_str(n);
            input.push('\n');
        }
        let mut stdin = child.stdin.take().context("rev-list's stdin")?;
        let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
        let out = child.wait_with_output().context("running `git rev-list`")?;
        let _ = writer.join();
        if !out.status.success() {
            bail!(
                "git could not walk the history (a shallow or partial clone has missing parents): {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_owned)
            .collect())
    }

    /// The bytes of `path` in `commit`, or empty when it has none.
    fn blob_at(&self, commit: &str, path: &str) -> Result<Vec<u8>> {
        let spec = format!("{commit}:{path}");
        let Some(oid) = self.ask(&["rev-parse", "--verify", "--quiet", &spec])? else {
            return Ok(Vec::new());
        };
        let out = crate::gitrepo::scrub_view_cmd(&self.dir, &["cat-file", "blob", &oid])?
            .stdin(Stdio::null())
            .output()
            .context("running `git cat-file`")?;
        anyhow::ensure!(
            out.status.success(),
            "git could not read {path} at {commit}"
        );
        Ok(out.stdout)
    }

    /// Write `bytes` to `name` in the view's work tree (never tracked).
    fn put(&self, name: &str, bytes: &[u8]) -> Result<()> {
        std::fs::write(self.dir.join(name), bytes).with_context(|| format!("writing {name}"))
    }

    /// Run the scanner with `args`, as `host`, stopping it after `bound`.
    fn scan(&self, args: &[&str], host: &Host, bound: Option<Duration>) -> Result<ScanRun> {
        let denylist = host.denylist()?;
        let (out_path, err_path) = (self.dir.join(".scan-out"), self.dir.join(".scan-err"));
        let stdout = std::fs::File::create(&out_path).context("the scanner's output")?;
        let stderr = std::fs::File::create(&err_path).context("the scanner's output")?;
        let mut cmd = scanner_cmd(&self.dir, args, &denylist, host);
        let mut child = cmd
            .stdout(stdout)
            .stderr(stderr)
            .spawn()
            .context("running /bin/bash for the scanner")?;
        let deadline = bound.map(|b| Instant::now() + b);
        let status = loop {
            match child.try_wait().context("waiting for the scanner")? {
                Some(s) => break s.code(),
                None if deadline.is_some_and(|d| Instant::now() >= d) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    bail!(
                        "the scan ran past {} s and was stopped",
                        bound.map_or(0, |b| b.as_secs())
                    );
                }
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        let read = |p: &Path| {
            let mut s = String::new();
            if let Ok(mut f) = std::fs::File::open(p) {
                let _ = f.read_to_string(&mut s);
            }
            s
        };
        Ok(ScanRun {
            status,
            stdout: read(&out_path),
            stderr: read(&err_path),
        })
    }
}

impl Drop for View {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// The scanner's spawn: `/bin/bash <view>/scan.sh <args>` in the view, never a `bash` found on PATH,
/// with the caller's repository selection scrubbed, replace objects and lazy fetches off, no graft
/// file, and the denylist forced to `denylist` over any inherited `JKB_SCRUB_DENYLIST`. The global
/// git config is kept, so the operator's `user.name` and `user.email` stay value rules.
fn scanner_cmd(view: &Path, args: &[&str], denylist: &Path, host: &Host) -> Command {
    let mut cmd = Command::new("/bin/bash");
    cmd.arg(view.join("scan.sh")).args(args).current_dir(view);
    crate::gitrepo::scrub_repo_selection(&mut cmd);
    // The fixture's settings first, so nothing in them outranks what is forced below.
    for (k, v) in &host.git_env {
        cmd.env(k, v);
    }
    if let Some(h) = &host.home {
        cmd.env("HOME", h);
    }
    cmd.env("JKB_SCRUB_DENYLIST", denylist)
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_GRAFT_FILE", NO_GRAFT_FILE)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null());
    cmd
}

/// Whether `s` is a full object id.
fn is_oid(s: &str) -> bool {
    matches!(s.len(), 40 | 64) && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The first 12 digits of an object id, as shown.
fn short(oid: &str) -> &str {
    oid.get(..12).unwrap_or(oid)
}

/// One of git's pre-push ref lines: `<local ref> <local oid> <remote ref> <remote oid>`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RefLine {
    local_ref: String,
    local: String,
    remote_ref: String,
    remote: String,
}

/// git's pre-push stdin, line by line.
fn parse_refs(refs: &[u8]) -> Result<Vec<RefLine>> {
    let text = std::str::from_utf8(refs).context("git's ref lines are not UTF-8")?;
    let mut lines = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let f: Vec<&str> = line.split_whitespace().collect();
        let [local_ref, local, remote_ref, remote] = f.as_slice() else {
            bail!("git's pre-push input has a line this cannot read");
        };
        if !is_oid(local) || !is_oid(remote) {
            bail!("git's pre-push input names an object id this cannot read");
        }
        lines.push(RefLine {
            local_ref: (*local_ref).to_owned(),
            local: (*local).to_owned(),
            remote_ref: (*remote_ref).to_owned(),
            remote: (*remote).to_owned(),
        });
    }
    Ok(lines)
}

/// Where the push runs: the hook's working directory (git sets it to the work tree's top), the
/// repository-selection variables git exported to the hook, and the host.
pub(crate) struct Pusher {
    pub(crate) cwd: PathBuf,
    pub(crate) selection: Vec<(String, OsString)>,
    pub(crate) host: Host,
}

impl Pusher {
    /// This process's.
    fn from_env() -> Result<Self> {
        Ok(Self {
            cwd: std::env::current_dir().context("reading the working directory")?,
            selection: crate::gitrepo::REPO_SELECTION_VARS
                .iter()
                .filter_map(|k| std::env::var_os(k).map(|v| ((*k).to_owned(), v)))
                .collect(),
            host: Host::from_env(),
        })
    }
}

/// What `jkb scrub pre-push` says, and its exit status: 0 clean, 1 findings, 2 could not scan.
#[derive(Debug)]
pub(crate) struct Outcome {
    pub(crate) code: i32,
    pub(crate) lines: Vec<String>,
}

/// The pushing repository's work tree, after checking that what git exported agrees with it: a push
/// from a bare repository, and a repository-selection variable naming another repository, are refused.
fn pushing_repository(at: &Pusher) -> Result<PathBuf> {
    let Some(top) = crate::gitrepo::root(&at.cwd)? else {
        bail!(
            "the push is not from a work tree (a bare repository?), and the scanner needs one: push \
             from a checkout"
        );
    };
    let Some((git_dir, common)) = crate::gitrepo::git_dirs(&at.cwd)? else {
        bail!("git could not say which repository is pushing");
    };
    let real = |v: &OsString| {
        let p = at.cwd.join(v);
        std::fs::canonicalize(&p).unwrap_or(p)
    };
    let top_real = std::fs::canonicalize(&top).unwrap_or_else(|_| top.clone());
    for (key, value) in &at.selection {
        match key.as_str() {
            "GIT_DIR" => {
                let named = real(value);
                if named != git_dir && named != common {
                    bail!(
                        "git exported GIT_DIR naming a repository other than the one at the push's \
                         working directory, so what the push sends may not be what the scan reads"
                    );
                }
            }
            "GIT_WORK_TREE" => {
                if real(value) != top_real {
                    bail!(
                        "GIT_WORK_TREE names a work tree other than the pushing repository's, so what \
                         the push sends may not be what the scan reads; unset it and push again"
                    );
                }
            }
            "GIT_INDEX_FILE" => {}
            other => bail!(
                "{other} is set, so what the push sends may not be what the scan reads; unset it and \
                 push again"
            ),
        }
    }
    Ok(top)
}

/// `jkb scrub pre-push <remote> <url>` over git's ref lines `refs`, for the push `at` describes.
pub(crate) fn pre_push(remote: &str, url: &str, refs: &[u8], at: &Pusher) -> Outcome {
    let mut notes = Vec::new();
    match pre_push_scan(remote, url, refs, at, &mut notes) {
        Ok(mut o) => {
            notes.append(&mut o.lines);
            Outcome {
                code: o.code,
                lines: notes.iter().map(|l| at.host.redact(l)).collect(),
            }
        }
        Err(e) => {
            notes.push(format!("jkb scrub: the push cannot be scanned: {e:#}"));
            Outcome {
                code: 2,
                lines: notes.iter().map(|l| at.host.redact(l)).collect(),
            }
        }
    }
}

/// The commits this push sends, each once, and the remote oids it names that are present here:
/// the server holds those already. A deletion publishes nothing; a tag, tree or blob is refused.
fn pushed_tips<'a>(view: &View, lines: &'a [RefLine]) -> Result<(Vec<&'a str>, BTreeSet<String>)> {
    let mut tips: Vec<&str> = Vec::new();
    let mut known: BTreeSet<String> = BTreeSet::new();
    for line in lines {
        if line.local.bytes().all(|b| b == b'0') {
            continue; // a deletion publishes nothing
        }
        match view.object_type(&line.local)?.as_deref() {
            Some("commit") => {}
            Some("tag") => bail!(
                "{} -> {}: the scan does not read a tag's message; push a lightweight tag, or use \
                 --no-verify",
                line.local_ref,
                line.remote_ref
            ),
            Some(kind) => bail!(
                "{} -> {}: {} is a {kind}, not a commit",
                line.local_ref,
                line.remote_ref,
                short(&line.local)
            ),
            None => bail!(
                "{} -> {}: {} is not in this repository",
                line.local_ref,
                line.remote_ref,
                short(&line.local)
            ),
        }
        if !tips.contains(&line.local.as_str()) {
            tips.push(&line.local);
        }
        if !line.remote.bytes().all(|b| b == b'0') && view.object_type(&line.remote)?.is_some() {
            known.insert(line.remote.clone());
        }
    }
    Ok((tips, known))
}

/// Adds what the server already holds, on its own word: never local `refs/remotes/*`, which the
/// container writes. A listing that fails adds nothing, so the scan reads back to the roots.
fn server_holds(
    view: &View,
    url: &str,
    known: &mut BTreeSet<String>,
    notes: &mut Vec<String>,
) -> Result<()> {
    let listed = crate::gitrepo::scrub_ls_remote(&view.dir, url)?;
    if listed.status.success() {
        for line in String::from_utf8_lossy(&listed.stdout).lines() {
            let Some((oid, _)) = line.split_once('\t') else {
                continue;
            };
            if is_oid(oid) && view.object_type(oid)?.is_some() {
                known.insert(oid.to_owned());
            }
        }
    } else {
        notes.push(
            "jkb scrub: could not list the remote's branches: scanning the pushed history back to its \
             roots"
                .to_owned(),
        );
    }
    Ok(())
}

fn pre_push_scan(
    _remote: &str,
    url: &str,
    refs: &[u8],
    at: &Pusher,
    notes: &mut Vec<String>,
) -> Result<Outcome> {
    at.host.denylist()?;
    let top = pushing_repository(at)?;
    let lines = parse_refs(refs)?;
    let view = View::open(&top)?;
    let (tips, mut known) = pushed_tips(&view, &lines)?;
    if tips.is_empty() {
        return Ok(Outcome {
            code: 0,
            lines: vec!["jkb scrub: nothing this push publishes needs a scan".to_owned()],
        });
    }
    server_holds(&view, url, &mut known, notes)?;
    let known: Vec<String> = known.into_iter().collect();
    let mut commits: BTreeSet<String> = BTreeSet::new();
    let mut findings: Vec<String> = Vec::new();
    for (i, tip) in tips.iter().enumerate() {
        let new = view.rev_list(&[tip], &known, None)?;
        commits.extend(new.iter().cloned());
        let allow = format!("allow-{i}");
        view.put(&allow, &view.blob_at(tip, ALLOW_PATH)?)?;
        if !new.is_empty() && !view.rev_list(&[tip], &known, Some(ALLOW_PATH))?.is_empty() {
            notes.push(format!(
                "jkb scrub: the pushed commits change {ALLOW_PATH}: its exemptions were applied as \
                 pushed (structural kinds only, never a denylist value)"
            ));
        }
        let listed = format!("commits-{i}");
        let mut list = new.join("\n");
        if !list.is_empty() {
            list.push('\n');
        }
        view.put(&listed, list.as_bytes())?;
        let at_list = format!("@{listed}");
        let mut args = vec!["--tree", tip];
        if !new.is_empty() {
            args.extend(["--diffs", &at_list, "--messages", &at_list]);
        }
        args.extend([
            "--allow-file",
            &allow,
            "--require-denylist",
            "--redact-entries",
        ]);
        let run = view.scan(&args, &at.host, None)?;
        match run.status {
            Some(0) => {}
            Some(1) => {
                for f in run.findings() {
                    if !findings.contains(&f) {
                        findings.push(f);
                    }
                }
            }
            _ => bail!("{}", run.reason()),
        }
    }
    if findings.is_empty() {
        return Ok(Outcome {
            code: 0,
            lines: vec![format!(
                "jkb scrub: scanned {} new commit(s) and {} tree(s) for personal identifiers: none found",
                commits.len(),
                tips.len()
            )],
        });
    }
    let mut lines = findings;
    lines.push(format!(
        "jkb scrub: {} finding(s) in what this push publishes (values are not printed): the push is \
         refused. Every pushed commit is published, so a later commit removing a value does not help: \
         rewrite the commits that add it, then push again.",
        lines.len()
    ));
    Ok(Outcome { code: 1, lines })
}

/// The advisory landing scan: what landing `head` on `onto` brings (`head ^onto`), in the repository
/// containing `checkout`. `onto` is read from the repository's refs, which the container writes: when
/// it names no branch, the repository's trunk stands in, and with neither the whole history is read.
///
/// # Errors
/// Why the scan could not run.
pub(crate) fn landing_scan(
    checkout: &Path,
    head: &str,
    onto: &str,
    host: &Host,
    bound: Duration,
) -> Result<ScanVerdict> {
    host.denylist()?;
    anyhow::ensure!(is_oid(head), "the head is not a full commit id");
    let view = View::open(checkout)?;
    anyhow::ensure!(
        view.object_type(head)?.as_deref() == Some("commit"),
        "{} is not a commit in this repository",
        short(head)
    );
    let mut base = crate::gitrepo::commit_of(checkout, &format!("refs/heads/{onto}"))?;
    if base.is_none() {
        if let Some(trunk) = crate::gitrepo::trunk(checkout)? {
            base = crate::gitrepo::commit_of(checkout, &trunk)?;
        }
    }
    let not: Vec<String> = base.into_iter().collect();
    let new = view.rev_list(&[head], &not, None)?;
    if new.is_empty() {
        return Ok(ScanVerdict::Clean { commits: 0 });
    }
    view.put("allow", &view.blob_at(head, ALLOW_PATH)?)?;
    view.put("commits", format!("{}\n", new.join("\n")).as_bytes())?;
    let run = view.scan(
        &[
            "--diffs",
            "@commits",
            "--messages",
            "@commits",
            "--allow-file",
            "allow",
            "--require-denylist",
            "--redact-entries",
        ],
        host,
        Some(bound),
    )?;
    match run.status {
        Some(0) => Ok(ScanVerdict::Clean { commits: new.len() }),
        Some(1) => {
            let lines: Vec<String> = run.findings().iter().map(|l| host.redact(l)).collect();
            Ok(ScanVerdict::Findings {
                count: lines.len(),
                lines,
            })
        }
        _ => bail!("{}", run.reason()),
    }
}

/// The host's landing scanner, which `jkb serve` installs: it finds the repository's checkout from the
/// daemon's own record (the root mount of its registered `repos/<key>` namespace, under the host's
/// `~/repos`), never from the request.
pub(crate) struct HostLandScan {
    repos_root: PathBuf,
    host: Host,
}

impl HostLandScan {
    /// Scanning checkouts under `$HOME/repos`, as `$HOME`.
    pub(crate) fn host() -> Self {
        let host = Host::from_env();
        let repos_root = host
            .home
            .clone()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("repos");
        Self { repos_root, host }
    }
}

impl LandScan for HostLandScan {
    fn scan_landing(
        &self,
        db: &jkb_core::Db,
        ask: &LandScanAsk,
    ) -> std::result::Result<ScanVerdict, String> {
        let said = crate::ci_poll::host_checkout(db, &ask.repo, &self.repos_root).and_then(|dir| {
            landing_scan(&dir, &ask.head, &ask.onto, &self.host, LAND_SCAN_BOUND)
                .map_err(|e| self.host.redact(&format!("{e:#}")))
        });
        let what = format!("scrub: {} {} onto {}", ask.repo, short(&ask.head), ask.onto);
        jkb_daemon::log::err(&match &said {
            Ok(ScanVerdict::Clean { commits }) => format!("{what}: clean ({commits} commits)"),
            Ok(ScanVerdict::Findings { count, .. }) => format!("{what}: {count} finding(s)"),
            Err(why) => format!("{what}: could not run: {why}"),
        });
        said
    }
}

/// git's ref lines, whole: one byte past [`MAX_REFS_BYTES`] refuses, since a scan of the first
/// lines alone would pass a push whose later refs nobody read.
///
/// # Errors
/// The read failed, or there was more than [`MAX_REFS_BYTES`].
pub(crate) fn read_refs(input: impl Read) -> Result<Vec<u8>> {
    let mut refs = Vec::new();
    input
        .take(MAX_REFS_BYTES + 1)
        .read_to_end(&mut refs)
        .context("reading git's ref lines")?;
    anyhow::ensure!(
        refs.len() as u64 <= MAX_REFS_BYTES,
        "git's ref lines run past {MAX_REFS_BYTES} bytes, so not every pushed ref could be read"
    );
    Ok(refs)
}

/// `jkb scrub …`. Exits the process with the scan's status when it is not 0: a failure to read
/// git's ref lines is the scan's own exit 2, like any other reason it cannot run.
pub(crate) fn run(cmd: &ScrubCmd) {
    match cmd {
        ScrubCmd::PrePush { remote, url } => {
            let outcome = match read_refs(std::io::stdin().lock())
                .and_then(|refs| Ok((refs, Pusher::from_env()?)))
            {
                Ok((refs, at)) => pre_push(remote, url, &refs, &at),
                Err(e) => Outcome {
                    code: 2,
                    lines: vec![format!("jkb scrub: the push cannot be scanned: {e:#}")],
                },
            };
            for line in &outcome.lines {
                eprintln!("{line}");
            }
            if outcome.code != 0 {
                std::process::exit(outcome.code);
            }
        }
    }
}

/// `jkb repo scrub [<repo>] [--on|--off]`.
///
/// # Errors
/// Not in a repository (with no repo named), or the daemon's refusal (anyone but the operator).
pub(crate) fn repo_scrub(
    backend: &dyn Backend,
    remote: bool,
    repo: Option<String>,
    on: Option<bool>,
    json: bool,
) -> Result<()> {
    let repo = match repo {
        Some(r) => r,
        None => crate::repo::repo_ctx()?.key,
    };
    let (repo, on) = match backend
        .call(Request::RepoScrub { repo, on })
        .map_err(|e| crate::ops_cli::op_error(e, remote, "repo.scrub"))?
    {
        Response::RepoScrubbed { repo, on } => (repo, on),
        other => bail!("unexpected response: {other:?}"),
    };
    if json {
        println!(
            "{}",
            serde_json::json!({ "repo": repo, "scrub_on_land": on })
        );
    } else if on {
        println!(
            "{repo}: staging.land scans what each landing brings for personal identifiers (an early \
             warning; the pre-push scan is the guarantee)"
        );
    } else {
        println!("{repo}: landings are not scanned (the pre-push scan still guards every push)");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
