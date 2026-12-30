//! The host's CI poller: a coordinator in the container learns the CI result of a commit it pushed
//! (the "coordinator reads forge CI results" design, revision 6).
//!
//! `jkb serve` runs one [`Poller`] beside the daemon and installs it on every backend it builds
//! ([`jkb_api::ci_poll::CiPoll`]). **There is no standing poller**: it polls only open *watches*, each
//! one `(repo, commit)`, opened by `ci.watch` (`jkb ci wait`) or `staging.ci.poll` (`jkb staging ci
//! fetch`, on the newest unverified landing post only). With no watch open, its thread waits on its
//! condition variable with no timeout, and it makes no GitHub call.
//!
//! **A watch's poll** ([`Poller::poll_watch`]), every [`AUTH_EVERY`] with a token for the pinned
//! owner, or round-robin across the anonymous watches at one runs query per [`ANON_EVERY`]:
//!
//! 1. `GET repos/{o}/{n}/actions/runs?head_sha=<sha>&per_page=100&page=<k>`, paged to a short page or
//!    `total_count`, at most [`RUNS_PAGES`] pages (past the cap the poll reads as unknown). A run whose
//!    `head_sha` is not the commit, or whose `repository.id` is not the pin's, is recorded
//!    **unaccountable** ([`jkb_core::ci_ledger::UNACCOUNTABLE`]), which no verdict reads green;
//! 2. for each run not yet recorded complete, its jobs (`filter=latest`, at most [`JOBS_PAGES`]
//!    pages), recorded as `ci` check-run rows carrying the run's id and attempt. **A pending run
//!    records only its failures**; its job set is *complete* only when every page was fetched;
//! 3. the ledger ([`jkb_core::ci_ledger`]) under actor `ci-poll`; and, once every run is completed with
//!    its job set complete and the set unchanged for [`SETTLE`] across two consecutive polls, the
//!    commit's settle, which closes the watch. A watch with no run after [`NO_RUN`] closes as "no CI
//!    ran"; one past its episode's absolute expiry ([`EPISODE`]) closes as expired;
//! 4. at most once per [`RULES_TTL`] per repository, the trunk's rulesets ([`trunk_rules`]).
//!
//! **Watches** ([`Poller::open`]): every open, reopen and join first clears the commit's settle in its
//! own write (refused if that write fails), and resets the watch's in-memory settle window, so no
//! green from before the open is trusted after it. Caps, refused and never by evicting: [`PER_PRINCIPAL`],
//! [`PER_REPO`], [`TOTAL`], [`ANONYMOUS`]. An episode lasts [`EPISODE`] from its first open and nothing
//! extends it; a closed watch reopens inside it; only `ci.watch` opens a new one after it, at most
//! [`EPISODES_PER_DAY`] a day. Closed watches are kept [`CLOSED_KEPT`], at most [`CLOSED_MAX`].
//!
//! **Budgets.** Every unauthenticated call is charged to one hourly bucket ([`Bucket`]): polls 24,
//! finishing 12, housekeeping 4, so 40 an hour. A call that cannot be afforded waits (the watch says
//! so) and is never skipped silently. A rate limit (a 403 or 429 with no requests left or a
//! `retry-after`) marks the anonymous budget, or the owner's, limited until its reset, and reads as
//! unknown.
//!
//! **The token** for owner `o` is `~/.jkb/github-tokens/<o>` ([`owner_token`]); with no file for
//! `o`, the shared `~/.jkb/github-token`; with neither, the host's `gh` login (`gh auth token`,
//! [`gh_login`]), the operator's own, which lives on the host only and is never handed to the
//! container. Each is read at each use, sent as `Authorization: Bearer` to
//! `api.github.com/repos/<o>/…` only ([`auth_for`]), never on a redirect, and never in a log line, an
//! answer or an error. A token file that is present always wins: an empty one keeps the owner
//! anonymous, a refused one means no token, and neither falls through to `gh`. API redirects are never followed: a 301 closes the
//! watch as moved. A job log's 302 is followed by hand, once, without `Authorization`, only to an
//! `https` host in [`LOG_HOSTS`]. Every URL is built from the pin and numeric ids; a response's
//! `jobs_url`, `html_url` and `url` are not read.
//!
//! Measured 2026-12-21 against a public repository, unauthenticated: the annotations endpoint answers
//! (200), the job-log endpoint does not (403), so without a token a failing job's excerpt is its
//! annotations only.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use anyhow::Result;
use jkb_api::ci_poll::{CiPoll, Opener, PollStatus, WatchAsk, WatchOpened, WatchView};
use jkb_core::staging;
use jkb_core::Db;
use jkb_types::check::{
    CheckOutcome, CheckRunReport, CheckSource, CheckStep, RecorderRole, StepStatus, MAX_EXCERPT,
};
use jkb_types::forge::PinnedForge;
use serde::Deserialize;

/// How often a watch is polled with a token for its owner.
pub(crate) const AUTH_EVERY: Duration = Duration::from_mins(1);
/// How often an anonymous runs query is made, round-robin across the anonymous watches: 24 an hour.
pub(crate) const ANON_EVERY: Duration = Duration::from_secs(150);
/// How long a run set must stay unchanged, across at least two consecutive polls, to settle.
pub(crate) const SETTLE: Duration = Duration::from_mins(2);
/// How long a watch with no run waits before it closes as "no CI ran".
pub(crate) const NO_RUN: Duration = Duration::from_mins(10);
/// An episode's absolute length, from its first open.
pub(crate) const EPISODE: Duration = Duration::from_hours(2);
/// At most this many episodes per commit in a day.
pub(crate) const EPISODES_PER_DAY: usize = 3;
/// How long a closed watch is kept.
pub(crate) const CLOSED_KEPT: Duration = Duration::from_mins(30);
/// At most this many closed watches are kept.
pub(crate) const CLOSED_MAX: usize = 256;
/// Open watches per principal.
pub(crate) const PER_PRINCIPAL: usize = 4;
/// Open watches per repository.
pub(crate) const PER_REPO: usize = 16;
/// Open watches in total.
pub(crate) const TOTAL: usize = 32;
/// Open watches whose owner has no token.
pub(crate) const ANONYMOUS: usize = 4;
/// Pages of a runs query, at most.
pub(crate) const RUNS_PAGES: u32 = 5;
/// Pages of a run's jobs, at most.
pub(crate) const JOBS_PAGES: u32 = 10;
/// How long a repository's trunk rules are trusted before they are asked again.
const RULES_TTL: Duration = Duration::from_mins(30);
/// The hosts a job log's 302 may be followed to: `(prefix, suffix)` of an `https` host name. GitHub's
/// Actions log host, and its results storage. Checked against a real 302 by
/// `live_a_real_run_is_read`.
pub(crate) const LOG_HOSTS: &[(&str, &str)] = &[
    ("", ".actions.githubusercontent.com"),
    ("productionresults", ".blob.core.windows.net"),
];
/// Where the host keeps the fallback read-only token, under the jkb home.
pub(crate) const TOKEN_FILE: &str = "github-token";
/// The one host the token is ever sent to.
const API: &str = "https://api.github.com/";
/// One hour, in ms.
const HOUR_MS: u64 = 3_600_000;
/// One day, in ms.
const DAY_MS: u64 = 86_400_000;

/// A duration in ms.
fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// The unauthenticated budget's buckets, and what each pays for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Bucket {
    /// The runs query: 24 an hour.
    Polls,
    /// Jobs pages, annotations, the fallback's retry: 12 an hour.
    Finishing,
    /// Rulesets: 4 an hour.
    Housekeeping,
}

impl Bucket {
    /// Its calls an hour.
    pub(crate) const fn per_hour(self) -> usize {
        match self {
            Self::Polls => 24,
            Self::Finishing => 12,
            Self::Housekeeping => 4,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Polls => "polls",
            Self::Finishing => "finishing",
            Self::Housekeeping => "housekeeping",
        }
    }

    const fn index(self) -> usize {
        match self {
            Self::Polls => 0,
            Self::Finishing => 1,
            Self::Housekeeping => 2,
        }
    }
}

/// Whether `location` (a job log's 302) may be followed: `https`, no user info or port, and a host
/// in [`LOG_HOSTS`].
pub(crate) fn log_host_allowed(location: &str) -> bool {
    let Some(rest) = location.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || host.contains(['@', ':', '\\']) {
        return false;
    }
    let host = host.to_ascii_lowercase();
    LOG_HOSTS.iter().any(|(pre, suf)| {
        host.len() > pre.len() + suf.len() && host.starts_with(pre) && host.ends_with(suf)
    })
}

/// A forge's answer to one `GET`: its status and body, the `Location` of a redirect (which is never
/// followed for it), and the rate-limit facts its headers carried.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Answer {
    pub(crate) status: u16,
    pub(crate) body: String,
    /// A redirect's `Location`.
    pub(crate) location: Option<String>,
    /// `x-ratelimit-remaining`.
    pub(crate) remaining: Option<u64>,
    /// `x-ratelimit-reset`, in ms since the epoch.
    pub(crate) reset_at: Option<u64>,
    /// `retry-after`, in ms.
    pub(crate) retry_after: Option<u64>,
}

impl Answer {
    /// A plain answer with no headers.
    #[cfg(test)]
    pub(crate) fn of(status: u16, body: &str) -> Self {
        Self {
            status,
            body: body.to_owned(),
            ..Self::default()
        }
    }
}

/// A forge's HTTP: `GET url`, with the bearer `token` when given ([`auth_for`] decides whether it is
/// attached), never following a redirect.
pub(crate) trait Forge: Send + Sync {
    /// `GET url`.
    ///
    /// # Errors
    /// The request could not be made.
    fn get(&self, url: &str, owner: &str, token: Option<&str>) -> Result<Answer>;
}

/// The `Authorization` value for `url`: the bearer token, and only for an API path under
/// `repos/<owner>/` — never for another owner's repository, another host, or a redirect's target.
#[must_use]
pub(crate) fn auth_for(url: &str, owner: &str, token: Option<&str>) -> Option<String> {
    let prefix = format!("{API}repos/");
    let under_owner = url
        .strip_prefix(&prefix)
        .and_then(|rest| rest.split_once('/'))
        .is_some_and(|(o, _)| o.eq_ignore_ascii_case(owner) && !owner.is_empty());
    token.filter(|_| under_owner).map(|t| format!("Bearer {t}"))
}

/// GitHub's REST API through the environment's proxy. No redirect is followed: an API 301 is how a
/// renamed repository answers (the watch closes as moved), and a job log's 302 is followed by hand,
/// without `Authorization`, only to an allowlisted host.
pub(crate) struct Http(ureq::Agent);

