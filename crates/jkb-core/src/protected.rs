//! A repository's protected branches: the branches no landing may target, beyond the
//! [`jkb_types::DEFAULT_TRUNKS`] every repository has (the "landing on a staging branch" design).
//!
//! For a repository whose default branch is not one of the four names. Set by the operator alone
//! (`jkb repo protect`, the `repo.protect` op), kept in the repository namespace's metadata
//! (`repos/<key>`, key [`METADATA_KEY`]) beside its gate — so every change is changelogged and
//! undoable as any metadata write is.
//!
//! **Compared case-insensitively**, everywhere ([`is_protected`]): the host's filesystem is
//! case-insensitive, so `refs/heads/Release` is `refs/heads/release` there.
//!
//! **And so is the repository.** `/home/vscode/repos/JKB` is the `jkb` checkout on that filesystem, and
//! a repository key is a checkout directory's name (`gitrepo::key`) or a task's `repo=` tag, both
//! the caller's to spell. Read as typed, `JKB` named the empty `repos/JKB` and none of `jkb`'s
//! protected branches (review round 2 of the land guard). So every key is resolved by
//! [`resolve_repo`] — one plain ASCII name, matched ignoring ASCII case to the repository the
//! knowledge base registers — and [`protected`], [`is_protected`] and [`set`] take it through
//! there, so no caller compares or looks up a raw spelling.

use rusqlite::Connection;
use serde_json::{json, Value};

use crate::{ns, Result, WriteMeta};

/// The metadata key on `repos/<key>` holding the protected branch names.
pub const METADATA_KEY: &str = "protected_branches";

/// The most protected names a repository keeps.
pub const MAX_PROTECTED: usize = 64;

/// The longest protected name, in bytes.
pub const MAX_NAME_BYTES: usize = 256;

fn validation(why: impl Into<String>) -> crate::Error {
    jkb_types::Error::Validation(why.into()).into()
}

/// A repository key as [`resolve_repo`] resolved it: the registered `repos/<key>` namespace's own
/// spelling when there is one, and otherwise the spelling given, folded to ASCII lower case, so two
/// spellings of one unregistered repository are still one key. Compare these, never raw strings.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RepoKey {
    key: String,
    registered: bool,
}

impl RepoKey {
    /// The key.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.key
    }

    /// Whether the knowledge base registers it: its `repos/<key>` namespace exists.
    #[must_use]
    pub fn is_registered(&self) -> bool {
        self.registered
    }
}

impl std::fmt::Display for RepoKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.key)
    }
}

/// Resolve `spelling` to the repository it names. It must be one plain ASCII name — letters,
/// digits, `.`, `_` and `-`, and not `.` or `..`: the land runner's own rule for a key
/// (`RepoFd::open`), so a Unicode case or normalization variant is refused rather than folded
/// wrongly. It is then matched, ignoring ASCII case, against the registered `repos/<key>`
/// namespaces; two that differ only by case make the spelling ambiguous, and it is refused.
///
/// # Errors
/// A validation error for a key that is not one plain ASCII name, or one that matches two
/// registered repositories; a database error.
pub fn resolve_repo(conn: &Connection, spelling: &str) -> Result<RepoKey> {
    let plain = !spelling.is_empty()
        && spelling
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        && spelling != "."
        && spelling != "..";
    if !plain {
        return Err(validation(format!(
            "{spelling:?} is not a repository key: one plain name of ASCII letters, digits, `.`, \
             `_` and `-`"
        )));
    }
    let matches: Vec<String> = ns::children(conn, "repos")?
        .into_iter()
        .filter_map(|(_, path)| path.strip_prefix("repos/").map(str::to_owned))
        .filter(|key| key.eq_ignore_ascii_case(spelling))
        .collect();
    match matches.as_slice() {
        [] => Ok(RepoKey {
            key: spelling.to_ascii_lowercase(),
            registered: false,
        }),
        [one] => Ok(RepoKey {
            key: one.clone(),
            registered: true,
        }),
        many => Err(validation(format!(
            "the repository key `{spelling}` is ambiguous: the knowledge base registers {}, which \
             differ only by case, and one filesystem holds only one of them",
            many.join(", ")
        ))),
    }
}

