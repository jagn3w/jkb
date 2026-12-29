//! The agent message board: posts grouped by topic, each topic made of channels (migration V061;
//! the "Investigator, advocate and judge roles for agent deliberations" design).
//!
//! **Addressing.** A task topic is named by its task's canonical uid, and every topic has a
//! [`MAIN`] channel. A sub-channel is one point under discussion, named `[a-z0-9-]{1,48}`, and is
//! argued in rounds. A topic and its channels are created by their first post: there is no create
//! op, so there is no empty-topic litter, and a binding can name a channel before it exists.
//!
//! **Who wrote a post is a fact.** [`post`] takes the [`Author`] and what the caller is [`Held`] to
//! from the API handler, which builds both from the caller's principal; no request field names an
//! author or a round. Every rule a post must pass lives here, in the one writer, rather than in each
//! client: the exact task (a subtask's topic is refused although a task scope would admit it), the
//! channel a role may post in, the kind a role writes (never chosen, save by the operator), and the
//! rounds of a deliberation.
//!
//! **Rounds are derived.** A sub-channel's current round is 1 plus the questions posted in it. Round
//! 1 takes one case per option; the judge alone opens round r+1, by a question to one option or to
//! all, up to the channel's round cap; the options it asked each answer once, with a rebuttal whose
//! stance is a rebuttal, an answer or a concession. One judgement closes the channel, and it must
//! cite every case and rebuttal of every round (`board_post_reads`).
//!
//! **Append-only, not changelogged, never reaped**, as `reviews` are: `jkb undo` does not un-happen a
//! case. A post also emits a best-effort `board.posted` wake-up on the message queue's [`WAKE_TOPIC`]
//! inside a savepoint, so a full queue never fails a post; a waiter re-reads the board after every
//! wake-up, so a missed or forged one costs at most a delay ([`check`]).

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;

use jkb_types::ItemId;

use crate::mq::{self, Draft, QueueError, TopicSpec};
use crate::roles::{self, Point, Role};
use crate::store::WriteMeta;
use crate::{item, task, Error};

/// Every topic's first channel; it has no rounds.
pub const MAIN: &str = "main";
/// The message-queue topic a post's wake-up is sent on.
pub const WAKE_TOPIC: &str = "board";
/// The wake-up's kind.
pub const WAKE_KIND: &str = "board.posted";
/// The wake-up's producer: the board itself, never a request field.
pub const PRODUCER: &str = "jkb-board";
/// How long a wake-up lives on the queue.
pub const WAKE_TTL_MS: i64 = 60 * 60 * 1000;
/// The longest body a post holds, in bytes.
pub const MAX_BODY_BYTES: usize = 65_536;
/// The longest option label, in bytes.
pub const MAX_OPTION_BYTES: usize = 64;
/// The longest channel name, in bytes.
pub const MAX_CHANNEL_BYTES: usize = 48;
/// The fewest options a channel may declare.
pub const MIN_OPTIONS: usize = 2;
/// The most options a channel may declare.
pub const MAX_OPTIONS: usize = 8;
/// A channel's round cap when its creating post declares none.
pub const DEFAULT_MAX_ROUNDS: i64 = 3;
/// The highest round cap a channel may declare.
pub const MAX_ROUNDS: i64 = 10;

/// Why a post, binding or read was refused.
#[derive(Debug, thiserror::Error)]
pub enum BoardError {
    /// The caller may not do this: the wrong task, channel, kind or round, or a judgement that skips
    /// a case.
    #[error("{0}")]
    Refused(String),
    /// A malformed field.
    #[error("{0}")]
    Invalid(String),
    /// The task names nothing.
    #[error("{0}")]
    NotFound(String),
    /// Anything else.
    #[error(transparent)]
    Core(#[from] Error),
}

impl From<rusqlite::Error> for BoardError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Core(Error::Sqlite(e))
    }
}

type Result<T> = std::result::Result<T, BoardError>;

fn refused(msg: impl Into<String>) -> BoardError {
    BoardError::Refused(msg.into())
}

fn invalid(msg: impl Into<String>) -> BoardError {
    BoardError::Invalid(msg.into())
}

/// What a post is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PostKind {
    /// A plain post: the coordinator's question and outcome, or the operator's.
    Post,
    /// An investigator's finding, in `main`.
    Finding,
    /// An advocate's round-1 argument for its option.
    Case,
    /// The judge's question, which opens the next round.
    Question,
    /// An advocate's reply to a question.
    Rebuttal,
    /// The judge's recommendation, which closes the channel.
    Judgement,
}

impl PostKind {
    /// Every kind.
    pub const ALL: &'static [Self] = &[
        Self::Post,
        Self::Finding,
        Self::Case,
        Self::Question,
        Self::Rebuttal,
        Self::Judgement,
    ];

    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Post => "post",
            Self::Finding => "finding",
            Self::Case => "case",
            Self::Question => "question",
            Self::Rebuttal => "rebuttal",
            Self::Judgement => "judgement",
        }
    }

    /// Parse a stored or requested name.
    ///
    /// # Errors
    /// [`BoardError::Invalid`] naming the kinds.
    pub fn parse(s: &str) -> Result<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|k| k.as_str() == s)
            .ok_or_else(|| {
                invalid(format!(
                    "no post kind `{s}` (kinds: {})",
                    Self::ALL
                        .iter()
                        .map(|k| k.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            })
    }

    /// The plural a summary counts it by.
    #[must_use]
    pub const fn plural(self) -> &'static str {
        match self {
            Self::Post => "posts",
            Self::Finding => "findings",
            Self::Case => "cases",
            Self::Question => "questions",
            Self::Rebuttal => "rebuttals",
            Self::Judgement => "judgements",
        }
    }
}

/// A rebuttal's stance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stance {
    /// It answers a rival.
    Rebuttal,
    /// It answers the judge.
    Answer,
    /// The other side is right on this point; final for the option.
    Concession,
}

impl Stance {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Rebuttal => "rebuttal",
            Self::Answer => "answer",
            Self::Concession => "concession",
        }
    }

    /// Parse a requested or stored stance.
    ///
    /// # Errors
    /// [`BoardError::Invalid`] naming the stances.
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "rebuttal" => Ok(Self::Rebuttal),
            "answer" => Ok(Self::Answer),
            "concession" => Ok(Self::Concession),
            _ => Err(invalid(format!(
                "no stance `{s}` (stances: rebuttal, answer, concession)"
            ))),
        }
    }
}

/// Who is posting: built by the API handler from the caller's principal, never from a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Author {
    /// The role it posts as.
    pub role: Role,
    /// The principal's label (`operator`, `grant:<id>`, `<agent_type>@<agent_id>`, `session:<id>`).
    pub label: String,
    /// The grant, when a grant token made the call.
    pub grant_id: Option<i64>,
    /// The Claude Code session a harness ticket vouched for.
    pub session: Option<String>,
    /// The subagent, as the harness reported it.
    pub agent_id: Option<String>,
    /// The subagent's type, as the harness reported it.
    pub agent_type: Option<String>,
}