impl Http {
    pub(crate) fn new() -> Self {
        Self(
            ureq::Agent::config_builder()
                .http_status_as_error(false)
                .user_agent("jkb")
                .max_redirects(0)
                .redirect_auth_headers(ureq::config::RedirectAuthHeaders::Never)
                .timeout_global(Some(Duration::from_secs(30)))
                .build()
                .new_agent(),
        )
    }
}

impl Forge for Http {
    fn get(&self, url: &str, owner: &str, token: Option<&str>) -> Result<Answer> {
        let mut req = self
            .0
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28");
        if let Some(auth) = auth_for(url, owner, token) {
            req = req.header("Authorization", &auth);
        }
        // The transport's own error is not carried: it is rendered by the caller from the path.
        let mut resp = req.call().map_err(|_| anyhow::anyhow!("unreachable"))?;
        let status = resp.status().as_u16();
        let header = |name: &str| {
            resp.headers()
                .get(name)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned)
        };
        let number = |name: &str| header(name).and_then(|v| v.trim().parse::<u64>().ok());
        let location = header("location");
        let remaining = number("x-ratelimit-remaining");
        let reset_at = number("x-ratelimit-reset").map(|s| s.saturating_mul(1000));
        let retry_after = number("retry-after").map(|s| s.saturating_mul(1000));
        let body = resp
            .body_mut()
            .read_to_string()
            .map_err(|_| anyhow::anyhow!("unreadable"))?;
        Ok(Answer {
            status,
            body,
            location,
            remaining,
            reset_at,
            retry_after,
        })
    }
}

/// Why a poll could not read CI, rendered from the status and the path only: never from the request,
/// so the token cannot reach it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Failure {
    /// Why, from the status and the path: the forge answered, and the answer is final (a 4xx, or a
    /// 200 whose body does not parse).
    Said(String),
    /// The forge did not answer: a transport error or a timeout, or a 5xx. Worth asking again.
    Unanswered(String),
    /// A 301 from a `repos/<o>/<n>/…` call: the repository moved. Never followed.
    Moved,
    /// A call that cannot be afforded yet, or waits for a rate limit's reset (ms, when known).
    Waiting(String, Option<u64>),
}

impl Failure {
    fn status(status: u16, path: &str, owner: &str, token: &OwnerToken) -> Self {
        let hint = match (status, &token.token) {
            (404, _) => format!("; {}", not_found_hint(owner, token)),
            (401 | 403, Token::Refused) => format!("; {}", refused_hint()),
            (401 | 403, Token::Read(_)) if token.source == TokenSource::GhLogin => {
                "; gh's login was refused".to_owned()
            }
            (401 | 403, Token::Read(_)) => format!("; {owner}'s token was refused"),
            _ => String::new(),
        };
        let why = format!("{status} from the forge for GET {path}{hint}");
        if (500..=599).contains(&status) {
            Self::Unanswered(why)
        } else {
            Self::Said(why)
        }
    }

    fn unreachable(path: &str) -> Self {
        Self::Unanswered(format!("could not reach api.github.com for GET {path}"))
    }

    fn unreadable(path: &str) -> Self {
        Self::Said(format!("the forge's answer to GET {path} did not parse"))
    }
}

/// Why a refused token file ([`Token::Refused`]) was not used. Names the file only as
/// `~/.jkb/github-token`, never by its host path, and says nothing of what it holds.
fn refused_hint() -> String {
    format!(
        "the token at ~/.jkb/{TOKEN_FILE} was not used: it must be a regular file this user owns, \
         mode 600 or stricter, with no symbolic link on its path"
    )
}

/// [`PollStatus::token_warning`]: said whether or not a request fails, since a public repository
/// answers an unauthenticated poll and nothing else would show that the file was ignored.
fn token_warning() -> String {
    format!("{}; CI is read unauthenticated", refused_hint())
}

/// The path of an API url, for a [`Failure`].
fn path_of(url: &str) -> &str {
    let rest = url.strip_prefix(API.trim_end_matches('/')).unwrap_or(url);
    rest.split('?').next().unwrap_or(rest)
}

/// What the token file gave this cycle. Its `Debug` never shows the token.
pub(crate) enum Token {
    /// No file, or an empty one.
    Absent,
    /// A file that is not used: a link on its path, not a regular file, another user's, a mode
    /// looser than 600, too large, or not text.
    Refused,
    /// The token.
    Read(String),
}

impl Token {
    /// The token to send, when there is one.
    fn bearer(&self) -> Option<&str> {
        match self {
            Self::Read(t) => Some(t),
            Self::Absent | Self::Refused => None,
        }
    }
}

/// Under the jkb home: one token file per forge owner, named for the owner in lower case.
pub(crate) const OWNER_TOKENS_DIR: &str = "github-tokens";

/// Where an [`OwnerToken`] came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TokenSource {
    /// `~/.jkb/github-tokens/<owner>`: chosen for this owner.
    OwnerFile,
    /// The shared `~/.jkb/github-token`, used because the owner has no file at all.
    SharedFile,
    /// The host's `gh` login, used because neither file exists.
    GhLogin,
    /// No token.
    None,
}

/// The token for one owner's repositories, as [`owner_token`] chose it.
#[derive(Debug)]
pub(crate) struct OwnerToken {
    /// What was read.
    pub(crate) token: Token,
    /// Where it came from. Anything but [`TokenSource::OwnerFile`] was not chosen for this owner, so
    /// a 401 or 404 with it is retried once without it ([`Ask::answer`]).
    pub(crate) source: TokenSource,
    /// That a token was not used, said even when a request succeeds unauthenticated.
    pub(crate) warning: Option<String>,
}

/// A token file read under [`jkb_core::nofollow::read_private`]'s rule: `None` when there is no
/// file at all, [`Token::Absent`] for an empty one.
fn token_file(path: &std::path::Path) -> Option<Token> {
    match jkb_core::nofollow::read_private(path) {
        Ok(None) => None,
        Err(_) => Some(Token::Refused),
        Ok(Some(bytes)) => Some(match String::from_utf8(bytes) {
            Err(_) => Token::Refused,
            Ok(t) if t.trim().is_empty() => Token::Absent,
            Ok(t) => Token::Read(t.trim().to_owned()),
        }),
    }
}

/// What reads the host's `gh` login for [`owner_token`]: [`gh_login`] on the host, a canned answer in
/// tests.
pub(crate) type LoginReader<'a> = dyn Fn() -> GhLogin + Send + Sync + 'a;

/// The token for `owner`'s repositories, read now: `<home>/github-tokens/<owner lowercased>` under
/// [`jkb_core::nofollow::read_private`]'s rule; **only when the owner has no file at all**, the
/// shared `<home>/github-token`; and only when neither file exists, `login` (the host's `gh`
/// login). A file that is present decides: an empty one means no token (the way to keep an owner
/// anonymous), a refused one no token and a warning, and neither falls through. `gh` is never asked
/// when a file applies.
pub(crate) fn owner_token(
    home: &std::path::Path,
    owner: &str,
    login: &LoginReader<'_>,
) -> OwnerToken {
    let lower = owner.to_ascii_lowercase();
    let named = format!("~/.jkb/{OWNER_TOKENS_DIR}/{lower}");
    let (token, source, warning) = match token_file(&home.join(OWNER_TOKENS_DIR).join(&lower)) {
        Some(Token::Read(t)) => (Token::Read(t), TokenSource::OwnerFile, None),
        Some(Token::Absent) => (Token::Absent, TokenSource::None, None),
        Some(Token::Refused) => (
            Token::Refused,
            TokenSource::None,
            Some(format!(
                "the token at {named} was not used: it must be a regular file this user owns, \
                 mode 600 or stricter, with no symbolic link on its path; {owner}'s CI is read \
                 unauthenticated"
            )),
        ),
        None => match token_file(&home.join(TOKEN_FILE)) {
            Some(Token::Read(t)) => (Token::Read(t), TokenSource::SharedFile, None),
            Some(Token::Absent) => (Token::Absent, TokenSource::None, None),
            Some(Token::Refused) => (Token::Refused, TokenSource::None, Some(token_warning())),
            None => match login() {
                GhLogin::Token(t) => (Token::Read(t), TokenSource::GhLogin, None),
                unused => (
                    Token::Absent,
                    TokenSource::None,
                    Some(format!(
                        "no token for {owner}: {}, and there is no ~/.jkb/{OWNER_TOKENS_DIR}/{lower} \
                         or ~/.jkb/{TOKEN_FILE}; check `gh auth status` on the host; CI is read \
                         unauthenticated",
                        unused.why()
                    )),
                ),
            },
        },
    };
    OwnerToken {
        token,
        source,
        warning,
    }
}

/// Where `gh` may be on the host, in the order looked: Homebrew's on Apple silicon, then on Intel
/// and `/usr/local` installs, then a distribution's. `PATH` is never searched: the `jkb serve`
/// launchd agent has none worth the name, and a fixed list means no directory on a `PATH` can plant
/// a `gh`.
pub(crate) const GH_PROGRAMS: &[&str] =
    &["/opt/homebrew/bin/gh", "/usr/local/bin/gh", "/usr/bin/gh"];

/// What `gh auth token` is run with and without: `gh`'s own host and repository selection, the
/// enterprise tokens (which would point it at another host), and `GH_DEBUG`, which would have it
/// print request detail. `GH_TOKEN`/`GITHUB_TOKEN` stay: they are the operator's own way to choose
/// `gh`'s login.
pub(crate) const GH_REMOVED_ENV: &[&str] = &[
    "GH_HOST",
    "GH_REPO",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
    "GH_DEBUG",
];

/// How long `gh auth token` may take before it is stopped: a keychain prompt nobody answers must
/// not stall a poll cycle.
const GH_DEADLINE: Duration = Duration::from_secs(10);

/// The longest token taken from `gh`.
const MAX_GH_TOKEN_BYTES: usize = 255;

/// What asking the host's `gh` for its login gave. Its `Debug` never shows the token, and nothing
/// `gh` printed is kept in any other variant.
pub(crate) enum GhLogin {
    /// No `gh` at any of [`GH_PROGRAMS`].
    NotInstalled,
    /// `gh` would not run, exited non-zero (not logged in), or ran past its deadline.
    Failed,
    /// `gh` printed something that is not a token.
    Unusable,
    /// The token.
    Token(String),
}

