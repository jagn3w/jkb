//! `jkb task reconcile`: which unfinished tasks of this repository look already done, judged
//! against the repository's default branch — a report, and a confirm step a person runs.
//!
//! **Proposals, never an auto-close.** `close-merged` closes on proof alone (a pull request number,
//! or a landing jkb recorded) and runs from the `post-merge` hook with no one there to confirm. A
//! reviewed commit found on trunk is evidence, not proof — a squash merge hides it, and a review of
//! a branch with no commits of its own has its head on trunk already — so it only ever proposes,
//! and `--confirm` closes exactly the tasks a person names, through `task.close_merged`, whose
//! `Land` permission is the operator's and a coordinator's. Two kinds of finding:
//!
//! - **Likely landed**: the task's reviewed commit — its review record's head, else a legacy
//!   `reviewed=` tag, which is printed as unverified — is an ancestor of trunk.
//! - **Likely obsolete**: every `path:line` the body names is gone at trunk, or the paths remain but
//!   none of the code it quotes does. A hint for whoever triages; never confirmable.
//!
//! Anything git could not answer is listed as unprobed, and is never read as *no*.
//!
//! The rules are pure functions over a task's facts and a [`TrunkReads`], which the checkout
//! answers and a test can answer instead.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use jkb_api::kb::{TagPair, TaskDetail};
use jkb_api::{Request, Response};
use jkb_fsm::Fact;

use crate::ops_cli::unexpected;
use crate::session_cli::Kb;
use crate::{gitrepo, repo};

/// The most distinct paths one run reads at trunk; a task naming more is unprobed.
const MAX_PATHS: usize = 200;
/// The shortest backtick span that counts as quoted code: shorter ones (`Option`, `--json`) are too
/// common to say anything about whether the code is still there.
const MIN_QUOTE_CHARS: usize = 16;
/// The most bytes of one file read at trunk.
const MAX_FILE_BYTES: usize = 4 << 20;

// ---- the rules ----------------------------------------------------------------------------------

/// Where a task's reviewed commit was read from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Source {
    /// The review record (`jkb task review record`), which the land gate reads.
    Review,
    /// A legacy `reviewed=` tag: content anyone who can tag the task could have written.
    Tag,
}

impl Source {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Review => "review",
            Self::Tag => "tag",
        }
    }

    const fn describe(self) -> &'static str {
        match self {
            Self::Review => "review record",
            Self::Tag => "unverified tag content",
        }
    }
}

/// The reviewed commit a task's facts name, and where from. The review record wins over a tag.
fn evidence<'a>(reviewed: Option<&'a str>, tags: &'a [TagPair]) -> Option<(&'a str, Source)> {
    if let Some(sha) = reviewed.filter(|s| !s.is_empty()) {
        return Some((sha, Source::Review));
    }
    tags.iter()
        .find(|t| t.facet == "reviewed" && !t.value.is_empty())
        .map(|t| (t.value.as_str(), Source::Tag))
}

/// Whether a commit is on trunk, as git answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Ancestry {
    /// It is an ancestor of trunk; its full id.
    Ancestor(String),
    /// It is in this repository and not an ancestor of trunk.
    NotAncestor,
    /// Not established: no such commit here, or git could not say. Never a *no*.
    Unknown(String),
}

/// One file at trunk, as git answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AtTrunk {
    /// Nothing at that path.
    Absent,
    /// A text file.
    Text(String),
    /// Something is there whose text was not read: binary, too large, a link, a directory.
    Opaque,
    /// Not established.
    Unreadable(String),
}

/// What reconcile asks git, at the trunk commit it resolved once.
pub(crate) trait TrunkReads {
    /// Whether `sha` (a full or abbreviated id) is an ancestor of trunk.
    fn ancestry(&self, sha: &str) -> Ancestry;
    /// `commit`'s subject line, when git answers.
    fn subject(&self, commit: &str) -> Option<String>;
    /// `path` at trunk.
    fn file(&self, path: &str) -> AtTrunk;
}

/// A likely-landed proposal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Proposal {
    /// The reviewed commit's full id.
    pub(crate) sha: String,
    pub(crate) source: Source,
    pub(crate) subject: Option<String>,
}

/// What a task's reviewed commit says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Landed {
    /// Proposed: the reviewed commit is on trunk.
    Proposed(Proposal),
    /// The reviewed commit is not on trunk.
    NotOnTrunk,
    /// The task names no reviewed commit.
    NoEvidence,
    /// Not established, and why.
    Unprobed(String),
}