impl Author {
    /// The attested subagent this is, if it is one: `(session, agent_id)`.
    fn attested(&self) -> Option<(&str, &str)> {
        Some((self.session.as_deref()?, self.agent_id.as_deref()?))
    }
}

/// What the caller is held to: its bound task (or a grant's scope) and its board point. Built by the
/// API handler from the principal and the caller's binding, never from a request.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Held {
    /// The task it is bound or scoped to.
    pub task: Option<ItemId>,
    /// Its bound channel and option.
    pub point: Point,
}

/// A post as stored and read back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Post {
    /// Its id: global across channels, so `--after <id>` is a sound cursor.
    pub id: i64,
    /// The channel's name.
    pub channel: String,
    /// What it is.
    pub kind: PostKind,
    /// Its round; none in `main`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<i64>,
    /// The option a case or rebuttal argues, or a judgement recommends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub option: Option<String>,
    /// A rebuttal's stance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stance: Option<Stance>,
    /// A question's addressee; none asks every option.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addressed_to: Option<String>,
    /// The text.
    pub body: String,
    /// Who wrote it, as jkb recorded it.
    pub author: PostAuthor,
    /// What a judgement cites: the ids of every case and rebuttal it read.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cites: Vec<i64>,
    /// When.
    pub created_at: String,
}

/// A post's recorded author.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostAuthor {
    /// The role it posted as.
    pub role: String,
    /// The principal's label.
    pub label: String,
    /// The grant, for a grant token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_id: Option<i64>,
    /// The session, for a harness ticket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The subagent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    /// The subagent's type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
}

/// Where a sub-channel's deliberation stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoundState {
    /// The current round: 1 plus the questions posted.
    pub round: i64,
    /// The channel's round cap.
    pub max_rounds: i64,
    /// The options expected to post in this round.
    pub expected: Vec<String>,
    /// The options that have posted in this round.
    pub answered: Vec<String>,
    /// The options that conceded, in any round.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub conceded: Vec<String>,
    /// The judgement that closed the channel, if one has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_by: Option<i64>,
}

impl RoundState {
    /// The expected options that have not posted in this round.
    #[must_use]
    pub fn missing(&self) -> Vec<String> {
        self.expected
            .iter()
            .filter(|o| !self.answered.contains(o))
            .cloned()
            .collect()
    }
}

/// What a post asks for: the request's fields, with nothing about who is asking.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PostAsk {
    /// The topic: a task reference.
    pub topic: String,
    /// The channel; none is the caller's bound channel, else `main`.
    pub channel: Option<String>,
    /// The text.
    pub body: String,
    /// The option.
    pub option: Option<String>,
    /// A rebuttal's stance.
    pub stance: Option<String>,
    /// A question's addressee.
    pub to: Option<String>,
    /// A judgement's citations.
    pub reads: Vec<i64>,
    /// The options a channel's creating post declares.
    pub options: Option<Vec<String>>,
    /// The round cap a channel's creating post declares.
    pub max_rounds: Option<i64>,
    /// The kind, which only the operator chooses; anyone else's must match its role's.
    pub kind: Option<String>,
}

/// What [`post`] wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Posted {
    /// The post.
    pub id: i64,
    /// Its kind.
    pub kind: PostKind,
    /// Its round, in a sub-channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<i64>,
    /// The topic.
    pub topic: String,
    /// The channel.
    pub channel: String,
    /// Whether this post created the topic.
    pub created_topic: bool,
    /// Whether this post created the channel.
    pub created_channel: bool,
}

/// Whether `name` is a task topic: every name but the prefixes later topic kinds are reserved for.
/// Only task topics exist yet; a later kind is a migration widening `board_topics.kind` and a rule
/// here naming who may post there.
#[must_use]
pub fn is_task_topic(name: &str) -> bool {
    !["repo:", "design:", "dispute:"]
        .iter()
        .any(|p| name.starts_with(p))
}

/// The address of a channel, as messages and listings spell it: `<topic>#<channel>`.
#[must_use]
pub fn address(topic: &str, channel: &str) -> String {
    format!("{topic}#{channel}")
}

/// Refuse a channel name outside `[a-z0-9-]{1,48}`.
///
/// # Errors
/// [`BoardError::Invalid`].
pub fn check_channel_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > MAX_CHANNEL_BYTES
        || !name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return Err(invalid(format!(
            "a channel name is 1 to {MAX_CHANNEL_BYTES} of `a-z`, `0-9` and `-` (got `{name}`)"
        )));
    }
    Ok(())
}

/// Refuse an option label outside `[A-Za-z0-9._-]{1,64}`.
///
/// # Errors
/// [`BoardError::Invalid`].
pub fn check_option(label: &str) -> Result<()> {
    if label.is_empty()
        || label.len() > MAX_OPTION_BYTES
        || !label
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(invalid(format!(
            "an option label is 1 to {MAX_OPTION_BYTES} of letters, digits and `._-` (got \
             `{label}`)"
        )));
    }
    Ok(())
}

/// The task a topic names: a task reference, which must name an item of kind `task`.
fn resolve_task(conn: &Connection, topic: &str) -> Result<item::ItemMeta> {
    if !is_task_topic(topic) {
        return Err(invalid(format!(
            "`{topic}` names a kind of topic that does not exist yet; only task topics do"
        )));
    }
    let id = task::resolve_ref(conn, topic)?
        .ok_or_else(|| BoardError::NotFound(format!("no task `{topic}`")))?;
    let meta =
        item::get(conn, id)?.ok_or_else(|| BoardError::NotFound(format!("no task `{topic}`")))?;
    if meta.kind != crate::nstype::tasks::KIND_TASK {
        return Err(invalid(format!(
            "`{topic}` is a {}, and a board topic is a task's",
            meta.kind
        )));
    }
    Ok(meta)
}

/// A channel as stored.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ChannelRow {
    id: i64,
    name: String,
    options: Option<Vec<String>>,
    max_rounds: i64,
}

fn topic_id(conn: &Connection, name: &str) -> Result<Option<i64>> {
    Ok(conn
        .prepare_cached("SELECT id FROM board_topics WHERE name = ?1")?
        .query_row([name], |r| r.get(0))
        .optional()?)
}

fn channel_row(conn: &Connection, topic: i64, name: &str) -> Result<Option<ChannelRow>> {
    let row = conn
        .prepare_cached(
            "SELECT id, name, options, max_rounds FROM board_channels
             WHERE topic_id = ?1 AND name = ?2",
        )?
        .query_row(params![topic, name], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })
        .optional()?;
    row.map(|(id, name, options, max_rounds)| {
        Ok(ChannelRow {
            id,
            name,
            options: options
                .map(|o| {
                    serde_json::from_str::<Vec<String>>(&o)
                        .map_err(|e| invalid(format!("a channel's stored options: {e}")))
                })
                .transpose()?,
            max_rounds,
        })
    })
    .transpose()
}