impl GhLogin {
    /// Why this is no token, for a warning: names no byte `gh` printed.
    const fn why(&self) -> &'static str {
        match self {
            Self::NotInstalled => "gh is not installed on the host",
            Self::Failed => "gh's login could not be read (not logged in, or it did not answer)",
            Self::Unusable => "gh printed something that is not a token",
            Self::Token(_) => "gh's login was read",
        }
    }
}

impl std::fmt::Debug for GhLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotInstalled => "NotInstalled",
            Self::Failed => "Failed",
            Self::Unusable => "Unusable",
            Self::Token(_) => "Token(..)",
        })
    }
}

/// `gh auth token`'s output as a token: one trimmed line of at most [`MAX_GH_TOKEN_BYTES`] bytes
/// of `[A-Za-z0-9_]`, else [`GhLogin::Unusable`].
pub(crate) fn parse_login(bytes: &[u8]) -> GhLogin {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return GhLogin::Unusable;
    };
    let t = text.trim();
    if t.is_empty()
        || t.len() > MAX_GH_TOKEN_BYTES
        || !t.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
    {
        return GhLogin::Unusable;
    }
    GhLogin::Token(t.to_owned())
}

/// The `gh auth token --hostname github.com` invocation, with `program` (an absolute path), run in
/// the jkb home `jkb_home` (never a repository, so no repository config is read), with
/// [`GH_REMOVED_ENV`] and the caller's repository selection
/// ([`crate::gitrepo::scrub_repo_selection`]) removed, stdin null, stdout piped and stderr
/// discarded. `gh` finds a repository through git, so an exported `GIT_DIR` would otherwise
/// outrank the cwd here as it does for git.
pub(crate) fn gh_cmd(program: &str, jkb_home: &std::path::Path) -> std::process::Command {
    use std::process::Stdio;
    let mut cmd = std::process::Command::new(program);
    cmd.args(["auth", "token", "--hostname", "github.com"])
        .current_dir(jkb_home)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    crate::gitrepo::scrub_repo_selection(&mut cmd);
    for var in GH_REMOVED_ENV {
        cmd.env_remove(var);
    }
    cmd
}

/// The host's `gh` login, asked now ([`gh_cmd`]) and given [`GH_DEADLINE`]; the child is killed
/// and reaped past it. Read at each use, like the token files, so a `gh auth logout` takes effect at
/// the next poll.
pub(crate) fn gh_login(jkb_home: &std::path::Path) -> GhLogin {
    let Some(program) = GH_PROGRAMS
        .iter()
        .find(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file()))
    else {
        return GhLogin::NotInstalled;
    };
    let Ok(mut child) = gh_cmd(program, jkb_home).spawn() else {
        return GhLogin::Failed;
    };
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return GhLogin::Failed;
    };
    // Read on a thread of its own, capped, so a full pipe cannot hold the child past the deadline.
    let reader = std::thread::spawn(move || {
        use std::io::Read as _;
        let mut buf = Vec::new();
        let cap = u64::try_from(MAX_GH_TOKEN_BYTES).unwrap_or(u64::MAX) + 2;
        let _ = (&mut stdout).take(cap).read_to_end(&mut buf);
        buf
    });
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = reader.join().unwrap_or_default();
                return if status.success() {
                    parse_login(&out)
                } else {
                    GhLogin::Failed
                };
            }
            Ok(None) if started.elapsed() < GH_DEADLINE => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return GhLogin::Failed;
            }
        }
    }
}

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Absent => "Absent",
            Self::Refused => "Refused",
            Self::Read(_) => "Read(..)",
        })
    }
}

/// One watch's calls: the pin chooses every URL, and the owner's token goes only with them.
struct Ask<'a> {
    poller: &'a Poller,
    pin: &'a PinnedForge,
    token: &'a OwnerToken,
}

impl Ask<'_> {
    fn owner(&self) -> &str {
        self.pin.id().owner()
    }

    /// Whether this owner's calls go without a token, and so are charged to the hourly buckets.
    fn anonymous(&self) -> bool {
        self.token.token.bearer().is_none()
    }

    /// `repos/{o}/{n}/<tail>` under the API root, from the pin alone.
    fn api(&self, tail: &str) -> String {
        format!("{}/{tail}", self.pin.api_repo())
    }

    /// One `GET`, charged to `bucket` when it goes without a token, and checked for a rate limit and
    /// a 301 (never followed). A token not chosen for this owner (the shared file's, or `gh`'s
    /// login) refused with 401 or 404 is retried once without one, charged to the finishing bucket,
    /// and not at all when that bucket is spent.
    fn answer(&self, url: &str, bucket: Bucket) -> std::result::Result<Answer, Failure> {
        let mut answer = self.once(url, bucket, self.token.token.bearer())?;
        if self.token.source != TokenSource::OwnerFile
            && !self.anonymous()
            && matches!(answer.status, 401 | 404)
            && self
                .poller
                .charge(self.owner(), true, Bucket::Finishing)
                .is_ok()
        {
            answer = self.sent(url, None, true)?;
        }
        Ok(answer)
    }

    fn once(
        &self,
        url: &str,
        bucket: Bucket,
        bearer: Option<&str>,
    ) -> std::result::Result<Answer, Failure> {
        self.poller.charge(self.owner(), bearer.is_none(), bucket)?;
        self.sent(url, bearer, bearer.is_none())
    }

    fn sent(
        &self,
        url: &str,
        bearer: Option<&str>,
        anonymous: bool,
    ) -> std::result::Result<Answer, Failure> {
        let answer = self
            .poller
            .forge
            .get(url, self.owner(), bearer)
            .map_err(|_| Failure::unreachable(path_of(url)))?;
        let now = (self.poller.clock)();
        if let Some(reset) = rate_limited(&answer, now) {
            self.poller.limit(self.owner(), anonymous, reset);
            return Err(Failure::Waiting(
                format!(
                    "rate limited by GitHub until {}",
                    jkb_types::check::utc_timestamp(reset)
                ),
                Some(reset),
            ));
        }
        if answer.status == 301 {
            return Err(Failure::Moved);
        }
        Ok(answer)
    }

    fn get(&self, url: &str, bucket: Bucket) -> std::result::Result<String, Failure> {
        let a = self.answer(url, bucket)?;
        if a.status == 200 {
            Ok(a.body)
        } else {
            Err(Failure::status(
                a.status,
                path_of(url),
                self.owner(),
                self.token,
            ))
        }
    }

    fn json<T: serde::de::DeserializeOwned>(
        &self,
        url: &str,
        bucket: Bucket,
    ) -> std::result::Result<T, Failure> {
        let body = self.get(url, bucket)?;
        serde_json::from_str(&body).map_err(|_| Failure::unreadable(path_of(url)))
    }
}

#[derive(Debug, Deserialize)]
struct Runs {
    #[serde(default)]
    total_count: Option<u64>,
    #[serde(default)]
    workflow_runs: Vec<Run>,
}

/// A run as a runs query lists it. Its `url`, `html_url` and `jobs_url` are not read: every URL is
/// built from the pin and the run's id.
#[derive(Debug, Clone, Deserialize)]
struct Run {
    id: u64,
    #[serde(default)]
    name: Option<String>,
    head_sha: String,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    event: Option<String>,
    /// Which attempt the run is on: "Re-run jobs" keeps the run's `id` and bumps this, so a run is
    /// known by both ([`Run::key`]).
    #[serde(default = "first_attempt", rename = "run_attempt")]
    attempt: u64,
    /// The repository it ran in: every accepted run carries the pin's numeric id.
    #[serde(default)]
    repository: Option<RepoRef>,
}

#[derive(Debug, Clone, Deserialize)]
struct RepoRef {
    id: u64,
}

const fn first_attempt() -> u64 {
    1
}

impl Run {
    /// The run's identity in [`Watch::done_runs`]: its id and attempt, since a re-run is the same
    /// run id on a later attempt.
    fn key(&self) -> (u64, u32) {
        (self.id, self.attempt_u32())
    }

    /// The attempt as the ledger stores it (from 1).
    fn attempt_u32(&self) -> u32 {
        u32::try_from(self.attempt).unwrap_or(u32::MAX).max(1)
    }
}

#[derive(Debug, Deserialize)]
struct Jobs {
    #[serde(default)]
    total_count: Option<u64>,
    #[serde(default)]
    jobs: Vec<Job>,
}

/// A job as a jobs page lists it; its `url` and `html_url` are not read.
#[derive(Debug, Clone, Deserialize)]
struct Job {
    id: u64,
    name: String,
    status: String,
    #[serde(default)]
    conclusion: Option<String>,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    completed_at: Option<String>,
    #[serde(default)]
    steps: Vec<JobStep>,
}

