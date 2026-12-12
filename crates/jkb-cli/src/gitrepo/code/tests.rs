use std::path::{Path, PathBuf};

use super::super::tests::fixture_git;
use super::{
    code_changes, code_file, code_worktrees, parse_name_status_renames, parse_worktree_list,
    CodeChange, Side,
};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = fixture_git(dir, args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn commit_all(dir: &Path, msg: &str) -> String {
    git(dir, &["add", "-A"]);
    git(dir, &["commit", "-qm", msg]);
    git(dir, &["rev-parse", "HEAD"])
}

/// A repository on `main` with one commit: `keep.txt`, `edit.txt`, `gone.txt`, `move.txt`, and a
/// `.gitignore` ignoring `target/`.
fn repo() -> (tempfile::TempDir, PathBuf) {
    let t = tempfile::tempdir().unwrap();
    let dir = t.path().join("r");
    std::fs::create_dir_all(&dir).unwrap();
    git(&dir, &["init", "-q", "-b", "main"]);
    let dir = std::fs::canonicalize(&dir).unwrap();
    std::fs::write(dir.join(".gitignore"), "target/\n").unwrap();
    std::fs::write(dir.join("keep.txt"), "keep\n").unwrap();
    std::fs::write(dir.join("edit.txt"), "one\n").unwrap();
    std::fs::write(dir.join("gone.txt"), "gone\n").unwrap();
    std::fs::write(
        dir.join("move.txt"),
        "a file long enough that a rename of it is found by its content\n",
    )
    .unwrap();
    commit_all(&dir, "base");
    (t, dir)
}

fn change(status: &str, path: &str, old: Option<&str>) -> CodeChange {
    CodeChange {
        status: status.to_owned(),
        path: path.to_owned(),
        old_path: old.map(str::to_owned),
    }
}

#[test]
fn the_worktrees_are_listed_main_first_with_their_branches() {
    let (t, dir) = repo();
    let linked = t.path().join("linked");
    let detached = t.path().join("detached");
    git(
        &dir,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            linked.to_str().unwrap(),
        ],
    );
    git(
        &dir,
        &[
            "worktree",
            "add",
            "-q",
            "--detach",
            detached.to_str().unwrap(),
        ],
    );
    let head = git(&dir, &["rev-parse", "HEAD"]);
    // Asked from a linked worktree, the answer is the whole repository's.
    let list = code_worktrees(&linked).unwrap().unwrap();
    assert_eq!(list.len(), 3, "{list:?}");
    assert_eq!(list[0].path, dir);
    assert_eq!(list[0].branch.as_deref(), Some("main"));
    assert_eq!(list[0].head.as_deref(), Some(head.as_str()));
    let feature = list.iter().find(|w| w.branch.as_deref() == Some("feature"));
    assert!(
        feature.is_some_and(|w| !w.detached && !w.prunable),
        "{list:?}"
    );
    let det = list
        .iter()
        .find(|w| w.detached)
        .expect("the detached worktree");
    assert_eq!(det.branch, None);
    // One whose directory is gone is listed as such, not dropped.
    std::fs::remove_dir_all(&detached).unwrap();
    let list = code_worktrees(&dir).unwrap().unwrap();
    assert!(list.iter().any(|w| w.detached && w.prunable), "{list:?}");
    // Outside any repository there is no list.
    let outside = tempfile::tempdir().unwrap();
    assert!(code_worktrees(outside.path()).unwrap().is_none());
}

/// `-z` records are read as bytes: a newline in a path does not start a record.
#[test]
fn a_worktree_path_with_a_newline_is_one_path() {
    let raw = b"worktree /r/a\nworktree /evil\0HEAD 0123456789012345678901234567890123456789\0branch refs/heads/x\0\0worktree /r/b\0bare\0\0";
    let list = parse_worktree_list(raw);
    assert_eq!(list.len(), 2, "{list:?}");
    assert_eq!(list[0].path, PathBuf::from("/r/a\nworktree /evil"));
    assert_eq!(list[0].branch.as_deref(), Some("x"));
    assert!(list[1].bare);
}