fn channels_of(conn: &Connection, topic: i64) -> Result<Vec<ChannelRow>> {
    let names: Vec<String> = conn
        .prepare_cached("SELECT name FROM board_channels WHERE topic_id = ?1 ORDER BY id")?
        .query_map([topic], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::with_capacity(names.len());
    for n in names {
        if let Some(c) = channel_row(conn, topic, &n)? {
            out.push(c);
        }
    }
    Ok(out)
}

const POST_COLUMNS: &str = "p.id, c.name, p.kind, p.round, p.option, p.stance, p.addressed_to, \
     p.body, p.author_role, p.author_label, p.grant_id, p.session, p.agent_id, p.agent_type, \
     p.created_at";

/// A post row, with its kind and stance as stored, for the caller to parse.
type RawPost = (Post, String, Option<String>);

fn post_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawPost> {
    Ok((
        Post {
            id: r.get(0)?,
            channel: r.get(1)?,
            kind: PostKind::Post,
            round: r.get(3)?,
            option: r.get(4)?,
            stance: None,
            addressed_to: r.get(6)?,
            body: r.get(7)?,
            author: PostAuthor {
                role: r.get(8)?,
                label: r.get(9)?,
                grant_id: r.get(10)?,
                session: r.get(11)?,
                agent_id: r.get(12)?,
                agent_type: r.get(13)?,
            },
            cites: Vec::new(),
            created_at: r.get(14)?,
        },
        r.get(2)?,
        r.get(5)?,
    ))
}

fn cites_of(conn: &Connection, judgement: i64) -> Result<Vec<i64>> {
    Ok(conn
        .prepare_cached(
            "SELECT cited_id FROM board_post_reads WHERE judgement_id = ?1 ORDER BY cited_id",
        )?
        .query_map([judgement], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

/// Every post of channel `channel`, oldest first, with a judgement's citations.
fn channel_posts(conn: &Connection, channel: i64) -> Result<Vec<Post>> {
    let rows: Vec<RawPost> = conn
        .prepare_cached(&format!(
            "SELECT {POST_COLUMNS} FROM board_posts p JOIN board_channels c ON c.id = p.channel_id
             WHERE p.channel_id = ?1 ORDER BY p.id"
        ))?
        .query_map([channel], post_row)?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::with_capacity(rows.len());
    for (mut p, kind, stance) in rows {
        p.kind = PostKind::parse(&kind)?;
        p.stance = stance.as_deref().map(Stance::parse).transpose()?;
        if p.kind == PostKind::Judgement {
            p.cites = cites_of(conn, p.id)?;
        }
        out.push(p);
    }
    Ok(out)
}

/// The options a channel deliberates: those it declared, else those advocates bound on it and those
/// that posted a case, sorted and each once.
fn options_of(
    conn: &Connection,
    task: ItemId,
    channel: &ChannelRow,
    posts: &[Post],
) -> Result<Vec<String>> {
    if let Some(declared) = &channel.options {
        return Ok(declared.clone());
    }
    let mut all: BTreeSet<String> = roles::bound_options(conn, task, &channel.name)?
        .into_iter()
        .collect();
    all.extend(
        posts
            .iter()
            .filter(|p| p.kind == PostKind::Case)
            .filter_map(|p| p.option.clone()),
    );
    Ok(all.into_iter().collect())
}

/// Where `channel`'s deliberation stands, from its posts.
fn state_of(
    conn: &Connection,
    task: ItemId,
    channel: &ChannelRow,
    posts: &[Post],
) -> Result<RoundState> {
    let questions: Vec<&Post> = posts
        .iter()
        .filter(|p| p.kind == PostKind::Question)
        .collect();
    let round = 1 + i64::try_from(questions.len()).unwrap_or(i64::MAX - 1);
    let conceded_before: BTreeSet<String> = posts
        .iter()
        .filter(|p| p.stance == Some(Stance::Concession) && p.round.is_some_and(|r| r < round))
        .filter_map(|p| p.option.clone())
        .collect();
    let options = options_of(conn, task, channel, posts)?;
    let expected: Vec<String> = match questions.last().map(|q| q.addressed_to.clone()) {
        None => options,
        Some(Some(to)) => {
            if conceded_before.contains(&to) {
                Vec::new()
            } else {
                vec![to]
            }
        }
        Some(None) => options
            .into_iter()
            .filter(|o| !conceded_before.contains(o))
            .collect(),
    };
    let answering = if round == 1 {
        PostKind::Case
    } else {
        PostKind::Rebuttal
    };
    let answered: BTreeSet<String> = posts
        .iter()
        .filter(|p| p.kind == answering && p.round == Some(round))
        .filter_map(|p| p.option.clone())
        .collect();
    let conceded: BTreeSet<String> = posts
        .iter()
        .filter(|p| p.stance == Some(Stance::Concession))
        .filter_map(|p| p.option.clone())
        .collect();
    Ok(RoundState {
        round,
        max_rounds: channel.max_rounds,
        expected,
        answered: answered.into_iter().collect(),
        conceded: conceded.into_iter().collect(),
        closed_by: posts
            .iter()
            .find(|p| p.kind == PostKind::Judgement)
            .map(|p| p.id),
    })
}

/// The kind a role writes in a channel at `round`, when the caller does not choose: an investigator
/// a finding, an advocate a case in round 1 and a rebuttal after, a judge a judgement when it cites
/// and otherwise a question, the coordinator and the operator a plain post. None for a role that
/// does not post.
const fn kind_for(role: Role, round: Option<i64>, cites: bool) -> Option<PostKind> {
    Some(match role {
        Role::Investigator => PostKind::Finding,
        Role::Advocate => match round {
            Some(r) if r > 1 => PostKind::Rebuttal,
            _ => PostKind::Case,
        },
        Role::Judge => {
            if cites {
                PostKind::Judgement
            } else {
                PostKind::Question
            }
        }
        Role::Coordinator | Role::Operator => PostKind::Post,
        Role::Designer | Role::Implementer | Role::Reviewer | Role::SystemicReviewer => {
            return None
        }
    })
}

/// Hold the binding an attested `role` asks for on `task` to the board's rules, and store what is
/// not bound yet ([`roles::bind_point`], first bind wins): an investigator binds no channel and no
/// option; an advocate binds a sub-channel and an option; a judge a sub-channel and no option; and
/// nobody binds `main`. A channel that exists and declared its options refuses an undeclared one.
///
/// # Errors
/// [`BoardError::Refused`] or [`BoardError::Invalid`] for a binding the rules refuse; a database
/// error.
pub fn bind(
    conn: &Connection,
    meta: &WriteMeta,
    role: Role,
    session: &str,
    agent_id: &str,
    task: ItemId,
    point: &Point,
) -> Result<()> {
    if point.channel.is_none() && point.option.is_none() {
        return Ok(());
    }
    if let Some(c) = &point.channel {
        check_channel_name(c)?;
    }
    if let Some(o) = &point.option {
        check_option(o)?;
    }
    match role {
        Role::Advocate | Role::Judge => {}
        Role::Investigator => {
            return Err(refused(
                "an investigator binds no channel or option: it posts its findings in its \
                 task's `main` channel",
            ))
        }
        _ => {
            return Err(refused(format!(
                "a {} binds no board channel or option: those are an advocate's and a judge's",
                role.as_str()
            )))
        }
    }
    if point.channel.as_deref() == Some(MAIN) {
        return Err(refused(
            "an advocate or judge binds a sub-channel, one point under discussion, never `main`",
        ));
    }
    if point.option.is_some() && role != Role::Advocate {
        return Err(refused("only an advocate binds an option"));
    }
    let bound = roles::agent_point(conn, session, agent_id)?;
    let channel = point
        .channel
        .clone()
        .or_else(|| bound.as_ref().and_then(|(_, p)| p.channel.clone()));
    if let (Some(c), Some(o)) = (&channel, &point.option) {
        refuse_undeclared(conn, task, c, o)?;
    }
    roles::bind_point(conn, meta, session, agent_id, task, point)?.map_err(BoardError::Refused)
}

/// Refuse `option` on `task`'s channel `channel` when the channel exists and declared options that do
/// not include it.
fn refuse_undeclared(conn: &Connection, task: ItemId, channel: &str, option: &str) -> Result<()> {
    let Some(uid) = item::get(conn, task)?.map(|m| m.uid) else {
        return Ok(());
    };
    let Some(topic) = topic_id(conn, &uid)? else {
        return Ok(());
    };
    if let Some(row) = channel_row(conn, topic, channel)? {
        if let Some(declared) = &row.options {
            if !declared.iter().any(|d| d == option) {
                return Err(refused(format!(
                    "option `{option}` is not one `#{channel}` declared ({})",
                    declared.join(", ")
                )));
            }
        }
    }
    Ok(())
}

fn validate_declared(options: &[String]) -> Result<()> {
    if !(MIN_OPTIONS..=MAX_OPTIONS).contains(&options.len()) {
        return Err(invalid(format!(
            "a channel declares {MIN_OPTIONS} to {MAX_OPTIONS} options (got {})",
            options.len()
        )));
    }
    let mut seen = BTreeSet::new();
    for o in options {
        check_option(o)?;
        if !seen.insert(o.as_str()) {
            return Err(invalid(format!("option `{o}` is declared twice")));
        }
    }
    Ok(())
}

/// The channel a post goes to: the one it names, else an advocate's or judge's bound one, else
/// `main`.
fn channel_for(role: Role, held: &Held, ask: &PostAsk) -> Result<String> {
    let name = match &ask.channel {
        Some(c) => c.clone(),
        None if matches!(role, Role::Advocate | Role::Judge) => {
            held.point.channel.clone().ok_or_else(|| {
                refused(format!(
                    "a {} posts in the one sub-channel it is bound to: name it (`--channel \
                     <point>`), or bind it first (`jkb role attach <uid> --channel <point>`)",
                    role.as_str()
                ))
            })?
        }
        None => MAIN.to_owned(),
    };
    check_channel_name(&name)?;
    Ok(name)
}

/// Refuse a post outside what `author` is held to: the exact task for a deliberation role (a subtask
/// is not it), the scope for anyone else held to a task, and the channel each role may post in.
fn refuse_outside(
    conn: &Connection,
    author: &Author,
    held: &Held,
    task: &item::ItemMeta,
    channel: &str,
) -> Result<()> {
    let role = author.role;
    let deliberates = role.deliberates();
    if role != Role::Operator {
        match held.task {
            Some(t) if deliberates && t != task.id => {
                return Err(refused(format!(
                    "a {} posts only in its own task's topic, and `{}` is not the task it is bound \
                     to (not even a subtask of it)",
                    role.as_str(),
                    task.uid
                )))
            }
            Some(t) if !deliberates && !roles::in_scope(conn, t, task.id)? => {
                return Err(refused(format!(
                    "`{}` is outside the task this caller is held to",
                    task.uid
                )))
            }
            None if deliberates => {
                return Err(refused(format!(
                    "a {} posts only once it is bound to its task: `jkb role attach <uid>`",
                    role.as_str()
                )))
            }
            _ => {}
        }
    }
    let is_main = channel == MAIN;
    match role {
        Role::Investigator if !is_main => Err(refused(
            "an investigator posts its findings only in its task's `main` channel",
        )),
        Role::Advocate | Role::Judge => {
            if is_main {
                return Err(refused(format!(
                    "a {} posts only in its bound sub-channel, never in `main`",
                    role.as_str()
                )));
            }
            if author.attested().is_none() {
                return Err(refused(format!(
                    "a {} posts as an attested subagent bound to its channel; this caller has no \
                     binding to hold it to one",
                    role.as_str()
                )));
            }
            match &held.point.channel {
                Some(bound) if bound != channel => Err(refused(format!(
                    "this {} is bound to `#{bound}`, and posts nowhere else",
                    role.as_str()
                ))),
                _ => Ok(()),
            }
        }
        Role::Investigator | Role::Coordinator | Role::Operator => Ok(()),
        Role::Designer | Role::Implementer | Role::Reviewer | Role::SystemicReviewer => {
            Err(refused(format!(
                "a {} does not post to the message board",
                role.as_str()
            )))
        }
    }
}

/// An advocate's option, which is its identity: the bound one, or the one its first post binds.
/// Anyone else's is what it asked.
fn option_for(author: &Author, held: &Held, ask: &PostAsk) -> Result<Option<String>> {
    if author.role != Role::Advocate {
        return Ok(ask.option.clone());
    }
    match (&held.point.option, &ask.option) {
        (Some(h), Some(a)) if h != a => Err(refused(format!(
            "this advocate is bound to option `{h}`, and argues no other (not `{a}`)"
        ))),
        (Some(h), _) => Ok(Some(h.clone())),
        (None, Some(a)) => Ok(Some(a.clone())),
        (None, None) => Err(refused(
            "an advocate argues one option: bind it (`jkb role attach <uid> --channel <point> \
             --option <label>`) or name it with --option",
        )),
    }
}

/// The topic and channel a post goes to, each created by its first post — the channel with the
/// options and round cap its creating post declares, which only the coordinator or the operator may.
fn ensure_channel(
    conn: &Connection,
    role: Role,
    task: &item::ItemMeta,
    name: &str,
    ask: &PostAsk,
) -> Result<(ChannelRow, bool, bool)> {
    let (topic, created_topic) = if let Some(id) = topic_id(conn, &task.uid)? {
        (id, false)
    } else {
        let id: i64 = conn
            .prepare_cached(
                "INSERT INTO board_topics (name, kind, subject_item_id, created_at)
                 VALUES (?1, 'task', ?2, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) RETURNING id",
            )?
            .query_row(params![task.uid, task.id.get()], |r| r.get(0))?;
        (id, true)
    };
    let existing = channel_row(conn, topic, name)?;
    if ask.options.is_some() || ask.max_rounds.is_some() {
        if !matches!(role, Role::Coordinator | Role::Operator) {
            return Err(refused(
                "only the coordinator or the operator declares a channel's options and round cap",
            ));
        }
        if name == MAIN {
            return Err(invalid("`main` has no options and no rounds"));
        }
        if existing.is_some() {
            return Err(refused(format!(
                "`#{name}` exists: its options and round cap are declared only by the post that \
                 creates it"
            )));
        }
        if let Some(o) = &ask.options {
            validate_declared(o)?;
        }
        if let Some(m) = ask.max_rounds {
            if !(1..=MAX_ROUNDS).contains(&m) {
                return Err(invalid(format!(
                    "a channel's round cap is 1 to {MAX_ROUNDS} (got {m})"
                )));
            }
        }
    }
    if let Some(c) = existing {
        return Ok((c, created_topic, false));
    }
    let options = ask
        .options
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| invalid(e.to_string()))?;
    let max_rounds = ask.max_rounds.unwrap_or(DEFAULT_MAX_ROUNDS);
    let id: i64 = conn
        .prepare_cached(
            "INSERT INTO board_channels (topic_id, name, options, max_rounds, created_at)
             VALUES (?1, ?2, ?3, ?4, strftime('%Y-%m-%dT%H:%M:%fZ', 'now')) RETURNING id",
        )?
        .query_row(params![topic, name, options, max_rounds], |r| r.get(0))?;
    Ok((
        ChannelRow {
            id,
            name: name.to_owned(),
            options: ask.options.clone(),
            max_rounds,
        },
        created_topic,
        true,
    ))
}

/// The kind of this post: the operator's choice, else its role's, which a requested kind must match.
fn kind_of(role: Role, round: Option<i64>, ask: &PostAsk) -> Result<PostKind> {
    let requested = ask.kind.as_deref().map(PostKind::parse).transpose()?;
    if let (Role::Operator, Some(k)) = (role, requested) {
        return Ok(k);
    }
    let derived = kind_for(role, round, !ask.reads.is_empty())
        .ok_or_else(|| refused(format!("a {} does not post", role.as_str())))?;
    match requested {
        Some(k) if k != derived => Err(refused(format!(
            "a {} posts a {} here, and may not choose `{}`",
            role.as_str(),
            derived.as_str(),
            k.as_str()
        ))),
        _ => Ok(derived),
    }
}

/// Refuse the fields a kind does not carry: an option off a case, rebuttal or judgement, a stance off
/// a rebuttal, an addressee off a question, citations off a judgement, and a round's kinds in `main`.
fn refuse_fields(
    kind: PostKind,
    channel: &str,
    option: Option<&String>,
    ask: &PostAsk,
) -> Result<()> {
    let rounded = matches!(
        kind,
        PostKind::Case | PostKind::Question | PostKind::Rebuttal | PostKind::Judgement
    );
    if rounded && channel == MAIN {
        return Err(refused(format!(
            "a {} belongs in a sub-channel: `main` has no rounds",
            kind.as_str()
        )));
    }
    if option.is_some()
        && !matches!(
            kind,
            PostKind::Case | PostKind::Rebuttal | PostKind::Judgement
        )
    {
        return Err(refused(format!("a {} names no option", kind.as_str())));
    }
    if ask.stance.is_some() && kind != PostKind::Rebuttal {
        return Err(refused(format!("a {} takes no stance", kind.as_str())));
    }
    if ask.to.is_some() && kind != PostKind::Question {
        return Err(refused(format!(
            "a {} is addressed to no one: only a question is",
            kind.as_str()
        )));
    }
    if !ask.reads.is_empty() && kind != PostKind::Judgement {
        return Err(refused(format!("a {} cites nothing", kind.as_str())));
    }
    Ok(())
}

/// What a post of `kind` stores beyond its fields: its round (a question's is the one it opens), a
/// rebuttal's stance, and a judgement's citations — or its refusal by the round rules.
struct Stamp {
    round: Option<i64>,
    stance: Option<Stance>,
    cites: Vec<i64>,
}

/// The rounds' rules for a post of `kind` in `channel`, whose posts so far are `posts`.
#[allow(clippy::too_many_lines, clippy::too_many_arguments)] // one arm per kind; what it reads
fn round_rules(
    conn: &Connection,
    task: ItemId,
    channel: &ChannelRow,
    posts: &[Post],
    state: &RoundState,
    kind: PostKind,
    role: Role,
    option: Option<&String>,
    ask: &PostAsk,
) -> Result<Stamp> {
    let name = &channel.name;
    let declared = channel.options.as_ref();
    let undeclared = |o: &str| declared.is_some_and(|d| !d.iter().any(|x| x == o));
    let round = (name != MAIN).then_some(state.round);
    let mut stamp = Stamp {
        round,
        stance: None,
        cites: Vec::new(),
    };
    match kind {
        PostKind::Case => {
            let Some(o) = option else {
                return Err(refused("a case names the option it argues"));
            };
            if state.round > 1 {
                return Err(refused(format!(
                    "a case is round 1's, and `#{name}` is at round {}: answer the judge's question \
                     with a rebuttal",
                    state.round
                )));
            }
            if undeclared(o) {
                return Err(refused(format!(
                    "option `{o}` is not one `#{name}` declared"
                )));
            }
            if let Some(p) = posts
                .iter()
                .find(|p| p.kind == PostKind::Case && p.option.as_ref() == Some(o))
            {
                return Err(refused(format!(
                    "option `{o}` already posted its case (#{}): one per option",
                    p.id
                )));
            }
        }
        PostKind::Question => {
            if !matches!(role, Role::Judge | Role::Operator) {
                return Err(refused("only the judge opens a round"));
            }
            if state.round >= channel.max_rounds {
                return Err(refused(format!(
                    "round cap {} reached: rule",
                    channel.max_rounds
                )));
            }
            if let Some(to) = &ask.to {
                let known = options_of(conn, task, channel, posts)?;
                if undeclared(to) || (declared.is_none() && !known.contains(to)) {
                    return Err(refused(format!(
                        "option `{to}` is not one `#{name}` deliberates"
                    )));
                }
                if state.conceded.contains(to) {
                    return Err(refused(format!(
                        "option `{to}` conceded, and is asked nothing more"
                    )));
                }
            }
            stamp.round = Some(state.round + 1);
        }
        PostKind::Rebuttal => {
            let Some(o) = option else {
                return Err(refused("a rebuttal names the option it argues"));
            };
            if state.round < 2 {
                return Err(refused(
                    "round 1 takes a case: a rebuttal answers a judge's question",
                ));
            }
            if undeclared(o) {
                return Err(refused(format!(
                    "option `{o}` is not one `#{name}` declared"
                )));
            }
            if let Some(to) = posts
                .iter()
                .rev()
                .find(|p| p.kind == PostKind::Question)
                .and_then(|q| q.addressed_to.clone())
            {
                if to != *o {
                    return Err(refused(format!(
                        "round {}'s question is to option `{to}`, not `{o}`",
                        state.round
                    )));
                }
            }
            if posts.iter().any(|p| {
                p.stance == Some(Stance::Concession)
                    && p.option.as_ref() == Some(o)
                    && p.round.is_some_and(|r| r < state.round)
            }) {
                return Err(refused(format!("option `{o}` conceded: its side is done")));
            }
            if let Some(p) = posts.iter().find(|p| {
                p.kind == PostKind::Rebuttal
                    && p.option.as_ref() == Some(o)
                    && p.round == Some(state.round)
            }) {
                return Err(refused(format!(
                    "option `{o}` already answered round {} (#{}): one per option per round",
                    state.round, p.id
                )));
            }
            stamp.stance = Some(
                ask.stance
                    .as_deref()
                    .map(Stance::parse)
                    .transpose()?
                    .unwrap_or(Stance::Rebuttal),
            );
        }
        PostKind::Judgement => {
            if ask.reads.is_empty() {
                return Err(refused(
                    "a judgement cites every case and rebuttal it weighed (`--reads <id>,…`)",
                ));
            }
            let citable: BTreeMap<i64, &Post> = posts
                .iter()
                .filter(|p| matches!(p.kind, PostKind::Case | PostKind::Rebuttal))
                .map(|p| (p.id, p))
                .collect();
            let asked: BTreeSet<i64> = ask.reads.iter().copied().collect();
            if let Some(id) = asked.iter().find(|id| !citable.contains_key(id)) {
                return Err(refused(format!(
                    "judgement refused: #{id} is not a case or rebuttal of `#{name}`"
                )));
            }
            if let Some((id, p)) = citable.iter().find(|(id, _)| !asked.contains(id)) {
                return Err(refused(format!(
                    "judgement refused: it does not cite #{id} ({}, option {})",
                    p.kind.as_str(),
                    p.option.as_deref().unwrap_or("?")
                )));
            }
            if let Some(o) = option {
                if !posts
                    .iter()
                    .any(|p| p.kind == PostKind::Case && p.option.as_ref() == Some(o))
                {
                    return Err(refused(format!(
                        "judgement refused: option `{o}` posted no case to recommend"
                    )));
                }
            }
            stamp.cites = asked.into_iter().collect();
        }
        PostKind::Post | PostKind::Finding => {}
    }
    Ok(stamp)
}

/// Post to the board as `author`, held to `held`, and answer what was written. The only writer of a
/// post: every rule in the module doc is held here.
///
/// # Errors
/// [`BoardError::Refused`] for a post the rules refuse, [`BoardError::Invalid`] for a malformed one,
/// [`BoardError::NotFound`] for a topic naming no task; a database error.
#[allow(clippy::too_many_lines)] // the rules in the order a post must pass them, then its rows
pub fn post(
    conn: &Connection,
    meta: &WriteMeta,
    author: &Author,
    held: &Held,
    ask: &PostAsk,
    now: i64,
) -> Result<Posted> {
    let role = author.role;
    if ask.body.is_empty() || ask.body.len() > MAX_BODY_BYTES {
        return Err(invalid(format!(
            "a post's body is 1 to {MAX_BODY_BYTES} bytes (got {})",
            ask.body.len()
        )));
    }
    for o in ask.option.iter().chain(ask.to.iter()) {
        check_option(o)?;
    }
    if let Some(s) = &ask.stance {
        Stance::parse(s)?;
    }
    let channel_name = channel_for(role, held, ask)?;
    let task = resolve_task(conn, &ask.topic)?;
    refuse_outside(conn, author, held, &task, &channel_name)?;
    let option = option_for(author, held, ask)?;
    let (channel, created_topic, created_channel) =
        ensure_channel(conn, role, &task, &channel_name, ask)?;
    let posts = channel_posts(conn, channel.id)?;
    let state = state_of(conn, task.id, &channel, &posts)?;
    let kind = kind_of(role, (channel_name != MAIN).then_some(state.round), ask)?;
    if let Some(j) = state.closed_by {
        if !(kind == PostKind::Post && matches!(role, Role::Coordinator | Role::Operator)) {
            return Err(refused(format!(
                "`#{channel_name}` is closed by judgement #{j}: only the coordinator's or the \
                 operator's post, for the outcome, is accepted; deliberate again in a new channel"
            )));
        }
    }
    refuse_fields(kind, &channel_name, option.as_ref(), ask)?;
    let stamp = round_rules(
        conn,
        task.id,
        &channel,
        &posts,
        &state,
        kind,
        role,
        option.as_ref(),
        ask,
    )?;
    // Store what this post binds: an attested advocate's or judge's channel, and an advocate's
    // option, each where it is not bound yet. In this transaction, so a refused post binds nothing.
    if let (Some((session, agent)), true) = (
        author.attested(),
        matches!(role, Role::Advocate | Role::Judge),
    ) {
        let point = Point {
            channel: held.point.channel.is_none().then(|| channel_name.clone()),
            option: if role == Role::Advocate && held.point.option.is_none() {
                option.clone()
            } else {
                None
            },
        };
        bind(conn, meta, role, session, agent, task.id, &point)?;
    }
    let id: i64 = conn
        .prepare_cached(
            "INSERT INTO board_posts
                 (channel_id, kind, round, option, stance, addressed_to, body, author_role,
                  author_label, grant_id, session, agent_id, agent_type, txn_id, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                     strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))
             RETURNING id",
        )?
        .query_row(
            params![
                channel.id,
                kind.as_str(),
                stamp.round,
                option,
                stamp.stance.map(Stance::as_str),
                if kind == PostKind::Question {
                    ask.to.as_deref()
                } else {
                    None
                },
                ask.body,
                role.as_str(),
                author.label,
                author.grant_id,
                author.session,
                author.agent_id,
                author.agent_type,
                meta.txn_id,
            ],
            |r| r.get(0),
        )?;
    for cited in &stamp.cites {
        conn.prepare_cached(
            "INSERT INTO board_post_reads (judgement_id, cited_id) VALUES (?1, ?2)",
        )?
        .execute(params![id, cited])?;
    }
    wake(
        conn,
        meta,
        &address(&task.uid, &channel_name),
        id,
        kind,
        stamp.round,
        now,
    );
    Ok(Posted {
        id,
        kind,
        round: stamp.round,
        topic: task.uid,
        channel: channel_name,
        created_topic,
        created_channel,
    })
}

/// Send the `board.posted` wake-up for post `id` on [`WAKE_TOPIC`], creating the topic with the
/// queue's defaults on its first use — inside a savepoint, so that ANY queue error (a full topic, a
/// conflicting spec) is rolled back alone and the post still commits. Best-effort by design: a waiter
/// re-reads the board after each wake-up and after each poll interval, so a lost one only delays it.
fn wake(
    conn: &Connection,
    meta: &WriteMeta,
    address: &str,
    id: i64,
    kind: PostKind,
    round: Option<i64>,
    now: i64,
) {
    if conn.execute_batch("SAVEPOINT board_wake").is_err() {
        return;
    }
    let draft = Draft {
        key: address.to_owned(),
        kind: WAKE_KIND.to_owned(),
        payload: json!({ "post": id, "kind": kind.as_str(), "round": round }),
        ttl_ms: Some(WAKE_TTL_MS),
        producer: PRODUCER.to_owned(),
    };
    let sent = match mq::send(conn, meta, WAKE_TOPIC, &draft, now) {
        Err(Error::Queue(QueueError::NoSuchTopic(_))) => {
            mq::topic_create(conn, meta, WAKE_TOPIC, &TopicSpec::default(), now)
                .and_then(|_| mq::send(conn, meta, WAKE_TOPIC, &draft, now))
        }
        other => other,
    };
    let end = if sent.is_ok() {
        "RELEASE board_wake"
    } else {
        "ROLLBACK TO board_wake; RELEASE board_wake"
    };
    // A savepoint that will not close leaves the post's own transaction to decide: the writer's
    // commit or rollback ends it either way.
    let _ = conn.execute_batch(end);
}

/// Which round a read selects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoundSel {
    /// The channel's current round.
    Current,
    /// This round.
    Number(i64),
}

impl RoundSel {
    /// Parse `current` or a round number.
    ///
    /// # Errors
    /// [`BoardError::Invalid`].
    pub fn parse(s: &str) -> Result<Self> {
        if s == "current" {
            return Ok(Self::Current);
        }
        s.parse::<i64>()
            .ok()
            .filter(|n| *n >= 1)
            .map(Self::Number)
            .ok_or_else(|| {
                invalid(format!(
                    "a round is `current` or a number from 1 (got `{s}`)"
                ))
            })
    }
}

/// What a read keeps.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadFilter {
    /// Only this kind.
    pub kind: Option<PostKind>,
    /// Only this round (a sub-channel's).
    pub round: Option<RoundSel>,
    /// Only posts after this id.
    pub after: Option<i64>,
}

