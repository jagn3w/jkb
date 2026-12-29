//! `jkb board` — the agent message board from the command line: post, read, list topics, and wait
//! on a channel (`jkb_core::message_board`).
//!
//! **The channel is a flag, `--channel <point>`, never `<topic>#<point>`.** The attestation hook
//! approves a line of plain `jkb` words, and a bare `#` is one of the characters it refuses to model
//! (`FATAL` in `rbac_cli.rs`), so an address spelled with `#` would have every board call deferred to
//! the session's own permission rules — a prompt in front of the operator on each post. Pinned by
//! `board_lines_with_a_channel_flag_are_approved_and_a_hash_address_is_not` in `rbac_cli.rs`.
//!
//! **A wait is woken through the message queue, and trusts only the board.** `jkb board wait` makes a
//! consumer group on the `board` topic, asks `board.check`, and between checks long-polls the group;
//! every wake-up — real, missed or forged — only makes it ask the board again.

use std::io::Read as _;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use clap::Subcommand;
use jkb_api::{Backend, ErrorCode, Request, Response};
use jkb_core::message_board::{self as board, BoardView, Checked, Post};
use serde_json::json;

/// The longest one `jkb board wait` waits: under the Bash tool's 10-minute limit and the ticket
/// backstop, so a wait is never killed mid-call. A longer wait is a loop of calls.
pub const MAX_WAIT: Duration = Duration::from_secs(9 * 60 + 30);
/// A wait's default.
pub const DEFAULT_WAIT: Duration = Duration::from_mins(9);
/// The exit status of a wait that timed out.
pub const EXIT_TIMEOUT: i32 = 3;
/// The exit status of a wait on a channel that does not exist yet.
pub const EXIT_NO_CHANNEL: i32 = 4;

#[derive(Subcommand)]
pub enum BoardCmd {
    /// Post to a task's board topic as yourself, the body read from stdin. jkb records who you are,
    /// derives the kind from your role, and holds you to the channel your binding names.
    Post {
        /// The topic: a task uid.
        topic: String,
        /// The channel: one point under discussion; `main` when left out (an advocate's or judge's
        /// own bound channel, for them).
        #[arg(long)]
        channel: Option<String>,
        /// A case's or rebuttal's option (an advocate's own, if bound), or the option a judgement
        /// recommends.
        #[arg(long)]
        option: Option<String>,
        /// A rebuttal's stance: rebuttal (the default), answer or concession.
        #[arg(long)]
        stance: Option<String>,
        /// A judge's question to one option; left out, the question is to all.
        #[arg(long)]
        to: Option<String>,
        /// A judgement's citations: every case and rebuttal of the channel, comma-separated ids.
        #[arg(long, value_delimiter = ',')]
        reads: Vec<i64>,
        /// The options this post's new channel declares, comma-separated (coordinator or operator,
        /// on the channel's creating post only).
        #[arg(long, value_delimiter = ',')]
        options: Option<Vec<String>>,
        /// The round cap this post's new channel declares (1 to 10; 3 when left out).
        #[arg(long)]
        max_rounds: Option<i64>,
        /// The kind: only the operator chooses one; anyone else's must be its role's.
        #[arg(long)]
        kind: Option<String>,
        /// Read the body from stdin (required: a post's body is never an argument).
        #[arg(long)]
        stdin: bool,
    },
    /// Read a task's board topic: one channel, or every channel.
    Read {
        /// The topic: a task uid.
        topic: String,
        /// Only this channel.
        #[arg(long)]
        channel: Option<String>,
        /// Only this kind: post, finding, case, question, rebuttal or judgement.
        #[arg(long)]
        kind: Option<String>,
        /// Only this round: `current` or a number.
        #[arg(long)]
        round: Option<String>,
        /// Only posts after this id.
        #[arg(long)]
        after: Option<i64>,
    },
    /// List the board's topics, their channels and their post counts.
    Topics {
        /// Only this task's topic.
        #[arg(long)]
        subject: Option<String>,
    },
    /// Block until a channel's condition holds, then print the posts since and where the
    /// deliberation stands. Exit 3 on timeout, 4 for a channel that does not exist yet.
    Wait {
        /// The topic: a task uid.
        topic: String,
        /// The channel.
        #[arg(long)]
        channel: String,
        /// `responses` (every expected option posted this round; the default but for an advocate),
        /// `judge` (a question or judgement newer than your own last post; an advocate's default) or
        /// `closed` (the judgement is in).
        #[arg(long)]
        until: Option<String>,
        /// Met by this many posts after the cursor instead.
        #[arg(long)]
        count: Option<usize>,
        /// The cursor: posts after this id (default: your own last post, else the round's start).
        #[arg(long)]
        after: Option<i64>,
        /// How long to wait: `<n>s`, `<n>m` or seconds (default 9m, at most 9m30s).
        #[arg(long)]
        timeout: Option<String>,
        /// How often the board is re-read when no wake-up arrives, in milliseconds.
        #[arg(long, hide = true, default_value_t = 2000)]
        poll_ms: u64,
    },
}

