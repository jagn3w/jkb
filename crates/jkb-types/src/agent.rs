//! [`AgentId`]: who is holding a task, as a parsed type rather than a string with a parser
//! scattered across a module (design S3.1).
//!
//! A claim's owner was always an owner id — it was never keyed by branch — in one of two ad-hoc
//! shapes read with `split(':').nth(1)`. The model underneath is sound, and its two tempting
//! alternatives stay rejected: there is **no TTL and no heartbeat**, so an agent paused on a
//! permission prompt keeps its claim (design D27.1). What was wrong with it is the *string*:
//!
//! * the shapes were not enumerable, so nothing could check that every shape has a liveness
//!   rule — see [`Liveness`], which is a closed enum precisely so adding a shape breaks the
//!   probe until it is taught;
//! * there was no room for a third shape, which is what an agent that is neither a process we
//!   can see nor a worktree on this disk needs.
//!
//! The probe itself stays at the edge (`jkb-cli`'s `owner` module): this crate says what
//! *would* prove an owner alive, not how to look.

use std::fmt;
use std::path::{Path, PathBuf};

/// The host segment marking a **session** owner: `session:<pid>[@<claude session>]:<worktree>`.
const SESSION: &str = "session";

/// The host segment marking an **agent** owner: `agent:<id>`.
const AGENT: &str = "agent";

/// The host segment marking a **Claude Code session** owner:
/// `claude-session:<session>[:<subagent>]`.
const CLAUDE_SESSION: &str = "claude-session";

/// Host segments that mean something, and so may never be produced as an actual hostname.
const RESERVED_HOSTS: &[&str] = &[SESSION, AGENT, CLAUDE_SESSION];

/// Who holds a claim.
///
/// Round-trips through [`AgentId::as_str`]/[`AgentId::parse`] to the string stored in
/// `items.claimant_id`, so existing claims keep their meaning.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum AgentId {
    /// A process on this machine: `host:pid`, or `host:pid:run` for a coordinator that wants to
    /// distinguish its runs. Subagents share their coordinator's pid, so the pid is the signal.
    Process {
        /// WHICH MACHINE the pid belongs to, and therefore whether it may be probed at all.
        ///
        /// Not informational — it decides. `~/.jkb` is bind-mounted into the dev container on
        /// purpose, so pid 812 written in there is a different process from pid 812 out here;
        /// probing one against the other reports a live owner dead (and frees its claim) or a
        /// dead one alive. `Liveness::Process` carries it, and the caller — which is the only
        /// party that knows this host's name — compares.
        host: String,
        /// The process to probe.
        pid: u32,
        /// An optional run discriminator, kept so two runs of one coordinator are distinct ids.
        run: Option<String>,
    },
    /// A `jkb task work` session: `session:<pid>[@<claude session>]:<worktree>` (design D36.6).
    ///
    /// The pid is **provenance** — which process opened the session — and is deliberately never
    /// consulted for liveness: `jkb task work` exits within a second, long before anybody reads
    /// the claim. The worktree is what persists and what means "this work is in flight".
    ///
    /// The Claude Code session that opened it, when there was one, is provenance too (tasks S6.4,
    /// decision E): it lets another session tell a worktree someone is still working in from one
    /// whose opener has ended. It never decides liveness either — the worktree does.
    ///
    /// The worktree may be written home-relative (`~/repos/…`): the dev container and the host see
    /// the same `~/repos` under different homes, and a `~` path is resolved by each side against its
    /// own, where an absolute one names a directory only one of them has.
    Session {
        /// Which process opened it. Recorded, never probed.
        pid: u32,
        /// The Claude Code session that opened it, if any.
        opened_by: Option<String>,
        /// The checkout whose existence is the claim, absolute or `~/`-relative.
        worktree: PathBuf,
    },
    /// An externally-minted agent identity: `agent:<id>`.
    ///
    /// For a caller that knows who it is and whose process and checkout are not the thing that
    /// persists — a subagent, a resumed session, a cloud run. Its liveness is
    /// [`Liveness::External`]: **nothing local can establish it**, which is a real answer rather
    /// than a missing one, and the machinery that consumes it treats an unestablished liveness
    /// as *do not reclaim* (design S3.2).
    ///
    /// The old objection — "session ids will not work, subagents are not resumable and there is
    /// no way to message them" — answered a different question, namely whether jkb could go and
    /// *ask* an agent something. A claim needs only a value that is stable for the life of the
    /// work; it does not need to be reachable.
    Agent {
        /// The opaque identity, as minted by whoever runs the agent.
        id: String,
    },
    /// A claim made through an attested call: `claude-session:<session>[:<subagent>]`.
    ///
    /// `jkb serve` writes it from the call's attestation ticket, never from the caller's argument:
    /// the Claude Code session the call was made in, and the subagent's agent id when a subagent made
    /// it. A claim of this shape is attributed to its session straight from the owner, with no match
    /// against the registry's process rows — inside the agent sandbox every command runs in its own PID
    /// namespace, so a `host:pid` taken there is always pid 2 and names no session.
    ///
    /// Its liveness is the session's, [`Liveness::Registry`]: a subagent's claim lives while its
    /// session does, so a coordinator can hand a group's claims from one implementer run to the next,
    /// and no claim outlives the session's processes.
    ClaudeSession {
        /// The Claude Code session id ([`is_session_id`], and never all digits, which would read
        /// back as a `host:pid`).
        session: String,
        /// The subagent's agent id, when a subagent made the call.
        agent: Option<String>,
    },
    /// An id in none of the shapes above, kept verbatim.
    ///
    /// Not an error: `items.claimant_id` is a plain column that older binaries and hand edits
    /// can write, and a value we cannot read is emphatically not a licence to free the task
    /// (see [`Liveness::External`]).
    Unrecognized {
        /// The stored value, unchanged, so it round-trips.
        raw: String,
    },
}