/// One channel, as a read answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelView {
    /// Its name.
    pub name: String,
    /// `<topic>#<name>`.
    pub address: String,
    /// The options it declared.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<String>>,
    /// Its round cap.
    pub max_rounds: i64,
    /// Where its deliberation stands; none for `main`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<RoundState>,
    /// Its posts the filter kept, oldest first.
    pub posts: Vec<Post>,
}

/// A topic, as a read answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardView {
    /// The topic's name: the task's uid.
    pub topic: String,
    /// Whether the topic exists yet (its first post makes it).
    pub exists: bool,
    /// Its channels the read named, in creation order.
    pub channels: Vec<ChannelView>,
}

fn view_of(
    conn: &Connection,
    task: ItemId,
    topic: &str,
    channel: &ChannelRow,
    filter: &ReadFilter,
) -> Result<ChannelView> {
    let posts = channel_posts(conn, channel.id)?;
    let state = if channel.name == MAIN {
        None
    } else {
        Some(state_of(conn, task, channel, &posts)?)
    };
    let round = match filter.round {
        Some(RoundSel::Current) => Some(state.as_ref().map_or(1, |s| s.round)),
        Some(RoundSel::Number(n)) => Some(n),
        None => None,
    };
    let posts = posts
        .into_iter()
        .filter(|p| filter.kind.is_none_or(|k| p.kind == k))
        .filter(|p| round.is_none_or(|r| p.round == Some(r)))
        .filter(|p| filter.after.is_none_or(|a| p.id > a))
        .collect();
    Ok(ChannelView {
        name: channel.name.clone(),
        address: address(topic, &channel.name),
        options: channel.options.clone(),
        max_rounds: channel.max_rounds,
        state,
        posts,
    })
}