/// Whether a task with review head `reviewed` and `tags` is a likely-landed proposal.
pub(crate) fn landed_proposal(
    reviewed: Option<&str>,
    tags: &[TagPair],
    reads: &dyn TrunkReads,
) -> Landed {
    let Some((sha, source)) = evidence(reviewed, tags) else {
        return Landed::NoEvidence;
    };
    match reads.ancestry(sha) {
        Ancestry::Ancestor(full) => Landed::Proposed(Proposal {
            subject: reads.subject(&full),
            sha: full,
            source,
        }),
        Ancestry::NotAncestor => Landed::NotOnTrunk,
        Ancestry::Unknown(why) => Landed::Unprobed(format!(
            "its reviewed commit {sha} ({}) could not be checked against trunk: {why}",
            source.describe()
        )),
    }
}

/// A `path:line` a task's body names.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct CodeRef {
    pub(crate) path: String,
    pub(crate) line: u64,
}

/// Whether `c` can be part of a `path:line` token.
fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | ':')
}

/// Whether `path` reads as a file in a repository: relative, with real components, and either a
/// directory in it or a file name with an extension that starts with a letter (so `v1.2` and a
/// clock time are not paths).
fn looks_like_path(path: &str) -> bool {
    if path.is_empty() || path.starts_with('/') {
        return false;
    }
    let parts: Vec<&str> = path.split('/').collect();
    if parts
        .iter()
        .any(|p| p.is_empty() || *p == "." || *p == "..")
    {
        return false;
    }
    let name = parts.last().copied().unwrap_or_default();
    let extension = name
        .rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map(|(_, ext)| ext);
    let has_extension =
        extension.is_some_and(|e| e.chars().next().is_some_and(|c| c.is_ascii_alphabetic()));
    parts.len() > 1 || has_extension
}

/// The top-level domains a dotted `host:port` ends in, which no file name here does.
const HOST_SUFFIXES: &[&str] = &[
    "com",
    "org",
    "net",
    "io",
    "dev",
    "app",
    "ai",
    "co",
    "edu",
    "gov",
    "local",
    "internal",
    "localhost",
];

/// Whether `path` begins with a dotted host name (`api.github.com`), as a `host:port` or a URL
/// written without its scheme does.
fn starts_with_host(path: &str) -> bool {
    let first = path.split('/').next().unwrap_or_default();
    first
        .rsplit_once('.')
        .is_some_and(|(_, tld)| HOST_SUFFIXES.contains(&tld.to_ascii_lowercase().as_str()))
}

/// The `path:line` references in `body`, deduplicated, in order of first mention. A URL's
/// `host:port` is not one, with or without its scheme (`api.github.com:443`), nor is a bare
/// `word:12`.
pub(crate) fn code_refs(body: &str) -> Vec<CodeRef> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for token in body.split(|c: char| !token_char(c)) {
        if token.contains("://") {
            continue;
        }
        let mut parts = token.split(':');
        let (Some(path), Some(line)) = (parts.next(), parts.next()) else {
            continue;
        };
        let path = path.strip_prefix("./").unwrap_or(path);
        let digits: String = line.chars().take_while(char::is_ascii_digit).collect();
        let Ok(line) = digits.parse::<u64>() else {
            continue;
        };
        if !looks_like_path(path) || starts_with_host(path) {
            continue;
        }
        let r = CodeRef {
            path: path.to_owned(),
            line,
        };
        if seen.insert(r.clone()) {
            out.push(r);
        }
    }
    out
}

/// The code `body` quotes: single-line backtick spans of at least [`MIN_QUOTE_CHARS`] characters,
/// outside fenced blocks, that are not themselves a `path:line` or a path.
pub(crate) fn quotes(body: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut fenced = false;
    for line in body.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let pieces = line.split('`').count();
        for (i, span) in line.split('`').enumerate() {
            // Odd pieces are inside a span; a trailing unclosed one is not a span.
            if i % 2 == 0 || i + 1 == pieces {
                continue;
            }
            let span = span.trim();
            if span.chars().count() < MIN_QUOTE_CHARS || is_reference(span) {
                continue;
            }
            if !out.iter().any(|q| q == span) {
                out.push(span.to_owned());
            }
        }
    }
    out
}

/// Whether a span is a path or a `path:line` rather than code: one token of path characters whose
/// part before any `:` reads as a path.
fn is_reference(span: &str) -> bool {
    span.chars().all(token_char) && looks_like_path(span.split(':').next().unwrap_or_default())
}

/// Why a task is likely obsolete.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    /// Every path it names is gone at trunk.
    FileGone,
    /// The paths remain, but none of the code it quotes does.
    QuotedCodeGone,
}

impl Reason {
    const fn as_str(self) -> &'static str {
        match self {
            Self::FileGone => "file_gone",
            Self::QuotedCodeGone => "quoted_code_gone",
        }
    }

    const fn describe(self) -> &'static str {
        match self {
            Self::FileGone => "every file it names is gone at trunk",
            Self::QuotedCodeGone => "none of the code it quotes is in the files it names at trunk",
        }
    }
}