/// What would prove an owner is still there.
///
/// A closed enum on purpose: the probe at the edge matches exhaustively, so a new owner shape
/// cannot be added without the compiler demanding a liveness rule for it. That is the property
/// a string with an ad-hoc parser could not have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Liveness {
    /// A process with this pid exists **on this host**.
    ///
    /// The host is carried because a pid means nothing without one: pid 812 in a dev container
    /// is a different process from pid 812 on the machine hosting it, and jkb deliberately shares
    /// `~/.jkb` across that boundary. Discarding it here made the probe answer about whichever
    /// process happened to hold that number locally — reporting a live owner dead, or a dead one
    /// alive, at exactly the boundary the claim model exists to be careful about. Only the caller
    /// knows this host's name, so the comparison is theirs; this type's job is to refuse to hand
    /// over a pid without the host it belongs to.
    Process { host: String, pid: u32 },
    /// This directory exists.
    Worktree(PathBuf),
    /// The session registry (`claude_sessions`) says: live while this Claude Code session has a
    /// live process row, ended once every row has ended, unknown with no row. Only a party holding
    /// the database can ask; anyone else has [`Liveness::External`]'s answer.
    Registry {
        /// The Claude Code session.
        session: String,
    },
    /// Nothing on this machine can say. Not "dead" — *unestablished*.
    External,
}

impl AgentId {
    /// This process's owner id, `host:pid`.
    #[must_use]
    pub fn this_process(host: &str, pid: u32) -> Self {
        Self::Process {
            host: sanitize_host(host),
            pid,
            run: None,
        }
    }

    /// The owner id for a session working in `worktree`, opened by process `pid` — and by the Claude
    /// Code session `opened_by`, when that is a valid session id (anything else is dropped rather than
    /// allowed to break the field boundaries).
    #[must_use]
    pub fn session(pid: u32, opened_by: Option<&str>, worktree: &Path) -> Self {
        Self::Session {
            pid,
            opened_by: opened_by.filter(|s| is_session_id(s)).map(str::to_owned),
            worktree: worktree.to_path_buf(),
        }
    }

