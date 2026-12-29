//! A repository's identity on its forge, in two forms (the "coordinator reads forge CI results"
//! design, §1).
//!
//! - [`ForgeId`] is what a user or an `origin` names: `github:<owner>/<name>`. It is **evidence,
//!   never authority** — parsing one chooses no URL and no token.
//! - [`PinnedForge`] is the operator's pin: the [`ForgeId`] plus the forge's own numeric id for the
//!   repository, as `jkb repo forge --set` looked it up. It is the only form a URL or a token is
//!   chosen by.
//!
//! **What keeps a pin the operator's.** [`PinnedForge`] has private fields, no `Deserialize`, and one
//! constructor, [`PinnedForge::new`], which only `jkb-core`'s `repo_forge` module calls, after
//! reading the store (a source scan in `jkb-core` holds that). That is not a compile-time guarantee —
//! `new` is public, as it must be for another crate to call it. The guarantee rests on the store:
//! the pin is written only by the `repo.forge` op, which RBAC admits for the operator alone, and the
//! host's poller takes its pin only from `repo_forge::get`.

use std::fmt;

use serde::Serialize;

/// The forges jkb reads. Closed: a new forge is a new adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ForgeKind {
    /// GitHub.
    Github,
}

impl ForgeKind {
    /// The prefix a [`ForgeId`] is written with.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Github => "github",
        }
    }
}

/// Whether `part` is one owner or name part: ASCII alphanumerics, `-`, `_` and `.`, not empty, and
/// not starting with `.` (`.`, `..` or `.x` would read as a path step in an API URL).
fn valid_part(part: &str) -> bool {
    !part.is_empty()
        && !part.starts_with('.')
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

/// A repository as a user or an `origin` names it: `github:<owner>/<name>`. Compared ignoring ASCII
/// case, as GitHub compares them.
#[derive(Debug, Clone, Eq)]
pub struct ForgeId {
    forge: ForgeKind,
    owner: String,
    name: String,
}

impl PartialEq for ForgeId {
    fn eq(&self, other: &Self) -> bool {
        self.forge == other.forge
            && self.owner.eq_ignore_ascii_case(&other.owner)
            && self.name.eq_ignore_ascii_case(&other.name)
    }
}

impl ForgeId {
    /// `github:<owner>/<name>`. Each part is one [`valid_part`]; a name ending in `.git` is refused
    /// (that is a clone URL's suffix, not a repository's name).
    ///
    /// # Errors
    /// Why `text` is not a forge id.
    pub fn parse(text: &str) -> Result<Self, String> {
        let shape = || format!("`{text}` is not a forge id: `github:<owner>/<name>`");
        let rest = text.strip_prefix("github:").ok_or_else(shape)?;
        let mut parts = rest.split('/');
        let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
            return Err(shape());
        };
        Self::github(owner, name).ok_or_else(shape)
    }

    /// A GitHub repository, when both parts are valid and the name does not end in `.git`.
    fn github(owner: &str, name: &str) -> Option<Self> {
        let git_suffix = name
            .get(name.len().saturating_sub(4)..)
            .is_some_and(|s| s.eq_ignore_ascii_case(".git"));
        (valid_part(owner) && valid_part(name) && !git_suffix).then(|| Self {
            forge: ForgeKind::Github,
            owner: owner.to_owned(),
            name: name.to_owned(),
        })
    }

    /// The forge.
    #[must_use]
    pub const fn forge(&self) -> ForgeKind {
        self.forge
    }

    /// The owner, as written.
    #[must_use]
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// The repository's name, as written.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }
}

impl fmt::Display for ForgeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}/{}", self.forge.as_str(), self.owner, self.name)
    }
}

impl Serialize for ForgeId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

/// The GitHub repository a remote URL names (`git@github.com:o/n.git`, `https://github.com/o/n`,
/// `ssh://git@github.com/o/n`), its prefixes matched ignoring ASCII case. `None` for any other URL.
/// Evidence only: a proposal shown to the operator and a cross-check, never a pin.
#[must_use]
pub fn github_slug(url: &str) -> Option<ForgeId> {
    const PREFIXES: [&str; 4] = [
        "git@github.com:",
        "ssh://git@github.com/",
        "https://github.com/",
        "http://github.com/",
    ];
    let rest = PREFIXES.iter().find_map(|p| {
        url.get(..p.len())
            .filter(|head| head.eq_ignore_ascii_case(p))
            .map(|_| &url[p.len()..])
    })?;
    let rest = rest.trim_end_matches('/');
    let rest = match rest.get(rest.len().saturating_sub(4)..) {
        Some(s) if s.eq_ignore_ascii_case(".git") => &rest[..rest.len() - 4],
        _ => rest,
    };
    let mut parts = rest.split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    ForgeId::github(owner, name)
}

