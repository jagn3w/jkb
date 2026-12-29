//! EVERY GIT COMMAND THE LAND RUNNER AND ITS GATE RUN, as a closed set of operations: the runner names
//! an operation ([`RepoOp`] in the real repository, inside the REPO jail; [`HostOp`] on the gate's own
//! area, as `jkb-land`), never an argument. Each builds its own argv here, from values validated here
//! ([`Branch`], [`Oid`]), after the hardening flags ([`HARDENING`]) — so no `-c alias.x=!sh`, no
//! option where a ref should be, and no subcommand outside the list can reach git.
//!
//! **The config audit runs before every operation, here** ([`audit`]): the repository's own config
//! (local, worktree, and a file either includes) may set only the repository-shape keys
//! [`config_key_allowed`] names, and its git directory must be its own. It was a function the runner
//! chose to call; it is now part of building the command, so there is no command without it.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use jkb_land_host::admitted;

use crate::jail::{self, Launcher, Plan, RepoRuns, Spawn};
use crate::trust::{RepoFd, Trusted};

/// The `-c` settings every git command here runs with, before its subcommand: no hooks, no
/// fsmonitor, no transport at all, no submodule entered, no automatic gc, no pager. A repository's
/// own value of any of them is outranked by these (`-c` is the highest scope), and the audit refuses
/// the keys that run programs besides.
pub const HARDENING: &[&str] = &[
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.fsmonitor=false",
    "-c",
    "protocol.allow=never",
    "-c",
    "diff.ignoreSubmodules=dirty",
    "-c",
    "submodule.recurse=false",
    "-c",
    "fetch.recurseSubmodules=false",
    "-c",
    "gc.auto=0",
    "-c",
    "core.pager=cat",
];

/// What [`RepoOp::FastImport`] runs in the REPO jail, as `/bin/sh -c IMPORT_SH jkb-rehearsal-import
/// <repository> <hardening flags>`: a fixed string, so no argument reaches the shell's parser.
///
/// fast-import never runs in the rehearsal's repository, which the agent's uid can write. Measured on
/// git 2.51.1: there, a hard link to another repository's file planted at `logs/HEAD` or
/// `logs/refs/heads/<branch>` is appended to even with `core.logAllRefUpdates=false` (git appends to
/// a reflog that exists), and one at `fast_import_crash_<pid>` is truncated and overwritten by the
/// crash report a broken repository provokes (`O_TRUNC`; in a pid namespace the pid is
/// predictable). The jail cannot stop either: a hard link is the same inode, not a path. So the
/// import is made in a bare repository in the jail's own `/tmp` (an empty tmpfs no one else sees:
/// every jail's argv mounts it, pinned by the jail tests), inside a `mktemp -d` directory that also
/// holds the pack, so no file of the import has a name another process could guess; and its
/// objects reach the rehearsal's repository by `index-pack --stdin` alone, which creates every file
/// `O_EXCL` and links it into place (a planted pack, index or reverse index is refused, never
/// written through, measured likewise). No ref is written there. The path-based plants (a
/// `gitdir:` file, symlinked `objects` or `logs`) are stopped by the jail's mounts alone, so they
/// are measured under the real `bwrap`: `in_jail_plants_write_nothing_outside_the_fixture`.
///
/// Measured on git 2.51.1, 2026-12-24, in the dev container outside the agent's sandbox with the
/// real `bwrap` launcher, by that `#[ignore]` test: a `gitdir:` file naming another repository's
/// `.git`; `objects`, `objects/pack`, `refs`, `refs/heads` and `logs` (with `.git` at `0311`)
/// symlinked to its; and hard links to its files at `refs/heads/staging`, `packed-refs`,
/// `logs/HEAD`, `logs/refs/heads/staging`, each pack, index and reverse index, and
/// `fast_import_crash_1` to `_64`. Each plant ran once with the rehearsal's stream and once with a
/// broken one (the `gitdir:` plant refused before git ran; the others exited 0 or 128), and after
/// every run the other repository was byte-identical, its modification times unchanged, and no
/// import directory was left on the host's `/tmp`. This is why the import runs in the jail's
/// private `/tmp` and not in the rehearsal's repository: there, git appends to a reflog that
/// exists even with `core.logAllRefUpdates=false`, and truncates `fast_import_crash_<pid>` through
/// a link.
pub const IMPORT_SH: &str = r#"set -eu
repo=$1; shift
d=$(mktemp -d /tmp/jkb-rehearsal-import.XXXXXX)
trap 'rm -rf "$d"' EXIT
r=$d/import.git
git "$@" init -q --bare "$r"
git -C "$r" "$@" -c core.logAllRefUpdates=false fast-import --quiet --done
git -C "$r" "$@" pack-objects --all --stdout -q </dev/null >"$d/import.pack"
git -C "$repo" "$@" index-pack --stdin <"$d/import.pack" >/dev/null
git -C "$r" "$@" for-each-ref --format='%(objectname) %(refname)'
"#;