    /// An externally-minted agent identity.
    ///
    /// The id is stored verbatim except that `:` is replaced with `-`, so it cannot absorb a
    /// field boundary and re-parse as something else.
    #[must_use]
    pub fn agent(id: &str) -> Self {
        Self::Agent {
            id: id.replace(':', "-"),
        }
    }

    /// The owner of a claim made through an attested call in Claude Code session `session`, by its
    /// subagent `agent` when one made it.
    ///
    /// `None` when either id could not round-trip: not a session id ([`is_session_id`]), or a session
    /// id of only digits, which would read back as the process `claude-session:<pid>`.
    #[must_use]
    pub fn claude_session(session: &str, agent: Option<&str>) -> Option<Self> {
        let ok = is_session_id(session)
            && session.parse::<u32>().is_err()
            && agent.is_none_or(is_session_id);
        ok.then(|| Self::ClaudeSession {
            session: session.to_owned(),
            agent: agent.map(str::to_owned),
        })
    }

    /// Read a stored `claimant_id`.
    ///
    /// Total: every string parses, because a value we cannot recognize must round-trip rather
    /// than be dropped or treated as free.
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        let mut parts = raw.split(':');
        let head = parts.next().unwrap_or_default();
        let rest: Vec<&str> = parts.collect();
        match head {
            SESSION => {
                // `session:<pid>[@<claude session>]:<worktree>`; fields 2.. are rejoined so a path
                // containing a colon survives the round trip.
                match rest.split_first() {
                    Some((opener, tail)) if !tail.is_empty() => {
                        let (pid, opened_by) = match opener.split_once('@') {
                            Some((pid, by)) => (pid, Some(by)),
                            None => (*opener, None),
                        };
                        match (pid.parse::<u32>(), opened_by) {
                            (Ok(pid), by) if by.is_none_or(is_session_id) => Self::Session {
                                pid,
                                opened_by: by.map(str::to_owned),
                                worktree: PathBuf::from(tail.join(":")),
                            },
                            _ => Self::Unrecognized {
                                raw: raw.to_owned(),
                            },
                        }
                    }
                    _ => Self::Unrecognized {
                        raw: raw.to_owned(),
                    },
                }
            }
            // The tail is rejoined with the `:` it was split on, like the other two arms: a stored
            // `agent:a:b` must read back as `agent:a:b`, or every compare-and-set and owner-scoped
            // clear built from the parsed value misses the stored bytes. Neutralizing a colon is
            // the `AgentId::agent` constructor's job, done before anything is stored.
            AGENT if !rest.is_empty() => Self::Agent { id: rest.join(":") },
            // Only the spelling [`AgentId::claude_session`] writes. Anything else under this head —
            // `claude-session:812` from a host of that name before the head was reserved — keeps the
            // meaning it was stored with, below.
            CLAUDE_SESSION => match rest.as_slice() {
                [session] => Self::claude_session(session, None),
                [session, agent] => Self::claude_session(session, Some(*agent)),
                _ => None,
            }
            .unwrap_or_else(|| Self::process_or_unrecognized(raw, head, &rest)),
            _ => Self::process_or_unrecognized(raw, head, &rest),
        }
    }

    /// `host:pid[:run]`, or the raw string kept verbatim.
    fn process_or_unrecognized(raw: &str, head: &str, rest: &[&str]) -> Self {
        match rest.split_first() {
            Some((pid, tail)) => match pid.parse::<u32>() {
                Ok(pid) => Self::Process {
                    host: head.to_owned(),
                    pid,
                    run: (!tail.is_empty()).then(|| tail.join(":")),
                },
                Err(_) => Self::Unrecognized {
                    raw: raw.to_owned(),
                },
            },
            None => Self::Unrecognized {
                raw: raw.to_owned(),
            },
        }
    }

    /// The stored spelling.
    ///
    /// `AgentId::parse(s).as_str() == s` for every string already in this spelling — including an
    /// `agent:` id whose tail carries a colon — but not for a non-canonical one: `host:007` reads
    /// back as `host:7`. A claim is therefore taken only by an owner already in this spelling
    /// (`jkb-api`'s `check_new_owner`), so the stored row, every comparison and the printed owner
    /// are the same bytes.
    #[must_use]
    pub fn as_str(&self) -> String {
        match self {
            Self::Process { host, pid, run } => match run {
                Some(run) => format!("{host}:{pid}:{run}"),
                None => format!("{host}:{pid}"),
            },
            Self::Session {
                pid,
                opened_by,
                worktree,
            } => match opened_by {
                Some(by) => format!("{SESSION}:{pid}@{by}:{}", worktree.to_string_lossy()),
                None => format!("{SESSION}:{pid}:{}", worktree.to_string_lossy()),
            },
            Self::Agent { id } => format!("{AGENT}:{id}"),
            Self::ClaudeSession { session, agent } => match agent {
                Some(agent) => format!("{CLAUDE_SESSION}:{session}:{agent}"),
                None => format!("{CLAUDE_SESSION}:{session}"),
            },
            Self::Unrecognized { raw } => raw.clone(),
        }
    }

    /// What would prove this owner is still there. See [`Liveness`].
    ///
    /// An [`AgentId::Unrecognized`] id is [`Liveness::External`], **not** dead. Treating an
    /// unreadable owner as reclaimable is the one direction of error that frees a live agent's
    /// task; the other direction reports a claim a person can clear with one command
    /// (design S3.2).
    #[must_use]
    pub fn liveness(&self) -> Liveness {
        match self {
            Self::Process { host, pid, .. } => Liveness::Process {
                host: host.clone(),
                pid: *pid,
            },
            Self::Session { worktree, .. } => Liveness::Worktree(worktree.clone()),
            Self::ClaudeSession { session, .. } => Liveness::Registry {
                session: session.clone(),
            },
            Self::Agent { .. } | Self::Unrecognized { .. } => Liveness::External,
        }
    }

    /// The session worktree this owner names, if it is a session owner — as written, so possibly
    /// `~/`-relative; the caller resolves it against its own home.
    #[must_use]
    pub fn worktree(&self) -> Option<&Path> {
        match self {
            Self::Session { worktree, .. } => Some(worktree),
            _ => None,
        }
    }

    /// The Claude Code session that made this claim through an attested call, if it is one
    /// ([`AgentId::ClaudeSession`]).
    #[must_use]
    pub fn claude_session_id(&self) -> Option<&str> {
        match self {
            Self::ClaudeSession { session, .. } => Some(session),
            _ => None,
        }
    }

    /// The Claude Code session that opened this session owner's work, if recorded.
    #[must_use]
    pub fn opened_by(&self) -> Option<&str> {
        match self {
            Self::Session { opened_by, .. } => opened_by.as_deref(),
            _ => None,
        }
    }
}