/// What a task's references say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Staleness {
    /// Nothing suggests it is obsolete (or it names no code).
    NotFlagged,
    /// Likely obsolete; each reference, and whether its path is at trunk.
    Flagged(Reason, Vec<(CodeRef, bool)>),
    /// Not established, and why.
    Unprobed(String),
}

/// Whether a reference names a file by its path from the repository's top (`crates/a/b.rs`). A bare
/// file name (`gitrepo.rs`) does not: it names a file somewhere in the tree, and looking it up at
/// the top would find it absent wherever it lives.
fn is_repo_relative(r: &CodeRef) -> bool {
    r.path.contains('/')
}

/// Whether a task whose body names `refs` and quotes `quoted` is likely obsolete at trunk.
///
/// Only repo-relative references are probed ([`is_repo_relative`]); bare file names are left
/// unresolved and never flag a task. A task naming nothing else is unprobed.
pub(crate) fn staleness(refs: &[CodeRef], quoted: &[String], reads: &dyn TrunkReads) -> Staleness {
    let (refs, bare): (Vec<CodeRef>, Vec<CodeRef>) =
        refs.iter().cloned().partition(is_repo_relative);
    let bare_names = || {
        bare.iter()
            .map(|r| format!("{}:{}", r.path, r.line))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if refs.is_empty() {
        return if bare.is_empty() {
            Staleness::NotFlagged
        } else {
            Staleness::Unprobed(format!(
                "it names files only by bare name ({}), which this probe does not resolve",
                bare_names()
            ))
        };
    }
    match probe(&refs, quoted, reads) {
        // A bare name is a file that was not read: it may be present, and may hold the quote, so
        // neither "every file it names is gone" nor "the quoted code is gone" is established.
        Staleness::Flagged(..) if !bare.is_empty() => Staleness::Unprobed(format!(
            "it also names files by bare name ({}), which this probe does not resolve, so whether \
             they are gone is not established",
            bare_names()
        )),
        verdict => verdict,
    }
}

/// [`staleness`] over repo-relative references alone.
fn probe(refs: &[CodeRef], quoted: &[String], reads: &dyn TrunkReads) -> Staleness {
    let mut files: BTreeMap<&str, AtTrunk> = BTreeMap::new();
    for r in refs {
        if files.contains_key(r.path.as_str()) {
            continue;
        }
        let at = reads.file(&r.path);
        if let AtTrunk::Unreadable(why) = &at {
            return Staleness::Unprobed(format!("`{}` could not be read at trunk: {why}", r.path));
        }
        files.insert(&r.path, at);
    }
    let with_presence = || {
        refs.iter()
            .map(|r| {
                (
                    r.clone(),
                    files.get(r.path.as_str()) != Some(&AtTrunk::Absent),
                )
            })
            .collect::<Vec<_>>()
    };
    if files.values().all(|f| *f == AtTrunk::Absent) {
        return Staleness::Flagged(Reason::FileGone, with_presence());
    }
    if quoted.is_empty() || files.values().any(|f| *f == AtTrunk::Opaque) {
        // No quote to look for, or a file whose text was not read and might hold one.
        return Staleness::NotFlagged;
    }
    let any_quote_found = files.values().any(|f| match f {
        AtTrunk::Text(text) => quoted.iter().any(|q| text.contains(q.as_str())),
        _ => false,
    });
    if any_quote_found {
        Staleness::NotFlagged
    } else {
        Staleness::Flagged(Reason::QuotedCodeGone, with_presence())
    }
}

/// What git's merge-base of `full` and trunk says about `full`: on trunk when the base is `full`
/// itself, not on trunk when it is another commit or there is none (git exited 1), and not
/// established when git failed — never read as a *no*.
fn ancestry_of(full: String, base: Result<Option<String>>) -> Ancestry {
    match base {
        Ok(Some(base)) if base == full => Ancestry::Ancestor(full),
        Ok(_) => Ancestry::NotAncestor,
        Err(e) => Ancestry::Unknown(format!("{e:#}")),
    }
}

// ---- the checkout -------------------------------------------------------------------------------

/// [`TrunkReads`] in the checkout at `root`, at trunk commit `trunk`, caching each path's answer
/// for the run and reading at most [`MAX_PATHS`] of them.
struct Checkout {
    root: PathBuf,
    trunk: String,
    files: RefCell<BTreeMap<String, AtTrunk>>,
}

impl Checkout {
    fn new(root: &Path, trunk: &str) -> Self {
        Self {
            root: root.to_path_buf(),
            trunk: trunk.to_owned(),
            files: RefCell::new(BTreeMap::new()),
        }
    }
}

impl TrunkReads for Checkout {
    fn ancestry(&self, sha: &str) -> Ancestry {
        let full = match gitrepo::full_commit_id(&self.root, sha) {
            Ok(full) => full,
            Err(e) => return Ancestry::Unknown(format!("{e:#}")),
        };
        let base = gitrepo::merge_base_strict(&self.root, &full, &self.trunk);
        ancestry_of(full, base)
    }

    fn subject(&self, commit: &str) -> Option<String> {
        gitrepo::commit_subject(&self.root, commit).ok().flatten()
    }

    fn file(&self, path: &str) -> AtTrunk {
        if let Some(at) = self.files.borrow().get(path) {
            return at.clone();
        }
        if self.files.borrow().len() >= MAX_PATHS {
            return AtTrunk::Unreadable(format!(
                "this run already read {MAX_PATHS} distinct paths, its cap"
            ));
        }
        let at = match gitrepo::code_file(
            &self.root,
            &self.root,
            path,
            None,
            Some(&self.trunk),
            &[],
            MAX_FILE_BYTES,
        ) {
            Ok(Some(file)) => match file.old {
                Some(gitrepo::Side::Absent) => AtTrunk::Absent,
                Some(gitrepo::Side::Text { text, .. }) => AtTrunk::Text(text),
                Some(_) => AtTrunk::Opaque,
                None => AtTrunk::Unreadable("git gave no base side".to_owned()),
            },
            Ok(None) => AtTrunk::Unreadable("the checkout is not readable here".to_owned()),
            Err(e) => AtTrunk::Unreadable(format!("{e:#}")),
        };
        self.files.borrow_mut().insert(path.to_owned(), at.clone());
        at
    }
}

// ---- the verb -----------------------------------------------------------------------------------

impl Kb<'_> {
    /// `task.show`.
    fn task_detail(&self, uid: &str) -> Result<TaskDetail> {
        match self.call(Request::TaskShow {
            uid: uid.to_owned(),
        })? {
            Response::Task { task, .. } => Ok(*task),
            other => unexpected("task.show", &other),
        }
    }
}