/// A local branch name a landing may name: `name_problem`'s rules (git's `check-ref-format` for a
/// branch, no leading `-`, nothing that names another kind of ref).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch(String);

impl Branch {
    /// `name`, if it is one.
    ///
    /// # Errors
    /// Why it is not.
    pub fn new(name: &str) -> anyhow::Result<Self> {
        if let Some(why) = jkb_types::exec::land::name_problem(name) {
            anyhow::bail!(why);
        }
        Ok(Self(name.to_owned()))
    }

    /// The branch's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.0
    }

    /// `refs/heads/<name>`.
    #[must_use]
    pub fn full_ref(&self) -> String {
        format!("refs/heads/{}", self.0)
    }
}

/// An object id: 40 or 64 lower-case hex digits, nothing else.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Oid(String);

impl Oid {
    /// `hex`, if it is one.
    ///
    /// # Errors
    /// It is not 40 or 64 lower-case hex digits.
    pub fn new(hex: &str) -> anyhow::Result<Self> {
        anyhow::ensure!(
            (hex.len() == 40 || hex.len() == 64)
                && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
            "`{hex}` is not an object id"
        );
        Ok(Self(hex.to_owned()))
    }

    /// The hex.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A path in a commit's tree a land profile names (a pin file, a lockfile, the jkb kind's presence
/// check): [`jkb_types::exec::land::path_problem`]'s rules — relative, normal components only, of
/// `[A-Za-z0-9._/-]`, no `..`, no leading `/` or `-`, at most 256 bytes — so it is never an option,
/// never a revision expression, and never climbs out of the tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelPath(String);

impl RelPath {
    /// `path`, if it is one.
    ///
    /// # Errors
    /// Why it is not.
    pub fn new(path: &str) -> anyhow::Result<Self> {
        if let Some(why) = jkb_types::exec::land::path_problem("path", path) {
            anyhow::bail!(why);
        }
        Ok(Self(path.to_owned()))
    }

    /// The path.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A commit to look up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rev {
    /// A local branch's tip.
    Branch(Branch),
    /// An object.
    Oid(Oid),
    /// `HEAD`.
    Head,
}

impl Rev {
    fn arg(&self) -> String {
        match self {
            Self::Branch(b) => b.full_ref(),
            Self::Oid(o) => o.0.clone(),
            Self::Head => "HEAD".to_owned(),
        }
    }
}

/// Where in the REPO jail a [`RepoOp`] runs: the repository's root, or the worktree holding the
/// staging branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum At {
    /// The repository's root.
    Repo,
    /// The worktree bound beside it.
    Worktree,
}