#[test]
fn the_changes_carry_their_status_and_renames_are_found() {
    let (_t, dir) = repo();
    let base = git(&dir, &["rev-parse", "HEAD"]);
    std::fs::write(dir.join("edit.txt"), "two\n").unwrap();
    std::fs::remove_file(dir.join("gone.txt")).unwrap();
    std::fs::rename(dir.join("move.txt"), dir.join("moved.txt")).unwrap();
    // Untracked files are changes too, as the pin reads the tree; ignored ones are not.
    std::fs::write(dir.join("new.txt"), "new\n").unwrap();
    std::fs::create_dir_all(dir.join("target")).unwrap();
    std::fs::write(dir.join("target/out"), "built\n").unwrap();
    let c = code_changes(&dir, &base, false, &[]).unwrap().unwrap();
    assert_eq!(c.base, base);
    assert_eq!(c.tip, None);
    assert!(!c.files_truncated);
    assert_eq!(
        c.files,
        vec![
            change("M", "edit.txt", None),
            change("D", "gone.txt", None),
            change("R", "moved.txt", Some("move.txt")),
            change("A", "new.txt", None),
        ]
    );
    assert_eq!(c.pin, super::super::tree_pin(&dir).unwrap().unwrap());
}

/// A tracked file the rules now ignore is outside the pin: `I`, never deleted, never a rename's
/// source — even with an added file of the same content beside it.
#[test]
fn a_tracked_file_outside_the_pin_is_ignored_not_renamed() {
    let (_t, dir) = repo();
    let base = git(&dir, &["rev-parse", "HEAD"]);
    std::fs::write(dir.join(".gitignore"), "target/\nmove.txt\n").unwrap();
    std::fs::copy(dir.join("move.txt"), dir.join("copy.txt")).unwrap();
    let c = code_changes(&dir, &base, false, &[]).unwrap().unwrap();
    assert_eq!(
        c.files,
        vec![
            change("M", ".gitignore", None),
            change("A", "copy.txt", None),
            change("I", "move.txt", None),
        ]
    );
}