fn call(b: &dyn Backend, r: Request) -> Result<Response> {
    b.call(r).map_err(|e| anyhow::anyhow!("{}", e.message))
}

fn unexpected<T>(op: &str, r: &Response) -> Result<T> {
    bail!("{op}: unexpected answer {r:?}")
}

/// A topic as the CLI takes it: a task uid with no `#` — the channel is `--channel`.
fn topic_arg(topic: &str) -> Result<()> {
    if topic.contains('#') {
        bail!(
            "name the channel with --channel, not in the topic: `jkb board … {} --channel {}`",
            topic.split('#').next().unwrap_or(topic),
            topic.split('#').nth(1).unwrap_or("<point>")
        );
    }
    Ok(())
}

/// Parse a wait's `--timeout`: `<n>s`, `<n>m`, or a bare number of seconds, held to [`MAX_WAIT`].
fn parse_timeout(s: Option<&str>) -> Result<Duration> {
    let Some(s) = s else {
        return Ok(DEFAULT_WAIT);
    };
    let (digits, unit) = match s.strip_suffix('m') {
        Some(d) => (d, 60),
        None => (s.strip_suffix('s').unwrap_or(s), 1),
    };
    let n: u64 = digits
        .parse()
        .map_err(|_| anyhow::anyhow!("--timeout is `<n>s`, `<n>m` or seconds (got `{s}`)"))?;
    Ok(Duration::from_secs(n.saturating_mul(unit)).min(MAX_WAIT))
}

fn print_post(p: &Post) {
    use std::fmt::Write as _;
    let mut head = format!("#{} {}", p.id, p.kind.as_str());
    if let Some(r) = p.round {
        let _ = write!(head, " r{r}");
    }
    if let Some(o) = &p.option {
        let _ = write!(head, " option {o}");
    }
    if let Some(s) = p.stance {
        let _ = write!(head, " ({})", s.as_str());
    }
    if let Some(t) = &p.addressed_to {
        let _ = write!(head, " to {t}");
    }
    let _ = write!(
        head,
        " — {} as {}, {}",
        p.author
            .agent_type
            .as_deref()
            .unwrap_or(p.author.label.as_str()),
        p.author.role,
        p.created_at
    );
    println!("{head}");
    if !p.cites.is_empty() {
        println!(
            "  reads: [{}]",
            p.cites
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    for line in p.body.lines() {
        println!("  {line}");
    }
}

fn print_state(s: &board::RoundState) {
    println!(
        "round {}/{}: expected [{}], answered [{}]{}{}",
        s.round,
        s.max_rounds,
        s.expected.join(", "),
        s.answered.join(", "),
        if s.conceded.is_empty() {
            String::new()
        } else {
            format!(", conceded [{}]", s.conceded.join(", "))
        },
        s.closed_by
            .map(|j| format!(", closed by #{j}"))
            .unwrap_or_default()
    );
}

fn print_view(v: &BoardView) {
    if !v.exists {
        println!("{}: no posts yet", v.topic);
        return;
    }
    for c in &v.channels {
        println!("{}", c.address);
        if let Some(o) = &c.options {
            println!("options: {}", o.join(", "));
        }
        if let Some(s) = &c.state {
            print_state(s);
        }
        for p in &c.posts {
            print_post(p);
        }
        println!();
    }
}

fn print_checked(json_out: bool, c: &Checked) {
    if json_out {
        println!("{}", json!(c));
        return;
    }
    if let Some(s) = &c.state {
        print_state(s);
        let missing = s.missing();
        if !c.met && !missing.is_empty() {
            println!("not answered: {}", missing.join(", "));
        }
    }
    for p in &c.posts {
        print_post(p);
    }
}

/// The consumer group a wait long-polls: the caller's own session and agent, so two waiters never
/// share one; this process's pid when no ticket names a session.
fn wait_group(b: &dyn Backend) -> String {
    let named = match b.call(Request::RoleWhoami {}) {
        Ok(Response::WhoAmI { whoami }) => {
            whoami
                .owner
                .as_deref()
                .and_then(|o| match jkb_types::AgentId::parse(o) {
                    jkb_types::AgentId::ClaudeSession { session, agent } => {
                        Some(format!("{session}-{}", agent.as_deref().unwrap_or("main")))
                    }
                    _ => None,
                })
        }
        _ => None,
    };
    let raw = named.unwrap_or_else(|| format!("pid{}", std::process::id()));
    let safe: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '-'
            }
        })
        .take(160)
        .collect();
    format!("board-wait-{safe}")
}