/// A git operation in the real repository, inside the REPO jail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RepoOp {
    /// `symbolic-ref --quiet --short refs/remotes/origin/HEAD`: the default branch.
    OriginHead,
    /// `symbolic-ref --quiet refs/heads/<branch>`: succeeds when the branch is a symref.
    IsSymbolic(Branch),
    /// `symbolic-ref --quiet HEAD`: what HEAD names.
    HeadName,
    /// `rev-parse --verify --quiet <rev>^{commit}`.
    Commit(Rev),
    /// `cat-file --batch-check=%(objectname) %(objecttype)`, object ids on stdin.
    ObjectTypes,
    /// `pack-objects --stdout --revs -q`, revisions on stdin.
    PackObjects,
    /// `index-pack --stdin`, a pack on stdin.
    IndexPack,
    /// `merge-base --is-ancestor <a> <b>`.
    IsAncestor(Oid, Oid),
    /// `worktree list --porcelain`.
    WorktreeList,
    /// `update-ref --no-deref refs/heads/<branch> <to> <from>`: a compare-and-swap, of the branch the
    /// daemon admitted `landing` onto alone, and only forward (see [`repo_git`]).
    MoveBranch {
        /// The landing (`exec-<n>`) this move is for.
        landing: String,
        /// The branch.
        branch: Branch,
        /// Its new tip.
        to: Oid,
        /// The tip it must still have.
        from: Oid,
    },
    /// `status --porcelain --untracked-files=no`.
    Status,
    /// `fast-import --quiet --done` with `-c core.logAllRefUpdates=false`, a stream on stdin: of the
    /// land rehearsal's repository alone ([`RepoFd::rehearsal`]), at its root with no worktree bound.
    /// It runs [`IMPORT_SH`], not git in the repository: the import is made in a repository in the
    /// jail's own `/tmp`, and only its objects come into the rehearsal's, by `index-pack`. It prints
    /// `<object id> <ref>` for each ref the stream set, and sets none in the rehearsal's repository.
    FastImport,
    /// `merge --ff-only -q <to>` in the worktree holding `branch`: of the branch the daemon admitted
    /// `landing` onto alone, and only when HEAD there names exactly it (see [`repo_git`]).
    FastForward {
        /// The landing (`exec-<n>`) this move is for.
        landing: String,
        /// The branch HEAD must name.
        branch: Branch,
        /// Its new tip.
        to: Oid,
    },
}

impl RepoOp {
    /// The landing and branch a move names, if this op moves a branch.
    fn moves(&self) -> Option<(&str, &Branch)> {
        match self {
            Self::MoveBranch {
                landing, branch, ..
            }
            | Self::FastForward {
                landing, branch, ..
            } => Some((landing, branch)),
            _ => None,
        }
    }

    fn args(&self) -> Vec<String> {
        let v = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        match self {
            Self::OriginHead => v(&[
                "symbolic-ref",
                "--quiet",
                "--short",
                "refs/remotes/origin/HEAD",
            ]),
            Self::IsSymbolic(b) => vec!["symbolic-ref".into(), "--quiet".into(), b.full_ref()],
            Self::HeadName => v(&["symbolic-ref", "--quiet", "HEAD"]),
            Self::Commit(r) => vec![
                "rev-parse".into(),
                "--verify".into(),
                "--quiet".into(),
                format!("{}^{{commit}}", r.arg()),
            ],
            Self::ObjectTypes => v(&["cat-file", "--batch-check=%(objectname) %(objecttype)"]),
            Self::PackObjects => v(&["pack-objects", "--stdout", "--revs", "-q"]),
            Self::IndexPack => v(&["index-pack", "--stdin"]),
            Self::IsAncestor(a, b) => vec![
                "merge-base".into(),
                "--is-ancestor".into(),
                a.0.clone(),
                b.0.clone(),
            ],
            Self::WorktreeList => v(&["worktree", "list", "--porcelain"]),
            Self::MoveBranch {
                branch, to, from, ..
            } => vec![
                "update-ref".into(),
                "--no-deref".into(),
                branch.full_ref(),
                to.0.clone(),
                from.0.clone(),
            ],
            Self::Status => v(&["status", "--porcelain", "--untracked-files=no"]),
            // [`IMPORT_SH`] spells its git commands itself, after the hardening flags.
            Self::FastImport => Vec::new(),
            Self::FastForward { to, .. } => {
                vec![
                    "merge".into(),
                    "--ff-only".into(),
                    "-q".into(),
                    to.0.clone(),
                ]
            }
        }
    }
}