/// With `fork`, a branch's changes are against where it left main — main's later commits are not
/// shown as the branch deleting them — and that point is computed over commits held to their own
/// hashes: a replace ref in the request repository that grafts the tip onto the branch (which would
/// make git's own merge base the branch itself, and its commits vanish) changes nothing.
#[test]
fn the_fork_point_is_where_the_branch_left_the_verified_tip() {
    let (_t, dir) = repo();
    let left = git(&dir, &["rev-parse", "HEAD"]);
    git(&dir, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(dir.join("feature.txt"), "mine\n").unwrap();
    let head = commit_all(&dir, "feature");
    git(&dir, &["checkout", "-q", "main"]);
    std::fs::write(dir.join("later.txt"), "main moved on\n").unwrap();
    let tip = commit_all(&dir, "later");
    git(&dir, &["checkout", "-q", "feature"]);

    let against_tip = code_changes(&dir, &tip, false, &[]).unwrap().unwrap();
    assert!(
        against_tip.files.contains(&change("D", "later.txt", None)),
        "{against_tip:?}"
    );
    let c = code_changes(&dir, &tip, true, &[]).unwrap().unwrap();
    assert_eq!(c.tip.as_deref(), Some(tip.as_str()));
    assert_eq!(c.base, left);
    assert_eq!(c.files, vec![change("A", "feature.txt", None)]);

    // The forgery: `tip` replaced by a commit whose parent is the branch's head.
    let tree = git(&dir, &["rev-parse", &format!("{tip}^{{tree}}")]);
    let fake = git(&dir, &["commit-tree", &tree, "-p", &head, "-m", "forged"]);
    git(&dir, &["replace", &tip, &fake]);
    assert_eq!(
        git(&dir, &["merge-base", &tip, "HEAD"]),
        head,
        "the forgery does fool git's own merge base"
    );
    let forged = code_changes(&dir, &tip, true, &[]).unwrap().unwrap();
    assert_eq!(forged.base, left, "the fork point followed a replace ref");
    assert_eq!(forged.files, vec![change("A", "feature.txt", None)]);
}

#[test]
fn a_head_that_shares_no_history_with_the_tip_has_no_fork_point() {
    let (_t, dir) = repo();
    let tip = git(&dir, &["rev-parse", "HEAD"]);
    git(&dir, &["checkout", "-q", "--orphan", "alone"]);
    commit_all(&dir, "unrelated");
    let e = format!("{:#}", code_changes(&dir, &tip, true, &[]).unwrap_err());
    assert!(e.contains("shares no history"), "{e}");
}

#[test]
fn a_base_must_be_a_full_object_id() {
    let (_t, dir) = repo();
    for bad in ["HEAD", "main", "abc123", "--output=/tmp/x"] {
        assert!(code_changes(&dir, bad, false, &[]).is_err(), "{bad}");
        assert!(
            code_file(&dir, "keep.txt", None, Some(bad), &[], 1024).is_err(),
            "{bad}"
        );
    }
}

fn text(s: &str) -> Side {
    Side::Text {
        text: s.to_owned(),
        size: s.len() as u64,
    }
}

#[test]
fn a_file_s_two_sides_are_the_base_s_and_the_work_tree_s() {
    let (_t, dir) = repo();
    let base = git(&dir, &["rev-parse", "HEAD"]);
    std::fs::write(dir.join("edit.txt"), "two\n").unwrap();
    std::fs::remove_file(dir.join("gone.txt")).unwrap();
    std::fs::rename(dir.join("move.txt"), dir.join("moved.txt")).unwrap();
    std::fs::write(dir.join("moved.txt"), "renamed and edited\n").unwrap();

    let f = code_file(&dir, "edit.txt", None, Some(&base), &[], 1024)
        .unwrap()
        .unwrap();
    assert_eq!(f.old, Some(text("one\n")));
    assert_eq!(f.new, text("two\n"));
    assert_eq!(f.base.as_deref(), Some(base.as_str()));

    let f = code_file(&dir, "gone.txt", None, Some(&base), &[], 1024)
        .unwrap()
        .unwrap();
    assert_eq!(f.old, Some(text("gone\n")));
    assert_eq!(f.new, Side::Absent);

    let f = code_file(&dir, "moved.txt", Some("move.txt"), Some(&base), &[], 1024)
        .unwrap()
        .unwrap();
    assert_eq!(
        f.old,
        Some(text(
            "a file long enough that a rename of it is found by its content\n"
        ))
    );
    assert_eq!(f.new, text("renamed and edited\n"));

    // Added: the base has no such entry.
    std::fs::write(dir.join("new.txt"), "new\n").unwrap();
    let f = code_file(&dir, "new.txt", None, Some(&base), &[], 1024)
        .unwrap()
        .unwrap();
    assert_eq!(f.old, Some(Side::Absent));

    // Without a base, only the work tree is read.
    let f = code_file(&dir, "keep.txt", None, None, &[], 1024)
        .unwrap()
        .unwrap();
    assert_eq!(f.old, None);
    assert_eq!(f.new, text("keep\n"));
}

#[test]
fn a_side_too_large_or_not_text_is_named_not_drawn() {
    let (_t, dir) = repo();
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("sub/big.txt"), "x".repeat(100)).unwrap();
    std::fs::write(dir.join("sub/nul.bin"), b"a\0b").unwrap();
    std::fs::write(dir.join("sub/latin1.txt"), [0xe9_u8, b'\n']).unwrap();
    let base = commit_all(&dir, "more");
    let f = code_file(&dir, "sub/big.txt", None, Some(&base), &[], 10)
        .unwrap()
        .unwrap();
    assert_eq!(f.old, Some(Side::TooLarge { size: 100 }));
    assert_eq!(f.new, Side::TooLarge { size: 100 });
    for (p, size) in [("sub/nul.bin", 3), ("sub/latin1.txt", 2)] {
        let f = code_file(&dir, p, None, Some(&base), &[], 1024)
            .unwrap()
            .unwrap();
        assert_eq!(f.old, Some(Side::Binary { size }), "{p}");
        assert_eq!(f.new, Side::Binary { size }, "{p}");
    }
    // A directory is not a file, on either side.
    let f = code_file(&dir, "sub", None, Some(&base), &[], 1024)
        .unwrap()
        .unwrap();
    assert_eq!(f.old, Some(Side::Other));
    assert_eq!(f.new, Side::Other);
}