/// Make the wait's group on the `board` topic from now — creating the topic with the queue's
/// defaults, as a post's first wake-up would. `false` when the queue will not have it: the wait then
/// re-reads the board on its interval alone.
fn join_wake(b: &dyn Backend, group: &str) -> bool {
    let create = || {
        b.call(Request::MqGroupCreate {
            topic: board::WAKE_TOPIC.to_owned(),
            group: group.to_owned(),
            from_start: false,
        })
    };
    match create() {
        Ok(_) => true,
        Err(e) if e.code == ErrorCode::NoSuchTopic => {
            let _ = b.call(Request::MqTopicCreate {
                topic: board::WAKE_TOPIC.to_owned(),
                spec: jkb_api::SpecInput::default(),
            });
            create().is_ok()
        }
        Err(_) => false,
    }
}

/// One wake-up interval: a long-poll of the group (the daemon holds it until a post or its wait),
/// acked so the next one waits again; then the rest of `interval`, so an in-process backend — whose
/// poll answers at once — does not spin.
fn await_wake(b: &dyn Backend, group: Option<&str>, interval: Duration, left: Duration) {
    let began = Instant::now();
    let interval = interval.min(left);
    if let Some(g) = group {
        if let Ok(Response::Messages { messages }) = b.call(Request::MqPoll {
            topic: board::WAKE_TOPIC.to_owned(),
            group: g.to_owned(),
            max: 64,
            after: None,
        }) {
            if let Some(last) = messages.last() {
                let _ = b.call(Request::MqAck {
                    topic: board::WAKE_TOPIC.to_owned(),
                    group: g.to_owned(),
                    seq: last.seq,
                });
                // Woken: ask the board now.
                return;
            }
        }
    }
    if let Some(rest) = interval.checked_sub(began.elapsed()) {
        std::thread::sleep(rest);
    }
}

/// What a wait ended with: the exit status, and the last check.
fn wait(
    b: &dyn Backend,
    ask: &Request,
    timeout: Duration,
    interval: Duration,
) -> Result<(i32, Checked)> {
    let deadline = Instant::now() + timeout;
    let group = wait_group(b);
    let joined = join_wake(b, &group).then_some(group);
    let outcome = loop {
        let checked = match b.call(ask.clone()) {
            Ok(Response::BoardChecked { checked }) => checked,
            Ok(other) => break unexpected("board.check", &other),
            Err(e) => break Err(anyhow::anyhow!("{}", e.message)),
        };
        if !checked.exists {
            break Ok((EXIT_NO_CHANNEL, checked));
        }
        if checked.met {
            break Ok((0, checked));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break Ok((EXIT_TIMEOUT, checked));
        }
        await_wake(b, joined.as_deref(), interval, left);
    };
    if let Some(g) = &joined {
        // Best-effort: `mq.compact` removes a group a crashed waiter left behind.
        let _ = b.call(Request::MqGroupDelete {
            topic: board::WAKE_TOPIC.to_owned(),
            group: g.clone(),
        });
    }
    outcome
}

