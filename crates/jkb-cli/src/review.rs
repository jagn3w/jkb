//! Review state and the land gate (design D38.4–D38.6).
//!
//! Whether a review has run is the one fact in the staging picture with nowhere authoritative
//! to live: git does not know, and the reviewer is a Claude workflow the CLI cannot run. So it
//! is **stored**, as facets on the task — the smallest thing that can hold it, already
//! carrying the sibling `branch=`/`repo=` facets, and queryable for free. (Whether the review
//! *saw* a task's work is a different question, and no longer stored at all: jkb performs the
//! graft, so a `land` transition onto the reviewed branch is the answer — see `credited_by`.)
//!
//! It deliberately does **not** live on the review folder's namespace: that object's metadata
//! is owned by the sync engine (`header_line`, `sync_section`), and adding a
//! second writer to it is the class of bug that collapsed `openspec/`.

use anyhow::{Context, Result};

pub(crate) use jkb_core::reviews::ReviewState;

pub(crate) use jkb_api::review_gate::{gate_with, GateVerdict};
/// What a review's namespaces actually contain.
pub(crate) use jkb_api::sessions::ReviewFindings as Findings;

/// The findings of the review(s) at `review_nss`, split into open must-fix and total seen — the one
/// query ([`jkb_api::sessions::review_findings`]), through whichever backend serves this command.
///
/// # Errors
/// Returns an error if the op fails.
pub(crate) fn findings_via(
    kb: &crate::session_cli::Kb<'_>,
    review_nss: &[String],
) -> Result<Findings> {
    chunked(review_nss, |nss| kb.review_findings(nss))
}

/// Ask `read` about `review_nss` in pieces the query accepts, and add the answers up
/// ([`jkb_api::review_gate::merge`]).
fn chunked(
    review_nss: &[String],
    read: impl Fn(&[String]) -> Result<Findings>,
) -> Result<Findings> {
    let parts = review_nss
        .chunks(jkb_api::sessions::MAX_REVIEW_NAMESPACES)
        .map(read)
        .collect::<Result<Vec<_>>>()?;
    Ok(jkb_api::review_gate::merge(parts))
}

/// Decide whether a task's review record permits a landing (design D38.5, D52.6): the rule is
/// [`gate_with`]'s, which `jkb serve` also asks of a landing it records for anyone but the operator.
///
/// # Errors
/// Returns an error if the findings cannot be read.
pub(crate) fn gate(kb: &crate::session_cli::Kb<'_>, review: &ReviewState) -> Result<GateVerdict> {
    Ok(gate_with(&findings_via(kb, &review.namespaces)?, review))
}

