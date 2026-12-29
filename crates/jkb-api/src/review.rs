//! A review's database steps (tasks S6.4 stage 5, design-s6-4.md F and G): filing its findings and
//! recording it against a branch.
//!
//! `jkb task review file` and `jkb task review record` resolve the repo, branch and HEAD with git
//! where they run and hand the rest to these ops, so a review logged in the dev container and one
//! logged on the host are the same rows. Pure database work (design H4), like [`crate::sessions`].
//!
//! **Findings are filed as `managed:` tasks, never through a mount.** A mount has the host's sync read
//! and write files at a path the client chose; filing through an op writes nothing but rows.

use jkb_core::location::{valid_ref, FACET_BRANCH};
use jkb_core::query::{Query, Scope};
use jkb_core::{item, mount, ns, tag, task, transition, WriteMeta};
use jkb_types::{ItemId, TaskStatus};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

use crate::sessions::{check_name, review_findings};
use crate::tasks::{writable_id, FileRoots};
use crate::{ApiError, ErrorCode};

/// The facet a filed finding names its file under, so repeated review areas can be told apart
/// (design D52.6). Content on the *finding*, never on the reviewed task: the review's own record
/// is in [`jkb_core::reviews`], not in tags.
pub const FACET_AREA: &str = jkb_core::workflow::store::FACET_AREA;

/// The most findings one `task.review_file` files. A review has tens; a reviewer that returned
/// thousands is broken, and each finding is a task, a mirror and a changelog entry.
pub const MAX_FINDINGS: usize = 1000;

/// The longest one-line summary a finding may have, in bytes.
pub const MAX_SUMMARY_BYTES: usize = 2048;

/// The longest scenario or fix a finding may carry, in bytes.
pub const MAX_DETAIL_BYTES: usize = 32 * 1024;

/// The most one filing's findings may take, serialized. It is one request, and a client of `jkb serve`
/// sends at most a mebibyte; a filing cannot be split, because a review is filed once. [`fit`] trims a
/// review's longest texts until it fits.
pub const MAX_FILING_BYTES: usize = 768 * 1024;

/// The shortest a scenario or fix is trimmed to by [`fit`].
const MIN_TRIMMED_BYTES: usize = 256;

/// What [`fit`] appends to a text it cut.
pub const TRIMMED: &str = " … (cut to fit one filing; the reviewer's result holds the rest)";

/// Cut `text` to at most `max` bytes, marked with [`TRIMMED`]; whether it was cut.
fn trim(text: &mut String, max: usize) -> bool {
    if text.len() <= max {
        return false;
    }
    let mut end = max.saturating_sub(TRIMMED.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.truncate(end);
    text.push_str(TRIMMED);
    true
}

/// Fit `findings` to one filing: every summary and file to [`MAX_SUMMARY_BYTES`] and every scenario and fix to
/// [`MAX_DETAIL_BYTES`], then the scenarios and fixes further, halving their allowance each round down
/// to [`MIN_TRIMMED_BYTES`], until the whole serializes within [`MAX_FILING_BYTES`]. Returns whether
/// anything was cut. A review that still does not fit — a thousand long summaries — is left for
/// [`file`] to refuse.
pub fn fit(findings: &mut [Finding]) -> bool {
    let size = |f: &[Finding]| serde_json::to_vec(f).map_or(usize::MAX, |v| v.len());
    let mut cut = false;
    for f in findings.iter_mut() {
        cut |= trim(&mut f.summary, MAX_SUMMARY_BYTES);
        if let Some(file) = &mut f.file {
            cut |= trim(file, MAX_SUMMARY_BYTES);
        }
        for text in [&mut f.scenario, &mut f.fix].into_iter().flatten() {
            cut |= trim(text, MAX_DETAIL_BYTES);
        }
    }
    let mut allowance = MAX_DETAIL_BYTES;
    while size(findings) > MAX_FILING_BYTES && allowance > MIN_TRIMMED_BYTES {
        allowance /= 2;
        for f in findings.iter_mut() {
            for text in [&mut f.scenario, &mut f.fix].into_iter().flatten() {
                cut |= trim(text, allowance);
            }
        }
    }
    cut
}

/// How serious a finding is: where it is filed, and at what priority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Severity {
    /// Blocks landing: priority 1.
    #[serde(rename = "must-fix")]
    MustFix,
    /// Priority 2.
    #[serde(rename = "concern")]
    Concern,
    /// Priority 3.
    #[serde(rename = "nit")]
    Nit,
}

impl Severity {
    /// The section it is filed under, below the review's namespace.
    #[must_use]
    pub const fn section(self) -> &'static str {
        match self {
            Self::MustFix => "must-fix",
            Self::Concern => "concern",
            Self::Nit => "nit",
        }
    }

    /// Its priority. The land gate counts priority 1 and above as must-fix
    /// ([`review_findings`]), so this is what makes a must-fix finding block.
    #[must_use]
    pub const fn priority(self) -> i64 {
        match self {
            Self::MustFix => 1,
            Self::Concern => 2,
            Self::Nit => 3,
        }
    }
}