/// Run a `jkb board` verb.
///
/// # Errors
/// A refused op, a malformed argument, or stdin that could not be read.
#[allow(clippy::too_many_lines)] // one arm per verb
pub fn run(b: &dyn Backend, cmd: BoardCmd, json_out: bool) -> Result<()> {
    match cmd {
        BoardCmd::Post {
            topic,
            channel,
            option,
            stance,
            to,
            reads,
            options,
            max_rounds,
            kind,
            stdin,
        } => {
            topic_arg(&topic)?;
            if !stdin {
                bail!("a post's body is read from stdin: pass --stdin");
            }
            let mut body = String::new();
            std::io::stdin().read_to_string(&mut body)?;
            let body = body.trim_end_matches('\n').to_owned();
            match call(
                b,
                Request::BoardPost {
                    topic,
                    channel,
                    body,
                    option,
                    stance,
                    to,
                    reads,
                    options,
                    max_rounds,
                    kind,
                },
            )? {
                Response::BoardPosted { posted } => {
                    if json_out {
                        println!("{}", json!(posted));
                    } else {
                        println!(
                            "post #{} ({}) in {}",
                            posted.id,
                            posted.kind.as_str(),
                            board::address(&posted.topic, &posted.channel)
                        );
                    }
                    Ok(())
                }
                other => unexpected("board.post", &other),
            }
        }
        BoardCmd::Read {
            topic,
            channel,
            kind,
            round,
            after,
        } => {
            topic_arg(&topic)?;
            match call(
                b,
                Request::BoardRead {
                    topic,
                    channel,
                    kind,
                    round,
                    after,
                },
            )? {
                Response::BoardRead { board } => {
                    if json_out {
                        println!("{}", json!(board));
                    } else {
                        print_view(&board);
                    }
                    Ok(())
                }
                other => unexpected("board.read", &other),
            }
        }
        BoardCmd::Topics { subject } => match call(b, Request::BoardTopics { subject })? {
            Response::BoardTopics { topics } => {
                if json_out {
                    println!("{}", json!(topics));
                } else if topics.is_empty() {
                    println!("no topics");
                } else {
                    for t in &topics {
                        println!("{}", t.line());
                    }
                }
                Ok(())
            }
            other => unexpected("board.topics", &other),
        },
        BoardCmd::Wait {
            topic,
            channel,
            until,
            count,
            after,
            timeout,
            poll_ms,
        } => {
            topic_arg(&topic)?;
            let timeout = parse_timeout(timeout.as_deref())?;
            let ask = Request::BoardCheck {
                topic: topic.clone(),
                channel: channel.clone(),
                until,
                count,
                after,
            };
            let (code, checked) = wait(b, &ask, timeout, Duration::from_millis(poll_ms.max(1)))?;
            let address = board::address(&topic, &channel);
            match code {
                _ if json_out => print_checked(true, &checked),
                EXIT_NO_CHANNEL => {
                    eprintln!("{address} does not exist yet: its first post creates it");
                }
                EXIT_TIMEOUT => {
                    eprintln!("timed out waiting on {address} ({})", checked.until);
                    print_checked(false, &checked);
                }
                _ => print_checked(false, &checked),
            }
            if code != 0 {
                std::process::exit(code);
            }
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wait's timeout reads as the help says, and never past the cap.
    #[test]
    fn a_wait_timeout_parses_and_is_capped() {
        assert_eq!(parse_timeout(None).unwrap(), DEFAULT_WAIT);
        assert_eq!(parse_timeout(Some("30s")).unwrap(), Duration::from_secs(30));
        assert_eq!(parse_timeout(Some("2m")).unwrap(), Duration::from_mins(2));
        assert_eq!(parse_timeout(Some("45")).unwrap(), Duration::from_secs(45));
        assert_eq!(parse_timeout(Some("60m")).unwrap(), MAX_WAIT);
        assert!(parse_timeout(Some("soon")).is_err());
    }

    /// The channel is a flag: a `#` address is refused with the spelling to use instead.
    #[test]
    fn a_hash_address_is_refused_with_the_flag_spelled() {
        let e = topic_arg("task:x--1#storage").unwrap_err().to_string();
        assert!(e.contains("--channel storage"), "{e}");
        topic_arg("task:x--1").unwrap();
    }
}