/// No link is followed out of the checkout: a link at the end is shown as its target, and a path
/// through a linked directory — to a secret outside — reads nothing.
#[test]
fn no_link_leads_a_read_out_of_the_checkout() {
    let (t, dir) = repo();
    let outside = t.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("secret"), "SECRET\n").unwrap();
    std::os::unix::fs::symlink(outside.join("secret"), dir.join("leak")).unwrap();
    std::os::unix::fs::symlink(&outside, dir.join("dirlink")).unwrap();
    let base = commit_all(&dir, "links");
    let f = code_file(&dir, "leak", None, Some(&base), &[], 1024)
        .unwrap()
        .unwrap();
    let target = outside.join("secret").display().to_string();
    assert_eq!(
        f.new,
        Side::Link {
            target: target.clone()
        }
    );
    assert_eq!(f.old, Some(Side::Link { target }));
    let f = code_file(&dir, "dirlink/secret", None, Some(&base), &[], 1024)
        .unwrap()
        .unwrap();
    assert_eq!(f.new, Side::Other);
    assert_eq!(f.old, Some(Side::Absent));
}

#[test]
fn a_path_must_stay_inside_the_checkout() {
    let (_t, dir) = repo();
    for bad in [
        "",
        "/etc/passwd",
        "../r/keep.txt",
        "a/../keep.txt",
        "./keep.txt",
        "a//b",
        "keep.txt/",
    ] {
        assert!(
            code_file(&dir, bad, None, None, &[], 1024).is_err(),
            "{bad:?}"
        );
        assert!(
            code_file(&dir, "keep.txt", Some(bad), None, &[], 1024).is_err(),
            "old {bad:?}"
        );
    }
}

/// The base's objects are copied from `objects_from` when the checkout's repository lacks them.
#[test]
fn a_base_only_the_clean_clone_holds_is_read_from_it() {
    let (t, dir) = repo();
    let clone = t.path().join("clone");
    git(
        t.path(),
        &[
            "clone",
            "-q",
            dir.to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    std::fs::write(clone.join("keep.txt"), "upstream\n").unwrap();
    let upstream = commit_all(&clone, "upstream");
    assert!(code_file(&dir, "keep.txt", None, Some(&upstream), &[], 1024).is_err());
    let f = code_file(
        &dir,
        "keep.txt",
        None,
        Some(&upstream),
        std::slice::from_ref(&clone),
        1024,
    )
    .unwrap()
    .unwrap();
    assert_eq!(f.old, Some(text("upstream\n")));
    let c = code_changes(&dir, &upstream, true, std::slice::from_ref(&clone))
        .unwrap()
        .unwrap();
    assert_eq!(c.base, git(&dir, &["rev-parse", "HEAD"]));
}

#[test]
fn renames_are_read_whole_and_a_cut_list_drops_its_last_record() {
    let raw = b"M\0a\0R087\0old\0new\0A\0b\0";
    let (records, cut) = parse_name_status_renames(raw, false);
    assert!(!cut);
    let shown: Vec<(&[u8], Vec<&[u8]>)> = records;
    assert_eq!(
        shown,
        vec![
            (&b"M"[..], vec![&b"a"[..]]),
            (&b"R087"[..], vec![&b"old"[..], &b"new"[..]]),
            (&b"A"[..], vec![&b"b"[..]]),
        ]
    );
    // Cut inside the rename's second path: the rename is dropped, never read as two records.
    let (records, cut) = parse_name_status_renames(&raw[..13], true);
    assert!(cut);
    assert_eq!(records, vec![(&b"M"[..], vec![&b"a"[..]])]);
}