/// The repository and trunk a run judges against.
struct Here {
    key: String,
    trunk: String,
    trunk_commit: String,
    reads: Checkout,
}

fn here(kb: &Kb<'_>, repo: Option<String>) -> Result<Here> {
    let ctx = repo::repo_ctx().map_err(|e| anyhow::anyhow!("{e}"))?;
    let key = repo.unwrap_or_else(|| ctx.key.clone());
    // Commit ids are per-repository, and the probe runs in this checkout.
    anyhow::ensure!(
        key == ctx.key,
        "`--repo {key}` names a different repository from this checkout ({}), and the probe reads \
         this checkout's commits. Run it from {key}'s checkout.",
        ctx.key,
    );
    // Never a staging branch, whatever `origin/HEAD` happens to name in this checkout: judged
    // against one, every task that landed past it would go unproposed. A staging branch is a
    // task's land target, the record `jkb staging ls` reads; spent batches count too.
    let is_staging = |name: &str| -> Result<bool> {
        Ok(kb
            .staging(&key, true)?
            .iter()
            .any(|t| t.land_target == name))
    };
    let trunk =
        gitrepo::default_trunk(&ctx.root, is_staging).context("no trunk to reconcile against")?;
    let trunk_commit = gitrepo::rev_commit(&ctx.root, &trunk)?
        .with_context(|| format!("the trunk `{trunk}` names no commit here"))?;
    Ok(Here {
        reads: Checkout::new(&ctx.root, &trunk_commit),
        key,
        trunk,
        trunk_commit,
    })
}

/// One task's findings in a report.
struct Finding {
    uid: String,
    title: String,
    status: String,
    landed: Landed,
    stale: Staleness,
}

fn judge(detail: &TaskDetail, reads: &dyn TrunkReads) -> Finding {
    let item = &detail.item;
    let body = item.content.as_deref().unwrap_or_default();
    Finding {
        uid: item.uid.clone(),
        title: jkb_core::item::title_from(&item.uid, item.content.as_deref()),
        status: item.status.clone().unwrap_or_default(),
        landed: landed_proposal(detail.review.reviewed.as_deref(), &item.tags, reads),
        stale: staleness(&code_refs(body), &quotes(body), reads),
    }
}

/// What a report found, borrowed from the findings.
struct Report<'a> {
    landed: Vec<(&'a Finding, &'a Proposal)>,
    obsolete: Vec<Obsolete<'a>>,
    unprobed: Vec<(String, String)>,
}

/// A likely-obsolete finding.
struct Obsolete<'a> {
    finding: &'a Finding,
    reason: Reason,
    refs: &'a [(CodeRef, bool)],
}