/// Apply the land gate, or explain why the landing is refused (design D38.5).
///
/// `no_review` records a waiver instead of refusing. The waiver is *stored*, because an
/// override nobody can see is indistinguishable from a rule that does not exist.
///
/// Returns whether a waiver is **owed** — the gate did not pass and `--no-review` carried the
/// landing. The caller records it only once the landing has actually happened: writing it here
/// left a permanent waiver behind for a land that then failed on the graft or the gate build,
/// marking a task as deliberately-unreviewed for something that never occurred.
///
/// # Errors
/// Returns an error — the refusal itself — when the task has no recorded review, its review
/// namespace holds no findings at all, or its review has open must-fix findings.
pub(crate) fn enforce(
    kb: &crate::session_cli::Kb<'_>,
    uid: &str,
    review: &ReviewState,
    no_review: bool,
    json: bool,
) -> Result<bool> {
    let verdict = match gate(kb, review) {
        Ok(v) => v,
        // A review whose findings cannot be read is not a passed one — and `--no-review` is the
        // operator saying not to ask, so it is not a reason to refuse the waiver either.
        Err(e) if no_review => {
            if !json {
                eprintln!("note: the task's review could not be read ({e:#})");
            }
            GateVerdict::NeverReviewed
        }
        Err(e) => return Err(e),
    };
    if matches!(verdict, GateVerdict::Passed) {
        return Ok(false);
    }
    if no_review {
        if !json {
            println!(
                "review: WAIVED with --no-review (recorded on the task if this land succeeds)"
            );
        }
        return Ok(true);
    }
    match verdict {
        GateVerdict::Passed => Ok(false),
        GateVerdict::NeverReviewed => anyhow::bail!(
            "{uid} has no recorded review — run `/jkb-review` in the session (it records the \
             review itself), or land with --no-review to record a waiver instead"
        ),
        GateVerdict::NoFindingsRecorded(nss) => anyhow::bail!(
            "{uid} records a review of {} but that namespace holds no findings at all — so \
             the review's findings never reached the KB (a typo'd --findings, or a namespace \
             renamed since). Re-run `/jkb-review`, or land with \
             --no-review. This is NOT read as a clean review.",
            nss.join(", ")
        ),
        GateVerdict::OpenFindings(count, open) => {
            use std::fmt::Write as _;
            let mut msg = format!("{uid} has {count} open must-fix finding(s) from its review:");
            for f in open.iter().take(10) {
                let _ = write!(msg, "\n  - {} ({})", f.title, f.uid);
            }
            msg.push_str(
                "\nfix them (or `jkb task set <uid> --status cancelled` to dismiss one), then \
                 land again; --no-review records a waiver instead",
            );
            anyhow::bail!(msg)
        }
        GateVerdict::LastRoundNotClean { ns, must_fix } => anyhow::bail!(
            "{uid}'s newest review round ({ns}) found {must_fix} must-fix finding(s). Fixing them is \
             not a review of the fix: run another round (`/jkb-review`), which must come back \
             with none — or land with --no-review to record a waiver instead"
        ),
        GateVerdict::RoundsUnknown => anyhow::bail!(
            "the jkb serve answering is too old to report review rounds, so {uid}'s last-round \
             check cannot run — restart it on this jkb (./scripts/setup.sh on the host), or land \
             with --no-review"
        ),
        // `gate_with` never answers this — it asks nothing of a head — but the verdict is one type.
        stale @ GateVerdict::StaleHead { .. } => anyhow::bail!(
            "{uid}: {}",
            stale.short().unwrap_or_default()
        ),
    }
}

/// A review round's result, as `jkb task review file` reads it: its `findings`, each with the fields
/// the op files, a `scope` that is checked, and whatever else the reviewer reports (`kind`), which is
/// ignored. A pre-existing finding is refused (see [`parse_result`]): the review coordinator files
/// those to the backlog, and one filed here would hold the branch for a defect it did not cause.
#[derive(serde::Deserialize)]
struct WorkflowResult {
    findings: Vec<WorkflowFinding>,
    /// Set when the review did not run (the reviewer could not read the change). Its empty `findings` are
    /// not a clean review, and filing them as one would let the land gate pass unreviewed work.
    #[serde(default)]
    error: Option<String>,
    /// How many reviewers were launched: none means nothing was reviewed.
    #[serde(default)]
    reviewers: Option<u64>,
    /// How many of them came back. An empty result is only a clean review when one did: a run whose
    /// reviewers all died also returns no findings.
    #[serde(default)]
    returned: Option<u64>,
    #[serde(default)]
    note: Option<String>,
}

#[derive(serde::Deserialize)]
struct WorkflowFinding {
    severity: jkb_api::review::Severity,
    summary: String,
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    line: Option<u64>,
    #[serde(default)]
    scenario: Option<String>,
    #[serde(default)]
    fix: Option<String>,
    /// Absent reads as introduced. A closed set, so a spelling it does not know (`pre_existing`,
    /// `Pre-existing`) is refused as a malformed result rather than filed as the change's own.
    #[serde(default)]
    scope: Option<FindingScope>,
}

/// Whose a finding is: this change's (`introduced`, `aggravated`) or not (`pre-existing`).
#[derive(serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum FindingScope {
    Introduced,
    Aggravated,
    PreExisting,
}

