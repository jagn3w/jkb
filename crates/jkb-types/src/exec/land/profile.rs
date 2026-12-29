//! A repository's LAND PROFILE: what a landing's gate is and what its jails get, declared by the
//! operator on the host (`jkb repo land-profile`, the `repo.land_profile` op) and stored on
//! `repos/<repo>` beside the stored gate. Never inferred from the lockfiles a tree holds, and never
//! read from a file in the candidate's tree: a candidate cannot widen what its own jail gets.
//!
//! [`LandProfile::parse`] is the one validator, applied when the profile is stored, when a landing
//! is admitted, and by the land gate, which reads the profile from its header as untrusted input.
//! An absent profile means [`ProfileKind::Jkb`]: today's merge queue, unchanged.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The most fetchers a profile declares.
pub const MAX_FETCHERS: usize = 8;

/// The longest directory or pin path a profile names, in bytes.
pub const MAX_PATH_BYTES: usize = 256;

/// The longest stored gate command a landing carries, in bytes.
pub const MAX_COMMAND_BYTES: usize = 1024;

/// What a landing's gate is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProfileKind {
    /// jkb's own merge-queue steps (build, test, shell suites, ui), exactly as before profiles.
    Jkb,
    /// The repository's stored gate (`jkb task gate`), run offline after a fetch jail.
    Command,
    /// No gate at all: the graft only, landed deliberately UNVERIFIED.
    None,
}

impl ProfileKind {
    /// The snake-case word, as serialized.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Jkb => "jkb",
            Self::Command => "command",
            Self::None => "none",
        }
    }

    /// The kind `word` names.
    ///
    /// # Errors
    /// Why it names none.
    pub fn parse(word: &str) -> Result<Self, String> {
        match word {
            "jkb" => Ok(Self::Jkb),
            "command" => Ok(Self::Command),
            "none" => Ok(Self::None),
            other => Err(format!(
                "`{other}` is not a land profile kind: jkb, command or none"
            )),
        }
    }
}

/// A dependency fetcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fetcher {
    /// Bundler: a directory's `Gemfile.lock`, its gems downloaded from rubygems.org.
    Bundler,
    /// pnpm: a directory's `pnpm-lock.yaml`, fetched into the land area's store.
    Pnpm,
}

impl Fetcher {
    /// The word, as serialized.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bundler => "bundler",
            Self::Pnpm => "pnpm",
        }
    }

    /// The lockfile this fetcher reads in its directory: the only file of the candidate's tree the
    /// fetch jail sees.
    #[must_use]
    pub const fn lockfile(self) -> &'static str {
        match self {
            Self::Bundler => "Gemfile.lock",
            Self::Pnpm => "pnpm-lock.yaml",
        }
    }

    /// The tools a fetcher runs with, each of which the profile must pin.
    #[must_use]
    pub const fn needs(self) -> &'static [Tool] {
        match self {
            Self::Bundler => &[Tool::Ruby],
            Self::Pnpm => &[Tool::Node, Tool::Pnpm],
        }
    }
}

/// One fetcher over one directory of the repository.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fetch {
    /// Which fetcher.
    pub with: Fetcher,
    /// The directory holding its lockfile, relative to the repository's root: `.` is the root.
    pub dir: String,
}

impl Fetch {
    /// The one spelling of the repository's root as a fetch directory.
    pub const ROOT: &'static str = ".";

    /// Whether this fetcher's directory is the repository's root.
    #[must_use]
    pub fn is_root(&self) -> bool {
        self.dir == Self::ROOT
    }

    /// The lockfile's path in the tree: `<dir>/<lockfile>`, or the bare lockfile at the root.
    #[must_use]
    pub fn lockfile(&self) -> String {
        if self.is_root() {
            self.with.lockfile().to_owned()
        } else {
            format!("{}/{}", self.dir, self.with.lockfile())
        }
    }

    /// `bundler:<dir>` or `pnpm:<dir>`, as the CLI spells it: `.` is the root.
    ///
    /// # Errors
    /// Why it is not one.
    pub fn parse_flag(flag: &str) -> Result<Self, String> {
        let (with, dir) = flag
            .split_once(':')
            .ok_or_else(|| format!("`{flag}` is not `bundler:<dir>` or `pnpm:<dir>`"))?;
        let with = match with {
            "bundler" => Fetcher::Bundler,
            "pnpm" => Fetcher::Pnpm,
            other => {
                return Err(format!(
                    "`{other}` is not a fetcher: bundler or pnpm (cargo is not offered in a land \
                     profile)"
                ))
            }
        };
        let f = Self {
            with,
            dir: dir.to_owned(),
        };
        match fetch_dir_problem(&f.dir) {
            None => Ok(f),
            Some(why) if f.dir.is_empty() => {
                Err(format!("{why}: `{}:{}`", f.with.as_str(), Self::ROOT))
            }
            Some(why) => Err(why),
        }
    }
}