/// One finding, as the reviewer workflow reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    /// How serious it is.
    pub severity: Severity,
    /// One line saying what is wrong. Line breaks are folded to spaces: it is the task's title.
    pub summary: String,
    /// The file it is in.
    #[serde(default)]
    pub file: Option<String>,
    /// The line it is at.
    #[serde(default)]
    pub line: Option<u64>,
    /// How it goes wrong.
    #[serde(default)]
    pub scenario: Option<String>,
    /// What to do about it.
    #[serde(default)]
    pub fix: Option<String>,
}

impl Finding {
    /// The task's title and body: the summary alone is the title ([`check_findings`] holds it to
    /// [`task::MAX_TITLE_CHARS`]); the body is the location on its first line, then the scenario and
    /// the fix. `None` for a finding with nothing but a summary.
    fn title_and_body(&self) -> (String, Option<String>) {
        let mut parts: Vec<String> = Vec::new();
        match (&self.file, self.line) {
            (Some(file), Some(line)) => parts.push(format!("{}:{line}", fold(file))),
            (Some(file), None) => parts.push(fold(file)),
            _ => {}
        }
        if let Some(s) = self.scenario.as_deref().filter(|s| !s.trim().is_empty()) {
            parts.push(s.trim().to_owned());
        }
        if let Some(f) = self.fix.as_deref().filter(|s| !s.trim().is_empty()) {
            parts.push(format!("Fix: {}", f.trim()));
        }
        let body = (!parts.is_empty()).then(|| parts.join("\n\n"));
        (fold(&self.summary), body)
    }
}

/// `text` on one line: a line break in a title would make the rest of it the body.
fn fold(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How the review ran, as the reviewer workflow reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewRun {
    /// How many reviewers were launched.
    pub reviewers: u64,
    /// How many of them came back.
    pub returned: u64,
    /// Why the review did not run, when it did not.
    #[serde(default)]
    pub error: Option<String>,
}

impl ReviewRun {
    /// Why this run is not a review the land gate may rely on: it reported an error, no reviewer ran,
    /// or not every reviewer came back — a partly read change with no findings reads as clean, and one
    /// with findings as complete.
    #[must_use]
    pub fn refusal(&self) -> Option<String> {
        if let Some(e) = &self.error {
            return Some(e.clone());
        }
        if self.reviewers == 0 {
            return Some("no reviewer read the change".to_owned());
        }
        (self.returned != self.reviewers).then(|| {
            format!(
                "{} of {} reviewers came back, so part of the change was not read",
                self.returned, self.reviewers
            )
        })
    }
}

/// `task.review_file`'s request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileAsk {
    /// The review's namespace, e.g. `repos/<repo>/codereviews/<folder>`, which must hold nothing yet;
    /// or a parent of rounds, e.g. `repos/<repo>/codereviews`, below which the filing gets a fresh
    /// round of its own ([`Filed::ns`] names it).
    pub ns: String,
    /// How the review ran. A review that did not run fully is refused: filed, it would let
    /// `task land` pass work nobody read.
    pub run: ReviewRun,
    /// What the reviewer found. Empty files one finished "clean review" item, so the review is on
    /// record: `task.review_record` refuses a findings namespace that holds nothing.
    pub findings: Vec<Finding>,
    /// The task this review is of, for a caller bound to none (the operator filing by hand): its
    /// findings are filed under that task's plan step, beside it. A caller held to one task files
    /// for that task, and naming another is refused. Absent, an unbound filing goes where its
    /// namespace says (a mapped step, else the repo's Open work › Inbox).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task: Option<String>,
}

/// What `task.review_file` filed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Filed {
    /// The review's namespace, normalized.
    pub ns: String,
    /// Each finding's task uid, in the order given.
    pub uids: Vec<String>,
    /// No findings were given, so one finished "clean review" item was filed instead.
    pub clean: bool,
    /// The uid of the plan step the findings were filed under. Defaulted when absent, so a newer
    /// client still reads an older server's answer.
    #[serde(default)]
    pub step: String,
    /// The parent of rounds the ask named, when it named one ([`jkb_core::reviews::is_rounds_parent`])
    /// and [`Self::ns`] is the fresh round derived below it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

/// The title of the item a clean review files.
pub const CLEAN_REVIEW: &str = "No findings — clean review";

fn invalid(why: impl Into<String>) -> ApiError {
    ApiError::with_code(ErrorCode::Invalid, why)
}

fn check_bytes(what: &str, value: &str, max: usize) -> Result<(), ApiError> {
    if value.len() > max {
        return Err(invalid(format!(
            "a finding's {what} of at most {max} bytes ({} given)",
            value.len()
        )));
    }
    Ok(())
}