/// Read a review result, refusing one that files a pre-existing finding as the change's own.
///
/// **In the callee, not in the prompt.** Which findings are this change's was one clause in the
/// review coordinator's prompt, and a pre-existing must-fix it forgot to set aside became an open
/// must-fix on the branch (and a second task, once the coordinator also filed it to the backlog).
fn parse_result(text: &str, what: &str) -> Result<WorkflowResult> {
    let result: WorkflowResult = serde_json::from_str(text).with_context(|| {
        format!(
            "{what} is not a review result: a JSON object with a `findings` array of {{severity \
             (must-fix|concern|nit), scope (introduced|aggravated), summary, file, line, scenario, \
             fix}}"
        )
    })?;
    if let Some(f) = result
        .findings
        .iter()
        .find(|f| f.scope == Some(FindingScope::PreExisting))
    {
        anyhow::bail!(
            "{what} files a pre-existing finding (`{}`) as this change's own — nothing was filed. \
             Leave pre-existing findings out of the round and report them to your coordinator, which \
             files them to the backlog",
            f.summary
        );
    }
    Ok(result)
}

/// The largest workflow result `task review file` reads.
const MAX_RESULT_BYTES: u64 = 64 * 1024 * 1024;

/// Where `jkb task review file` takes its round from.
pub(crate) enum ResultSource {
    /// The reviewer workflow's result, as JSON in a file, or on stdin for `-`.
    From(std::path::PathBuf),
    /// `--clean`: a round that found nothing, filed with no result to write.
    Clean,
}

/// The run a `--clean` round reports: one reviewer, which came back. It is what the empty result the
/// reviewer templates wrote said (`{"reviewers": 1, "returned": 1, "findings": []}`), so a clean round
/// filed either way is the same filing — and the op judges it, and refuses it, exactly as it did.
const CLEAN_RUN: jkb_api::review::ReviewRun = jkb_api::review::ReviewRun {
    reviewers: 1,
    returned: 1,
    error: None,
};

/// Read and check the workflow result at `from`: the run it reports and its findings.
fn read_result(
    from: &std::path::Path,
) -> Result<(String, jkb_api::review::ReviewRun, Vec<WorkflowFinding>)> {
    use std::io::Read as _;
    let mut text = String::new();
    let what = if from.as_os_str() == "-" {
        std::io::stdin()
            .take(MAX_RESULT_BYTES)
            .read_to_string(&mut text)
            .context("reading the review result from stdin")?;
        "stdin".to_owned()
    } else {
        std::fs::File::open(from)
            .and_then(|f| f.take(MAX_RESULT_BYTES).read_to_string(&mut text))
            .with_context(|| format!("reading {}", from.display()))?;
        from.display().to_string()
    };
    let result = parse_result(&text, &what)?;
    // Whether the review ran fully is the op's to judge (`ReviewRun::refusal`); what a result must
    // say for it to judge is checked here, where the file can be named.
    let (Some(reviewers), Some(returned)) = (result.reviewers, result.returned) else {
        anyhow::bail!(
            "{what} does not say how many reviewers ran and came back (`reviewers`, `returned`), so a \
             review that read part of the change cannot be told from one that read all of it — \
             nothing was filed; say both in the result"
        );
    };
    let run = jkb_api::review::ReviewRun {
        reviewers,
        returned,
        error: result.error.clone().map(|e| match &result.note {
            Some(note) => format!("{e}: {note}"),
            None => e,
        }),
    };
    Ok((what, run, result.findings))
}

/// `jkb task review file` — file a review's findings as tasks (design-s6-4.md F).
///
/// `--clean` builds the request an empty one-reviewer result builds and sends it through the same
/// `task.review_file`, so its role check, its scope and the round it makes are that op's, unchanged.
///
/// # Errors
/// An unreadable or malformed result, or the op's refusal.
pub(crate) fn file_cmd(
    kb: &crate::session_cli::Kb<'_>,
    findings_ns: &str,
    source: &ResultSource,
    task: Option<String>,
    json: bool,
) -> Result<()> {
    let (what, run, result_findings) = match source {
        ResultSource::From(from) => read_result(from)?,
        ResultSource::Clean => ("--clean".to_owned(), CLEAN_RUN, Vec::new()),
    };
    let mut findings: Vec<jkb_api::review::Finding> = result_findings
        .into_iter()
        .map(|f| jkb_api::review::Finding {
            severity: f.severity,
            summary: f.summary,
            file: f.file,
            line: f.line,
            scenario: f.scenario,
            fix: f.fix,
        })
        .collect();
    if jkb_api::review::fit(&mut findings) {
        eprintln!(
            "note: some scenarios and fixes were cut to fit one filing; {what} holds them in full"
        );
    }
    let filed = kb.review_file(jkb_api::review::FileAsk {
        ns: findings_ns.to_owned(),
        run,
        findings,
        task,
    })?;
    if json {
        println!(
            "{}",
            serde_json::json!({ "ns": filed.ns, "uids": filed.uids, "clean": filed.clean,
                                "step": filed.step, "parent": filed.parent })
        );
        return Ok(());
    }
    if let Some(parent) = &filed.parent {
        println!(
            "{parent} holds review rounds, so this one is a fresh round below it: {} (record it with \
             --findings {parent}, or name the round)",
            filed.ns
        );
    }
    if filed.clean {
        println!(
            "filed a clean review under {}, in sprint {}",
            filed.ns, filed.step
        );
    } else {
        println!(
            "filed {} finding(s) under {}, in sprint {}",
            filed.uids.len(),
            filed.ns,
            filed.step
        );
        for uid in &filed.uids {
            println!("  {uid}");
        }
    }
    Ok(())
}

