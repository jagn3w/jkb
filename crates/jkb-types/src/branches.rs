//! The branch names jkb treats as a repository's default branch when nothing else says which it is.
//!
//! One list, read by the CLI's trunk fallback (`gitrepo::trunk`) and by the daemon's staging-only
//! check for a landing (`staging.land`), so the two cannot disagree about which names are trunks.

/// Branch names tried, in order, when a repo does not say which branch is its trunk — and never a
/// land target for `staging.land`, whatever their case.
pub const DEFAULT_TRUNKS: &[&str] = &["main", "master", "trunk", "develop"];

/// Whether `name` is one of [`DEFAULT_TRUNKS`], compared case-insensitively: the host's filesystem is
/// case-insensitive, so `refs/heads/Main` is the same file as `refs/heads/main` there, and a landing
/// onto `Main` would move `main`.
#[must_use]
pub fn is_default_trunk(name: &str) -> bool {
    DEFAULT_TRUNKS.iter().any(|t| t.eq_ignore_ascii_case(name))
}

/// Why `name` cannot be handed to `git` as a ref operand, or `None` when it can.
///
/// `git` parses argv positionally, so a ref beginning with `-` becomes an option: `jkb task work
/// <uid> --onto=-D` reached `git branch -D <trunk>` and deleted the repository's trunk branch. Nothing
/// legitimate is lost: `git check-ref-format` rejects a name starting with `-`. Empty is refused for
/// the same reason. The sentence is shared by the store's refusal (`jkb_core::location::valid_ref`) and the CLI's
/// check at every git call, so the two cannot word one rule differently.
#[must_use]
pub fn ref_problem(name: &str) -> Option<String> {
    if name.is_empty() {
        return Some("an empty branch or revision name cannot be passed to git".to_owned());
    }
    if name.starts_with('-') {
        return Some(format!(
            "`{name}` cannot be used as a branch or revision: git reads a leading `-` as an option, \
             and no valid ref name begins with one"
        ));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_default_trunk_is_recognised_in_any_case() {
        for name in ["main", "Main", "MASTER", "develop", "Trunk"] {
            assert!(is_default_trunk(name), "{name}");
        }
        for name in ["staging", "mainline", "main2", "feature/main", ""] {
            assert!(!is_default_trunk(name), "{name}");
        }
    }
}