/// Why `dir` is not a directory a fetcher may name, or `None`: exactly `.` (the root), or a path
/// [`path_problem`] accepts. An empty one is refused with a hint naming `.`.
fn fetch_dir_problem(dir: &str) -> Option<String> {
    if dir == Fetch::ROOT {
        return None;
    }
    path_problem("fetch directory", dir).map(|why| {
        if dir.is_empty() {
            format!("{why} (write `.` for the repository root)")
        } else {
            why
        }
    })
}

/// A tool whose version the head pins.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tool {
    /// Ruby.
    Ruby,
    /// Node.js.
    Node,
    /// pnpm.
    Pnpm,
}

impl Tool {
    /// The word, as serialized and as the image's directory under the toolchain root names it.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ruby => "ruby",
            Self::Node => "node",
            Self::Pnpm => "pnpm",
        }
    }

    /// The pin-file names this tool's version may be read from.
    #[must_use]
    pub const fn pin_files(self) -> &'static [&'static str] {
        match self {
            Self::Ruby => &[".ruby-version", "mise.toml", ".tool-versions"],
            Self::Node => &[".node-version", ".nvmrc", "mise.toml", ".tool-versions"],
            Self::Pnpm => &["package.json", "mise.toml", ".tool-versions"],
        }
    }
}

/// Where the head pins one tool's version.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    /// The tool.
    pub tool: Tool,
    /// The file, relative to the repository's root.
    pub file: String,
}

impl Pin {
    /// `ruby=<file>`, `node=<file>` or `pnpm=<file>`, as the CLI spells it.
    ///
    /// # Errors
    /// Why it is not one.
    pub fn parse_flag(flag: &str) -> Result<Self, String> {
        let (tool, file) = flag
            .split_once('=')
            .ok_or_else(|| format!("`{flag}` is not `<tool>=<file>`"))?;
        let tool = match tool {
            "ruby" => Tool::Ruby,
            "node" => Tool::Node,
            "pnpm" => Tool::Pnpm,
            other => {
                return Err(format!(
                    "`{other}` is not a pinned tool: ruby, node or pnpm"
                ))
            }
        };
        let p = Self {
            tool,
            file: file.to_owned(),
        };
        p.problem().map_or(Ok(p), Err)
    }

    /// The file's own name: what says how it is read.
    #[must_use]
    pub fn file_name(&self) -> &str {
        self.file.rsplit('/').next().unwrap_or(&self.file)
    }

    fn problem(&self) -> Option<String> {
        if let Some(why) = path_problem("pin file", &self.file) {
            return Some(why);
        }
        let name = self.file_name();
        (!self.tool.pin_files().contains(&name)).then(|| {
            format!(
                "{} is pinned by `{}`, which is not a file its version is read from ({})",
                self.tool.as_str(),
                self.file,
                self.tool.pin_files().join(", ")
            )
        })
    }
}

/// A service the gate needs the image to provide.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Need {
    /// `PostgreSQL`'s server binaries (`initdb`, `pg_ctl`, `postgres`): the gate starts its own
    /// throwaway cluster on loopback.
    Postgres,
}

impl Need {
    /// The word, as serialized.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
        }
    }

    /// The need `word` names.
    ///
    /// # Errors
    /// Why it names none.
    pub fn parse(word: &str) -> Result<Self, String> {
        match word {
            "postgres" => Ok(Self::Postgres),
            other => Err(format!("`{other}` is not a need: postgres")),
        }
    }
}

/// A repository's land profile, as the module docs describe.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LandProfile {
    /// What the gate is.
    pub kind: ProfileKind,
    /// The dependency fetchers, each over one directory.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fetch: Vec<Fetch>,
    /// Where the head pins each tool.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pins: Vec<Pin>,
    /// The services the gate needs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needs: Vec<Need>,
}

impl LandProfile {
    /// The profile of a repository that stores none: jkb's own queue.
    #[must_use]
    pub const fn jkb() -> Self {
        Self {
            kind: ProfileKind::Jkb,
            fetch: Vec::new(),
            pins: Vec::new(),
            needs: Vec::new(),
        }
    }