/// `jkb task review record` — record that a review ran against a branch (design D38.4): the branch and
/// its HEAD resolved here with git, the rest by `task.review_record`.
///
/// # Errors
/// A git failure, or the op's refusal.
pub(crate) fn record_cmd(
    kb: &crate::session_cli::Kb<'_>,
    branch: Option<String>,
    sha: Option<String>,
    findings: &str,
    json: bool,
) -> Result<()> {
    let ctx = crate::repo::repo_ctx()?;
    let cwd = std::env::current_dir()?;
    let branch = match branch {
        Some(b) => b,
        None => crate::gitrepo::current_branch(&cwd)?
            .context("not on a branch here (detached HEAD?) — pass --branch")?,
    };
    let sha = match sha {
        // The full id, never the abbreviation given: the land gate compares the recorded id with the
        // head as strings, so a short one is a review of no head at all.
        Some(s) => Some(crate::gitrepo::full_commit_id(&ctx.root, &s)?),
        // `refs/heads/<branch>`, not the bare name: a same-named tag outranks the branch in git's
        // lookup, and the review would be recorded against the tag's commit. Unanswered refuses.
        None => crate::archive::branch_head(&ctx.root, &branch)?,
    };
    let recording = kb.review_record(jkb_api::review::RecordAsk {
        repo: ctx.key.clone(),
        branch: branch.clone(),
        sha: sha.clone(),
        findings: findings.to_owned(),
    })?;
    if json {
        println!(
            "{}",
            serde_json::json!({
                "branch": branch,
                "sha": sha,
                "findings": recording.findings.as_deref().unwrap_or(findings),
                "tasks": recording.recorded.iter().map(|r| serde_json::json!({
                    "uid": r.uid, "moved_to_review": r.moved_to_review,
                })).collect::<Vec<_>>(),
                "skipped_unlanded": recording.skipped_unlanded,
                "unusable": recording.unusable,
                "unwritable": recording.unwritable,
                "out_of_scope": recording.out_of_scope,
                "held_to": recording.held_to,
            })
        );
        return Ok(());
    }
    print_recording(&recording, &branch, sha.as_deref(), findings);
    Ok(())
}

fn print_recording(
    recording: &jkb_api::review::Recording,
    branch: &str,
    sha: Option<&str>,
    findings: &str,
) {
    print!("{}", render_recording(recording, branch, sha, findings));
}

/// `title`, then each of `uids` indented under it — nothing at all when there are none.
fn bucket<'a>(out: &mut Vec<String>, title: &str, uids: impl Iterator<Item = &'a String>) {
    let uids: Vec<_> = uids.collect();
    if !uids.is_empty() {
        out.push(title.to_owned());
        out.extend(uids.into_iter().map(|uid| format!("  {uid}")));
    }
}

