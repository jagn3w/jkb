//! `jkb code branches`, against real temporary repositories: each evidence rule, the measured case
//! the cherry count exists for, where a branch exists, which trunk is read, and the bound and audit
//! every `jkb code` read is held to.

use std::path::{Path, PathBuf};

use super::super::tests::fixture_git;
use super::{code_branches, BranchExists, BranchFacts, MergeEvidence, PrLookup};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = fixture_git(dir, args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn commit(dir: &Path, file: &str, text: &str, msg: &str) -> String {
    std::fs::write(dir.join(file), text).unwrap();
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A repository on `main` with one commit, its trunk published as `origin/main`.
fn repo() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("r");
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    let dir = std::fs::canonicalize(&dir).unwrap();
    commit(&dir, "base.txt", "base\n", "base");
    publish(&dir, "main");
    (t, dir)
}

/// `origin/<branch>` set to the local branch's tip, as a push leaves it.
fn publish(dir: &Path, branch: &str) {
    let tip = git(dir, &["rev-parse", &format!("refs/heads/{branch}")]);
    let remote = format!("refs/remotes/origin/{branch}");
    git(dir, &["update-ref", &remote, &tip]);
}

/// `branch` merged into the checked-out trunk by a merge commit with GitHub's subject for pull request
/// `number` from `owner/<from>`.
fn merge_pr(dir: &Path, number: u32, from: &str, branch: &str) {
    let subject = format!("Merge pull request #{number} from owner/{from}");
    git(dir, &["merge", "-q", "--no-ff", "-m", &subject, branch]);
}

fn read(dir: &Path, branches: &[&str]) -> Vec<BranchFacts> {
    read_with(dir, branches, None)
}

fn read_with(dir: &Path, branches: &[&str], prs: Option<PrLookup<'_>>) -> Vec<BranchFacts> {
    let names: Vec<String> = branches.iter().map(|b| (*b).to_owned()).collect();
    code_branches(dir, dir, &names, prs)
        .unwrap()
        .expect("a repository")
        .branches
}

fn one(dir: &Path, branch: &str) -> BranchFacts {
    read(dir, &[branch]).remove(0)
}

/// A branch `feat` with one commit of its own, cut from `main`, back on `main`.
fn feature(dir: &Path) -> String {
    git(dir, &["switch", "-q", "-c", "feat"]);
    let tip = commit(dir, "feat.txt", "feat\n", "feat work");
    git(dir, &["switch", "-q", "main"]);
    tip
}

#[test]
fn a_branch_merged_by_a_merge_commit_names_its_pull_request_only_when_the_subject_names_it() {
    let (_t, dir) = repo();
    feature(&dir);
    publish(&dir, "feat");
    // Trunk moves on first, so the merge is a real two-parent commit.
    commit(&dir, "main.txt", "main\n", "main work");
    merge_pr(&dir, 84, "feat", "feat");
    let merge = git(&dir, &["rev-parse", "HEAD"]);
    publish(&dir, "main");
    let b = one(&dir, "feat");
    assert_eq!(b.exists, BranchExists::Both);
    assert_eq!(b.merged.evidence, MergeEvidence::MergeCommit);
    assert_eq!(b.merged.commit.as_deref(), Some(merge.as_str()));
    assert_eq!(b.merged.pr, Some(84));
    assert_eq!(b.ahead, Some(0));
    assert_eq!(b.unpushed, Some(0));

    // A subject naming another branch gives no number.
    git(&dir, &["switch", "-q", "-c", "other"]);
    commit(&dir, "other.txt", "other\n", "other work");
    git(&dir, &["switch", "-q", "main"]);
    commit(&dir, "main2.txt", "main\n", "main work 2");
    merge_pr(&dir, 85, "elsewhere", "other");
    publish(&dir, "main");
    let b = one(&dir, "other");
    assert_eq!(b.merged.evidence, MergeEvidence::MergeCommit);
    assert_eq!(b.merged.pr, None, "the subject names another branch");
}

/// The 2026-12-18 measurement: the local branch is one commit past the tip its pull request merged,
/// and that commit's patch is already on trunk. Counting commits trunk cannot reach says 1 and would
/// call it open; the cherry count says 0, and the merge of its pushed tip says merged.
#[test]
fn a_local_commit_past_the_merged_tip_whose_patch_is_on_trunk_is_merged_and_not_ahead() {
    let (_t, dir) = repo();
    feature(&dir);
    publish(&dir, "feat");
    commit(&dir, "main.txt", "main\n", "main work");
    merge_pr(&dir, 84, "feat", "feat");
    // The same patch lands on trunk on its own, and as one more commit on the local branch.
    commit(&dir, "late.txt", "late\n", "late fix");
    publish(&dir, "main");
    git(&dir, &["switch", "-q", "feat"]);
    commit(&dir, "late.txt", "late\n", "late fix");
    git(&dir, &["switch", "-q", "main"]);
    let naive = ["rev-list", "--count", "feat", "--not", "origin/main"];
    let reachable = git(&dir, &naive);
    assert_eq!(reachable, "1", "the naive count would call it open");
    let b = one(&dir, "feat");
    assert_eq!(b.ahead, Some(0));
    assert_eq!(b.unpushed, Some(1));
    assert_eq!(b.merged.evidence, MergeEvidence::MergeCommit);
    assert_eq!(b.merged.pr, Some(84));
}

#[test]
fn a_squash_merged_branch_is_merged_by_content() {
    let (_t, dir) = repo();
    feature(&dir);
    publish(&dir, "feat");
    commit(&dir, "main.txt", "main\n", "main work");
    git(&dir, &["merge", "-q", "--squash", "feat"]);
    git(&dir, &["commit", "-qm", "feat (#12)"]);
    publish(&dir, "main");
    let b = one(&dir, "feat");
    assert_eq!(b.merged.evidence, MergeEvidence::Content);
    assert_eq!(b.merged.commit, None);
}

#[test]
fn a_freshly_cut_branch_and_a_fast_forwarded_one_are_both_at_trunk() {
    let (_t, dir) = repo();
    git(&dir, &["branch", "fresh"]);
    let b = one(&dir, "fresh");
    assert_eq!(b.merged.evidence, MergeEvidence::AtTrunk);
    assert_eq!((b.ahead, b.unpushed), (Some(0), Some(0)));
    assert_eq!(b.exists, BranchExists::Local);

    feature(&dir);
    git(&dir, &["merge", "-q", "--ff-only", "feat"]);
    commit(&dir, "after.txt", "after\n", "after");
    publish(&dir, "main");
    let b = one(&dir, "feat");
    assert_eq!(b.merged.evidence, MergeEvidence::AtTrunk);
}

#[test]
fn a_branch_with_commits_of_its_own_is_not_merged_and_counts_them() {
    let (_t, dir) = repo();
    feature(&dir);
    git(&dir, &["switch", "-q", "feat"]);
    commit(&dir, "two.txt", "two\n", "second");
    git(&dir, &["switch", "-q", "main"]);
    let b = one(&dir, "feat");
    assert_eq!(b.merged.evidence, MergeEvidence::None);
    assert_eq!(b.ahead, Some(2));
    // With no remote copy, all of it is unpushed.
    assert_eq!(b.unpushed, Some(2));
    publish(&dir, "feat");
    assert_eq!(one(&dir, "feat").unpushed, Some(0));
}

#[test]
fn local_only_remote_only_and_deleted_branches_say_where_they_exist() {
    let (_t, dir) = repo();
    let tip = feature(&dir);
    publish(&dir, "feat");
    git(&dir, &["branch", "-q", "-D", "feat"]);
    let b = one(&dir, "feat");
    assert_eq!(b.exists, BranchExists::Remote);
    assert_eq!(b.remote.as_deref(), Some(tip.as_str()));
    assert_eq!(b.local, None);
    assert_eq!(b.unpushed, None, "no local tip, nothing to push");
    assert_eq!(b.ahead, Some(1));
    git(&dir, &["update-ref", "-d", "refs/remotes/origin/feat"]);
    let b = one(&dir, "feat");
    assert_eq!(b.exists, BranchExists::None);
    assert_eq!(b.merged.evidence, MergeEvidence::None);
    assert_eq!(b.ahead, None);
}

/// A pull request merges into `origin/main`; a local `main` not pulled since is stale, and judging
/// against it would call the merged branch open.
#[test]
fn origin_main_is_read_over_a_stale_local_main() {
    let (_t, dir) = repo();
    let stale = git(&dir, &["rev-parse", "main"]);
    feature(&dir);
    commit(&dir, "main.txt", "main\n", "main work");
    merge_pr(&dir, 9, "feat", "feat");
    publish(&dir, "main");
    git(&dir, &["reset", "-q", "--hard", &stale]);
    let answer = code_branches(&dir, &dir, &["feat".to_owned()], None)
        .unwrap()
        .unwrap();
    let trunk = answer.trunk.expect("a trunk");
    assert_eq!(trunk.name, "main");
    assert_eq!(trunk.reference, "origin/main");
    let evidence = answer.branches[0].merged.evidence;
    assert_eq!(evidence, MergeEvidence::MergeCommit);
}

#[test]
fn a_repository_whose_config_names_a_program_is_refused() {
    let (_t, dir) = repo();
    git(&dir, &["config", "core.pager", "touch /tmp/never"]);
    let e = code_branches(&dir, &dir, &["main".to_owned()], None).expect_err("audited");
    assert!(format!("{e:#}").contains("core.pager"), "{e:#}");
}

#[test]
fn a_directory_outside_the_bound_is_refused_and_a_bad_name_too() {
    let (t, dir) = repo();
    let elsewhere = tempfile::tempdir().unwrap();
    let e = code_branches(&dir, elsewhere.path(), &["main".to_owned()], None)
        .expect_err("outside the bound");
    assert!(format!("{e:#}").contains("is not inside"), "{e:#}");
    // A plain directory under the bound is no repository.
    let plain = t.path().join("plain");
    std::fs::create_dir_all(&plain).unwrap();
    assert!(code_branches(&plain, &plain, &[], None).unwrap().is_none());
    for bad in ["-D", "refs/heads/main", "a..b", ""] {
        assert!(
            code_branches(&dir, &dir, &[bad.to_owned()], None).is_err(),
            "{bad:?}"
        );
    }
}

/// `--prs`: asked only for a pushed branch no merge commit shows merged, the newest pull request's
/// state in the wire's words, and a lookup that could not be made is unknown with its reason.
#[test]
fn a_pull_request_is_asked_only_where_it_can_say_something() {
    let (_t, dir) = repo();
    feature(&dir);
    git(&dir, &["branch", "local-only"]);
    publish(&dir, "feat");
    let asked = std::cell::RefCell::new(Vec::new());
    let open = |_: &Path, b: &str| {
        asked.borrow_mut().push(b.to_owned());
        Ok(Some((7, "OPEN".to_owned())))
    };
    let lookup: PrLookup<'_> = &open;
    let read = read_with(&dir, &["feat", "local-only"], Some(lookup));
    // An unpushed branch has no pull request to ask about.
    assert_eq!(asked.borrow().as_slice(), ["feat"]);
    let pr = read[0].pr.as_ref().expect("asked");
    assert_eq!((pr.number, pr.state.as_str()), (Some(7), "open"));
    assert!(read[1].pr.is_none());

    let failing = |_: &Path, _: &str| Err("`gh` is not installed".to_owned());
    let lookup: PrLookup<'_> = &failing;
    let pr = read_with(&dir, &["feat"], Some(lookup))
        .remove(0)
        .pr
        .unwrap();
    assert_eq!((pr.number, pr.state.as_str()), (None, "unknown"));
    assert!(pr.reason.unwrap().contains("not installed"));

    // The real lookup, in a repository GitHub cannot be asked about (no `gh`, or no GitHub remote):
    // unknown, with a reason, never "no pull request".
    let github: PrLookup<'_> = &crate::pr::newest_headed_by;
    let pr = read_with(&dir, &["feat"], Some(github))
        .remove(0)
        .pr
        .unwrap();
    assert_eq!(pr.state, "unknown");
    assert!(pr.reason.is_some_and(|r| !r.is_empty()));
}

/// A staging branch cut on an old root shares no history with trunk: `history` says so, its ahead
/// count is not given (it would be the whole old history), and it is not merged. A branch on the
/// shared root keeps its count.
#[test]
fn a_branch_on_another_root_is_unrelated_with_no_count() {
    let (_t, dir) = repo();
    feature(&dir);
    git(&dir, &["switch", "-q", "--orphan", "old"]);
    commit(&dir, "old.txt", "old\n", "old root");
    commit(&dir, "old2.txt", "old\n", "old work");
    git(&dir, &["switch", "-q", "main"]);
    let old = one(&dir, "old");
    assert_eq!(old.history, super::BranchHistory::Unrelated);
    assert_eq!(
        old.ahead, None,
        "no count against a history it does not share"
    );
    assert_eq!(old.merged.evidence, MergeEvidence::None);
    let feat = one(&dir, "feat");
    assert_eq!(feat.history, super::BranchHistory::Shared);
    assert_eq!(feat.ahead, Some(1));
}