#[derive(Debug, Clone, Deserialize)]
struct JobStep {
    name: String,
    #[serde(default)]
    conclusion: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Annotation {
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    message: String,
    #[serde(default, rename = "annotation_level")]
    level: Option<String>,
}

fn outcome_of(conclusion: Option<&str>) -> CheckOutcome {
    match conclusion {
        Some("success") => CheckOutcome::Pass,
        Some("skipped" | "neutral") => CheckOutcome::Skip,
        Some("cancelled" | "stale") => CheckOutcome::Cancelled,
        _ => CheckOutcome::Fail,
    }
}

fn step_status(conclusion: Option<&str>) -> StepStatus {
    match outcome_of(conclusion) {
        CheckOutcome::Pass => StepStatus::Pass,
        CheckOutcome::Fail => StepStatus::Fail,
        CheckOutcome::Skip | CheckOutcome::Cancelled => StepStatus::Skip,
    }
}

/// GitHub's `2026-12-20T09:33:29Z` as the record's `…29.000Z`.
fn millis(ts: &str) -> Option<String> {
    let base = ts.strip_suffix('Z')?;
    let base = base.split('.').next()?;
    let out = format!("{base}.000Z");
    jkb_types::check::is_utc_timestamp(&out).then_some(out)
}

fn secs_between(a: Option<&str>, b: Option<&str>) -> Option<u64> {
    let parse = |s: &str| -> Option<i64> {
        // `YYYY-MM-DDTHH:MM:SS`: seconds within one day is enough for a job's duration; across
        // midnight the day difference is added.
        let (date, time) = s.trim_end_matches('Z').split_once('T')?;
        let day: i64 = date.rsplit('-').next()?.parse().ok()?;
        let mut hms = time.split('.').next()?.split(':');
        let (h, m, sec): (i64, i64, i64) = (
            hms.next()?.parse().ok()?,
            hms.next()?.parse().ok()?,
            hms.next()?.parse().ok()?,
        );
        Some(day * 86_400 + h * 3600 + m * 60 + sec)
    };
    let d = parse(b?)? - parse(a?)?;
    u64::try_from(d).ok()
}

/// Whether `f` means the call was **not made** — a budget spent, a rate limit, or a 301 that
/// closes the watch — so what it would have fetched must be fetched again, never recorded without.
const fn not_made(f: &Failure) -> bool {
    matches!(f, Failure::Waiting(..) | Failure::Moved)
}

/// Whether what `f` would have fetched is to be fetched again at the next poll, never recorded
/// without: a call [`not_made`], or one the forge did not answer ([`Failure::Unanswered`]). The one
/// rule both excerpt calls ([`excerpt`], [`log_of`]) follow.
const fn retry_later(f: &Failure) -> bool {
    not_made(f) || matches!(f, Failure::Unanswered(_))
}

/// How many polls in a row a failing job's excerpt may go unanswered ([`Failure::Unanswered`])
/// before the job is recorded without one: a 502 blip is retried, a job whose annotations always
/// answer 500 does not hold `jkb ci wait` for its whole episode. A call not made never counts.
pub(crate) const EXCERPT_TRIES: u8 = 3;

/// The excerpt of failing job `job`: its annotations (what `scripts/ci-annotate.sh` writes), and
/// failing those, the tail of its log. A call that was made and answered nothing usable leaves no
/// excerpt; **a call that was not made, or not answered** ([`retry_later`]) is the error, so the job
/// is not recorded without its excerpt (and then deduplicated forever) but asked again at the next
/// poll. With `give_up` (the [`EXCERPT_TRIES`]th unanswered poll), an unanswered call leaves no
/// excerpt instead.
fn excerpt(
    ask: &Ask<'_>,
    job: &Job,
    give_up: bool,
) -> std::result::Result<Option<String>, Failure> {
    match excerpt_once(ask, job) {
        Err(Failure::Unanswered(_)) if give_up => Ok(None),
        other => other,
    }
}

fn excerpt_once(ask: &Ask<'_>, job: &Job) -> std::result::Result<Option<String>, Failure> {
    let mut text = String::new();
    match ask.json::<Vec<Annotation>>(
        &ask.api(&format!("check-runs/{}/annotations?per_page=50", job.id)),
        Bucket::Finishing,
    ) {
        Ok(list) => {
            for a in list.iter().filter(|a| a.level.as_deref() != Some("notice")) {
                if let Some(t) = a.title.as_deref().filter(|t| !t.is_empty()) {
                    text.push_str(t);
                    text.push_str(": ");
                }
                text.push_str(&a.message);
                text.push('\n');
            }
        }
        Err(f) if retry_later(&f) => return Err(f),
        Err(_) => {}
    }
    // Without a token the log endpoint refuses (measured), so the annotations stand alone.
    if text.trim().is_empty() && !ask.anonymous() {
        if let Some(body) = log_of(ask, job.id)? {
            text = body;
        }
    }
    let text = text.trim();
    Ok((!text.is_empty()).then(|| jkb_types::check::tail(text, MAX_EXCERPT).to_owned()))
}

/// Job `job`'s log. The API answers a 302, which is followed by hand, once, **without
/// `Authorization`**, and only when its `Location` is `https` on a host in [`LOG_HOSTS`]; any other
/// `Location` means no log. A call not made or not answered ([`retry_later`]) is the error, the
/// hop's included: a transport error or a 5xx from the log host is asked again at the next poll,
/// which asks the API afresh for a newly signed `Location`; a 4xx from it means no log.
fn log_of(ask: &Ask<'_>, job: u64) -> std::result::Result<Option<String>, Failure> {
    let url = ask.api(&format!("actions/jobs/{job}/logs"));
    let a = match ask.answer(&url, Bucket::Finishing) {
        Ok(a) => a,
        Err(f) if retry_later(&f) => return Err(f),
        Err(_) => return Ok(None),
    };
    match a.status {
        200 => Ok(Some(a.body)),
        302 => {
            let Some(to) = a.location.filter(|l| log_host_allowed(l)) else {
                return Ok(None);
            };
            // No owner and no token: `auth_for` attaches nothing, and none is passed. The hop's
            // signed URL is never named in a failure.
            let hop = ask.poller.forge.get(&to, "", None).map_err(|_| {
                Failure::Unanswered(format!("could not reach the log host for job {job}'s log"))
            })?;
            match hop.status {
                200 => Ok(Some(hop.body)),
                s @ 500..=599 => Err(Failure::Unanswered(format!(
                    "{s} from the log host for job {job}'s log"
                ))),
                _ => Ok(None),
            }
        }
        s @ 500..=599 => Err(Failure::status(s, path_of(&url), ask.owner(), ask.token)),
        _ => Ok(None),
    }
}

/// The report of one finished job of `run` on `commit`.
///
/// # Errors
/// A failing job's excerpt call that was not made or not answered ([`excerpt`], `give_up` passed
/// to it): the job is not to be recorded yet.
fn report_of(
    ask: &Ask<'_>,
    repo: &str,
    commit: &str,
    run: &Run,
    job: &Job,
    give_up: bool,
) -> std::result::Result<CheckRunReport, Failure> {
    let workflow = run.name.as_deref().unwrap_or("CI");
    let outcome = outcome_of(job.conclusion.as_deref());
    let steps: Vec<CheckStep> = job
        .steps
        .iter()
        .take(jkb_types::check::MAX_STEPS)
        .map(|s| {
            let mut status = step_status(s.conclusion.as_deref());
            // A passing job has no failing step; a step GitHub reports failed under a passing job
            // (`continue-on-error`) is kept as skipped.
            if outcome == CheckOutcome::Pass && status == StepStatus::Fail {
                status = StepStatus::Skip;
            }
            CheckStep {
                name: s.name.clone(),
                status,
                secs: None,
                detail: None,
                reach: None,
            }
        })
        .collect();
    let excerpt = if outcome == CheckOutcome::Fail {
        excerpt(ask, job, give_up)?
    } else {
        None
    };
    Ok(CheckRunReport {
        repo: repo.to_owned(),
        source: CheckSource::Ci,
        command: format!("{workflow}/{}", job.name),
        cwd: String::new(),
        commit_sha: commit.to_owned(),
        tree: None,
        base: None,
        clean: true,
        outcome,
        exit_code: None,
        duration_ms: secs_between(job.started_at.as_deref(), job.completed_at.as_deref())
            .map(|s| s * 1000),
        steps: (!steps.is_empty()).then_some(steps),
        scope: None,
        excerpt,
        url: Some(ask.pin.run_link(run.id, Some(job.id))),
        forge: Some("github".to_owned()),
        artifacts: None,
        run_id: Some(run.id),
        run_attempt: Some(run.attempt_u32()),
        task: None,
        started_at: job
            .started_at
            .as_deref()
            .and_then(millis)
            .unwrap_or_else(|| jkb_types::check::utc_timestamp(0)),
    })
}

/// `commit`'s runs: the `head_sha` query, paged until a short page or `total_count`, at most
/// [`RUNS_PAGES`] pages. Answers whether the cap cut it short (the poll then reads as unknown).
fn runs_of(ask: &Ask<'_>, commit: &str) -> std::result::Result<(Vec<Run>, bool), Failure> {
    let mut out: Vec<Run> = Vec::new();
    for page in 1..=RUNS_PAGES {
        let url = ask.api(&format!(
            "actions/runs?head_sha={commit}&per_page=100&page={page}"
        ));
        // The first page is the poll itself; the rest finish it.
        let bucket = if page == 1 {
            Bucket::Polls
        } else {
            Bucket::Finishing
        };
        let list: Runs = ask.json(&url, bucket)?;
        let n = list.workflow_runs.len();
        out.extend(list.workflow_runs);
        let reached = list
            .total_count
            .is_some_and(|t| u64::try_from(out.len()).unwrap_or(u64::MAX) >= t);
        if n < 100 || reached {
            return Ok((out, false));
        }
    }
    Ok((out, true))
}

/// Run `run`'s jobs (`filter=latest`, GitHub's default named so it cannot drift: a re-run's attempt
/// replaces the failure it re-ran, and a job it did not re-run keeps its earlier result), paged to
/// `total_count`, at most [`JOBS_PAGES`] pages. Answers whether every page was fetched.
fn jobs_of(ask: &Ask<'_>, run: u64) -> std::result::Result<(Vec<Job>, bool), Failure> {
    let mut out: Vec<Job> = Vec::new();
    for page in 1..=JOBS_PAGES {
        let url = ask.api(&format!(
            "actions/runs/{run}/jobs?filter=latest&per_page=100&page={page}"
        ));
        let list: Jobs = ask.json(&url, Bucket::Finishing)?;
        let n = list.jobs.len();
        out.extend(list.jobs);
        let reached = list
            .total_count
            .is_some_and(|t| u64::try_from(out.len()).unwrap_or(u64::MAX) >= t);
        if n < 100 || reached {
            return Ok((out, true));
        }
    }
    Ok((out, false))
}

/// How the ledger records `run`, judged against the watched `commit` and the pin's repository id:
/// unaccountable when either differs, with the reason.
fn seen_of(run: &Run, commit: &str, repo_id: u64) -> jkb_core::ci_ledger::RunSeen {
    let foreign_sha = !run.head_sha.eq_ignore_ascii_case(commit);
    let foreign_repo = run.repository.as_ref().map(|r| r.id) != Some(repo_id);
    let reason = if foreign_sha {
        Some(format!(
            "the forge answered it for head {}, not the watched commit",
            run.head_sha.get(..12).unwrap_or(&run.head_sha)
        ))
    } else if foreign_repo {
        Some(match &run.repository {
            Some(r) => format!("it ran in repository id {}, not the pinned {repo_id}", r.id),
            None => "it names no repository id".to_owned(),
        })
    } else {
        None
    };
    let status = match &reason {
        Some(_) => jkb_core::ci_ledger::UNACCOUNTABLE.to_owned(),
        None => run
            .status
            .clone()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "queued".to_owned()),
    };
    let completed = status == "completed";
    jkb_core::ci_ledger::RunSeen {
        run_id: run.id,
        attempt: run.attempt_u32(),
        workflow: run.name.clone(),
        event: run.event.clone(),
        conclusion: completed.then(|| run.conclusion.clone()).flatten(),
        status,
        reason,
    }
}