/// `task.review_file`: file a review's findings as `managed:` tasks under `ask.ns`, one section per
/// severity (`must-fix`, `concern`, `nit`), each mirrored into `tasks/` like any task homed outside it
/// and tagged [`jkb_core::reviews::FINDING_TAG`], so a frontier query can leave findings out.
///
/// Given a parent of rounds (`repos/<repo>/codereviews`, or a namespace inside it that holds rounds:
/// [`jkb_core::reviews::is_rounds_parent`]), the filing goes into a fresh round below it,
/// `<parent>/<date>-<branch>-<n>` ([`jkb_core::reviews::fresh_round`], the branch the reviewed task
/// records), which [`Filed::ns`] names and `task.review_record` reads back from the same parent.
///
/// Refused when the review did not run fully ([`ReviewRun::refusal`]), when the namespace already
/// holds anything — a second filing into one review would mix two runs, and the gate reads them as
/// one — and when a `tasks` mount covers a section, where the host's sync would write the findings
/// into a file.
///
/// The findings are contained under the reviewed task's plan step, beside it ([`finding_under`]):
/// reachable from the plan of the work they review, and holding neither that task's frontier nor
/// its landing. [`Filed::step`] names the step.
///
/// # Errors
/// [`ErrorCode::Invalid`] for a malformed or occupied namespace, a covered section, an oversized
/// finding, or an [`FileAsk::task`] that names no task; [`ErrorCode::Forbidden`] for a caller held to
/// one task naming another; or a failed write.
pub fn file(
    conn: &Connection,
    meta: &WriteMeta,
    ask: &FileAsk,
    filed_by: &str,
    scope: Option<ItemId>,
) -> Result<Filed, ApiError> {
    if let Some(why) = ask.run.refusal() {
        return Err(invalid(format!(
            "this review did not run fully ({why}) — nothing was filed, because it would read as a \
             review of the whole change. Re-run the review."
        )));
    }
    check_findings(ask)?;
    let reviewed = reviewed_task(conn, ask, scope)?;
    let (root, parent) = filing_round(conn, ns::normalize(&ask.ns)?, reviewed)?;
    // Never into, above or below a recorded round: its findings were fixed when it was recorded, and a
    // must-fix filed beside them later would read as the round's (review round 2).
    if let Some(round) = jkb_core::reviews::round_overlapping(conn, &root)? {
        return Err(invalid(format!(
            "`{root}` overlaps the recorded review round `{round}` — file a review into a namespace \
             of its own"
        )));
    }
    if let Some(scope) = scope {
        check_filing_home(conn, scope, &root)?;
    }
    let held = Query {
        scope: Scope::Subtree(root.clone()),
        ..Query::default()
    }
    .evaluate(conn)?;
    if !held.is_empty() {
        return Err(invalid(format!(
            "`{root}` already holds {} item(s): a review's findings are filed once, into a namespace \
             of their own",
            held.len()
        )));
    }

    let under = finding_under(conn, &root, reviewed)?;
    let clean = ask.findings.is_empty();
    // The file each finding names, by position — its area, for telling repeated rounds apart.
    let files: Vec<Option<String>> = ask
        .findings
        .iter()
        .map(|f| {
            f.file
                .as_deref()
                .map(fold)
                // A path too long to be a tag is too long to be anyone's area; the finding is still
                // filed, it just joins no repetition.
                .filter(|f| !f.is_empty() && f.len() + FACET_AREA.len() <= tag::MAX_TAG_BYTES)
        })
        .collect();
    let entries: Vec<(String, i64, (String, Option<String>))> = if clean {
        vec![("summary".to_owned(), 3, (CLEAN_REVIEW.to_owned(), None))]
    } else {
        ask.findings
            .iter()
            .map(|f| {
                (
                    f.severity.section().to_owned(),
                    f.severity.priority(),
                    f.title_and_body(),
                )
            })
            .collect()
    };
    let mut uids = Vec::with_capacity(entries.len());
    let mut ids = Vec::with_capacity(entries.len());
    for (i, (section, priority, (title, body))) in entries.into_iter().enumerate() {
        let home = format!("{root}/{section}");
        let uid = format!("{}-{i}", task::mint_uid(&title));
        let mut spec = task::NewTask::new(uid.clone(), title, under.clone());
        // A finding goes under the reviewed task's step ([`finding_under`]), not a step anyone
        // chose: refusing it would lose the finding. It still counts toward the step's load.
        spec.over_cap = task::OverCap::Exempt;
        spec.body = body;
        spec.priority = Some(priority);
        spec.home = home;
        let id = task::create(conn, meta, &spec)?;
        let (facet, value) = jkb_core::reviews::FINDING_TAG;
        tag::apply(conn, meta, id, facet, value)?;
        if let Some(file) = files.get(i).and_then(Option::as_deref) {
            tag::apply(conn, meta, id, FACET_AREA, file)?;
        }
        if clean {
            task::set_status(conn, meta, id, TaskStatus::Done)?;
        }
        uids.push(uid);
        ids.push(id);
    }
    // What this filing holds, so recording it makes exactly these a task's round (and its scope).
    jkb_core::reviews::record_filing(conn, &root, &ids, filed_by)?;
    // Each finding names the task it was found in, for display (the clean-review item too, so a
    // round that found nothing still shows under its task). An unbound filing names none.
    if let Some(reviewed) = reviewed {
        jkb_core::reviews::link_findings(conn, meta, reviewed, &ids)?;
    }
    Ok(Filed {
        ns: root,
        uids,
        clean,
        step: step_of_filing(conn, &ids)?,
        parent,
    })
}