/// The longest Claude Code session id jkb records.
pub const MAX_SESSION_ID_BYTES: usize = 200;

/// Whether `s` can be a Claude Code session id as jkb records one: non-empty, bounded, and only
/// `[A-Za-z0-9_-]` — THE rule, which the session registry and the notification ops apply too, and
/// which keeps an id clear of an owner's `@` and `:`.
#[must_use]
pub fn is_session_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= MAX_SESSION_ID_BYTES && s.bytes().all(is_session_id_byte)
}

/// A byte a session id may hold — the alphabet [`is_session_id`] and the hook's sanitizer share.
#[must_use]
pub const fn is_session_id_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

impl fmt::Display for AgentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.as_str())
    }
}

/// A host segment that cannot be mistaken for a shape marker or absorb a field boundary.
///
/// `:` becomes `-` (a container host like `node:1` would otherwise make the pid parse read the
/// wrong field), and a host that spells a reserved marker is suffixed rather than being allowed
/// to claim that shape's meaning.
fn sanitize_host(host: &str) -> String {
    let host = host.replace(':', "-");
    if RESERVED_HOSTS.contains(&host.as_str()) {
        format!("{host}-host")
    } else {
        host
    }
}

#[cfg(test)]
mod tests {
    use super::{AgentId, Liveness};
    use std::path::{Path, PathBuf};