    /// `value` as a profile, validated: the one parser every side applies (store, admission, gate).
    ///
    /// # Errors
    /// Why it is not a valid profile.
    pub fn parse(value: &Value) -> Result<Self, String> {
        let p: Self = serde_json::from_value(value.clone())
            .map_err(|e| format!("not a land profile: {e}"))?;
        p.validate()?;
        Ok(p)
    }

    /// The profile as stored and carried: what [`LandProfile::parse`] reads back.
    #[must_use]
    pub fn as_json(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// The pin for `tool`, if the profile declares one.
    #[must_use]
    pub fn pin(&self, tool: Tool) -> Option<&Pin> {
        self.pins.iter().find(|p| p.tool == tool)
    }

    /// Whether the profile needs `need`.
    #[must_use]
    pub fn needs(&self, need: Need) -> bool {
        self.needs.contains(&need)
    }

    /// Every rule a profile must keep.
    ///
    /// # Errors
    /// The first broken one.
    pub fn validate(&self) -> Result<(), String> {
        if self.kind != ProfileKind::Command
            && (!self.fetch.is_empty() || !self.pins.is_empty() || !self.needs.is_empty())
        {
            return Err(format!(
                "a `{}` profile declares no fetchers, pins or needs: only a `command` profile's \
                 jails use them",
                self.kind.as_str()
            ));
        }
        if self.fetch.len() > MAX_FETCHERS {
            return Err(format!(
                "a land profile declares at most {MAX_FETCHERS} fetchers (this one {})",
                self.fetch.len()
            ));
        }
        for (i, f) in self.fetch.iter().enumerate() {
            if let Some(why) = fetch_dir_problem(&f.dir) {
                return Err(why);
            }
            if self.fetch[..i].contains(f) {
                return Err(format!("`{}:{}` is declared twice", f.with.as_str(), f.dir));
            }
            for tool in f.with.needs() {
                if self.pin(*tool).is_none() {
                    return Err(format!(
                        "the {} fetcher runs with the pinned {}: declare where the head pins it \
                         (`--pin {}=<file>`)",
                        f.with.as_str(),
                        tool.as_str(),
                        tool.as_str()
                    ));
                }
            }
        }
        for (i, p) in self.pins.iter().enumerate() {
            if let Some(why) = p.problem() {
                return Err(why);
            }
            if self.pins[..i].iter().any(|q| q.tool == p.tool) {
                return Err(format!("{} is pinned twice", p.tool.as_str()));
            }
        }
        for (i, n) in self.needs.iter().enumerate() {
            if self.needs[..i].contains(n) {
                return Err(format!("{} is needed twice", n.as_str()));
            }
        }
        Ok(())
    }
}

/// Why `path` is not a path a profile may name (`what` says which), or `None`: relative, of normal
/// components only, of `[A-Za-z0-9._/-]`, no `..`, no leading `/` or `-`, at most
/// [`MAX_PATH_BYTES`] bytes.
#[must_use]
pub fn path_problem(what: &str, path: &str) -> Option<String> {
    let bad = path.is_empty()
        || path.len() > MAX_PATH_BYTES
        || path.starts_with('/')
        || path.starts_with('-')
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
        || path
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == ".." || c.starts_with('-'));
    bad.then(|| {
        format!(
            "the {what} `{}` is not a plain relative path (letters, digits, `.`, `_`, `-` and `/`; \
             no `..`, no empty or `.` component, no leading `/` or `-`; at most {MAX_PATH_BYTES} \
             bytes)",
            super::clip(path)
        )
    })
}