/// The operator's pin of a repository's forge identity: the only form a URL or a token is chosen
/// by. See the module docs for what keeps it the operator's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PinnedForge {
    id: ForgeId,
    repo_id: u64,
    pinned_by: String,
    pinned_at: String,
}

impl PinnedForge {
    /// A pin, as `jkb-core`'s `repo_forge` read it from the store. Called nowhere else.
    #[must_use]
    pub fn new(id: ForgeId, repo_id: u64, pinned_by: String, pinned_at: String) -> Self {
        Self {
            id,
            repo_id,
            pinned_by,
            pinned_at,
        }
    }

    /// The repository it names.
    #[must_use]
    pub const fn id(&self) -> &ForgeId {
        &self.id
    }

    /// The forge's own numeric id for it: every accepted run must carry it.
    #[must_use]
    pub const fn repo_id(&self) -> u64 {
        self.repo_id
    }

    /// Who pinned it.
    #[must_use]
    pub fn pinned_by(&self) -> &str {
        &self.pinned_by
    }

    /// When.
    #[must_use]
    pub fn pinned_at(&self) -> &str {
        &self.pinned_at
    }

    /// `repos/{owner}/{name}` under the API root, built from the pin alone.
    #[must_use]
    pub fn api_repo(&self) -> String {
        format!(
            "https://api.github.com/repos/{}/{}",
            self.id.owner, self.id.name
        )
    }

    /// The page of run `run` (and of its job `job`), built from the pin and the ids alone.
    #[must_use]
    pub fn run_link(&self, run: u64, job: Option<u64>) -> String {
        let base = format!(
            "https://github.com/{}/{}/actions/runs/{run}",
            self.id.owner, self.id.name
        );
        match job {
            Some(j) => format!("{base}/job/{j}"),
            None => base,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forge_id_parses_compares_ignoring_case_and_refuses_dot_git() {
        let id = ForgeId::parse("github:O-x/r_y.z").unwrap();
        assert_eq!(id.owner(), "O-x");
        assert_eq!(id.to_string(), "github:O-x/r_y.z");
        assert_eq!(id, ForgeId::parse("github:o-X/R_Y.Z").unwrap());
        assert_ne!(id, ForgeId::parse("github:o-x/other").unwrap());
        for bad in [
            "github:o/r.git",
            "github:o/r.GIT",
            "github:o/..",
            "github:../r",
            "github:o/.",
            "github:.o/r",
            "github:o",
            "github:o/r/x",
            "github:o/",
            "github:o/r?x",
            "o/r",
            "gitlab:o/r",
        ] {
            assert!(ForgeId::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn github_slug_ignores_the_case_of_its_prefixes() {
        for (url, want) in [
            ("git@github.com:o/r.git", "github:o/r"),
            ("git@GitHub.com:o/n.git", "github:o/n"),
            ("HTTPS://github.com/o/n", "github:o/n"),
            ("https://GITHUB.COM/o/r-x_y.z/", "github:o/r-x_y.z"),
            ("ssh://git@github.com/o/r", "github:o/r"),
            ("https://github.com/o/r.s", "github:o/r.s"),
        ] {
            assert_eq!(
                github_slug(url).map(|i| i.to_string()).as_deref(),
                Some(want),
                "{url}"
            );
        }
        for url in [
            "https://gitlab.com/o/r",
            "https://github.com/o/r/x",
            "git@github.com:o/r?x",
            "https://github.com/o/..",
            "https://github.com/../r",
            "git@github.com:o/.hidden.git",
            "https://github.com/.o/r",
            "https://github.com/o/r.git.git",
            "https://user:pw@github.com/o/r",
        ] {
            assert_eq!(github_slug(url), None, "{url}");
        }
    }

    #[test]
    fn urls_are_built_from_the_pin_and_ids() {
        let pin = PinnedForge::new(
            ForgeId::parse("github:o/r").unwrap(),
            42,
            "operator".into(),
            "t".into(),
        );
        assert_eq!(pin.api_repo(), "https://api.github.com/repos/o/r");
        assert_eq!(
            pin.run_link(7, Some(9)),
            "https://github.com/o/r/actions/runs/7/job/9"
        );
        assert_eq!(
            pin.run_link(7, None),
            "https://github.com/o/r/actions/runs/7"
        );
    }
}