/// The REPO jail's git: `op` in the repository (or the worktree bound beside it), after the config
/// audit of that directory, run inside the same jail. The jail binds only the repository and that
/// worktree, with no network.
///
/// # Errors
/// The audit refused the repository, `at` names a worktree there is none of, the jail cannot be
/// built, or a branch move was refused: a move ([`RepoOp::MoveBranch`], [`RepoOp::FastForward`]) runs
/// only for a landing the daemon admitted (`jkb_land_host::admitted`, installed by the binary), in its repository and onto its
/// staging branch; never of a default trunk (`main`, `master`, `trunk`, `develop`, in any case) or
/// the branch `origin/HEAD` names; only forward; and a fast-forward only where HEAD names that branch.
/// [`RepoOp::FastImport`] is refused, before any git runs, unless `repo` is the rehearsal's
/// ([`RepoFd::rehearsal`]), at its root, with no worktree bound. With no `bwrap` ([`Launcher::missing`])
/// every operation is refused: none runs outside the jail.
pub fn repo_git(
    launcher: &Launcher,
    repo: &RepoFd,
    worktree: Option<&RepoFd>,
    at: At,
    op: &RepoOp,
) -> anyhow::Result<Spawn> {
    let dir = match at {
        At::Repo => repo.path().to_owned(),
        At::Worktree => worktree
            .ok_or_else(|| anyhow::anyhow!("no worktree is bound"))?
            .path()
            .to_owned(),
    };
    let roots: Vec<PathBuf> = std::iter::once(repo.path().to_owned())
        .chain(worktree.map(|w| w.path().to_owned()))
        .collect();
    import_aimed_at_the_rehearsal(repo, worktree, at, op)?;
    let jailed = |args: Vec<String>, runs: RepoRuns| -> anyhow::Result<Spawn> {
        let spec = jail::plan(Plan::Repo {
            repo,
            worktree,
            dir: dir.clone(),
            args: hardened(args),
            runs,
        })?;
        Ok(spec.command(launcher)?)
    };
    let here = |args: &[&str]| -> anyhow::Result<Output> {
        let mut sp = jailed(
            args.iter().map(|a| (*a).to_owned()).collect(),
            RepoRuns::Git,
        )?;
        Ok(sp.stdin(std::process::Stdio::null()).output()?)
    };
    audit(&dir, &roots, here)?;
    if let Some((landing, branch)) = op.moves() {
        let a = admitted(landing).ok_or_else(|| {
            anyhow::anyhow!(
                "refusing to move {}: landing {landing} is not one this runner was admitted",
                branch.name()
            )
        })?;
        anyhow::ensure!(
            a.repo == repo.key() && a.onto == branch.name(),
            "refusing to move {} in {}: landing {landing} was admitted onto {} in {}",
            branch.name(),
            repo.key(),
            a.onto,
            a.repo
        );
        anyhow::ensure!(
            !jkb_types::is_default_trunk(branch.name()),
            "refusing to move {}: a default trunk is never a landing's target",
            branch.name()
        );
        let origin = here(&[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ])?;
        let default = String::from_utf8_lossy(&origin.stdout).trim().to_owned();
        anyhow::ensure!(
            !default
                .strip_prefix("origin/")
                .is_some_and(|d| d.eq_ignore_ascii_case(branch.name())),
            "refusing to move {}: it is this repository's default branch ({default})",
            branch.name()
        );
        match op {
            RepoOp::MoveBranch { to, from, .. } => anyhow::ensure!(
                here(&["merge-base", "--is-ancestor", &from.0, &to.0])?
                    .status
                    .success(),
                "refusing to move {} to {}: not a descendant of {}",
                branch.name(),
                to.0,
                from.0
            ),
            RepoOp::FastForward { .. } => {
                let head = here(&["symbolic-ref", "--quiet", "HEAD"])?;
                anyhow::ensure!(
                    String::from_utf8_lossy(&head.stdout).trim() == branch.full_ref(),
                    "refusing to fast-forward {}: HEAD here names [{}]",
                    branch.name(),
                    String::from_utf8_lossy(&head.stdout).trim()
                );
            }
            _ => {}
        }
    }
    let runs = if *op == RepoOp::FastImport {
        RepoRuns::PrivateImport
    } else {
        RepoRuns::Git
    };
    jailed(op.args(), runs)
}

/// Refuse [`RepoOp::FastImport`] unless `repo` is the rehearsal's ([`RepoFd::rehearsal`]), at its
/// root, with no worktree bound. Every other op passes.
///
/// # Errors
/// The refusal.
fn import_aimed_at_the_rehearsal(
    repo: &RepoFd,
    worktree: Option<&RepoFd>,
    at: At,
    op: &RepoOp,
) -> anyhow::Result<()> {
    if *op == RepoOp::FastImport {
        anyhow::ensure!(
            repo.is_rehearsal(),
            "refusing to fast-import into {}: only the land rehearsal's own repository ({}, opened as \
             the rehearsal's) is imported into",
            repo.path().display(),
            crate::trust::REHEARSAL_KEY
        );
        anyhow::ensure!(
            worktree.is_none() && at == At::Repo,
            "refusing to fast-import into {}: the import is made at the repository's root, with no \
             worktree bound",
            repo.path().display()
        );
    }
    Ok(())
}