/// What `jkb task review record` prints for `recording`, one line per row.
fn render_recording(
    recording: &jkb_api::review::Recording,
    branch: &str,
    sha: Option<&str>,
    findings: &str,
) -> String {
    let jkb_api::review::Recording {
        recorded,
        skipped_unlanded,
        unusable,
        unwritable,
        out_of_scope,
        held_to,
        findings: recorded_under,
    } = recording;
    // The round the daemon recorded: the one asked for, or the caller's round below a parent.
    let findings = recorded_under.as_deref().unwrap_or(findings);
    let mut out = Vec::new();
    if recorded.is_empty() {
        // Reviewing an arbitrary range is a legitimate thing to do, so this is a note and not an error
        // (design D38.4). But "no task records this branch" and "tasks record it and every one was
        // skipped" are different facts.
        if skipped_unlanded.is_empty()
            && unusable.is_empty()
            && unwritable.is_empty()
            && out_of_scope.is_empty()
        {
            out.push(format!(
                "no task records branch={branch} — nothing to tag (review still filed)"
            ));
        } else {
            out.push(format!(
                "nothing tagged for branch={branch} — every matching task was skipped, below \
                 (review still filed)"
            ));
        }
    } else {
        out.push(format!(
            "recorded review of {branch}@{} -> {findings}",
            sha.unwrap_or("unknown")
        ));
        for r in recorded {
            let moved = if r.moved_to_review {
                " (now needs_review)"
            } else {
                ""
            };
            out.push(format!("  {}{moved}", r.uid));
        }
    }
    // Said out loud: silence reads as "everything was tagged", and a task skipped here may be one
    // `task land` refuses as never reviewed.
    bucket(
        &mut out,
        "not tagged — a recorded branch cannot be handed to git at all, so nothing about them could \
         be checked (`jkb task tag rm <uid> branch=<value>`):",
        unusable.iter(),
    );
    // A scope skip is expected, and never a file-roots refusal: a daemon that refuses on file roots
    // refuses the whole recording, so nothing it reports here asks for the host.
    let held = held_to.as_deref().unwrap_or("the task");
    bucket(
        &mut out,
        &format!(
            "not tagged here — outside {held}, the task this reviewer is held to. The land gate \
             reads branch={branch}'s rounds together, so this round covers them; nothing to do:"
        ),
        out_of_scope.iter().filter(|o| o.covered).map(|o| &o.uid),
    );
    bucket(
        &mut out,
        &format!(
            "not tagged — outside {held}, the task this reviewer is held to; a reviewer bound to \
             each, or the operator, records them:"
        ),
        out_of_scope.iter().filter(|o| !o.covered).map(|o| &o.uid),
    );
    // Only an older daemon fills this, and it put both reasons in it.
    bucket(
        &mut out,
        "not tagged — outside this client's file roots or the task it is held to:",
        unwritable.iter(),
    );
    if !skipped_unlanded.is_empty() {
        bucket(
            &mut out,
            &format!(
                "not tagged — landing on {branch}, but jkb has not grafted their work onto it yet, so \
                 this review did not see it:"
            ),
            skipped_unlanded.iter(),
        );
        out.push(
            "  review each in its own session (`/jkb-review` there), or land first.".to_owned(),
        );
    }
    let mut text = out.join("\n");
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use jkb_api::review::{OutOfScope, Recorded, Recording};

    fn scoped(covered: bool) -> Recording {
        Recording {
            recorded: vec![Recorded {
                uid: "task:mine".to_owned(),
                moved_to_review: true,
            }],
            out_of_scope: vec![OutOfScope {
                uid: "task:theirs".to_owned(),
                covered,
            }],
            held_to: Some("task:mine".to_owned()),
            ..Recording::default()
        }
    }

    /// A scope skip the branch's round covers says so, names the task the reviewer is held to, and
    /// never sends anyone to the host.
    #[test]
    fn a_covered_scope_skip_says_nothing_is_left_to_do() {
        let text = super::render_recording(&scoped(true), "feat", Some("abc"), "repos/r");
        assert!(text.contains("task:theirs"), "{text}");
        assert!(
            text.contains("outside task:mine, the task this reviewer is held to"),
            "{text}"
        );
        assert!(
            text.contains("reads branch=feat's rounds together"),
            "{text}"
        );
        assert!(text.contains("nothing to do"), "{text}");
        assert!(!text.contains("host"), "{text}");
        assert!(!text.contains("file roots"), "{text}");
    }

    /// One the round does not cover says who records it, still without the host.
    #[test]
    fn an_uncovered_scope_skip_says_who_records_it() {
        let text = super::render_recording(&scoped(false), "feat", Some("abc"), "repos/r");
        assert!(text.contains("task:theirs"), "{text}");
        assert!(
            text.contains("a reviewer bound to each, or the operator, records them"),
            "{text}"
        );
        assert!(!text.contains("nothing to do"), "{text}");
        assert!(!text.contains("host"), "{text}");
    }

    /// An older daemon's mixed list keeps a heading true of both of its reasons.
    #[test]
    fn an_older_daemon_s_unwritable_list_names_both_reasons() {
        let old = Recording {
            unwritable: vec!["task:theirs".to_owned()],
            ..Recording::default()
        };
        let text = super::render_recording(&old, "feat", None, "repos/r");
        assert!(text.contains("nothing tagged for branch=feat"), "{text}");
        assert!(
            text.contains("outside this client's file roots or the task it is held to"),
            "{text}"
        );
        assert!(text.contains("task:theirs"), "{text}");
    }

    /// A pre-existing finding is refused by the filer, whoever forgot to set it aside; introduced,
    /// aggravated and unscoped ones file.
    #[test]
    fn a_pre_existing_finding_is_refused_and_the_rest_file() {
        let result = |scope: &str| {
            format!(
                r#"{{"reviewers": 1, "returned": 1, "findings": [{{"severity": "must-fix",
                    "summary": "s", {scope}}}]}}"#
            )
        };
        let refused = super::parse_result(&result(r#""scope": "pre-existing""#), "r")
            .err()
            .expect("a pre-existing finding was accepted")
            .to_string();
        assert!(refused.contains("coordinator"), "{refused}");
        // An unknown spelling is refused too, never read as the change's own.
        assert!(super::parse_result(&result(r#""scope": "pre_existing""#), "r").is_err());
        for ok in [
            r#""scope": "introduced""#,
            r#""scope": "aggravated""#,
            r#""file": "f""#,
        ] {
            assert!(super::parse_result(&result(ok), "r").is_ok(), "{ok}");
        }
    }

    use super::ResultSource;
    use jkb_api::{Backend as _, LocalBackend, Response};
    use serde_json::json;

    /// The round's namespace, the same in every database here so their findings compare equal.
    const ROUND: &str = "repos/t/codereviews/round-1";
    const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

    fn call(b: &LocalBackend, v: serde_json::Value) -> Result<Response, jkb_api::ApiError> {
        b.call(serde_json::from_value(v).unwrap())
    }

    /// A task on branch `b` of repo `t`, and a backend acting as a `role` grant held to it.
    fn task_and(role: &str) -> (jkb_core::Db, LocalBackend, String, LocalBackend) {
        let db = crate::known_repo_t_db();
        let op = LocalBackend::new(db.clone());
        let uid = match call(
            &op,
            json!({ "op": "task.add", "text": "work +repos/t/work", "managed": true }),
        )
        .unwrap()
        {
            Response::Added { added } => added.uid,
            other => panic!("{other:?}"),
        };
        for tag in ["repo=t", "branch=b"] {
            call(
                &op,
                json!({ "op": "task.tag", "uid": uid, "facet_value": tag, "mode": "set" }),
            )
            .unwrap();
        }
        let token = match call(
            &op,
            json!({ "op": "role.grant", "role": role, "task": uid, "agent": "a" }),
        )
        .unwrap()
        {
            Response::Granted { token, .. } => token,
            other => panic!("{other:?}"),
        };
        let as_role =
            LocalBackend::new(db.clone()).with_caller(jkb_api::rbac::Caller::Token(token));
        (db, op, uid, as_role)
    }

    /// File `source` as a reviewer of a fresh task, record it at [`HEAD`], and answer the land
    /// gate's verdict with the findings it read.
    fn reviewed_by(source: &ResultSource) -> (super::GateVerdict, String) {
        let (db, _, uid, reviewer) = task_and("reviewer");
        let kb = crate::session_cli::Kb::new(&reviewer);
        super::file_cmd(&kb, ROUND, source, None, true).unwrap();
        call(
            &reviewer,
            json!({ "op": "task.review_record", "repo": "t", "branch": "b", "sha": HEAD,
                    "findings": ROUND }),
        )
        .unwrap();
        let state = db
            .read(move |c| {
                let id = jkb_core::item::id_for_uid(c, &uid)?.unwrap();
                jkb_core::reviews::state(c, id)
            })
            .unwrap();
        assert_eq!(state.reviewed.as_deref(), Some(HEAD), "bound to the head");
        let found = super::findings_via(&kb, &state.namespaces).unwrap();
        let verdict = super::gate_with(&found, &state);
        (verdict, format!("{found:?}"))
    }

    /// `--clean` is the filing an empty one-reviewer result makes: the land gate passes on either,
    /// and reads the same findings from both.
    #[test]
    fn a_clean_round_passes_the_land_gate_exactly_as_an_empty_result_does() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("result.json");
        std::fs::write(&file, r#"{"reviewers": 1, "returned": 1, "findings": []}"#).unwrap();
        let (by_file, found_by_file) = reviewed_by(&ResultSource::From(file));
        let (by_flag, found_by_flag) = reviewed_by(&ResultSource::Clean);
        assert!(matches!(by_file, super::GateVerdict::Passed), "{by_file:?}");
        assert!(matches!(by_flag, super::GateVerdict::Passed), "{by_flag:?}");
        assert_eq!(found_by_flag, found_by_file);
    }

    /// The author cannot file its own clean round: `--clean` goes through `task.review_file`, which
    /// only a reviewer (or the operator) may run. Nothing is filed.
    #[test]
    fn the_author_is_refused_a_clean_round() {
        let (db, _, _, implementer) = task_and("implementer");
        let kb = crate::session_cli::Kb::new(&implementer);
        let e = super::file_cmd(&kb, ROUND, &ResultSource::Clean, None, true)
            .expect_err("an implementer filed a clean review of its own work");
        assert!(format!("{e:#}").contains("reviewer"), "{e:#}");
        let held = db
            .read(|c| {
                jkb_core::query::Query {
                    scope: jkb_core::query::Scope::Subtree(ROUND.to_owned()),
                    ..jkb_core::query::Query::default()
                }
                .evaluate(c)
            })
            .unwrap();
        assert!(held.is_empty(), "{held:?}");
    }

    /// `--clean` and `--from` are one or the other, and one of them is required.
    #[test]
    fn clean_is_refused_with_from_and_one_of_them_is_required() {
        use clap::Parser as _;
        let parse = |extra: &[&str]| {
            let mut argv = vec!["jkb", "task", "review", "file", "--findings", "n"];
            argv.extend_from_slice(extra);
            crate::Cli::try_parse_from(argv).map(|_| ())
        };
        let both = parse(&["--clean", "--from", "r.json"]).unwrap_err();
        assert_eq!(
            both.kind(),
            clap::error::ErrorKind::ArgumentConflict,
            "{both}"
        );
        let both = parse(&["--from", "-", "--clean"]).unwrap_err();
        assert_eq!(
            both.kind(),
            clap::error::ErrorKind::ArgumentConflict,
            "{both}"
        );
        assert!(parse(&[]).is_err(), "neither");
        parse(&["--clean"]).unwrap();
        parse(&["--from", "r.json"]).unwrap();
    }

    /// A task whose reviews outnumber what one query takes is still gated by all of them — asked in
    /// pieces, added up — rather than refused outright, which blocked even `--no-review`.
    #[test]
    fn findings_across_more_reviews_than_one_query_takes_are_added_up() {
        let db = crate::known_repo_t_db();
        let backend = jkb_api::LocalBackend::new(db.clone());
        let n = jkb_api::sessions::MAX_REVIEW_NAMESPACES + 1;
        let nss: Vec<String> = (0..n)
            .map(|i| format!("repos/t/codereviews/r{i}"))
            .collect();
        for ns in [&nss[0], &nss[n - 1]] {
            jkb_api::Backend::call(
                &backend,
                serde_json::from_value(serde_json::json!({
                    "op": "task.add", "text": format!("must fix !p1 +{ns}"), "managed": true
                }))
                .unwrap(),
            )
            .unwrap();
        }
        let f = super::findings_via(&crate::session_cli::Kb::new(&backend), &nss).unwrap();
        assert_eq!((f.total, f.open_count, f.open_must_fix.len()), (2, 2, 2));
    }
}