/// The uid of the plan step a filing's items were filed under, or empty when they are under none.
fn step_of_filing(conn: &Connection, ids: &[ItemId]) -> Result<String, ApiError> {
    let Some(&first) = ids.first() else {
        return Ok(String::new());
    };
    Ok(match jkb_core::containment::parent(conn, first)? {
        Some(step) => item::get(conn, step)?.map(|m| m.uid).unwrap_or_default(),
        None => String::new(),
    })
}

/// The round a filing that names `asked` files into, and the parent it was derived below.
///
/// A parent of rounds (`repos/<repo>/codereviews`: [`jkb_core::reviews::is_rounds_parent`]) names no
/// round, so the filing gets a fresh one of its own below it, named for the branch the reviewed task
/// records: no caller has to invent a name that cannot collide (the swarm's templates hand reviewers
/// the parent). An explicit leaf is filed where it says, or refused by [`file`]'s overlap check.
fn filing_round(
    conn: &Connection,
    asked: String,
    reviewed: Option<ItemId>,
) -> Result<(String, Option<String>), ApiError> {
    if !jkb_core::reviews::is_rounds_parent(conn, &asked)? {
        return Ok((asked, None));
    }
    let branch = match reviewed {
        Some(id) => tag::applications(conn, id)?
            .into_iter()
            .find(|(f, _)| f == FACET_BRANCH)
            .map(|(_, v)| v),
        None => None,
    };
    let round = jkb_core::reviews::fresh_round(conn, &asked, branch.as_deref())?;
    Ok((round, Some(asked)))
}

/// The round a recording of `branch` that names `asked` records: `asked` itself, or — `asked` being a
/// parent of rounds, below which [`filing_round`] derived this caller's round — the newest round
/// `actor` filed below it for a task of `branch` and has not recorded
/// ([`jkb_core::reviews::newest_unrecorded_filing_below`]), so a reviewer records under the same name
/// it filed with, and one label's round of another branch is never recorded as this one's.
fn recording_round(
    conn: &Connection,
    asked: String,
    actor: &str,
    branch: &str,
) -> Result<String, ApiError> {
    if !jkb_core::reviews::is_rounds_parent(conn, &asked)? {
        return Ok(asked);
    }
    jkb_core::reviews::newest_unrecorded_filing_below(conn, &asked, actor, branch)?.ok_or_else(
        || {
            invalid(format!(
                "`{asked}` holds rounds rather than being one, and this caller has filed no round \
                 below it for a task of branch `{branch}` that is not recorded yet — nothing was \
                 recorded. File the review of `{branch}` first (`jkb task review file --findings \
                 {asked}`), or name the round to record."
            ))
        },
    )
}

/// Where a review's findings are filed (`root` is the review's namespace, `reviewed` the task
/// [`reviewed_task`] resolved): **the one place** that decides it, in order:
///
/// 1. The reviewed task — the one the caller is held to (`scope`), else the one the ask names
///    ([`FileAsk::task`]) — when it is under a plan step: that step, the **nearest above the task**
///    ([`jkb_core::plan::step_of`]), never the task's own container. Beside the task, a
///    finding holds nothing; as a subtask of it, or of any task above it, it would hold that task
///    off the ready frontier and its landing.
/// 2. Otherwise (no reviewed task, or one under no step) the default step for each finding's home:
///    a step the review namespace is mapped to, else — a review under `repos/<R>/codereviews/…`
///    names repo R — R's Open work › Inbox. A review namespace mapped to no step that names no repo,
///    or names one this knowledge base does not know (a mistyped `repos/<repo>/…`), is refused here,
///    before anything is filed, with the remedy this surface has: a namespace under
///    `repos/<repo>/codereviews/` of a repo it knows. (The generic refusals' `--under` and "run it
///    in a mounted repo" are not things a filing can do.)
fn finding_under(
    conn: &Connection,
    root: &str,
    reviewed: Option<ItemId>,
) -> Result<task::Under, ApiError> {
    if let Some(reviewed) = reviewed {
        if let Some(step) = jkb_core::plan::step_of(conn, reviewed)? {
            return Ok(task::Under::Parent(step));
        }
    }
    if jkb_core::plan::mapped_step(conn, root)?.is_some() {
        return Ok(task::Under::Default { ambient_repo: None });
    }
    match mount::repo_of_namespace(root) {
        Some(repo) if jkb_core::plan::knows_repo(conn, &repo)? => {
            Ok(task::Under::Default { ambient_repo: None })
        }
        Some(repo) => Err(invalid(format!(
            "`{root}` names repo `{repo}`, which this knowledge base does not know (there is no \
             `repos/{repo}`): check the repo name, and file the review under \
             `repos/<repo>/codereviews/…` of a repo it knows (`jkb ns ls repos` lists them)"
        ))),
        None => Err(invalid(format!(
            "`{root}` names no repository, so its findings would be in no repo's Open work › Inbox: \
             file the review under `repos/<repo>/codereviews/…`"
        ))),
    }
}