/// Why `command` is not a stored gate a landing may carry, or `None`: at most
/// [`MAX_COMMAND_BYTES`] bytes, one line, no NUL.
#[must_use]
pub fn command_problem(command: &str) -> Option<String> {
    if command.trim().is_empty() {
        return Some("the stored gate is empty".to_owned());
    }
    if command.len() > MAX_COMMAND_BYTES {
        return Some(format!(
            "the stored gate is {} bytes, over the {MAX_COMMAND_BYTES} a landing carries",
            command.len()
        ));
    }
    if command.contains('\0') || command.contains('\n') || command.contains('\r') {
        return Some("the stored gate is not one line (a newline or NUL)".to_owned());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;
    use serde_json::json;

    fn monorepo() -> LandProfile {
        LandProfile {
            kind: ProfileKind::Command,
            fetch: vec![
                Fetch::parse_flag("bundler:backend").unwrap(),
                Fetch::parse_flag("pnpm:frontend").unwrap(),
            ],
            pins: vec![
                Pin::parse_flag("ruby=backend/.ruby-version").unwrap(),
                Pin::parse_flag("node=mise.toml").unwrap(),
                Pin::parse_flag("pnpm=frontend/package.json").unwrap(),
            ],
            needs: vec![Need::Postgres],
        }
    }

    #[test]
    fn a_profile_round_trips_through_its_json() {
        let p = monorepo();
        let v = p.as_json();
        assert_eq!(v["kind"], "command");
        assert_eq!(
            v["fetch"][0],
            json!({ "with": "bundler", "dir": "backend" })
        );
        assert_eq!(LandProfile::parse(&v).unwrap(), p);
        let none = json!({ "kind": "none" });
        assert_eq!(LandProfile::parse(&none).unwrap().kind, ProfileKind::None);
        assert_eq!(
            LandProfile::parse(&LandProfile::jkb().as_json()).unwrap(),
            LandProfile::jkb()
        );
        assert_eq!(p.fetch[0].lockfile(), "backend/Gemfile.lock");
        assert_eq!(p.fetch[1].lockfile(), "frontend/pnpm-lock.yaml");
    }

    #[test]
    fn a_malformed_profile_is_refused_naming_why() {
        let base = monorepo().as_json();
        let with = |f: &dyn Fn(&mut Value)| {
            let mut v = base.clone();
            f(&mut v);
            LandProfile::parse(&v).unwrap_err()
        };
        assert!(with(&|v| v["fetch"][0]["dir"] = json!("../etc")).contains("not a plain"));
        assert!(with(&|v| v["fetch"][0]["dir"] = json!("/etc")).contains("not a plain"));
        assert!(with(&|v| v["fetch"][0]["dir"] = json!("-rf")).contains("not a plain"));
        assert!(with(&|v| v["fetch"][0]["dir"] = json!("a//b")).contains("not a plain"));
        assert!(with(&|v| v["fetch"][0]["dir"] = json!("a b")).contains("not a plain"));
        assert!(with(&|v| v["fetch"][0]["dir"] = json!("x".repeat(257))).contains("not a plain"));
        assert!(with(&|v| v["fetch"][0]["with"] = json!("cargo")).contains("not a land profile"));
        assert!(with(&|v| v["pins"][0]["file"] = json!("backend/Gemfile")).contains("not a file"));
        assert!(with(&|v| v["kind"] = json!("rails")).contains("not a land profile"));
        // The command is the stored gate's, never copied into the profile.
        assert!(with(&|v| v["command"] = json!("bin/check")).contains("unknown field"));
        let many: Vec<Value> = (0..9)
            .map(|i| json!({ "with": "pnpm", "dir": format!("d{i}") }))
            .collect();
        assert!(with(&|v| v["fetch"] = json!(many)).contains("at most 8"));
        assert!(
            with(&|v| v["fetch"][1] = json!({ "with": "bundler", "dir": "backend" }))
                .contains("twice")
        );
        let no_ruby = json!({ "kind": "command", "fetch": [{ "with": "bundler", "dir": "b" }] });
        assert!(LandProfile::parse(&no_ruby)
            .unwrap_err()
            .contains("pinned ruby"));
        let jkb_with = json!({ "kind": "jkb", "needs": ["postgres"] });
        assert!(LandProfile::parse(&jkb_with)
            .unwrap_err()
            .contains("only a `command`"));
        assert!(Fetch::parse_flag("cargo:.")
            .unwrap_err()
            .contains("cargo is not offered"));
        assert!(Pin::parse_flag("python=.python-version").is_err());
    }

    #[test]
    fn the_root_is_a_fetch_directory_spelled_dot() {
        let pnpm = Fetch::parse_flag("pnpm:.").unwrap();
        assert_eq!(pnpm.dir, ".");
        assert!(pnpm.is_root());
        assert_eq!(pnpm.lockfile(), "pnpm-lock.yaml");
        let bundler = Fetch::parse_flag("bundler:.").unwrap();
        assert_eq!(bundler.dir, ".");
        assert_eq!(bundler.lockfile(), "Gemfile.lock");
        assert_eq!(
            Fetch::parse_flag("pnpm:frontend").unwrap().lockfile(),
            "frontend/pnpm-lock.yaml"
        );
        assert!(!Fetch::parse_flag("pnpm:frontend").unwrap().is_root());

        // One spelling: a bare `pnpm:` is refused, naming the one that is meant.
        let empty = Fetch::parse_flag("pnpm:").unwrap_err();
        assert!(empty.contains("`pnpm:.`"), "{empty}");
        assert!(Fetch::parse_flag("bundler:")
            .unwrap_err()
            .contains("`bundler:.`"));
        for flag in ["pnpm:./", "pnpm:./x", "pnpm:x/.", "pnpm:..", "pnpm:x/./y"] {
            assert!(
                Fetch::parse_flag(flag).unwrap_err().contains("not a plain"),
                "{flag}"
            );
        }

        // The one parser every side applies reads the root back.
        let root = json!({
            "kind": "command",
            "fetch": [{ "with": "pnpm", "dir": "." }],
            "pins": [{ "tool": "node", "file": ".nvmrc" }, { "tool": "pnpm", "file": "package.json" }],
        });
        let p = LandProfile::parse(&root).unwrap();
        assert_eq!(p.fetch[0].dir, ".");
        assert_eq!(p.as_json(), root);
        assert_eq!(LandProfile::parse(&p.as_json()).unwrap(), p);
        let mut empty_dir = root.clone();
        empty_dir["fetch"][0]["dir"] = json!("");
        assert!(LandProfile::parse(&empty_dir)
            .unwrap_err()
            .contains("write `.` for the repository root"));

        // Duplicates: the root twice is refused; the root with a subdirectory is not.
        let mut twice = root.clone();
        twice["fetch"] = json!([{ "with": "pnpm", "dir": "." }, { "with": "pnpm", "dir": "." }]);
        assert!(LandProfile::parse(&twice)
            .unwrap_err()
            .contains("`pnpm:.` is declared twice"));
        let mut both = root;
        both["fetch"] =
            json!([{ "with": "pnpm", "dir": "." }, { "with": "pnpm", "dir": "frontend" }]);
        assert!(LandProfile::parse(&both).is_ok());

        // Only a fetch directory may be the root: pins and `path_problem` still refuse `.`.
        assert!(Pin::parse_flag("node=.").is_err());
        assert!(path_problem("fetch directory", ".").is_some());
    }

    #[test]
    fn a_stored_gate_is_one_bounded_line() {
        assert_eq!(command_problem("bin/check"), None);
        assert!(command_problem("a\nb").is_some());
        assert!(command_problem("a\0b").is_some());
        assert!(command_problem("").is_some());
        assert!(command_problem(&"x".repeat(1025)).is_some());
        assert_eq!(command_problem(&"x".repeat(1024)), None);
    }

    fn arb_dir() -> impl Strategy<Value = String> {
        prop_oneof![
            1 => Just(Fetch::ROOT.to_owned()),
            4 => proptest::collection::vec("[a-z0-9_][a-z0-9._-]{0,8}", 1..4)
                .prop_map(|c| c.join("/")),
        ]
    }

    fn arb_profile() -> impl Strategy<Value = LandProfile> {
        let pins = proptest::sample::subsequence(
            vec![
                Pin {
                    tool: Tool::Ruby,
                    file: "backend/.ruby-version".into(),
                },
                Pin {
                    tool: Tool::Node,
                    file: "mise.toml".into(),
                },
                Pin {
                    tool: Tool::Pnpm,
                    file: "frontend/package.json".into(),
                },
            ],
            0..=3,
        );
        (
            pins,
            proptest::collection::vec((any::<bool>(), arb_dir()), 0..=MAX_FETCHERS),
            any::<bool>(),
        )
            .prop_map(|(pins, fetch, pg)| {
                let has = |t| pins.iter().any(|p: &Pin| p.tool == t);
                let mut out: Vec<Fetch> = Vec::new();
                for (bundler, dir) in fetch {
                    let with = if bundler {
                        Fetcher::Bundler
                    } else {
                        Fetcher::Pnpm
                    };
                    let f = Fetch { with, dir };
                    if with.needs().iter().all(|t| has(*t)) && !out.contains(&f) {
                        out.push(f);
                    }
                }
                LandProfile {
                    kind: ProfileKind::Command,
                    fetch: out,
                    pins,
                    needs: if pg { vec![Need::Postgres] } else { Vec::new() },
                }
            })
    }

    proptest! {
        #[test]
        fn parse_reads_back_what_as_json_writes(p in arb_profile()) {
            prop_assert_eq!(LandProfile::parse(&p.as_json()), Ok(p));
        }
    }
}