/// Read `topic` — one channel when `channel` names one, else every channel — keeping what `filter`
/// keeps. A task with no topic yet, or a channel not created yet, reads as empty.
///
/// # Errors
/// [`BoardError::NotFound`] for a topic naming no task; [`BoardError::Invalid`]; a database error.
pub fn read(
    conn: &Connection,
    topic: &str,
    channel: Option<&str>,
    filter: &ReadFilter,
) -> Result<BoardView> {
    if let Some(c) = channel {
        check_channel_name(c)?;
    }
    let task = resolve_task(conn, topic)?;
    let Some(topic_id) = topic_id(conn, &task.uid)? else {
        return Ok(BoardView {
            topic: task.uid,
            exists: false,
            channels: Vec::new(),
        });
    };
    let rows = match channel {
        Some(c) => channel_row(conn, topic_id, c)?.into_iter().collect(),
        None => channels_of(conn, topic_id)?,
    };
    let mut channels = Vec::with_capacity(rows.len());
    for row in &rows {
        channels.push(view_of(conn, task.id, &task.uid, row, filter)?);
    }
    Ok(BoardView {
        topic: task.uid,
        exists: true,
        channels,
    })
}

/// One channel in a listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelSummary {
    /// Its name.
    pub name: String,
    /// Its posts, by kind (plural names: `cases`, `findings`, …).
    pub counts: BTreeMap<String, i64>,
    /// Its current round; none for `main`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub round: Option<i64>,
    /// Its round cap.
    pub max_rounds: i64,
    /// The judgement that closed it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_by: Option<i64>,
    /// The option that judgement recommends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommends: Option<String>,
}