/// The task a filing reviews: the one the caller is held to, else the one the ask names. A named uid
/// that is no task is refused, and so is a caller held to one task naming another.
fn reviewed_task(
    conn: &Connection,
    ask: &FileAsk,
    scope: Option<ItemId>,
) -> Result<Option<ItemId>, ApiError> {
    let named = match ask.task.as_deref() {
        Some(uid) => {
            let id = item::id_for_uid(conn, uid)?
                .ok_or_else(|| invalid(format!("no task `{uid}` to file this review for")))?;
            let kind = item::get(conn, id)?.map(|m| m.kind).unwrap_or_default();
            if kind != "task" {
                return Err(invalid(format!(
                    "`{uid}` is a {kind}, not a task: a review is filed for the task it reviews"
                )));
            }
            Some(id)
        }
        None => None,
    };
    match (scope, named) {
        (Some(held), Some(named)) if held != named => {
            let held_uid = item::get(conn, held)?.map(|m| m.uid).unwrap_or_default();
            Err(ApiError::with_code(
                ErrorCode::Forbidden,
                format!("a caller held to `{held_uid}` files findings only for that task"),
            ))
        }
        (Some(held), _) => Ok(Some(held)),
        (None, named) => Ok(named),
    }
}

/// A caller held to one task files only under its repository's `repos/<repo>/codereviews/`, found on
/// the task or the nearest task above it that records a `repo=`. Findings are ordinary open tasks,
/// mirrored into `tasks/` where a swarm picks work up, so a filing anywhere else is a new task on the
/// shared frontier that `task.add --under` would have refused.
fn check_filing_home(conn: &Connection, scope: ItemId, root: &str) -> Result<(), ApiError> {
    let mut at = Some(scope);
    let mut repo = None;
    for _ in 0..64 {
        let Some(id) = at else { break };
        repo = tag::applications(conn, id)?
            .into_iter()
            .find(|(f, _)| f == jkb_core::location::FACET_REPO)
            .map(|(_, v)| v);
        if repo.is_some() {
            break;
        }
        at = jkb_core::containment::parent(conn, id)?;
    }
    let Some(repo) = repo else {
        return Err(ApiError::with_code(
            ErrorCode::Forbidden,
            "a caller held to one task files a review only under its repository's codereviews, and \
             neither the task nor any task above it records a `repo=`",
        ));
    };
    let home = format!("repos/{repo}/codereviews/");
    if !root.starts_with(&home) {
        return Err(ApiError::with_code(
            ErrorCode::Forbidden,
            format!("a caller held to one task files a review only under `{home}`, not `{root}`"),
        ));
    }
    Ok(())
}

/// Refuse findings too many, too large, or with an empty summary.
fn check_findings(ask: &FileAsk) -> Result<(), ApiError> {
    if ask.findings.len() > MAX_FINDINGS {
        return Err(invalid(format!(
            "at most {MAX_FINDINGS} findings in one review ({} given)",
            ask.findings.len()
        )));
    }
    for (i, f) in ask.findings.iter().enumerate() {
        let summary = fold(&f.summary);
        if summary.is_empty() {
            return Err(invalid("a finding with an empty summary"));
        }
        // Every one before anything is written, so a refused round files none of its findings and the
        // reviewer workflow resubmits it whole. `task::create` would refuse the same title, but only
        // after the findings before it were filed.
        let n = summary.chars().count();
        if n > task::MAX_TITLE_CHARS {
            let head: String = summary.chars().take(40).collect();
            return Err(invalid(format!(
                "finding {} (\"{head}…\") has a summary of {n} characters; a finding's summary is its \
                 task's title, of at most {} characters. Shorten it and put the detail in the \
                 scenario — nothing from this review was filed",
                i + 1,
                task::MAX_TITLE_CHARS
            )));
        }
        check_bytes("summary", &f.summary, MAX_SUMMARY_BYTES)?;
        check_bytes("file", f.file.as_deref().unwrap_or(""), MAX_SUMMARY_BYTES)?;
        check_bytes(
            "scenario",
            f.scenario.as_deref().unwrap_or(""),
            MAX_DETAIL_BYTES,
        )?;
        check_bytes("fix", f.fix.as_deref().unwrap_or(""), MAX_DETAIL_BYTES)?;
    }
    let size = serde_json::to_vec(&ask.findings).map_or(usize::MAX, |v| v.len());
    if size > MAX_FILING_BYTES {
        return Err(invalid(format!(
            "these findings take {size} bytes and one filing takes at most {MAX_FILING_BYTES}, \
             even with their scenarios and fixes cut short; file fewer findings, or shorter summaries"
        )));
    }
    Ok(())
}