fn names_in(metadata: Option<&Value>) -> Vec<String> {
    metadata
        .and_then(|m| m.get(METADATA_KEY))
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The branches the operator protected in `repo` ([`resolve_repo`]: in any ASCII case), as recorded.
///
/// # Errors
/// A validation error for a malformed or ambiguous repository key; a database error.
pub fn protected(conn: &Connection, repo: &str) -> Result<Vec<String>> {
    let Some(id) = repo_namespace(conn, repo)? else {
        return Ok(Vec::new());
    };
    Ok(names_in(ns::get_metadata(conn, id)?.as_ref()))
}

/// The registered `repos/<key>` namespace `repo` names ([`resolve_repo`]: in any ASCII case), if
/// any — where a repository's settings (its gate, its protected branches) are read from. Never
/// `ns::get` of a spelling: `repos/JKB` is not where `jkb`'s settings are.
///
/// # Errors
/// As [`resolve_repo`].
pub fn repo_namespace(conn: &Connection, repo: &str) -> Result<Option<jkb_types::NamespaceId>> {
    let key = resolve_repo(conn, repo)?;
    if !key.is_registered() {
        return Ok(None);
    }
    ns::get(conn, &format!("repos/{key}"))
}

/// The `repos/<key>` namespace `repo` names, created when the knowledge base registers none — under
/// the registered spelling when there is one, so a setting stored through `JKB` lands on `jkb` and
/// never creates the case-variant namespace that would make every later spelling ambiguous.
///
/// # Errors
/// As [`resolve_repo`]; a database error.
pub fn ensure_repo_namespace(
    conn: &Connection,
    meta: &WriteMeta,
    repo: &str,
) -> Result<jkb_types::NamespaceId> {
    let key = resolve_repo(conn, repo)?;
    let key = if key.is_registered() {
        key.as_str().to_owned()
    } else {
        repo.to_owned()
    };
    ns::ensure(conn, meta, &format!("repos/{key}"))
}

/// Whether `name` may never be a land target in `repo`: one of [`jkb_types::DEFAULT_TRUNKS`] or of
/// [`protected`], in any case.
///
/// # Errors
/// As [`protected`].
pub fn is_protected(conn: &Connection, repo: &str, name: &str) -> Result<bool> {
    // Resolved first, so a malformed or ambiguous key is refused whatever the branch.
    let names = protected(conn, repo)?;
    Ok(jkb_types::is_default_trunk(name) || names.iter().any(|p| p.eq_ignore_ascii_case(name)))
}

/// Protect `branch` in `repo` (or, with `protect` false, stop protecting it, in any case), returning
/// the set as it now stands. Merges into the namespace's metadata rather than replacing it: the gate
/// and a type live there too.
///
/// # Errors
/// A validation error for a malformed key or name, or a set already at [`MAX_PROTECTED`]; a database
/// error.
pub fn set(
    conn: &Connection,
    meta: &WriteMeta,
    repo: &str,
    branch: &str,
    protect: bool,
) -> Result<Vec<String>> {
    if branch.is_empty()
        || branch.len() > MAX_NAME_BYTES
        || branch.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(validation(format!(
            "{branch:?} is not a branch name (1 to {MAX_NAME_BYTES} bytes, no spaces or control \
             characters)"
        )));
    }
    crate::location::valid_ref(branch)?;
    // The registered spelling when there is one, so protecting `JKB` protects `jkb` rather than
    // creating an empty case-variant namespace beside it.
    let id = ensure_repo_namespace(conn, meta, repo)?;
    let mut metadata = ns::get_metadata(conn, id)?.unwrap_or_else(|| json!({}));
    if !metadata.is_object() {
        metadata = json!({});
    }
    let mut names = names_in(Some(&metadata));
    names.retain(|n| !n.eq_ignore_ascii_case(branch));
    if protect {
        if names.len() >= MAX_PROTECTED {
            return Err(validation(format!(
                "{repo} already protects {MAX_PROTECTED} branches"
            )));
        }
        names.push(branch.to_owned());
        names.sort();
    }
    if let Some(obj) = metadata.as_object_mut() {
        if names.is_empty() {
            obj.remove(METADATA_KEY);
        } else {
            obj.insert(METADATA_KEY.to_owned(), json!(names));
        }
    }
    ns::set_metadata(conn, meta, id, &metadata)?;
    Ok(names)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Db;

    #[test]
    fn a_protected_branch_is_matched_in_any_case_and_keeps_the_other_metadata() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| {
            let id = ns::ensure(c, m, "repos/r")?;
            ns::set_metadata(c, m, id, &json!({ "gate": "make test" }))
        })
        .unwrap();
        let names = db
            .write_txn("t", |c, m| set(c, m, "r", "Release", true))
            .unwrap();
        assert_eq!(names, ["Release"]);
        db.read(|c| {
            for name in ["release", "RELEASE", "Release", "main", "Main", "develop"] {
                assert!(is_protected(c, "r", name)?, "{name}");
            }
            for name in ["staging", "release-2"] {
                assert!(!is_protected(c, "r", name)?, "{name}");
            }
            // Another repository's protection is not this one's.
            assert!(!is_protected(c, "q", "release")?);
            let id = ns::get(c, "repos/r")?.unwrap();
            assert_eq!(ns::get_metadata(c, id)?.unwrap()["gate"], "make test");
            Ok(())
        })
        .unwrap();
        // Unprotected in another case; the gate stays.
        let names = db
            .write_txn("t", |c, m| set(c, m, "r", "RELEASE", false))
            .unwrap();
        assert!(names.is_empty());
        db.read(|c| {
            assert!(!is_protected(c, "r", "release")?);
            let id = ns::get(c, "repos/r")?.unwrap();
            assert_eq!(
                ns::get_metadata(c, id)?.unwrap(),
                json!({ "gate": "make test" })
            );
            Ok(())
        })
        .unwrap();
    }

    /// A repository key is matched in any ASCII case to the one registered, so `JKB` reads `jkb`'s
    /// protected branches and protecting through it adds to `jkb`'s; a non-ASCII key, a path and two
    /// registered spellings differing only by case are refused.
    #[test]
    fn a_repository_key_is_resolved_in_any_case_to_the_one_registered() {
        let db = Db::open_in_memory().unwrap();
        db.write_txn("t", |c, m| set(c, m, "jkb", "release", true))
            .unwrap();
        db.read(|c| {
            for spelling in ["jkb", "JKB", "Jkb"] {
                let key = resolve_repo(c, spelling)?;
                assert_eq!(key.as_str(), "jkb", "{spelling}");
                assert!(key.is_registered());
                assert!(is_protected(c, spelling, "Release")?, "{spelling}");
                assert_eq!(protected(c, spelling)?, ["release"], "{spelling}");
            }
            // Unregistered: one key for every spelling, and nothing protected beyond the trunks.
            assert_eq!(resolve_repo(c, "Other")?, resolve_repo(c, "other")?);
            assert!(!resolve_repo(c, "Other")?.is_registered());
            assert!(!is_protected(c, "Other", "release")?);
            assert!(is_protected(c, "Other", "main")?);
            for bad in [
                "",
                ".",
                "..",
                "a/b",
                "a b",
                "jkb\u{212a}",
                "ｊｋｂ",
                "j\u{301}kb",
            ] {
                assert!(resolve_repo(c, bad).is_err(), "{bad:?}");
                assert!(is_protected(c, bad, "main").is_err(), "{bad:?}");
            }
            Ok(())
        })
        .unwrap();
        db.write_txn("t", |c, m| set(c, m, "JKB", "hotfix", true))
            .unwrap();
        db.read(|c| {
            assert_eq!(protected(c, "jkb")?, ["hotfix", "release"]);
            assert!(
                ns::get(c, "repos/JKB")?.is_none(),
                "no case-variant namespace"
            );
            Ok(())
        })
        .unwrap();
        // Two registered spellings of one name: ambiguous, refused rather than either read.
        db.write_txn("t", |c, m| ns::ensure(c, m, "repos/JKB").map(|_| ()))
            .unwrap();
        db.read(|c| {
            for spelling in ["jkb", "JKB", "jKb"] {
                let e = resolve_repo(c, spelling).unwrap_err().to_string();
                assert!(e.contains("ambiguous"), "{spelling}: {e}");
                assert!(is_protected(c, spelling, "staging").is_err());
            }
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn a_malformed_name_or_key_is_refused() {
        let db = Db::open_in_memory().unwrap();
        for (repo, branch) in [
            ("r", ""),
            ("r", "-D"),
            ("r", "a b"),
            ("a/b", "x"),
            ("", "x"),
        ] {
            assert!(
                db.write_txn("t", |c, m| set(c, m, repo, branch, true))
                    .is_err(),
                "{repo} {branch}"
            );
        }
    }
}