/// One topic in a listing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopicSummary {
    /// Its name.
    pub name: String,
    /// Its kind (`task`).
    pub kind: String,
    /// The task's uid, for a task topic.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// Its channels, in creation order.
    pub channels: Vec<ChannelSummary>,
}

impl TopicSummary {
    /// The one line `jkb task show` prints: each channel's counts, round and whether it is open.
    #[must_use]
    pub fn line(&self) -> String {
        let parts: Vec<String> = self
            .channels
            .iter()
            .map(|c| {
                let mut words = Vec::new();
                if let Some(r) = c.round {
                    words.push(format!("round {r}/{}", c.max_rounds));
                }
                let counts: Vec<String> = PostKind::ALL
                    .iter()
                    .filter_map(|k| {
                        let n = *c.counts.get(k.plural())?;
                        Some(if n == 1 {
                            format!("1 {}", k.as_str())
                        } else {
                            format!("{n} {}", k.plural())
                        })
                    })
                    .collect();
                if !counts.is_empty() {
                    words.push(counts.join(", "));
                }
                if c.round.is_some() {
                    words.push(match (c.closed_by, &c.recommends) {
                        (Some(j), Some(o)) => format!("closed (#{j} recommends {o})"),
                        (Some(j), None) => format!("closed (#{j})"),
                        (None, _) => "open".to_owned(),
                    });
                }
                if words.is_empty() {
                    format!("#{}", c.name)
                } else {
                    format!("#{} {}", c.name, words.join(", "))
                }
            })
            .collect();
        format!("{} — {}", self.name, parts.join("; "))
    }
}