/// Whether the forge requires CI checks on `trunk`, from its rulesets alone: `Some(true)` when a
/// `required_status_checks` rule applies, `Some(false)` when none does, `None` when the answer was
/// refused. It never changes a cadence or a verdict.
///
/// # Errors
/// A 301 ([`Failure::Moved`]), or a call that waits ([`Failure::Waiting`]); any other refusal is
/// `Ok(None)`.
fn trunk_rules(ask: &Ask<'_>, trunk: &str) -> std::result::Result<Option<bool>, Failure> {
    match ask.json::<Vec<serde_json::Value>>(
        &ask.api(&format!("rules/branches/{}", encode(trunk))),
        Bucket::Housekeeping,
    ) {
        Ok(rules) => Ok(Some(rules.iter().any(|r| {
            r.get("type").and_then(serde_json::Value::as_str) == Some("required_status_checks")
        }))),
        Err(Failure::Said(_) | Failure::Unanswered(_)) => Ok(None),
        Err(f) => Err(f),
    }
}

/// A branch name as a query value or path segment: every byte outside `A-Z a-z 0-9 - . _ ~`
/// percent-encoded (a staging branch's `/` included).
fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

/// A watch's key: the repo key and the commit, lower case.
type Key = (String, String);

/// Why a watch closed once its run set settled (`jkb ci wait` tells it from the other reasons).
pub(crate) const CLOSED_SETTLED: &str = "settled";

/// What one run looked like at a poll, for the settle window: id, attempt, status, conclusion, and
/// whether its job set is complete.
type Print = (u64, u32, String, Option<String>, bool);

/// One `(repo, commit)` the poller watches, or watched recently.
#[derive(Debug, Clone)]
struct Watch {
    /// The branch its opener named.
    branch: Option<String>,
    /// Whether its owner had no token when it was last opened: the anonymous cap counts it.
    anonymous: bool,
    /// The principals that opened or joined it in this opening.
    principals: BTreeSet<String>,
    /// Its latest open or join (ms).
    opened_at: u64,
    /// Its episode's end (ms): fixed at the episode's first open.
    expires_at: u64,
    /// When it closed, and why; `None` while open.
    closed: Option<(u64, String)>,
    /// Bumped by every open and join: a poll that began before one never settles or closes it.
    generation: u64,
    /// When it is next due (ms).
    next_at: u64,
    /// The settle window: the run set as last seen, since when (ms), across how many consecutive
    /// polls. Reset by every open and join.
    window: Option<(Vec<Print>, u64, u32)>,
    /// Run attempts whose whole job set is recorded: their jobs are not asked again.
    done_runs: HashSet<(u64, u32)>,
    /// Jobs whose row is recorded: their excerpt is not asked again.
    recorded: HashSet<u64>,
    /// Completed run attempts whose jobs hit [`JOBS_PAGES`] with every fetched failing job
    /// recorded: their job set is final though not complete, and their jobs are not asked again.
    capped_runs: HashSet<(u64, u32)>,
    /// Per failing job: how many polls in a row its excerpt went unanswered ([`EXCERPT_TRIES`]).
    unanswered: HashMap<u64, u8>,
    /// When the round robin last picked it (ms).
    last_try: u64,
    /// The last successful runs query (ms).
    polled_at: Option<u64>,
    /// Why the last poll could not read CI.
    poll_error: Option<String>,
    /// What the watch waits for, and the rate limit's reset when that is it.
    waiting: Option<(String, Option<u64>)>,
    /// That a token file was not used.
    token_warning: Option<String>,
}

impl Watch {
    const fn is_open(&self) -> bool {
        self.closed.is_none()
    }

    fn view(&self) -> WatchView {
        WatchView {
            open: self.is_open(),
            opened_at: self.opened_at,
            expires_at: self.expires_at,
            closed: self.closed.as_ref().map(|(_, why)| why.clone()),
            polled_at: self.polled_at,
            poll_error: self.poll_error.clone(),
            waiting: self.waiting.as_ref().map(|(w, _)| w.clone()),
            rate_limited_until: self.waiting.as_ref().and_then(|(_, until)| *until),
            token_warning: self.token_warning.clone(),
            jobs_capped: self
                .capped_runs
                .iter()
                .copied()
                .collect::<BTreeSet<(u64, u32)>>()
                .into_iter()
                .collect(),
        }
    }
}

/// The hourly budgets: the anonymous buckets' recent calls (ms), and the rate limits.
#[derive(Default)]
struct Budget {
    anonymous: [VecDeque<u64>; 3],
    /// GitHub limited unauthenticated calls until then (ms).
    anonymous_limited: Option<u64>,
    /// Per owner (lower case): GitHub limited the owner's token until then (ms).
    owners_limited: HashMap<String, u64>,
}

/// What the poller remembers.
#[derive(Default)]
struct Memory {
    db: Option<Db>,
    woken: bool,
    /// The watches, open and recently closed.
    watches: HashMap<Key, Watch>,
    /// Per commit: its episodes' first opens (ms) in the last day.
    episodes: HashMap<Key, Vec<u64>>,
    /// Per repo (lower case): whether main requires CI, and when that was asked (ms).
    rules: HashMap<String, (Option<bool>, u64)>,
    /// Per repo (lower case): the pin a 301 answered for. `ci.watch` refuses the repo until the pin
    /// is another.
    moved: HashMap<String, PinnedForge>,
    budget: Budget,
    /// When the last anonymous runs query was made (ms).
    last_anonymous: Option<u64>,
}

impl Memory {
    /// Drop closed watches past [`CLOSED_KEPT`], then the oldest closed past [`CLOSED_MAX`], and
    /// episodes older than a day.
    fn prune(&mut self, now: u64) {
        let kept = ms(CLOSED_KEPT);
        self.watches.retain(|_, w| {
            w.closed
                .as_ref()
                .is_none_or(|(at, _)| now.saturating_sub(*at) < kept)
        });
        let mut closed: Vec<(u64, Key)> = self
            .watches
            .iter()
            .filter_map(|(k, w)| w.closed.as_ref().map(|(at, _)| (*at, k.clone())))
            .collect();
        if closed.len() > CLOSED_MAX {
            closed.sort();
            for (_, k) in closed.iter().take(closed.len() - CLOSED_MAX) {
                self.watches.remove(k);
            }
        }
        self.episodes.retain(|_, starts| {
            starts.retain(|s| now.saturating_sub(*s) < DAY_MS);
            !starts.is_empty()
        });
    }

    fn open_watches(&self) -> impl Iterator<Item = (&Key, &Watch)> {
        self.watches.iter().filter(|(_, w)| w.is_open())
    }
}

/// Whether `answer` is GitHub's rate limit: a 403 or 429 with no requests left, or with a
/// `retry-after`. Answers when it resets (ms), `now_ms` plus the retry when no reset was sent.
pub(crate) fn rate_limited(answer: &Answer, now_ms: u64) -> Option<u64> {
    let limited = matches!(answer.status, 403 | 429)
        && (answer.remaining == Some(0) || answer.retry_after.is_some());
    limited.then(|| {
        answer
            .retry_after
            .map(|r| now_ms.saturating_add(r))
            .or(answer.reset_at)
            .unwrap_or_else(|| now_ms.saturating_add(60_000))
    })
}

/// A 404's hint (§2): with a token, it may not cover the repository; without one, a private
/// repository needs `gh` logged in on the host, or a token file.
fn not_found_hint(owner: &str, token: &OwnerToken) -> String {
    match (token.token.bearer(), token.source) {
        (Some(_), TokenSource::GhLogin) => "not found, or not visible to gh's login".to_owned(),
        (Some(_), _) => format!("not found, or not covered by {owner}'s token"),
        (None, _) => format!(
            "private or missing: log gh in on the host (`gh auth login`) or install \
             ~/.jkb/{OWNER_TOKENS_DIR}/{}",
            owner.to_ascii_lowercase()
        ),
    }
}

/// `jkb repo forge --set`'s one lookup: `GET /repos/<owner>/<name>` from the host CLI, with `token`
/// when there is one, answering GitHub's numeric id for the repository. Outside the daemon's budgets:
/// one call per operator command. A rate limit, a 404 and a 301 each refuse, and nothing is pinned.
///
/// # Errors
/// Why the pin is refused, naming no token.
pub(crate) fn lookup_repo_id(
    forge: &dyn Forge,
    id: &jkb_types::forge::ForgeId,
    token: &OwnerToken,
    now_ms: u64,
) -> std::result::Result<u64, String> {
    #[derive(Deserialize)]
    struct Repo {
        id: u64,
    }
    let url = format!("{API}repos/{}/{}", id.owner(), id.name());
    let answer = forge
        .get(&url, id.owner(), token.token.bearer())
        .map_err(|_| format!("could not reach api.github.com to look up {id}"))?;
    if let Some(reset) = rate_limited(&answer, now_ms) {
        return Err(format!(
            "GitHub's rate limit refused the lookup of {id} until {}; nothing is pinned",
            jkb_types::check::utc_timestamp(reset)
        ));
    }
    match answer.status {
        200 => serde_json::from_str::<Repo>(&answer.body)
            .ok()
            .map(|r| r.id)
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("GitHub's answer for {id} carried no repository id")),
        301 => Err(format!(
            "{id} has moved to {}: pin the new name",
            answer.location.as_deref().unwrap_or("another name")
        )),
        404 => Err(format!("{id}: {}", not_found_hint(id.owner(), token))),
        s => Err(format!(
            "{s} from GitHub for GET /repos/{}/{}",
            id.owner(),
            id.name()
        )),
    }
}

/// Reads a repository's host checkout `origin` ([`host_origin`]; a canned one in tests).
pub(crate) type OriginReader =
    Box<dyn Fn(&Db, &str) -> std::result::Result<Option<String>, String> + Send + Sync>;

/// The `origin` of `repo`'s host checkout ([`host_checkout`]), read with the hooks-off,
/// environment-scrubbed [`crate::gitrepo::remote_url`]. Evidence only.
///
/// # Errors
/// Why there is no checkout to read.
pub(crate) fn host_origin(
    db: &Db,
    repo: &str,
    repos_root: &std::path::Path,
) -> std::result::Result<Option<String>, String> {
    let dir = host_checkout(db, repo, repos_root)?;
    crate::gitrepo::remote_url(&dir, "origin")
        .map_err(|_| format!("could not read the origin of {repo}'s checkout"))
}