/// A git operation on the gate's own area, run as `jkb-land` outside any jail: only on paths no agent
/// can write ([`Trusted`]), never on anything the gate jail wrote (which only the export jail reads).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostOp {
    /// `init -q --bare objects.git`, in the repository's land area.
    InitObjects,
    /// `index-pack --stdin`, a pack on stdin.
    IndexPack,
    /// `rev-parse --verify --quiet <oid>^{commit}`.
    Commit(Oid),
    /// `rev-parse --verify --quiet <oid>^{tree}`.
    Tree(Oid),
    /// `merge-base --is-ancestor <a> <b>`.
    IsAncestor(Oid, Oid),
    /// `update-ref --no-deref refs/heads/<branch> <oid>`.
    SetBranch(Branch, Oid),
    /// `cat-file -p <oid>:rust-toolchain.toml`: the head's toolchain pin.
    ToolchainPin(Oid),
    /// `cat-file -p <oid>:<path>`: a file a land profile names in the head (a pin file), or whether
    /// one is there at all (the `jkb` kind's presence check).
    PinFile(Oid, RelPath),
    /// `clone -q --shared --no-checkout <area>/objects.git work`, in the repository's land area.
    CloneWork,
    /// `remote remove origin`.
    RemoveOrigin,
    /// `symbolic-ref HEAD refs/heads/jkb-land-unborn`: HEAD on an unborn branch.
    UnbornHead,
    /// `rev-list --merges <a>..<b>`.
    Merges(Oid, Oid),
    /// `rev-list --count <a>..<b>`.
    Count(Oid, Oid),
    /// `rev-list --count --no-merges --right-only --cherry-pick <a>...<b>`.
    ReplayCount(Oid, Oid),
    /// `pack-objects --stdout --revs -q`, revisions on stdin.
    PackObjects,
    /// `pack-refs --all --prune`.
    PackRefs,
}

impl HostOp {
    fn args(&self, dir: &Trusted) -> Vec<String> {
        let v = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        match self {
            Self::InitObjects => v(&["init", "-q", "--bare", "objects.git"]),
            Self::IndexPack => v(&["index-pack", "--stdin"]),
            Self::Commit(o) => v(&[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{}^{{commit}}", o.0),
            ]),
            Self::Tree(o) => v(&[
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("{}^{{tree}}", o.0),
            ]),
            Self::IsAncestor(a, b) => v(&["merge-base", "--is-ancestor", &a.0, &b.0]),
            Self::SetBranch(b, o) => v(&["update-ref", "--no-deref", &b.full_ref(), &o.0]),
            Self::ToolchainPin(o) => {
                v(&["cat-file", "-p", &format!("{}:rust-toolchain.toml", o.0)])
            }
            Self::PinFile(o, p) => v(&["cat-file", "-p", &format!("{}:{}", o.0, p.0)]),
            Self::CloneWork => {
                let from = dir.path().join("objects.git").display().to_string();
                v(&[
                    "-c",
                    "protocol.file.allow=always",
                    "clone",
                    "-q",
                    "--shared",
                    "--no-checkout",
                    &from,
                    "work",
                ])
            }
            Self::RemoveOrigin => v(&["remote", "remove", "origin"]),
            Self::UnbornHead => v(&["symbolic-ref", "HEAD", "refs/heads/jkb-land-unborn"]),
            Self::Merges(a, b) => v(&["rev-list", "--merges", &format!("{}..{}", a.0, b.0)]),
            Self::Count(a, b) => v(&["rev-list", "--count", &format!("{}..{}", a.0, b.0)]),
            Self::ReplayCount(a, b) => v(&[
                "rev-list",
                "--count",
                "--no-merges",
                "--right-only",
                "--cherry-pick",
                &format!("{}...{}", a.0, b.0),
            ]),
            Self::PackObjects => v(&["pack-objects", "--stdout", "--revs", "-q"]),
            Self::PackRefs => v(&["pack-refs", "--all", "--prune"]),
        }
    }
}

/// The shell every host git runs through: `umask 022`, then `exec git` with the arguments unchanged
/// (`$0` is `git`, `"$@"` the rest, never parsed). What git creates in the land area — `objects.git`,
/// `work/`, their directories, packs and refs — is then `0755`/`0644` whatever umask the gate was
/// started with: under the land uid's `002`, `git init` made `objects.git` `0775`, which
/// [`Trusted::check`] refuses, so no landing could pass. Not `--shared=0644` (or
/// `core.sharedRepository` by `-c`): `init` records it in the store's own config, which the audit
/// refuses. A fixed string: no argument reaches the shell's parser.
pub const HOST_GIT_SH: &str = "umask 022 && exec git \"$@\"";