    /// Every shape round-trips through the stored string, including one we cannot read.
    #[test]
    fn every_shape_round_trips() {
        let cases = [
            "host:123",
            "host:123:run-7",
            "session:99:/tmp/work/a-task",
            "session:99@0f1e-2d3c_4b:/tmp/work/a-task",
            "session:99:~/repos/jkb/.jkb/work/a-task",
            "agent:01JBX7Q4",
            "agent:cloud:run-3",
            "claude-session:569c7d04-cb2c-4fdd-9a1f-b6f962aa2386",
            "claude-session:569c7d04-cb2c-4fdd-9a1f-b6f962aa2386:a95f1d1766939d797",
            "claude-session:812",
            "claude-session:812:run-1",
            "claude-session:a b",
            "claude-session:s:a:b",
            "garbage",
            "",
        ];
        for raw in cases {
            assert_eq!(AgentId::parse(raw).as_str(), raw, "round trip of `{raw}`");
        }
    }

    #[test]
    fn a_path_with_a_colon_survives() {
        let odd = Path::new("/tmp/we:ird/work");
        let id = AgentId::session(7, None, odd);
        assert_eq!(AgentId::parse(&id.as_str()), id);
        assert_eq!(id.worktree(), Some(odd));
        let id = AgentId::session(7, Some("abc-1"), odd);
        assert_eq!(AgentId::parse(&id.as_str()), id);
        assert_eq!((id.worktree(), id.opened_by()), (Some(odd), Some("abc-1")));
    }

    /// The opening Claude session is provenance: recorded when it is a valid id, dropped when it is
    /// not (so it can never absorb a field boundary), and never the liveness basis.
    #[test]
    fn the_opening_session_is_recorded_and_never_decides_liveness() {
        let w = Path::new("/tmp/w");
        assert_eq!(
            AgentId::session(1, Some("a:b"), w).as_str(),
            "session:1:/tmp/w",
            "an id with a separator is dropped, not stored"
        );
        assert_eq!(AgentId::session(1, Some(""), w).opened_by(), None);
        let longest = "a".repeat(super::MAX_SESSION_ID_BYTES);
        assert_eq!(
            AgentId::session(1, Some(&longest), w).opened_by(),
            Some(longest.as_str()),
            "the longest id is kept"
        );
        assert_eq!(
            AgentId::session(1, Some(&format!("{longest}a")), w).opened_by(),
            None,
            "one byte longer is dropped"
        );
        assert_eq!(
            AgentId::parse("session:1@s-1:/tmp/w").liveness(),
            Liveness::Worktree(PathBuf::from("/tmp/w"))
        );
        for raw in [
            "session:1@:/tmp/w",
            "session:1@a b:/tmp/w",
            "session:x@s:/tmp/w",
        ] {
            assert!(
                matches!(AgentId::parse(raw), AgentId::Unrecognized { .. }),
                "{raw} is not a session owner"
            );
            assert_eq!(AgentId::parse(raw).as_str(), raw, "but it round-trips");
        }
    }

    /// The liveness basis is the whole point of the type: each shape declares what would prove
    /// it, and the probe at the edge matches this exhaustively.
    #[test]
    fn each_shape_declares_what_would_prove_it() {
        assert_eq!(
            AgentId::parse("host:42").liveness(),
            Liveness::Process {
                host: "host".into(),
                pid: 42
            },
            "a process is proven by its pid ON ITS OWN HOST — a pid without one names nothing"
        );
        assert_eq!(
            AgentId::parse("session:1:/tmp/w").liveness(),
            Liveness::Worktree(PathBuf::from("/tmp/w")),
            "a session is proven by its checkout, never by the pid that opened it"
        );
        assert_eq!(
            AgentId::parse("agent:abc").liveness(),
            Liveness::External,
            "nothing local can establish an external agent"
        );
    }

    /// An id we cannot read is **not** dead. Reading it as dead is the error that frees a live
    /// agent's task; reading it as unestablished holds the claim and reports it.
    #[test]
    fn an_unreadable_owner_is_unestablished_not_dead() {
        assert_eq!(AgentId::parse("garbage").liveness(), Liveness::External);
        assert_eq!(
            AgentId::parse("host:not-a-pid").liveness(),
            Liveness::External
        );
    }