/// `repo`'s host checkout: the directory of the root mount of its registered `repos/<key>`
/// namespace, which must be under `repos_root` (the host's `~/repos`) — the daemon's own record of
/// it, never a path a request names. Canonical.
///
/// # Errors
/// Why there is no checkout.
pub(crate) fn host_checkout(
    db: &Db,
    repo: &str,
    repos_root: &std::path::Path,
) -> std::result::Result<std::path::PathBuf, String> {
    let r = repo.to_owned();
    let dir = db
        .read(move |c| {
            let Some(id) = jkb_core::protected::repo_namespace(c, &r)? else {
                return Ok(None);
            };
            Ok(jkb_core::mount::get(c, id)?.and_then(|m| {
                jkb_core::onboard::mount_dir(&m.backing_uri).map(std::path::PathBuf::from)
            }))
        })
        .map_err(|e| format!("could not read {repo}'s mount: {e}"))?;
    let Some(dir) = dir else {
        return Err(format!(
            "repos/{repo} has no mount on the host, so there is no checkout to read"
        ));
    };
    let under = |d: &std::path::Path| {
        let (Ok(d), Ok(root)) = (std::fs::canonicalize(d), std::fs::canonicalize(repos_root))
        else {
            return None;
        };
        d.starts_with(&root).then_some(d)
    };
    under(&dir).ok_or_else(|| format!("{repo}'s mount is not a directory under the host's ~/repos"))
}

/// Clears a commit's settle: every open's one write ([`jkb_core::ci_ledger::clear_settle`] under actor
/// `ci-poll`; a failing one in tests).
pub(crate) type Clearer = Box<dyn Fn(&Db, &str, &str) -> Result<()> + Send + Sync>;

/// The settle clear every open makes, in its own transaction.
fn clear_settle(db: &Db, repo: &str, commit: &str) -> Result<()> {
    let (r, c) = (repo.to_owned(), commit.to_owned());
    db.write_txn("ci-poll", move |conn, m| {
        jkb_core::ci_ledger::clear_settle(conn, m, &r, &c)
    })?;
    Ok(())
}

/// The first 12 digits of a commit, as shown.
fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

fn no_pin(repo: &str) -> String {
    format!(
        "no forge pinned for {repo}: the operator pins it on the host with `jkb repo forge {repo} \
         --set github:<owner>/<name>`"
    )
}

fn moved(repo: &str) -> String {
    format!(
        "moved: {repo}'s pinned repository answered 301, so it is not watched until the operator \
         re-pins it with `jkb repo forge {repo} --set github:<owner>/<name>`"
    )
}

fn db_failure(e: &jkb_core::Error) -> Failure {
    Failure::Said(format!("the database refused the poll's write: {e}"))
}

/// The host's CI poller.
pub(crate) struct Poller {
    forge: Box<dyn Forge>,
    /// The jkb home: the token files are under it.
    home: PathBuf,
    /// The host's `gh` login, asked when no token file applies ([`owner_token`]).
    login: Box<LoginReader<'static>>,
    clock: Box<dyn Fn() -> u64 + Send + Sync>,
    origin: OriginReader,
    clear: Clearer,
    memory: Mutex<Memory>,
    wake: Condvar,
}