fn summary_of(
    conn: &Connection,
    id: i64,
    name: String,
    subject: Option<i64>,
) -> Result<TopicSummary> {
    let mut channels = Vec::new();
    for row in channels_of(conn, id)? {
        let posts = channel_posts(conn, row.id)?;
        let mut counts = BTreeMap::new();
        for p in &posts {
            *counts.entry(p.kind.plural().to_owned()).or_insert(0) += 1;
        }
        let round = (row.name != MAIN).then(|| {
            1 + i64::try_from(
                posts
                    .iter()
                    .filter(|p| p.kind == PostKind::Question)
                    .count(),
            )
            .unwrap_or(0)
        });
        let judgement = posts.iter().find(|p| p.kind == PostKind::Judgement);
        channels.push(ChannelSummary {
            name: row.name.clone(),
            counts,
            round,
            max_rounds: row.max_rounds,
            closed_by: judgement.map(|j| j.id),
            recommends: judgement.and_then(|j| j.option.clone()),
        });
    }
    let subject = match subject {
        Some(s) => item::get(conn, ItemId::new(s))?.map(|m| m.uid),
        None => None,
    };
    Ok(TopicSummary {
        name,
        kind: "task".to_owned(),
        subject,
        channels,
    })
}

/// Every topic — only `subject`'s when given — with its channels and their counts.
///
/// # Errors
/// A database error.
pub fn topics(conn: &Connection, subject: Option<ItemId>) -> Result<Vec<TopicSummary>> {
    let rows: Vec<(i64, String, Option<i64>)> = conn
        .prepare_cached(
            "SELECT id, name, subject_item_id FROM board_topics
             WHERE ?1 IS NULL OR subject_item_id = ?1 ORDER BY id",
        )?
        .query_map([subject.map(ItemId::get)], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let mut out = Vec::with_capacity(rows.len());
    for (id, name, subj) in rows {
        out.push(summary_of(conn, id, name, subj)?);
    }
    Ok(out)
}

/// `task`'s topic, summarized, if it has one: the `board:` line of `jkb task show`.
///
/// # Errors
/// A database error.
pub fn task_summary(conn: &Connection, task: ItemId) -> Result<Option<TopicSummary>> {
    Ok(topics(conn, Some(task))?.into_iter().next())
}

/// What `jkb board wait` waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Until {
    /// Every option expected in the current round has posted in it (or the channel closed).
    Responses,
    /// A question or judgement newer than the caller's own latest post in the channel.
    Judge,
    /// The channel has its judgement.
    Closed,
}