/// `task.review_record`'s request: a review of `branch` at `sha`, whose findings are under `findings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordAsk {
    /// The repo key (`repo=`).
    pub repo: String,
    /// The reviewed branch.
    pub branch: String,
    /// The reviewed HEAD, when the client could resolve it.
    #[serde(default)]
    pub sha: Option<String>,
    /// The namespace holding the review's findings, or the parent of rounds `task.review_file` was
    /// given, below which the caller's newest unrecorded filing for a task of [`Self::branch`] is the
    /// round recorded.
    pub findings: String,
}

/// One task a `task.review_record` tagged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recorded {
    /// Its uid.
    pub uid: String,
    /// It moved from `in_progress` to `needs_review`.
    pub moved_to_review: bool,
}

/// What a `task.review_record` did, and what it deliberately did not do.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recording {
    /// The tasks tagged.
    pub recorded: Vec<Recorded>,
    /// Tasks whose land target is this branch but whose work has not been grafted onto it yet, so the
    /// review cannot have covered them. Reported, because silence here reads as "everything was
    /// tagged".
    pub skipped_unlanded: Vec<String>,
    /// Skipped because a recorded branch value cannot be handed to git at all. Reported, not fatal:
    /// one malformed tag must not stop the whole branch being credited.
    pub unusable: Vec<String>,
    /// Kept on the wire for older clients, and always empty from this daemon: a task the review covers
    /// that is filed outside `jkb serve`'s file roots now refuses the whole recording, so a refused
    /// record never lands half a group. An older daemon put both that and [`Self::out_of_scope`] here.
    #[serde(default)]
    pub unwritable: Vec<String>,
    /// Tasks the review covers that are outside the one task a scoped caller is held to
    /// ([`Self::held_to`]), so the round was not recorded against them (D52.4). Expected, not a fault:
    /// see [`OutOfScope::covered`].
    #[serde(default)]
    pub out_of_scope: Vec<OutOfScope>,
    /// The uid of the task the caller is held to, whenever it is held to one.
    #[serde(default)]
    pub held_to: Option<String>,
    /// The findings namespace the round was recorded under: the one asked for, or — asked for a parent
    /// of rounds — the caller's round read back below it. Absent from an older daemon's answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub findings: Option<String>,
}

/// A task a scoped caller's review covers but did not record a round against.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutOfScope {
    /// Its uid.
    pub uid: String,
    /// The land gate reads this round for it anyway: it carries `branch=<the reviewed branch>`, and so
    /// does a task the round was recorded against, in the same repository — exactly the set
    /// [`crate::review_gate::landing`] judges together. When false, a reviewer bound to it (or the
    /// operator) has to record its review.
    pub covered: bool,
}