    /// A host that spells a shape marker must not be able to claim that shape's meaning.
    #[test]
    fn a_reserved_host_name_cannot_impersonate_a_shape() {
        let id = AgentId::this_process("session", 5);
        assert_eq!(id.as_str(), "session-host:5");
        assert_eq!(
            id.liveness(),
            Liveness::Process {
                host: "session-host".into(),
                pid: 5
            }
        );
        let id = AgentId::this_process("node:1", 5);
        assert_eq!(
            id.as_str(),
            "node-1:5",
            "a colon in the host is neutralized"
        );
    }

    /// A claim made through an attested call is its Claude session's, and a subagent's claim is its
    /// session's too: both are proven by the registry, never by a pid.
    #[test]
    fn a_claude_session_owner_parses_and_is_proven_by_the_registry() {
        let main = AgentId::claude_session("s-1", None).expect("a session id");
        assert_eq!(main.as_str(), "claude-session:s-1");
        let sub = AgentId::claude_session("s-1", Some("a9f")).expect("a subagent id");
        assert_eq!(sub.as_str(), "claude-session:s-1:a9f");
        for id in [&main, &sub] {
            assert_eq!(&AgentId::parse(&id.as_str()), id);
            assert_eq!(id.claude_session_id(), Some("s-1"));
            assert_eq!(
                id.liveness(),
                Liveness::Registry {
                    session: "s-1".into()
                }
            );
        }
        assert_eq!(AgentId::parse("host:1").claude_session_id(), None);
    }

    /// Only an id that reads back as itself is minted, and a string stored under the head before it
    /// was reserved keeps the meaning it was stored with.
    #[test]
    fn a_claude_session_owner_never_takes_over_an_older_meaning() {
        assert_eq!(AgentId::claude_session("", None), None);
        assert_eq!(AgentId::claude_session("a:b", None), None);
        assert_eq!(AgentId::claude_session("s", Some("a b")), None);
        assert_eq!(
            AgentId::claude_session("812", None),
            None,
            "a session of only digits would read back as a pid"
        );
        assert_eq!(
            AgentId::parse("claude-session:812"),
            AgentId::Process {
                host: "claude-session".into(),
                pid: 812,
                run: None
            },
            "a host of that name, from before the head was reserved"
        );
        assert!(matches!(
            AgentId::parse("claude-session:812:run-1"),
            AgentId::Process { pid: 812, .. }
        ));
        for raw in [
            "claude-session:a b",
            "claude-session:s:a:b",
            "claude-session:",
        ] {
            assert!(
                matches!(AgentId::parse(raw), AgentId::Unrecognized { .. }),
                "{raw} is no owner jkb writes"
            );
        }
        assert_eq!(
            AgentId::this_process("claude-session", 5).as_str(),
            "claude-session-host:5",
            "a host can no longer claim the head"
        );
    }

    /// A colon inside an externally-minted id cannot re-parse as another field.
    #[test]
    fn an_agent_id_cannot_absorb_a_field_boundary() {
        let id = AgentId::agent("run:7");
        assert_eq!(id.as_str(), "agent:run-7");
        assert_eq!(AgentId::parse(&id.as_str()), id);
    }

    /// A stored agent id that already carries a colon — written by `jkb task claim --owner`, an
    /// older binary or a hand edit, none of which go through [`AgentId::agent`] — reads back in
    /// the spelling it is stored in, so a compare-and-set built from it matches the row.
    #[test]
    fn a_stored_agent_id_with_a_colon_keeps_its_spelling() {
        let id = AgentId::parse("agent:cloud:run-3");
        assert_eq!(
            id,
            AgentId::Agent {
                id: "cloud:run-3".to_owned()
            }
        );
        assert_eq!(id.as_str(), "agent:cloud:run-3");
        assert_eq!(id.liveness(), Liveness::External);
    }
}