impl Until {
    /// The name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Responses => "responses",
            Self::Judge => "judge",
            Self::Closed => "closed",
        }
    }

    /// Parse a name.
    ///
    /// # Errors
    /// [`BoardError::Invalid`].
    pub fn parse(s: &str) -> Result<Self> {
        match s {
            "responses" => Ok(Self::Responses),
            "judge" => Ok(Self::Judge),
            "closed" => Ok(Self::Closed),
            _ => Err(invalid(format!(
                "no wait condition `{s}` (conditions: responses, judge, closed)"
            ))),
        }
    }

    /// A role's default: an advocate waits for the judge, everyone else for the responses.
    #[must_use]
    pub const fn default_for(role: Role) -> Self {
        match role {
            Role::Advocate => Self::Judge,
            _ => Self::Responses,
        }
    }
}

/// What a wait asks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckAsk {
    /// The condition; none is the caller's role's default.
    pub until: Option<Until>,
    /// Met by this many posts after `after` instead.
    pub count: Option<usize>,
    /// Posts after this id; none is the caller's own latest post in the channel, else the start of
    /// the current round.
    pub after: Option<i64>,
}

/// What [`check`] found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checked {
    /// Whether the channel exists yet.
    pub exists: bool,
    /// Whether the condition holds.
    pub met: bool,
    /// The condition asked (`responses`, `judge`, `closed`, or `count`).
    pub until: String,
    /// The cursor the posts are after.
    pub after: i64,
    /// Where the deliberation stands; none for `main` or a channel not created yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<RoundState>,
    /// The posts after the cursor.
    pub posts: Vec<Post>,
}

/// Whether the wait condition `ask` holds on `topic`'s channel `channel`, for a caller labelled
/// `caller` holding `role` — evaluated here rather than in each client, so it can use the caller's
/// own posts. Reads the board alone: a wake-up on the queue is only a reason to ask again.
///
/// # Errors
/// [`BoardError::NotFound`] for a topic naming no task; [`BoardError::Invalid`]; a database error.
pub fn check(
    conn: &Connection,
    topic: &str,
    channel: &str,
    ask: &CheckAsk,
    caller: &str,
    role: Role,
) -> Result<Checked> {
    check_channel_name(channel)?;
    let task = resolve_task(conn, topic)?;
    let until = ask.until.unwrap_or_else(|| Until::default_for(role));
    let until_name = if ask.count.is_some() {
        "count".to_owned()
    } else {
        until.as_str().to_owned()
    };
    let row = match topic_id(conn, &task.uid)? {
        Some(t) => channel_row(conn, t, channel)?,
        None => None,
    };
    let Some(row) = row else {
        return Ok(Checked {
            exists: false,
            met: false,
            until: until_name,
            after: ask.after.unwrap_or(0),
            state: None,
            posts: Vec::new(),
        });
    };
    let posts = channel_posts(conn, row.id)?;
    let state = if row.name == MAIN {
        None
    } else {
        Some(state_of(conn, task.id, &row, &posts)?)
    };
    let mine = posts
        .iter()
        .filter(|p| p.author.label == caller)
        .map(|p| p.id)
        .max();
    let after = ask.after.or(mine).unwrap_or_else(|| {
        // The start of the current round: just before the question that opened it.
        posts
            .iter()
            .rev()
            .find(|p| p.kind == PostKind::Question)
            .map_or(0, |q| q.id - 1)
    });
    let newer: Vec<Post> = posts.iter().filter(|p| p.id > after).cloned().collect();
    let met = if let Some(n) = ask.count {
        newer.len() >= n
    } else {
        match until {
            Until::Responses => state
                .as_ref()
                .is_some_and(|s| s.closed_by.is_some() || s.missing().is_empty()),
            Until::Judge => {
                let since = mine.unwrap_or(0);
                posts.iter().any(|p| {
                    p.id > since && matches!(p.kind, PostKind::Question | PostKind::Judgement)
                })
            }
            Until::Closed => state.as_ref().is_some_and(|s| s.closed_by.is_some()),
        }
    };
    Ok(Checked {
        exists: true,
        met,
        until: until_name,
        after,
        state,
        posts: newer,
    })
}