impl Poller {
    /// A poller asking `forge`, with the token files under the jkb home `home`, at the times `clock`
    /// (ms) gives, reading origins from checkouts under `$HOME/repos`, and never `gh` (its login is
    /// [`GhLogin::NotInstalled`]; [`Poller::host`] installs the host's).
    pub(crate) fn new(
        forge: Box<dyn Forge>,
        home: PathBuf,
        clock: Box<dyn Fn() -> u64 + Send + Sync>,
    ) -> Self {
        let repos =
            PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| ".".to_owned())).join("repos");
        Self {
            forge,
            home,
            login: Box::new(|| GhLogin::NotInstalled),
            clock,
            origin: Box::new(move |db, repo| host_origin(db, repo, &repos)),
            clear: Box::new(clear_settle),
            memory: Mutex::new(Memory::default()),
            wake: Condvar::new(),
        }
    }

    /// The same poller, reading the `gh` login with `login`.
    pub(crate) fn with_login(mut self, login: Box<LoginReader<'static>>) -> Self {
        self.login = login;
        self
    }

    /// The same poller, reading origins with `origin`.
    #[cfg(test)]
    pub(crate) fn with_origin(mut self, origin: OriginReader) -> Self {
        self.origin = origin;
        self
    }

    /// The same poller, clearing settles with `clear`.
    #[cfg(test)]
    pub(crate) fn with_clear(mut self, clear: Clearer) -> Self {
        self.clear = clear;
        self
    }

    /// The host's: GitHub over HTTP, the token files under `jkb_home` and then the host's `gh`
    /// login ([`gh_login`]), the wall clock.
    pub(crate) fn host(jkb_home: &std::path::Path) -> Self {
        let home = jkb_home.to_path_buf();
        Self::new(
            Box::new(Http::new()),
            jkb_home.to_path_buf(),
            Box::new(|| u64::try_from(jkb_core::mq::now_ms()).unwrap_or(0)),
        )
        .with_login(Box::new(move || gh_login(&home)))
    }

    fn memory(&self) -> std::sync::MutexGuard<'_, Memory> {
        self.memory.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> u64 {
        (self.clock)()
    }

    /// Charge one call to its budget: for a call without a token, one of the hourly [`Bucket`]s;
    /// either way, refused while GitHub's rate limit holds. A refused call waits: it is not made.
    fn charge(
        &self,
        owner: &str,
        anonymous: bool,
        bucket: Bucket,
    ) -> std::result::Result<(), Failure> {
        let now = self.now();
        let mut m = self.memory();
        let limited = if anonymous {
            m.budget.anonymous_limited
        } else {
            m.budget
                .owners_limited
                .get(&owner.to_ascii_lowercase())
                .copied()
        };
        if let Some(until) = limited.filter(|u| *u > now) {
            return Err(Failure::Waiting(
                format!(
                    "rate limited by GitHub until {}",
                    jkb_types::check::utc_timestamp(until)
                ),
                Some(until),
            ));
        }
        if anonymous {
            let calls = &mut m.budget.anonymous[bucket.index()];
            while calls
                .front()
                .is_some_and(|t| now.saturating_sub(*t) >= HOUR_MS)
            {
                calls.pop_front();
            }
            if calls.len() >= bucket.per_hour() {
                let free = calls.front().map_or(now, |t| t.saturating_add(HOUR_MS));
                return Err(Failure::Waiting(
                    format!(
                        "waiting for the unauthenticated {} budget ({} calls an hour) until {}",
                        bucket.name(),
                        bucket.per_hour(),
                        jkb_types::check::utc_timestamp(free)
                    ),
                    None,
                ));
            }
            calls.push_back(now);
        }
        Ok(())
    }

    /// GitHub's rate limit refused a call: no call of the same kind until `until`.
    fn limit(&self, owner: &str, anonymous: bool, until: u64) {
        let mut m = self.memory();
        if anonymous {
            m.budget.anonymous_limited = Some(until);
        } else {
            m.budget
                .owners_limited
                .insert(owner.to_ascii_lowercase(), until);
        }
    }

    /// The unauthenticated calls charged in the last hour, per bucket.
    #[cfg(test)]
    pub(crate) fn charged(&self, bucket: Bucket) -> usize {
        let now = self.now();
        self.memory().budget.anonymous[bucket.index()]
            .iter()
            .filter(|t| now.saturating_sub(**t) < HOUR_MS)
            .count()
    }

    /// Open, reopen or join the watch `ask` names (the module docs' rules). Its one write, the
    /// commit's settle clear, is made before the watch counts as opened, and a failing clear refuses
    /// it. Makes no forge call.
    ///
    /// # Errors
    /// Why it is refused.
    #[allow(clippy::too_many_lines)] // one ordered sequence: checks, reserve, clear, finish
    pub(crate) fn open(&self, db: &Db, ask: &WatchAsk) -> std::result::Result<WatchOpened, String> {
        let commit = ask.commit.to_ascii_lowercase();
        if commit.len() != 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!(
                "a watch names a full 40-digit commit, not `{}`",
                ask.commit
            ));
        }
        // The registered key, so `JKB` and `jkb` are one watch, one episode count and one ledger.
        let r = ask.repo.clone();
        let (repo, pin) = db
            .read(move |c| {
                let key = jkb_core::protected::resolve_repo(c, &r)?;
                Ok((key.as_str().to_owned(), jkb_core::repo_forge::get(c, &r)?))
            })
            .map_err(|e| format!("could not read {}'s forge pin: {e}", ask.repo))?;
        let pin = pin.ok_or_else(|| no_pin(&repo))?;
        let ask = &WatchAsk {
            repo,
            ..ask.clone()
        };
        let repo_l = ask.repo.to_ascii_lowercase();
        {
            let mut m = self.memory();
            match m.moved.get(&repo_l) {
                Some(was) if *was == pin => return Err(moved(&ask.repo)),
                Some(_) => {
                    m.moved.remove(&repo_l);
                }
                None => {}
            }
        }
        let origin = (self.origin)(db, &ask.repo)?;
        jkb_core::repo_forge::check_origin(&pin, origin.as_deref())?;
        let token = owner_token(&self.home, pin.id().owner(), &*self.login);
        let anonymous = token.token.bearer().is_none();
        let key: Key = (ask.repo.clone(), commit.clone());
        let now = self.now();
        let (previous, new_episode, generation) = {
            let mut m = self.memory();
            m.prune(now);
            let previous = m.watches.get(&key).cloned();
            let joining = previous.as_ref().is_some_and(Watch::is_open);
            // The episode is read from the episode memory, which outlives a closed watch pruned
            // after `CLOSED_KEPT`: a watch reopened after its record was pruned keeps its episode.
            let episode_end = m
                .episodes
                .get(&key)
                .and_then(|starts| starts.iter().max())
                .map(|start| start.saturating_add(ms(EPISODE)));
            let new_episode = episode_end.is_none_or(|end| now >= end);
            if new_episode {
                let count = m.episodes.get(&key).map_or(0, Vec::len);
                if ask.opener == Opener::StagingPoll && count > 0 {
                    return Err(format!(
                        "the watch on {} expired: only `jkb ci wait --commit {commit}` opens a new \
                         episode",
                        short(&commit)
                    ));
                }
                if count >= EPISODES_PER_DAY {
                    return Err(format!(
                        "{} has been watched {EPISODES_PER_DAY} times in the last day: no new \
                         episode until a day after the first",
                        short(&commit)
                    ));
                }
            }
            Self::check_caps(&m, &key, previous.as_ref(), &ask.principal, anonymous)?;
            let generation = previous.as_ref().map_or(0, |w| w.generation) + 1;
            let mut w = previous
                .clone()
                .filter(|_| !new_episode)
                .unwrap_or_else(|| Watch {
                    branch: None,
                    anonymous,
                    principals: BTreeSet::new(),
                    opened_at: now,
                    expires_at: episode_end
                        .filter(|_| !new_episode)
                        .unwrap_or_else(|| now.saturating_add(ms(EPISODE))),
                    closed: None,
                    generation,
                    next_at: now,
                    window: None,
                    done_runs: HashSet::new(),
                    recorded: HashSet::new(),
                    capped_runs: HashSet::new(),
                    unanswered: HashMap::new(),
                    last_try: 0,
                    polled_at: None,
                    poll_error: None,
                    waiting: None,
                    token_warning: None,
                });
            if !joining {
                w.principals.clear();
                w.closed = None;
            }
            w.principals.insert(ask.principal.clone());
            w.anonymous = anonymous;
            w.generation = generation;
            w.window = None;
            w.next_at = now;
            w.token_warning.clone_from(&token.warning);
            if ask.branch.is_some() {
                w.branch.clone_from(&ask.branch);
            }
            m.watches.insert(key.clone(), w);
            (previous, new_episode, generation)
        };
        if let Err(e) = (self.clear)(db, &ask.repo, &commit) {
            let mut m = self.memory();
            match previous {
                Some(mut w) => {
                    w.generation = generation;
                    m.watches.insert(key, w);
                }
                None => {
                    m.watches.remove(&key);
                }
            }
            return Err(format!(
                "the watch is refused: clearing {}'s settle failed: {e:#}",
                short(&commit)
            ));
        }
        let opened_at = self.now();
        let mut m = self.memory();
        let expires_at = match m.watches.get_mut(&key) {
            Some(w) => {
                w.opened_at = opened_at;
                if new_episode {
                    w.expires_at = opened_at.saturating_add(ms(EPISODE));
                }
                w.expires_at
            }
            None => return Err("the watch closed while it opened".to_owned()),
        };
        if new_episode {
            m.episodes.entry(key).or_default().push(opened_at);
        }
        m.woken = true;
        drop(m);
        self.wake.notify_all();
        Ok(WatchOpened {
            opened_at,
            expires_at,
        })
    }

    /// The open-watch caps, refused with a named reason and never by evicting: a principal not yet
    /// on this watch needs a slot of its own, and a watch not open needs every other.
    fn check_caps(
        m: &Memory,
        key: &Key,
        previous: Option<&Watch>,
        principal: &str,
        anonymous: bool,
    ) -> std::result::Result<(), String> {
        let joining = previous.is_some_and(Watch::is_open);
        let has = previous.is_some_and(|w| joining && w.principals.contains(principal));
        if !has {
            let mine = m
                .open_watches()
                .filter(|(_, w)| w.principals.contains(principal))
                .count();
            if mine >= PER_PRINCIPAL {
                return Err(format!(
                    "{principal} already has {PER_PRINCIPAL} open watches: wait for one to close"
                ));
            }
        }
        if joining {
            return Ok(());
        }
        let open: Vec<(&Key, &Watch)> = m.open_watches().filter(|(k, _)| *k != key).collect();
        if open.len() >= TOTAL {
            return Err(format!("{TOTAL} watches are open: wait for one to close"));
        }
        if open
            .iter()
            .filter(|(k, _)| k.0.eq_ignore_ascii_case(&key.0))
            .count()
            >= PER_REPO
        {
            return Err(format!(
                "{PER_REPO} watches are open on {}: wait for one to close",
                key.0
            ));
        }
        if anonymous && open.iter().filter(|(_, w)| w.anonymous).count() >= ANONYMOUS {
            return Err(format!(
                "{ANONYMOUS} watches without a token are open (GitHub allows 60 unauthenticated \
                 calls an hour): wait for one to close, or install the owner's token"
            ));
        }
        Ok(())
    }

    /// Poll every due watch once, and answer how long until the next is due (ms), or `None` when no
    /// watch is open. A watch past its episode's expiry closes here.
    pub(crate) fn run_due(&self, db: &Db) -> Option<u64> {
        let now = self.now();
        let due: Vec<(Key, u64)> = {
            let mut m = self.memory();
            m.prune(now);
            for w in m.watches.values_mut() {
                if w.is_open() && now >= w.expires_at {
                    w.closed = Some((now, "expired".to_owned()));
                }
            }
            let mut due: Vec<(Key, u64)> = m
                .open_watches()
                .filter(|(_, w)| !w.anonymous && w.next_at <= now)
                .map(|(k, w)| (k.clone(), w.generation))
                .collect();
            let anonymous_ready = m
                .last_anonymous
                .is_none_or(|t| now.saturating_sub(t) >= ms(ANON_EVERY));
            if anonymous_ready {
                // Round robin: the anonymous watch tried longest ago.
                let next = m
                    .open_watches()
                    .filter(|(_, w)| w.anonymous)
                    .min_by_key(|(k, w)| (w.last_try, (*k).clone()))
                    .map(|(k, w)| (k.clone(), w.generation));
                if let Some(next) = next {
                    m.last_anonymous = Some(now);
                    due.push(next);
                }
            }
            for (k, _) in &due {
                if let Some(w) = m.watches.get_mut(k) {
                    w.last_try = now;
                }
            }
            due
        };
        for (key, generation) in due {
            self.poll_watch(db, &key, generation);
        }
        self.next_wake()
    }

    /// How long until a watch is next due (ms), or `None` when none is open.
    fn next_wake(&self) -> Option<u64> {
        let now = self.now();
        let m = self.memory();
        let anonymous_at = m
            .last_anonymous
            .map_or(now, |t| t.saturating_add(ms(ANON_EVERY)));
        m.open_watches()
            .map(|(_, w)| {
                let at = if w.anonymous {
                    w.next_at.max(anonymous_at)
                } else {
                    w.next_at
                };
                at.min(w.expires_at).saturating_sub(now)
            })
            .min()
    }

    /// Poll one watch, and remember how it went.
    fn poll_watch(&self, db: &Db, key: &Key, generation: u64) {
        let started = self.now();
        let outcome = self.poll_with(db, key, generation, started);
        let mut m = self.memory();
        let Some(w) = m.watches.get_mut(key) else {
            return;
        };
        match outcome {
            Ok(()) => {
                w.poll_error = None;
                w.waiting = None;
            }
            Err(Failure::Moved) => {
                w.waiting = None;
                w.poll_error = Some("moved: re-pin".to_owned());
                if w.is_open() {
                    w.closed = Some((started, "moved: re-pin".to_owned()));
                }
            }
            Err(Failure::Waiting(why, until)) => {
                if let Some(until) = until {
                    w.next_at = w.next_at.max(until);
                }
                w.waiting = Some((why, until));
            }
            Err(Failure::Said(why) | Failure::Unanswered(why)) => {
                if w.poll_error.as_deref() != Some(&why) {
                    jkb_daemon::log::err(&format!(
                        "jkb serve: CI poll of {} {}: {why}",
                        key.0,
                        short(&key.1)
                    ));
                }
                w.waiting = None;
                w.poll_error = Some(why);
            }
        }
    }

    /// Close the watch on `key` as `why`, unless an open or join came since the poll began.
    fn close(&self, key: &Key, generation: u64, at: u64, why: String) {
        let mut m = self.memory();
        if let Some(w) = m.watches.get_mut(key) {
            if w.generation == generation && w.is_open() {
                w.closed = Some((at, why));
            }
        }
    }

    fn poll_with(
        &self,
        db: &Db,
        key: &Key,
        generation: u64,
        started: u64,
    ) -> std::result::Result<(), Failure> {
        let repo = key.0.as_str();
        let r = repo.to_owned();
        let (pin, trunk) = db
            .read(move |c| Ok((jkb_core::repo_forge::get(c, &r)?, staging::trunk_of(c, &r)?)))
            .map_err(|e| db_failure(&e))?;
        let Some(pin) = pin else {
            self.close(key, generation, started, no_pin(repo));
            return Ok(());
        };
        let token = owner_token(&self.home, pin.id().owner(), &*self.login);
        {
            let mut m = self.memory();
            if let Some(w) = m.watches.get_mut(key) {
                w.token_warning.clone_from(&token.warning);
                w.anonymous = token.token.bearer().is_none();
                w.next_at = started.saturating_add(ms(AUTH_EVERY));
            }
        }
        let ask = Ask {
            poller: self,
            pin: &pin,
            token: &token,
        };
        let out = self.poll_runs(db, &ask, key, generation, started, &trunk);
        if matches!(out, Err(Failure::Moved)) {
            self.memory()
                .moved
                .insert(repo.to_ascii_lowercase(), pin.clone());
        }
        out
    }

    /// The poll's forge calls and writes (the module docs' steps).
    #[allow(clippy::too_many_lines)]
    fn poll_runs(
        &self,
        db: &Db,
        ask: &Ask<'_>,
        key: &Key,
        generation: u64,
        started: u64,
        trunk: &str,
    ) -> std::result::Result<(), Failure> {
        let (repo, commit) = (key.0.as_str(), key.1.as_str());
        self.refresh_rules(repo, ask, trunk)?;
        let (listed, capped) = runs_of(ask, commit)?;
        // The newest attempt of each run supersedes its earlier ones.
        let mut newest: std::collections::BTreeMap<u64, Run> = std::collections::BTreeMap::new();
        for run in listed {
            let newer = newest
                .get(&run.id)
                .is_none_or(|seen| run.attempt_u32() > seen.attempt_u32());
            if newer {
                newest.insert(run.id, run);
            }
        }
        let seen: Vec<jkb_core::ci_ledger::RunSeen> = newest
            .values()
            .map(|r| seen_of(r, commit, ask.pin.repo_id()))
            .collect();
        let at = i64::try_from(started).unwrap_or(i64::MAX);
        {
            let (r, c, s) = (repo.to_owned(), commit.to_owned(), seen.clone());
            db.write_txn("ci-poll", move |conn, m| {
                for run in &s {
                    jkb_core::ci_ledger::observe_run(conn, m, &r, &c, run, at)?;
                }
                if !capped {
                    jkb_core::ci_ledger::polled(conn, m, &r, &c, at)?;
                }
                Ok(())
            })
            .map_err(|e| db_failure(&e))?;
        }
        if capped {
            return Err(Failure::Said(format!(
                "more than {} runs answered for {}: read as unknown",
                RUNS_PAGES * 100,
                short(commit)
            )));
        }
        let (done, capped_runs, recorded, unanswered) = self
            .memory()
            .watches
            .get(key)
            .map(|w| {
                (
                    w.done_runs.clone(),
                    w.capped_runs.clone(),
                    w.recorded.clone(),
                    w.unanswered.clone(),
                )
            })
            .unwrap_or_default();
        let mut prints: Vec<Print> = Vec::new();
        let mut settleable = !seen.is_empty();
        for (run, s) in newest.values().zip(&seen) {
            let print = |complete: bool| {
                (
                    s.run_id,
                    s.attempt,
                    s.status.clone(),
                    s.conclusion.clone(),
                    complete,
                )
            };
            if s.status == jkb_core::ci_ledger::UNACCOUNTABLE {
                settleable = false;
                prints.push(print(false));
                continue;
            }
            if done.contains(&run.key()) {
                prints.push(print(true));
                continue;
            }
            // A capped attempt's job set is final: asking its ten pages again finds nothing new.
            if capped_runs.contains(&run.key()) {
                settleable = false;
                prints.push(print(false));
                continue;
            }
            let (jobs, every_page) = jobs_of(ask, run.id)?;
            let finished = s.status == "completed" && jobs.iter().all(|j| j.status == "completed");
            let every_job = every_page && finished;
            // A pending run records only its failures: its passing jobs would speak for a job set
            // that has not finished. A failing job whose excerpt call was not made (a budget, a
            // rate limit) is not recorded or marked recorded: it is asked again at the next poll,
            // and the run's job set is not complete until it is.
            // One whose excerpt the forge did not answer is asked again too, up to
            // `EXCERPT_TRIES` polls in a row, and then recorded without it.
            let mut reports: Vec<CheckRunReport> = Vec::new();
            let mut ids: Vec<u64> = Vec::new();
            let mut not_made: Option<Failure> = None;
            let mut unanswered_now: Option<u64> = None;
            for j in jobs
                .iter()
                .filter(|j| j.status == "completed")
                .filter(|j| every_job || outcome_of(j.conclusion.as_deref()) == CheckOutcome::Fail)
            {
                if recorded.contains(&j.id) {
                    continue;
                }
                let tries = unanswered.get(&j.id).copied().unwrap_or(0);
                let give_up = tries.saturating_add(1) >= EXCERPT_TRIES;
                match report_of(ask, repo, commit, run, j, give_up) {
                    Ok(report) => {
                        reports.push(report);
                        ids.push(j.id);
                    }
                    Err(f) => {
                        if matches!(f, Failure::Unanswered(_)) {
                            unanswered_now = Some(j.id);
                        }
                        not_made = Some(f);
                        break;
                    }
                }
            }
            let complete = every_job && not_made.is_none();
            // Every fetched job finished and every failing one is recorded, but the pages ran out:
            // final. A job still pending on a fetched page may yet fail, so that run is not.
            let capped = !every_page && finished && not_made.is_none();
            let (r, c, id, attempt) = (repo.to_owned(), commit.to_owned(), run.id, s.attempt);
            db.write_txn("ci-poll", move |conn, m| {
                for report in &reports {
                    jkb_core::check_run::record(
                        conn,
                        m,
                        report,
                        "ci-poll",
                        RecorderRole::Operator,
                    )?;
                }
                jkb_core::ci_ledger::set_jobs_complete(conn, m, &r, &c, id, attempt, complete)
            })
            .map_err(|e| db_failure(&e))?;
            {
                let mut m = self.memory();
                if let Some(w) = m.watches.get_mut(key) {
                    for id in &ids {
                        w.unanswered.remove(id);
                    }
                    w.recorded.extend(ids);
                    if let Some(id) = unanswered_now {
                        let n = w.unanswered.entry(id).or_insert(0);
                        *n = n.saturating_add(1);
                    }
                    if complete {
                        w.done_runs.insert(run.key());
                    }
                    if capped {
                        w.capped_runs.insert(run.key());
                    }
                }
            }
            if let Some(f) = not_made {
                return Err(f);
            }
            settleable &= complete;
            prints.push(print(complete));
        }
        prints.sort();
        settleable &= seen.iter().all(|s| s.status == "completed");
        self.settle_or_wait(db, key, generation, started, prints, settleable)
    }

    /// Move the watch's settle window on by one poll, and settle and close it once its run set is
    /// complete and unchanged for [`SETTLE`] across two polls; close a watch with no run after
    /// [`NO_RUN`]. Neither happens when an open or join came since the poll began, and the settle is
    /// written **while the lock is held**, so no open can clear between the check and the write.
    fn settle_or_wait(
        &self,
        db: &Db,
        key: &Key,
        generation: u64,
        started: u64,
        prints: Vec<Print>,
        settleable: bool,
    ) -> std::result::Result<(), Failure> {
        let mut m = self.memory();
        let Some(w) = m.watches.get_mut(key) else {
            return Ok(());
        };
        if w.generation != generation || !w.is_open() {
            return Ok(());
        }
        w.polled_at = Some(started);
        let empty = prints.is_empty();
        let (since, polls) = match w.window.take() {
            Some((was, since, polls)) if was == prints => (since, polls + 1),
            _ => (started, 1),
        };
        w.window = Some((prints, since, polls));
        if empty {
            if started.saturating_sub(w.opened_at) >= ms(NO_RUN) {
                w.closed = Some((started, "no CI ran".to_owned()));
            }
            return Ok(());
        }
        if settleable && polls >= 2 && started.saturating_sub(since) >= ms(SETTLE) {
            let (r, c, at) = (
                key.0.clone(),
                key.1.clone(),
                i64::try_from(started).unwrap_or(i64::MAX),
            );
            db.write_txn("ci-poll", move |conn, meta| {
                jkb_core::ci_ledger::settle(conn, meta, &r, &c, at)
            })
            .map_err(|e| db_failure(&e))?;
            w.closed = Some((started, CLOSED_SETTLED.to_owned()));
        }
        Ok(())
    }

    /// Ask the trunk's rulesets again when the last answer is older than [`RULES_TTL`]: at most once
    /// per 30 min per repository, inside a watch's poll. Only a 301 from it matters to the poll.
    fn refresh_rules(
        &self,
        repo: &str,
        ask: &Ask<'_>,
        trunk: &str,
    ) -> std::result::Result<(), Failure> {
        let now = self.now();
        let repo_l = repo.to_ascii_lowercase();
        let fresh = self
            .memory()
            .rules
            .get(&repo_l)
            .is_some_and(|(_, at)| now.saturating_sub(*at) < ms(RULES_TTL));
        if fresh {
            return Ok(());
        }
        let answer = match trunk_rules(ask, trunk) {
            Ok(v) => v,
            Err(Failure::Moved) => return Err(Failure::Moved),
            // Not asked: try again at the next poll.
            Err(Failure::Waiting(..)) => return Ok(()),
            Err(Failure::Said(_) | Failure::Unanswered(_)) => None,
        };
        self.memory().rules.insert(repo_l, (answer, now));
        Ok(())
    }

    /// Poll watches until the process ends. With no watch open the thread waits on its condition
    /// variable with no timeout: no timed query, no GitHub call.
    pub(crate) fn spawn(self: Arc<Self>) -> std::io::Result<std::thread::JoinHandle<()>> {
        std::thread::Builder::new()
            .name("jkb-ci-poll".into())
            .spawn(move || loop {
                let db = {
                    let mut m = self.memory();
                    while m.db.is_none() || m.open_watches().next().is_none() {
                        m = self.wake.wait(m).unwrap_or_else(PoisonError::into_inner);
                    }
                    m.woken = false;
                    m.db.clone()
                };
                let Some(db) = db else { continue };
                if let Some(wait) = self.run_due(&db) {
                    let m = self.memory();
                    if !m.woken {
                        let _ = self
                            .wake
                            .wait_timeout_while(m, Duration::from_millis(wait.max(1000)), |m| {
                                !m.woken
                            })
                            .unwrap_or_else(PoisonError::into_inner);
                    }
                }
            })
    }
}