/// git on the gate's own area: `op` in `dir`, after the config audit of `dir`. Hooks and fsmonitor
/// off, no transport but the clone of its own object store, no global or system config, git kept from
/// walking above `dir` to find a repository, the environment built from an allowlist, and everything
/// it creates no wider than `0755`/`0644` ([`HOST_GIT_SH`]).
///
/// # Errors
/// The audit refused `dir`.
pub fn host_git(dir: &Trusted, home: &Trusted, op: &HostOp) -> anyhow::Result<Spawn> {
    let command = |args: Vec<String>| -> Spawn {
        let mut c = Command::new("/bin/sh");
        c.env_clear()
            .envs([
                ("PATH", jail::system_path().as_str()),
                ("HOME", &home.path().display().to_string()),
                ("GIT_CONFIG_GLOBAL", "/dev/null"),
                ("GIT_CONFIG_NOSYSTEM", "1"),
                ("GIT_NO_REPLACE_OBJECTS", "1"),
                ("GIT_TERMINAL_PROMPT", "0"),
                ("GIT_COMMITTER_NAME", jail::COMMITTER.0),
                ("GIT_COMMITTER_EMAIL", jail::COMMITTER.1),
                ("LANG", "C.UTF-8"),
            ])
            .args(["-c", HOST_GIT_SH, "git", "-C"])
            .arg(dir.path())
            .args(hardened(args));
        if let Some(parent) = dir.path().parent() {
            c.env("GIT_CEILING_DIRECTORIES", parent);
        }
        Spawn::of(c)
    };
    audit(dir.path(), &[dir.path().to_owned()], |args| {
        let mut sp = command(args.iter().map(|a| (*a).to_owned()).collect());
        Ok(sp.stdin(std::process::Stdio::null()).output()?)
    })?;
    Ok(command(op.args(dir)))
}

/// [`HARDENING`], then `args`.
fn hardened(args: Vec<String>) -> Vec<String> {
    HARDENING
        .iter()
        .map(|a| (*a).to_owned())
        .chain(args)
        .collect()
}