/// Whether `sha` is a whole git object id: 40 (SHA-1) or 64 (SHA-256) lowercase hex digits.
///
/// The land gate compares the recorded id with the head it lands **as strings**, so an abbreviated
/// id is a review of no head at all: `a601219d` once stalled the merge queue against the head
/// `a601219defc7…` it abbreviated. The op cannot resolve an abbreviation (it may have no checkout to
/// ask), so it refuses one, for every client alike; `jkb task review record --sha` resolves it first.
fn is_full_object_id(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The head a `task.review_waive` or `task.ran_on_host` names, refused unless it is a whole object id
/// ([`is_full_object_id`]), for every client alike.
///
/// A waiver passes the land gate only for the head it names, compared as a string, so an abbreviated
/// waiver waives nothing at all — silently; and a `gate_on_host` record of an abbreviation describes
/// no landing a reader can find. `jkb task land` sends the branch's whole head, read from
/// `refs/heads/<branch>`.
///
/// # Errors
/// [`ErrorCode::Invalid`] naming `op` when `sha` is not 40 or 64 lowercase hex digits.
pub(crate) fn whole_landed_head(op: &str, sha: &str) -> Result<(), ApiError> {
    if is_full_object_id(sha) {
        return Ok(());
    }
    Err(invalid(format!(
        "`{op}` refused: `{sha}` is not a whole commit id. The head it records is 40 or 64 \
         lowercase hex digits, because the land gate compares it with the landed head as a string \
         and an abbreviation matches no head. `git rev-parse refs/heads/<branch>` prints the whole \
         id."
    )))
}

/// `task.review_record`: record that a review ran against `ask.branch`, producing findings under
/// `ask.findings` (design D38.4).
///
/// Keyed by **branch**, because that is what a review knows: it reviewed a range on a branch, not a
/// task. Tasks are found through `branch=` (a session's own branch) **and** their branches' recorded
/// land target (the staging branch a batch lands on), so reviewing either level tags the work it
/// covers — see [`credited_by`]. A branch no task claims (trunk, an ad-hoc range) matches nothing and
/// returns an empty recording: reviewing an arbitrary range is a legitimate thing to do.
///
/// **Refused when the findings namespace holds nothing.** A review whose findings never reached the
/// knowledge base — a typo, a namespace renamed since — must never read as a clean review; this is the
/// moment the caller can still fix it, and the gate refuses the same thing later.
///
/// Recording moves `in_progress` to `needs_review` and is the **only** author of that transition
/// (design D38.6). It all happens in the one transaction the op runs in, each task's status read inside
/// it, so a task that landed meanwhile is not moved back, and an interrupted run tags nothing.
///
/// The round is **added** to the task's review record ([`jkb_core::reviews`]), never a tag: a second
/// run's findings do not retire the first run's still-open must-fix items (the gate unions every
/// recorded namespace), and the newest record's HEAD is the reviewed one. It is not a tag because a
/// tag is content a synced file can write, and this decides the land gate (D52.7, hole H3).
///
/// **Two different reasons a covered task goes unrecorded, reported apart.** A caller held to one task
/// records only for the work it is held to (D52.4); the rest are listed in
/// [`Recording::out_of_scope`], each saying whether the branch's round covers it at the land gate. A
/// task filed outside the client's file roots refuses the **whole** recording before anything is
/// written, naming each such task and its file: recording the rest would land half a group and leave
/// the operator to record it again on the host.
///
/// # Errors
/// [`ErrorCode::Invalid`] for a malformed ask (a reviewed SHA given must be a whole object id: see
/// `is_full_object_id`) or an empty findings namespace, a tagged task whose
/// tasks.md line the tags would break, or a failed write. [`ErrorCode::Forbidden`] when a task the
/// caller would record is filed outside its file roots.
pub fn record(
    conn: &Connection,
    meta: &WriteMeta,
    ask: &RecordAsk,
    roots: Option<&FileRoots>,
    actor: &str,
    scope: Option<ItemId>,
    source: jkb_core::reviews::RoundSource<'_>,
) -> Result<Recording, ApiError> {
    check_name("repo key", &ask.repo)?;
    check_name("branch", &ask.branch)?;
    valid_ref(&ask.branch)?;
    check_name("findings namespace", &ask.findings)?;
    let findings = recording_round(conn, ns::normalize(&ask.findings)?, actor, &ask.branch)?;
    // Absent is recorded as `unknown`, which matches no head; anything given must be a whole id.
    let sha = match ask.sha.as_deref() {
        None => "unknown",
        Some(s) if is_full_object_id(s) => s,
        Some(s) => {
            return Err(invalid(format!(
                "`{s}` is not a whole commit id: a reviewed SHA is 40 or 64 lowercase hex digits, \
                 because the land gate compares it with the head as a string and an abbreviation \
                 matches no head. `jkb task review record --sha` resolves an abbreviated id to the \
                 full one."
            )));
        }
    };
    if review_findings(conn, std::slice::from_ref(&findings))?.total == 0 {
        return Err(invalid(format!(
            "no findings found under `{findings}` — nothing was recorded. A review whose findings \
             never reached the KB must not be recorded as one: check the namespace exists (`jkb ls \
             {findings}`) and that `jkb task review file` filed the review into it."
        )));
    }

    let mut out = Recording {
        findings: Some(findings.clone()),
        ..Recording::default()
    };
    if let Some(s) = scope {
        out.held_to = item::get(conn, s)?.map(|m| m.uid);
    }
    // Every decision first, and only then any write: a task outside the file roots refuses the whole
    // recording, which must not have tagged the tasks walked before it.
    let mut credited: Vec<Credited> = Vec::new();
    let mut out_of_scope: Vec<Credited> = Vec::new();
    let ids = jkb_core::location::tasks_in_repo(&ask.repo).evaluate(conn)?;
    let metas = item::get_many(conn, &ids)?;
    for id in ids {
        let Some(m) = metas.get(&id) else { continue };
        let branches: Vec<String> = tag::applications(conn, id)?
            .into_iter()
            .filter(|(f, _)| f == FACET_BRANCH)
            .map(|(_, v)| v)
            .collect();
        // A branch value git cannot be handed at all costs its own row and no more: failing on one
        // recorded `reviewed=` for NO task, so one malformed tag anywhere in the repo turned every
        // landing in the batch into "never reviewed".
        if branches.iter().any(|b| valid_ref(b).is_err()) {
            out.unusable.push(m.uid.clone());
            continue;
        }
        let own_branch = match credited_by(conn, id, &branches, &ask.branch)? {
            Credit::OwnBranch => true,
            Credit::Grafted => false,
            Credit::LandsHereButHasNot => {
                out.skipped_unlanded.push(m.uid.clone());
                continue;
            }
            // Dropped, and that is right: this walks **every** task in the repo, so `Unrelated` is
            // overwhelmingly "records a different branch".
            Credit::Unrelated => continue,
        };
        let task = Credited {
            id,
            uid: m.uid.clone(),
            own_branch,
        };
        // A caller held to one task (D52.4) records a review only for the work it is held to: a
        // branch names whatever tasks record it, and a round recorded against another task's branch
        // is a review that task did not get. Not a refusal, and not about file roots.
        if let Some(s) = scope {
            if !jkb_core::roles::in_scope(conn, s, id)? {
                out_of_scope.push(task);
                continue;
            }
        }
        credited.push(task);
    }
    refuse_outside_roots(conn, &credited, roots)?;

    for t in &credited {
        jkb_core::reviews::record(conn, meta, t.id, &findings, sha, actor, source)?;
        let moved = item::get(conn, t.id)?.and_then(|m| m.status).as_deref() == Some("in_progress");
        if moved {
            task::set_status(conn, meta, t.id, TaskStatus::NeedsReview)?;
        }
        out.recorded.push(Recorded {
            uid: t.uid.clone(),
            moved_to_review: moved,
        });
    }
    // After every task is decided, so the order they were walked in cannot change the answer: the land
    // gate reads together the rounds of every task carrying `branch=<reviewed>` in the repository.
    let branch_has_a_round = credited.iter().any(|t| t.own_branch);
    out.out_of_scope = out_of_scope
        .into_iter()
        .map(|t| OutOfScope {
            uid: t.uid,
            covered: t.own_branch && branch_has_a_round,
        })
        .collect();
    Ok(out)
}

/// A task a review of the branch covers.
struct Credited {
    id: ItemId,
    uid: String,
    /// It carries `branch=<the reviewed branch>` ([`Credit::OwnBranch`]), rather than being grafted onto it.
    own_branch: bool,
}

/// Refuse the whole recording when any task it would record is filed outside `roots`, naming each with
/// the binding or uid that failed. Nothing has been written when this refuses.
fn refuse_outside_roots(
    conn: &Connection,
    credited: &[Credited],
    roots: Option<&FileRoots>,
) -> Result<(), ApiError> {
    let mut refused = Vec::new();
    for t in credited {
        match writable_id(conn, t.id, &t.uid, roots) {
            Ok(()) => {}
            Err(e) if e.code == ErrorCode::Forbidden => refused.push(e.message),
            Err(e) => return Err(e),
        }
    }
    if refused.is_empty() {
        return Ok(());
    }
    Err(ApiError::with_code(
        ErrorCode::Forbidden,
        format!(
            "this review covers {} task(s) this client may not write:\n  {}\nnothing was recorded; \
             record it on the host",
            refused.len(),
            refused.join("\n  ")
        ),
    ))
}

/// Why a review of one branch does — or does not — cover a task.
enum Credit {
    /// The reviewed branch **is** this task's work branch. Covered by definition: the review read it.
    OwnBranch,
    /// jkb itself grafted this task's work onto the reviewed branch, and recorded that it did.
    Grafted,
    /// The task means to land here and has not yet, so the review saw none of its work.
    LandsHereButHasNot,
    /// Nothing to do with this branch.
    Unrelated,
}

/// Whether a review of `branch` covers task `id`, whose recorded branches are `branches`.
///
/// A **recorded event** rather than an inference from the commit graph: jkb performs the graft, so a
/// `land` transition onto the reviewed branch is the answer. A containment probe could not tell a
/// rebased or squashed landing from a branch with no commits at all, and read an empty session as
/// covered.
fn credited_by(
    conn: &Connection,
    id: ItemId,
    branches: &[String],
    branch: &str,
) -> Result<Credit, ApiError> {
    if branches.iter().any(|b| b == branch) {
        return Ok(Credit::OwnBranch);
    }
    let landing = transition::landing(conn, id)?;
    let onto_is_branch = |r: Option<&transition::TransitionRow>| -> bool {
        r.and_then(|r| r.labels.onto.as_deref())
            .is_some_and(|onto| onto == branch)
    };
    // **Present tense first, and it is the one that can credit.** A landing that still speaks for the
    // work means this branch holds what the task is doing now.
    if onto_is_branch(landing.live()) {
        return Ok(Credit::Grafted);
    }
    // **Then the question the present tense cannot answer.** A task still aimed here has work coming
    // that this review has not seen, whatever it grafted before: a task that landed, was reopened for
    // a must-fix, and had its fix committed in a session this branch has never seen must not be
    // stamped `reviewed=` for work nobody reviewed.
    let target = transition::land_target(conn, id)?;
    if target.as_deref() == Some(branch) {
        return Ok(Credit::LandsHereButHasNot);
    }
    // **Only now the historical question**, and only because the task aims nowhere — what `abandon`
    // leaves. A graft does not un-happen, so a session abandoned after its work reached this branch is
    // still covered by a review of it — but only when this branch holds the task's **latest**
    // landing. `Landing::recorded` keeps no earlier one, so a task that landed here, was re-landed
    // on another branch and was then abandoned is not covered: it falls through to
    // `Credit::Unrelated`.
    if target.is_none() && onto_is_branch(landing.recorded()) {
        return Ok(Credit::Grafted);
    }
    Ok(Credit::Unrelated)
}

#[cfg(test)]
mod tests;