impl CiPoll for Poller {
    fn attach(&self, db: &Db) {
        self.memory().db = Some(db.clone());
        self.wake.notify_all();
    }

    fn watch(&self, db: &Db, ask: &WatchAsk) -> std::result::Result<WatchOpened, String> {
        self.open(db, ask)
    }

    fn watch_view(&self, repo: &str, commit: &str) -> Option<WatchView> {
        let commit = commit.to_ascii_lowercase();
        self.memory()
            .watches
            .iter()
            .find(|((r, c), _)| r.eq_ignore_ascii_case(repo) && *c == commit)
            .map(|(_, w)| w.view())
    }

    /// Opens (or reopens inside its episode) the watch on the newest landing post of the branch,
    /// when CI has not verified it; nothing when it has.
    fn poll_now(
        &self,
        db: &Db,
        repo: &str,
        branch: &str,
        principal: &str,
    ) -> std::result::Result<(), String> {
        let (r, b) = (repo.to_owned(), branch.to_owned());
        let state = db
            .read(move |c| staging::ci_state(c, &r, &b))
            .map_err(|e| format!("could not read {branch}'s CI state: {e}"))?;
        let Some(newest) = state.landings.iter().rev().find(|l| l.post.is_some()) else {
            return Err(format!("no landing on {branch} names a post to watch"));
        };
        if newest.verified {
            return Ok(());
        }
        let post = newest.post.clone().unwrap_or_default();
        self.open(
            db,
            &WatchAsk {
                repo: repo.to_owned(),
                commit: post,
                branch: Some(branch.to_owned()),
                principal: principal.to_owned(),
                opener: Opener::StagingPoll,
            },
        )
        .map(|_| ())
    }

    fn status(&self, repo: &str, branch: &str) -> PollStatus {
        let m = self.memory();
        let watch = m
            .watches
            .iter()
            .filter(|((r, _), w)| {
                r.eq_ignore_ascii_case(repo) && w.branch.as_deref() == Some(branch)
            })
            .max_by_key(|(_, w)| w.opened_at)
            .map(|(_, w)| w);
        PollStatus {
            main_requires_ci: m
                .rules
                .get(&repo.to_ascii_lowercase())
                .and_then(|(v, _)| *v),
            polled_at: watch
                .and_then(|w| w.polled_at)
                .map(jkb_types::check::utc_timestamp),
            poll_error: watch.and_then(|w| {
                w.poll_error
                    .clone()
                    .or_else(|| w.waiting.as_ref().map(|(why, _)| why.clone()))
            }),
            token_warning: watch.and_then(|w| w.token_warning.clone()),
        }
    }

    fn origin(&self, db: &Db, repo: &str) -> std::result::Result<Option<String>, String> {
        (self.origin)(db, repo)
    }
}

#[cfg(test)]
mod tests;