/// Refuse to run git in `dir` when its repository could make git run a program: its own config sets
/// a key outside [`config_key_allowed`], or its git directory (or the common directory it takes its
/// config and refs from) lies outside `roots`. Read with `config --list` and `rev-parse`, which
/// execute nothing, through `run` — the same jail, or the same environment, the operation will have.
///
/// # Errors
/// The refusal, or git could not read the config at all.
fn audit(
    dir: &Path,
    roots: &[PathBuf],
    run: impl Fn(&[&str]) -> anyhow::Result<Output>,
) -> anyhow::Result<()> {
    let out = run(&["config", "--list", "--show-origin", "--show-scope", "-z"])?;
    anyhow::ensure!(
        out.status.success(),
        "refusing to run git in {}: git could not read its config ({})",
        dir.display(),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let mut fields = text.split('\0');
    while let (Some(scope), Some(origin), Some(entry)) =
        (fields.next(), fields.next(), fields.next())
    {
        let file = origin.strip_prefix("file:").unwrap_or(origin);
        let judged = match scope {
            "system" | "global" | "command" | "" => false,
            // A relative origin is the repository's own file (git names those from its directory).
            "unknown" => {
                !Path::new(file).is_absolute()
                    || roots.iter().any(|r| Path::new(file).starts_with(r))
            }
            _ => true,
        };
        let key = entry.split_once('\n').map_or(entry, |(k, _)| k);
        anyhow::ensure!(
            !judged || config_key_allowed(key),
            "refusing to run git in {}: its config sets `{key}` ({file}, {scope} scope), which is not \
             a repository-shape key and can make git run a program",
            dir.display()
        );
    }
    let out = run(&[
        "rev-parse",
        "--path-format=absolute",
        "--git-dir",
        "--git-common-dir",
    ])?;
    if out.status.success() {
        let text = String::from_utf8_lossy(&out.stdout);
        for d in text.lines() {
            anyhow::ensure!(
                roots.iter().any(|r| Path::new(d).starts_with(r)),
                "refusing to run git in {}: its git directory takes config and refs from {d}, \
                 outside the repository",
                dir.display()
            );
        }
    }
    Ok(())
}

/// Whether `key` (as git lists it: section and name lower-cased, a subsection verbatim) may appear in
/// a repository's own config — the **repository-shape** keys: where it fetches, what its branches
/// track, how it is laid out, who commits. An allowlist, not a denylist, because git keeps growing
/// keys that run programs (`core.fsmonitor`, `core.sshCommand`, `core.pager`, `*.textconv`, `filter.*`,
/// `merge.*.driver`, `credential.*`, `gpg.program`, `alias.*`, `pager.*`, `submodule.*.update`,
/// `include.*`) and a denylist fails open on the next one. The one list: `jkb-cli`'s audit of every
/// git call it makes re-exports this.
#[must_use]
pub fn config_key_allowed(key: &str) -> bool {
    let (section, rest) = key.split_once('.').unwrap_or((key, ""));
    let name = rest.rsplit('.').next().unwrap_or(rest);
    let has_sub = rest.contains('.');
    match section {
        "core" => {
            !has_sub
                && matches!(
                    name,
                    "repositoryformatversion"
                        | "filemode"
                        | "bare"
                        | "logallrefupdates"
                        | "ignorecase"
                        | "precomposeunicode"
                        | "symlinks"
                        | "autocrlf"
                        | "eol"
                        | "safecrlf"
                        | "abbrev"
                        | "quotepath"
                        | "sparsecheckout"
                        | "sparsecheckoutcone"
                        | "commitgraph"
                        | "splitindex"
                        | "untrackedcache"
                        | "multipackindex"
                )
        }
        "remote" => {
            has_sub
                && matches!(
                    name,
                    "url"
                        | "fetch"
                        | "pushurl"
                        | "push"
                        | "tagopt"
                        | "prune"
                        | "mirror"
                        | "promisor"
                        | "partialclonefilter"
                )
        }
        "branch" => {
            has_sub
                && matches!(
                    name,
                    "remote" | "merge" | "rebase" | "pushremote" | "description"
                        // VS Code's Git extension records a branch's merge base here.
                        | "vscode-merge-base"
                )
        }
        "submodule" => has_sub && matches!(name, "url" | "active" | "branch"),
        "extensions" => {
            !has_sub
                && matches!(
                    name,
                    "objectformat" | "refstorage" | "relativeworktrees" | "preciousobjects"
                )
        }
        "worktree" => !has_sub && name == "userelativepaths",
        // Scalar preferences with no program in them, key by key: a whole section admitted
        // `status.showUntrackedFiles=no`, which silences the dirty check a landing asks before it
        // writes a tree. `core.worktree` is gone for the same reason — it points checkout at any
        // directory, `$HOME` included (measured on git 2.51.1); jkb's worktrees are `.git` files.
        "user" => !has_sub && matches!(name, "name" | "email" | "signingkey" | "useconfigonly"),
        "init" => !has_sub && name == "defaultbranch",
        "pull" => !has_sub && matches!(name, "rebase" | "ff"),
        "push" => {
            !has_sub
                && matches!(
                    name,
                    "default" | "autosetupremote" | "followtags" | "recursesubmodules"
                )
        }
        "fetch" => {
            !has_sub
                && matches!(
                    name,
                    "prune" | "prunetags" | "writecommitgraph" | "recursesubmodules" | "parallel"
                )
        }
        "gc" => {
            !has_sub
                && matches!(
                    name,
                    "auto" | "autodetach" | "autopacklimit" | "reflogexpire" | "writecommitgraph"
                )
        }
        "rerere" => !has_sub && matches!(name, "enabled" | "autoupdate"),
        "log" => !has_sub && matches!(name, "date" | "decorate" | "follow" | "showsignature"),
        "commit" => !has_sub && matches!(name, "gpgsign" | "verbose" | "cleanup"),
        "tag" => !has_sub && matches!(name, "gpgsign" | "sort"),
        "index" => !has_sub && matches!(name, "version" | "threads" | "skiphash"),
        "pack" => !has_sub && matches!(name, "threads" | "writebitmaps"),
        "maintenance" => !has_sub && matches!(name, "auto" | "strategy"),
        // Display only: no key in either names a program or changes what a command reports.
        "advice" => !has_sub,
        "color" => true,
        "merge" | "diff" => {
            !has_sub && matches!(name, "conflictstyle" | "ff" | "renames" | "algorithm")
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests;