impl<'a> Report<'a> {
    fn of(findings: &'a [Finding], mut unprobed: Vec<(String, String)>) -> Self {
        for f in findings {
            if let Landed::Unprobed(why) = &f.landed {
                unprobed.push((f.uid.clone(), why.clone()));
            }
            if let Staleness::Unprobed(why) = &f.stale {
                unprobed.push((f.uid.clone(), why.clone()));
            }
        }
        Self {
            landed: findings
                .iter()
                .filter_map(|f| match &f.landed {
                    Landed::Proposed(p) => Some((f, p)),
                    _ => None,
                })
                .collect(),
            obsolete: findings
                .iter()
                .filter_map(|f| match &f.stale {
                    Staleness::Flagged(reason, refs) => Some(Obsolete {
                        finding: f,
                        reason: *reason,
                        refs,
                    }),
                    _ => None,
                })
                .collect(),
            unprobed,
        }
    }

    fn json(&self, here: &Here) -> serde_json::Value {
        serde_json::json!({
            "repo": here.key,
            "trunk": here.trunk,
            "trunk_commit": here.trunk_commit,
            "landed": self.landed.iter().map(|(f, p)| serde_json::json!({
                "uid": f.uid, "title": f.title, "status": f.status, "sha": p.sha,
                "source": p.source.as_str(), "subject": p.subject,
            })).collect::<Vec<_>>(),
            "obsolete": self.obsolete.iter().map(|o| serde_json::json!({
                "uid": o.finding.uid, "title": o.finding.title, "reason": o.reason.as_str(),
                "refs": o.refs.iter().map(|(r, present)| serde_json::json!({
                    "path": r.path, "line": r.line,
                    "at_trunk": if *present { "present" } else { "absent" },
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
            "unprobed": self.unprobed.iter().map(|(uid, why)| serde_json::json!({
                "uid": uid, "why": why,
            })).collect::<Vec<_>>(),
        })
    }

    fn print(&self, here: &Here) {
        println!(
            "{} against {} ({})",
            here.key,
            here.trunk,
            short(&here.trunk_commit)
        );
        println!("likely landed: {}", self.landed.len());
        for (f, p) in &self.landed {
            println!("  {} [{}] {}", f.uid, f.status, f.title);
            println!(
                "      reviewed {} ({}) is on trunk: {}",
                short(&p.sha),
                p.source.describe(),
                p.subject.as_deref().unwrap_or("(no subject)")
            );
        }
        if !self.landed.is_empty() {
            println!(
                "  check each, then close the ones that landed: jkb task reconcile --confirm {}",
                self.landed
                    .iter()
                    .map(|(f, _)| f.uid.as_str())
                    .collect::<Vec<_>>()
                    .join(" ")
            );
        }
        println!("likely obsolete: {}", self.obsolete.len());
        for o in &self.obsolete {
            let f = o.finding;
            println!("  {} [{}] {}", f.uid, f.status, f.title);
            println!("      {}", o.reason.describe());
            for (r, present) in o.refs {
                let at = if *present { "present" } else { "absent" };
                println!("      {}:{} ({at} at trunk)", r.path, r.line);
            }
        }
        if !self.obsolete.is_empty() {
            println!("  a hint only: check each, then cancel it by hand or leave it");
        }
        if !self.unprobed.is_empty() {
            println!("unprobed: {}", self.unprobed.len());
            for (uid, why) in &self.unprobed {
                println!("  {uid} — {why}");
            }
        }
    }
}

/// `task reconcile [--repo <key>]`: report, changing nothing.
///
/// # Errors
/// The repository or its trunk cannot be resolved, or an op fails.
pub(crate) fn report(kb: &Kb<'_>, repo: Option<String>, json: bool) -> Result<()> {
    let here = here(kb, repo)?;
    let mut findings = Vec::new();
    let mut unread = Vec::new();
    for uid in kb.open_in_repo(&here.key, "reconcile")? {
        match kb.task_detail(&uid) {
            Ok(detail) => findings.push(judge(&detail, &here.reads)),
            // Deleted since the list was read, say: that task's verdict, not the run's.
            Err(e) => unread.push((uid, format!("could not be read: {e:#}"))),
        }
    }
    let report = Report::of(&findings, unread);
    if json {
        println!("{}", report.json(&here));
    } else {
        report.print(&here);
    }
    Ok(())
}

fn short(sha: &str) -> &str {
    sha.get(..12).unwrap_or(sha)
}

/// One `--confirm` verdict: why the task was not closed, or `None` if it was.
struct Confirmed {
    uid: String,
    held: Option<String>,
}

/// `task reconcile --confirm <uid>...`: close each named task that is a likely-landed proposal
/// now, probed again, through `task.close_merged` with its reviewed commit as the head.
///
/// # Errors
/// The repository or its trunk cannot be resolved, or any named task did not close.
pub(crate) fn confirm(
    kb: &Kb<'_>,
    repo: Option<String>,
    uids: &[String],
    json: bool,
) -> Result<()> {
    let here = here(kb, repo)?;
    let mut out = Vec::new();
    for uid in uids {
        let held = confirm_one(kb, &here, uid).unwrap_or_else(|e| Some(format!("{e:#}")));
        out.push(Confirmed {
            uid: uid.clone(),
            held,
        });
    }
    if json {
        println!(
            "{}",
            serde_json::Value::Array(
                out.iter()
                    .map(|c| serde_json::json!({
                        "uid": c.uid, "closed": c.held.is_none(), "held": c.held,
                    }))
                    .collect()
            )
        );
    } else {
        for c in &out {
            match &c.held {
                None => println!("closed {}", c.uid),
                Some(why) => println!("held {} — {why}", c.uid),
            }
        }
    }
    let held = out.iter().filter(|c| c.held.is_some()).count();
    anyhow::ensure!(
        held == 0,
        "{held} named task(s) did not close (listed above)"
    );
    Ok(())
}

/// Confirm one task: why it was held, or `None` once closed.
fn confirm_one(kb: &Kb<'_>, here: &Here, uid: &str) -> Result<Option<String>> {
    let detail = kb.task_detail(uid)?;
    let item = &detail.item;
    let status = item.status.as_deref().unwrap_or_default();
    if jkb_types::TaskStatus::is_terminal_str(Some(status)) {
        return Ok(Some(format!("it is already {status}")));
    }
    if !item
        .tags
        .iter()
        .any(|t| t.facet == "repo" && t.value == here.key)
    {
        return Ok(Some(format!(
            "it is not a task of {} (no `repo={}` tag), and the probe reads this checkout",
            here.key, here.key
        )));
    }
    let proposal = match landed_proposal(detail.review.reviewed.as_deref(), &item.tags, &here.reads)
    {
        Landed::Proposed(p) => p,
        Landed::NotOnTrunk => {
            return Ok(Some(format!(
                "not a likely-landed proposal: its reviewed commit is not on {}",
                here.trunk
            )))
        }
        Landed::NoEvidence => {
            return Ok(Some(
                "not a likely-landed proposal: it names no reviewed commit".to_owned(),
            ))
        }
        Landed::Unprobed(why) => {
            return Ok(Some(format!("not a likely-landed proposal: {why}")));
        }
    };
    let facts = kb.pr_facts(&item.uid)?;
    if !facts.writable {
        return Ok(Some(
            "filed outside the directories this client may write; confirm it on the host"
                .to_owned(),
        ));
    }
    let refusal = kb.close_merged(&facts, Fact::Yes, None, Some(&proposal.sha), false)?;
    Ok(refusal.map(|r| {
        if status == jkb_types::TaskStatus::Open.as_str() {
            // The lifecycle defines no landing from `open`: the work was never started through jkb.
            format!(
                "{} — it was never started, so the lifecycle records no landing for it; if its \
                 work did land, close it with `jkb task set {} --status done`",
                r.trim_end_matches('.'),
                item.uid
            )
        } else {
            r
        }
    }))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use jkb_api::kb::TagPair;

    use super::{
        ancestry_of, code_refs, landed_proposal, quotes, staleness, Ancestry, AtTrunk, CodeRef,
        Landed, Reason, Source, Staleness, TrunkReads,
    };

    /// git's answers, given by the test.
    #[derive(Default)]
    struct Fake {
        ancestry: BTreeMap<String, Ancestry>,
        files: BTreeMap<String, AtTrunk>,
    }

    impl TrunkReads for Fake {
        fn ancestry(&self, sha: &str) -> Ancestry {
            self.ancestry
                .get(sha)
                .cloned()
                .unwrap_or_else(|| Ancestry::Unknown(format!("`{sha}` names no commit")))
        }

        fn subject(&self, commit: &str) -> Option<String> {
            Some(format!("subject of {commit}"))
        }

        fn file(&self, path: &str) -> AtTrunk {
            self.files.get(path).cloned().unwrap_or(AtTrunk::Absent)
        }
    }

    fn tag(facet: &str, value: &str) -> TagPair {
        TagPair {
            facet: facet.to_owned(),
            value: value.to_owned(),
        }
    }

    fn on_trunk(sha: &str) -> (String, Ancestry) {
        (sha.to_owned(), Ancestry::Ancestor(format!("{sha}-full")))
    }

    #[test]
    fn a_reviewed_commit_on_trunk_is_proposed_with_its_source() {
        let reads = Fake {
            ancestry: [on_trunk("aaa"), on_trunk("bbb")].into_iter().collect(),
            ..Fake::default()
        };
        match landed_proposal(Some("aaa"), &[], &reads) {
            Landed::Proposed(p) => {
                assert_eq!((p.sha.as_str(), p.source), ("aaa-full", Source::Review));
                assert_eq!(p.subject.as_deref(), Some("subject of aaa-full"));
            }
            other => panic!("{other:?}"),
        }
        match landed_proposal(None, &[tag("reviewed", "bbb")], &reads) {
            Landed::Proposed(p) => assert_eq!(p.source, Source::Tag),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_review_record_wins_over_a_tag() {
        let reads = Fake {
            ancestry: [
                on_trunk("tagged"),
                ("recorded".to_owned(), Ancestry::NotAncestor),
            ]
            .into_iter()
            .collect(),
            ..Fake::default()
        };
        assert_eq!(
            landed_proposal(Some("recorded"), &[tag("reviewed", "tagged")], &reads),
            Landed::NotOnTrunk
        );
    }

    #[test]
    fn off_trunk_is_no_proposal_and_unknown_is_never_a_no() {
        let reads = Fake {
            ancestry: [("off".to_owned(), Ancestry::NotAncestor)]
                .into_iter()
                .collect(),
            ..Fake::default()
        };
        assert_eq!(
            landed_proposal(Some("off"), &[], &reads),
            Landed::NotOnTrunk
        );
        assert_eq!(landed_proposal(None, &[], &reads), Landed::NoEvidence);
        match landed_proposal(Some("elsewhere"), &[], &reads) {
            Landed::Unprobed(why) => assert!(why.contains("names no commit"), "{why}"),
            other => panic!("{other:?}"),
        }
        let failing = Fake {
            ancestry: [("x".to_owned(), Ancestry::Unknown("git failed".to_owned()))]
                .into_iter()
                .collect(),
            ..Fake::default()
        };
        match landed_proposal(None, &[tag("reviewed", "x")], &failing) {
            Landed::Unprobed(why) => {
                assert!(why.contains("git failed"), "{why}");
                assert!(why.contains("unverified tag content"), "{why}");
            }
            other => panic!("{other:?}"),
        }
    }

    fn r(path: &str, line: u64) -> CodeRef {
        CodeRef {
            path: path.to_owned(),
            line,
        }
    }

    #[test]
    fn references_are_paths_with_a_line() {
        let body = "See crates/a/b.rs:12 and (x.sh:3), plus ./scripts/c.sh:7.\n\
                    ```\nlet x = 1; // crates/in/fence.rs:40\n```\n\
                    Not https://h:443/path, nor foo:12, nor 13:08:11, nor v1.2:3, nor \
                    task:abc-12, nor /abs/x.rs:1. Again crates/a/b.rs:12.";
        assert_eq!(
            code_refs(body),
            vec![
                r("crates/a/b.rs", 12),
                r("x.sh", 3),
                r("scripts/c.sh", 7),
                r("crates/in/fence.rs", 40),
            ]
        );
        assert!(code_refs("http://localhost:8080 and https://h:443").is_empty());
        assert!(
            code_refs("api.github.com:443, github.com/o/r.rs:2, LOCALHOST.local:80").is_empty(),
            "a dotted host:port is no reference"
        );
        assert_eq!(code_refs("vite.config.ts:4"), vec![r("vite.config.ts", 4)]);
    }

    #[test]
    fn a_failing_merge_base_is_never_read_as_off_trunk() {
        let full = "aa".to_owned();
        assert_eq!(
            ancestry_of(full.clone(), Ok(Some(full.clone()))),
            Ancestry::Ancestor(full.clone())
        );
        assert_eq!(
            ancestry_of(full.clone(), Ok(Some("bb".to_owned()))),
            Ancestry::NotAncestor
        );
        assert_eq!(ancestry_of(full.clone(), Ok(None)), Ancestry::NotAncestor);
        match ancestry_of(
            full,
            Err(anyhow::anyhow!("git merge-base failed (exit 128)")),
        ) {
            Ancestry::Unknown(why) => assert!(why.contains("128"), "{why}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn quotes_are_long_backtick_spans_that_are_not_paths() {
        let body =
            "Fix `let total = count + 1;` and `short` there, and `self.files.borrow_mut()`.\n\
                    `crates/jkb-cli/src/main.rs:1858` is a reference, not a quote.\n\
                    ```\n`inside a fenced block entirely`\n```\n\
                    an unclosed `this span never closes at all";
        assert_eq!(
            quotes(body),
            vec![
                "let total = count + 1;".to_owned(),
                "self.files.borrow_mut()".to_owned()
            ]
        );
    }

    fn files(entries: &[(&str, AtTrunk)]) -> Fake {
        Fake {
            files: entries
                .iter()
                .map(|(p, a)| ((*p).to_owned(), a.clone()))
                .collect(),
            ..Fake::default()
        }
    }

    #[test]
    fn every_path_gone_is_flagged_file_gone() {
        let reads = files(&[]);
        match staleness(&[r("a/x.rs", 1), r("b/y.rs", 2)], &[], &reads) {
            Staleness::Flagged(Reason::FileGone, refs) => {
                assert!(refs.iter().all(|(_, present)| !present));
            }
            other => panic!("{other:?}"),
        }
    }

    /// A bare file name names a file somewhere in the tree: nothing at the top by that name is not
    /// the file being gone. It never flags a task, and a task naming nothing else is unprobed.
    #[test]
    fn a_bare_file_name_is_unresolved_and_never_flags() {
        let reads = files(&[]);
        match staleness(&[r("x.rs", 3)], &[], &reads) {
            Staleness::Unprobed(why) => assert!(why.contains("x.rs:3"), "{why}"),
            other => panic!("{other:?}"),
        }
        let quote = "let total = count + 1;".to_owned();
        let present = files(&[(
            "a/x.rs",
            AtTrunk::Text("let total = count + 1;\n".to_owned()),
        )]);
        assert_eq!(
            staleness(&[r("x.rs", 3), r("a/x.rs", 1)], &[quote], &present),
            Staleness::NotFlagged
        );
    }

    /// A bare name beside a repo-relative path is a file not read, as an opaque one is: the path
    /// being gone, or lacking the quote, does not make every named file gone or the quote gone.
    #[test]
    fn a_bare_name_beside_a_repo_path_never_flags() {
        let quote = "let total = count + 1;".to_owned();
        let lacking = files(&[("crates/a/y.rs", AtTrunk::Text("fn y() {}\n".to_owned()))]);
        let gone = files(&[]);
        for (reads, refs) in [
            (&lacking, [r("gitrepo.rs", 3), r("crates/a/y.rs", 1)]),
            (&gone, [r("gitrepo.rs", 3), r("crates/a/gone.rs", 1)]),
        ] {
            match staleness(&refs, std::slice::from_ref(&quote), reads) {
                Staleness::Unprobed(why) => assert!(why.contains("gitrepo.rs:3"), "{why}"),
                other => panic!("{refs:?}: {other:?}"),
            }
        }
        // Without the bare name, each is flagged: the bare name is what holds them back.
        assert!(matches!(
            staleness(
                &[r("crates/a/y.rs", 1)],
                std::slice::from_ref(&quote),
                &lacking
            ),
            Staleness::Flagged(Reason::QuotedCodeGone, _)
        ));
        assert!(matches!(
            staleness(&[r("crates/a/gone.rs", 1)], &[], &gone),
            Staleness::Flagged(Reason::FileGone, _)
        ));
    }

    #[test]
    fn present_paths_are_flagged_only_when_every_quote_is_gone() {
        let quote = "let total = count + 1;".to_owned();
        let other = "fn helper_that_moved()".to_owned();
        let reads = files(&[("a/x.rs", AtTrunk::Text("fn main() {}\n".to_owned()))]);
        match staleness(
            &[r("a/x.rs", 1), r("old/gone.rs", 3)],
            &[quote.clone(), other.clone()],
            &reads,
        ) {
            Staleness::Flagged(Reason::QuotedCodeGone, refs) => {
                assert_eq!(
                    refs,
                    vec![(r("a/x.rs", 1), true), (r("old/gone.rs", 3), false)]
                );
            }
            other => panic!("{other:?}"),
        }
        let still = files(&[(
            "a/x.rs",
            AtTrunk::Text("fn main() { let total = count + 1; }\n".to_owned()),
        )]);
        assert_eq!(
            staleness(&[r("a/x.rs", 1)], &[quote.clone(), other], &still),
            Staleness::NotFlagged,
            "one quote present"
        );
        assert_eq!(
            staleness(&[r("a/x.rs", 1)], &[], &reads),
            Staleness::NotFlagged,
            "no quotes, path present"
        );
        assert_eq!(
            staleness(&[r("a/x.rs", 1)], &quotes("`short span`"), &reads),
            Staleness::NotFlagged,
            "a quote under the minimum is ignored"
        );
        let opaque = files(&[("a/x.rs", AtTrunk::Opaque)]);
        assert_eq!(
            staleness(&[r("a/x.rs", 1)], std::slice::from_ref(&quote), &opaque),
            Staleness::NotFlagged,
            "a file whose text was not read might hold the quote"
        );
        let unreadable = files(&[("a/x.rs", AtTrunk::Unreadable("boom".to_owned()))]);
        match staleness(&[r("a/x.rs", 1)], &[quote], &unreadable) {
            Staleness::Unprobed(why) => assert!(why.contains("boom"), "{why}"),
            other => panic!("{other:?}"),
        }
        assert_eq!(staleness(&[], &[], &reads), Staleness::NotFlagged);
    }
}
