//! Approving a design by its changes (D53.5, "The operator reviews changes, not spans"): `jkb design
//! approve <design> --base <version>` approves every change still pending of those read at that
//! version, and `--change <handle>` approves one. Nobody names a span: a change is named by its
//! handle ([`Change::handle`]), and text no span covers is given its span by the approval itself.

use rusqlite::Connection;

use super::{
    analyse, approve, approve_change, approve_changes, crdt, design_id, invalid, load, load_base,
    slice, span_items, span_now, span_or_gone, span_over, threads, Analysed, Approver, Change,
    ChangesApproved, Crdt, Partner, Reviewer, Settled, SpanState, Version,
};
use crate::store::WriteMeta;
use crate::Result;
use jkb_types::ItemId;

impl Change {
    /// The change's handle as one token: its span (without `span:`) and its first word's Yjs id,
    /// `<span>.<client>.<clock>` — what `jkb design cat` prints and `jkb design approve --change`
    /// takes. A Yjs id never moves and is never reused, so the handle names this change whatever is
    /// approved around it, unlike a place in a list.
    #[must_use]
    pub fn handle(&self) -> String {
        handle(&self.span, &self.word)
    }
}

/// The handle of the change `word` of span `span` ([`Change::handle`]).
#[must_use]
pub fn handle(span: &str, word: &str) -> String {
    format!("{}.{word}", span.strip_prefix("span:").unwrap_or(span))
}

/// The handle of the run of new text whose first word is `word` (`<client>.<clock>`):
/// `new.<client>.<clock>`. It cannot be read as a span's handle: a minted span id is lowercase hex,
/// and `n` and `w` are not hex digits.
#[must_use]
pub fn new_text_handle(word: &str) -> String {
    format!("{NEW_TEXT}{word}")
}

/// The prefix of a new-text handle ([`new_text_handle`]).
const NEW_TEXT: &str = "new.";

/// What a change handle names ([`parse_handle`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Handle {
    /// A change to approved text: its span (`span:<id>`) and its first word's Yjs id.
    Change {
        /// The span it changes.
        span: String,
        /// Its first word's Yjs id, `<client>.<clock>`.
        word: String,
    },
    /// A run of new text no span covers: its first word's Yjs id ([`new_text_handle`]).
    NewText {
        /// Its first word's Yjs id, `<client>.<clock>`.
        word: String,
    },
}

/// What a change handle names: a span's change ([`Change::handle`]) or a run of new text
/// ([`new_text_handle`]).
///
/// # Errors
/// A token not of the shape [`handle`] or [`new_text_handle`] writes.
pub fn parse_handle(token: &str) -> Result<Handle> {
    let bad = || {
        invalid(format!(
            "`{token}` is not a change's handle — use one `jkb design cat` printed under `changes:`"
        ))
    };
    if let Some(word) = token.strip_prefix(NEW_TEXT) {
        crdt::parse_word(word).map_err(|_| bad())?;
        return Ok(Handle::NewText {
            word: word.to_owned(),
        });
    }
    let (span, word) = token.split_once('.').ok_or_else(bad)?;
    if span.is_empty()
        || !span
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
    {
        return Err(bad());
    }
    crdt::parse_word(word).map_err(|_| bad())?;
    Ok(Handle::Change {
        span: format!("span:{span}"),
        word: word.to_owned(),
    })
}

/// Approve design `uid` as the reviewer read it at `base`: the change `change` names (a handle,
/// [`Change::handle`], or a run of new text's, [`new_text_handle`], which gives the run its span as
/// below), or — with `None` — **every change still pending of those read at `base`**:
///
/// - each pending change of an approved span ([`approve_change`], a move's two halves together);
/// - each span reading PROPOSED in `base` (never approved, or its anchors moved off its words),
///   approved whole ([`approve`]);
/// - each run of text no span covers in `base`, trimmed of the whitespace at its ends, given a span
///   **naming the approver as its reviewer** and approved in the same transaction. A run of
///   whitespace alone is no change. Moved text is not such a run: its move's approval makes it a
///   span.
///
/// Each is held to the version read: refused when it is not, now, what `base` showed (an edit
/// since, or a handle whose change was edited since), so the reviewer re-reads; a change settled
/// since is passed over. Every one is approved or none is — one refusal fails the transaction.
/// Nothing left to approve answers [`Settled::Already`].
///
/// **It also confirms self-approval marks** ([`super::self_approval::confirm`]): an approver outside
/// a marked change's authors confirms the one `change` names, or — with `None` — every mark of the
/// design. A change already approved is not pending, so this is how a second approval of it lands.
///
/// # Errors
/// An unknown design, a malformed token or handle, a handle of another design's span, an approver a
/// span does not name, anything changed since `base`, or a database error.
pub fn approve_design(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    base: &str,
    change: Option<&str>,
    approver: &Approver,
) -> Result<Settled<ChangesApproved>> {
    let design = design_id(conn, uid)?;
    if let Some(token) = change {
        // A passage approved whole is marked by its span: nothing is pending under that name, so
        // the only approval it can get now is the confirmation.
        if !token.contains('.')
            && super::self_approval::marks(conn, design)?
                .iter()
                .any(|m| m.handle == token)
        {
            return with_confirmed(conn, meta, design, approver, Some(token), Settled::Already);
        }
        let (span, word) = match parse_handle(token)? {
            Handle::Change { span, word } => (span, word),
            Handle::NewText { word } => {
                let outcome = approve_new_word(conn, meta, (design, uid), base, &word, approver)?;
                return with_confirmed(conn, meta, design, approver, Some(token), outcome);
            }
        };
        let Some((_, of, of_uid)) = span_or_gone(conn, &span)? else {
            return Ok(Settled::Already);
        };
        if of != design {
            return Err(invalid(format!(
                "change {token} is a change of {of_uid}, not of {uid}"
            )));
        }
        let outcome = approve_change(conn, meta, &span, &word, base, approver)?;
        return with_confirmed(conn, meta, design, approver, Some(token), outcome);
    }
    let version = Version::parse(base)?;
    let (now, _) = load(conn, design)?;
    let read = load_base(conn, design, &version, &now)?;
    let Pending {
        changes,
        proposed,
        runs,
    } = pending(&crate::Conn::of(conn, meta), design, (&now, &read))?;
    let picks: Vec<(String, String)> = changes
        .iter()
        .map(|c| (c.span.clone(), c.word.clone()))
        .collect();
    let proposed: Vec<String> = proposed.into_iter().map(|(uid, ..)| uid).collect();

    let mut out = ChangesApproved {
        spans: Vec::new(),
        gone: Vec::new(),
        made: Vec::new(),
        confirmed: 0,
    };
    let mut touched: Vec<String> = Vec::new();
    if !picks.is_empty() {
        if let Settled::Now(done) = approve_changes(conn, meta, design, &picks, &version, approver)?
        {
            touched.extend(done.spans.into_iter().map(|v| v.uid));
            out.gone.extend(done.gone);
            out.made.extend(done.made);
        }
    }
    for span in proposed {
        // Gone since (its words all deleted), or approved since: nothing of it is left pending.
        let Some((item, d, _)) = span_or_gone(conn, &span)? else {
            continue;
        };
        if span_now(&crate::Conn::of(conn, meta), &item, d)?.state != SpanState::Proposed {
            continue;
        }
        touched.push(approve(conn, meta, &span, base, approver)?.uid);
    }
    out.made.extend(approve_new_text(
        conn,
        meta,
        (design, uid),
        (base, &read),
        &runs,
        approver,
    )?);
    touched.extend(out.made.iter().cloned());
    touched.sort();
    touched.dedup();
    for span in &touched {
        if out.gone.contains(span) {
            continue;
        }
        if let Some((item, d, _)) = span_or_gone(conn, span)? {
            out.spans
                .push(span_now(&crate::Conn::of(conn, meta), &item, d)?);
        }
    }
    out.spans.sort_by_key(|v| (!v.anchored, v.start, v.end));
    let outcome = if out.spans.is_empty() && out.gone.is_empty() && out.made.is_empty() {
        Settled::Already
    } else {
        Settled::Now(out)
    };
    with_confirmed(conn, meta, design, approver, None, outcome)
}

/// Approve the run of new text whose first word is `word`, as read at `base` ([`new_text_run`]):
/// give it a span naming the approver as its reviewer and approve it ([`approve_new_text`]). A run
/// approved or undone since answers [`Settled::Already`].
fn approve_new_word(
    conn: &Connection,
    meta: &WriteMeta,
    (design, uid): (ItemId, &str),
    base: &str,
    word: &str,
    approver: &Approver,
) -> Result<Settled<ChangesApproved>> {
    let version = Version::parse(base)?;
    let (now, _) = load(conn, design)?;
    let read = load_base(conn, design, &version, &now)?;
    let reader = crate::Conn::of(conn, meta);
    let Some(run) = new_text_run(&reader, design, (&now, &read), word)? else {
        return Ok(Settled::Already);
    };
    let made = approve_new_text(conn, meta, (design, uid), (base, &read), &[run], approver)?;
    let mut spans = Vec::new();
    for span in &made {
        if let Some((item, d, _)) = span_or_gone(conn, span)? {
            spans.push(span_now(&reader, &item, d)?);
        }
    }
    Ok(Settled::Now(ChangesApproved {
        spans,
        gone: Vec::new(),
        made,
        confirmed: 0,
    }))
}

/// The run of new text in `read` (the version read, against `now`) whose first word is `word` —
/// what a new-text handle ([`new_text_handle`]) names. `None` when it is settled: approved since
/// (a span covers all of it now) or undone (none of it is left). Refused as stale when part of it
/// was covered or removed since, and refused outright when `word` starts no run of new text in
/// `read` (a word of approved text, a word inside a run, or a made-up one).
///
/// # Errors
/// A malformed word, a word that names no new text in `read`, a run changed since, or a database
/// error.
pub(super) fn new_text_run(
    conn: &crate::Conn<'_>,
    design: ItemId,
    (now, read): (&Crdt, &Crdt),
    word: &str,
) -> Result<Option<(u32, u32)>> {
    let first = crdt::parse_word(word)?;
    let analysed = analyse(conn, design, read)?;
    let Some((start, end)) = read_runs(&analysed, read)
        .into_iter()
        .find(|(s, _)| read.ids(*s, *s + 1).first() == Some(&first))
    else {
        return Err(invalid(format!(
            "change {} names no new text in the version you read — use a handle `jkb design cat` \
             listed at that version",
            new_text_handle(word)
        )));
    };
    let ids = read.ids(start, end);
    let covered = now_covered(conn, design, now)?;
    let present = |id: &yrs::ID| now.all_present(std::slice::from_ref(id));
    if ids.iter().all(|id| covered.contains(id)) || !ids.iter().any(present) {
        return Ok(None);
    }
    if ids.iter().any(|id| covered.contains(id)) || !ids.iter().all(present) {
        return Err(crate::Error::Stale(format!(
            "the new text {:?} changed after the version you read — re-read with `jkb design \
             cat` and approve the version you read",
            slice(&read.text(), start, end)
        )));
    }
    Ok(Some((start, end)))
}

/// `outcome`, with the marks `approver` confirms ([`super::self_approval::confirm`]) counted in —
/// and a confirmation alone answered as settled now, not already.
fn with_confirmed(
    conn: &Connection,
    meta: &WriteMeta,
    design: ItemId,
    approver: &Approver,
    handle: Option<&str>,
    outcome: Settled<ChangesApproved>,
) -> Result<Settled<ChangesApproved>> {
    let confirmed = super::self_approval::confirm(conn, meta, design, approver, handle)?;
    Ok(match outcome {
        Settled::Now(mut done) => {
            done.confirmed += confirmed;
            Settled::Now(done)
        }
        Settled::Already if confirmed > 0 => Settled::Now(ChangesApproved {
            spans: Vec::new(),
            gone: Vec::new(),
            made: Vec::new(),
            confirmed,
        }),
        Settled::Already => Settled::Already,
    })
}

/// Everything pending in `read`, the version a reviewer read, as `approve_design` and
/// [`super::pushback`] both settle it — one answer, so *Approve all* and *Request changes on all*
/// cannot disagree about what "all" is.
pub(super) struct Pending {
    /// Each pending change of an approved span, as read (offsets into `read`).
    pub changes: Vec<Change>,
    /// Each span reading PROPOSED in `read`, with its range there and whether it was approved once
    /// (edited since, not new text).
    pub proposed: Vec<(String, (u32, u32), bool)>,
    /// Each run of new text no span covers in `read` ([`new_text`]).
    pub runs: Vec<(u32, u32)>,
}

/// What is pending in `read` (the version read), against `now` ([`Pending`]).
pub(super) fn pending(
    conn: &crate::Conn<'_>,
    design: ItemId,
    (now, read): (&Crdt, &Crdt),
) -> Result<Pending> {
    #[cfg(test)]
    super::cost::bump(&super::cost::PENDING);
    let analysed = analyse(conn, design, read)?;
    let changes = analysed
        .iter()
        .flat_map(|a| a.view.changes.iter().cloned())
        .collect();
    let proposed = analysed
        .iter()
        .filter(|a| {
            a.view.anchored && a.view.start < a.view.end && a.view.state == SpanState::Proposed
        })
        .map(|a| {
            (
                a.item.uid.clone(),
                (a.view.start, a.view.end),
                a.item.has_approval(),
            )
        })
        .collect();
    let runs = new_text(conn, design, &analysed, (now, read))?;
    Ok(Pending {
        changes,
        proposed,
        runs,
    })
}

/// The runs of new text in `read` (the version read): text no span covers there, less each move's
/// insertion half (its move's approval gives it a span), trimmed ([`uncovered_runs`]) — and less
/// each run a span covers now ([`now_covered`]).
fn new_text(
    conn: &Connection,
    design: ItemId,
    analysed: &[Analysed],
    (now, read): (&Crdt, &Crdt),
) -> Result<Vec<(u32, u32)>> {
    let now_covered = now_covered(conn, design, now)?;
    Ok(read_runs(analysed, read)
        .into_iter()
        .filter(|(s, e)| !read.ids(*s, *e).iter().all(|id| now_covered.contains(id)))
        .collect())
}

/// The runs of text no span covers in `read` (`analysed` is its analysis): the text less every
/// anchored span and every insertion half of a move, trimmed ([`uncovered_runs`]).
fn read_runs(analysed: &[Analysed], read: &Crdt) -> Vec<(u32, u32)> {
    let mut covered: Vec<(u32, u32)> = analysed
        .iter()
        .filter(|a| a.view.anchored)
        .map(|a| (a.view.start, a.view.end))
        .chain(
            analysed
                .iter()
                .flat_map(|a| a.partners.iter().flatten())
                .filter_map(|p| match p {
                    Partner::Uncovered(s, e, ..) => Some((*s, *e)),
                    Partner::Change(..) => None,
                }),
        )
        .collect();
    covered.sort_unstable();
    uncovered_runs(&read.text(), &covered)
}

/// The ids of every character some span covers in `now`. A run of the read covered now was given
/// its span since the read — by an approval of this same read, or a span made over it — so it is
/// settled, not new text. (Spans made after `base` are not anchored in it, which is why the read
/// alone shows the run uncovered.)
fn now_covered(
    conn: &Connection,
    design: ItemId,
    now: &Crdt,
) -> Result<std::collections::HashSet<yrs::ID>> {
    let mut covered = std::collections::HashSet::new();
    for span in span_items(conn, design)? {
        if let Some((a, b)) = now.range(&span.uid) {
            covered.extend(now.ids(a, b));
        }
    }
    Ok(covered)
}

/// Give each run of new text in `runs` (UTF-16 offsets into `read`, the version read) a span naming
/// the approver as its reviewer, and approve it — refused when the run is not, now, the characters
/// read. Answers the spans made.
fn approve_new_text(
    conn: &Connection,
    meta: &WriteMeta,
    (design, uid): (ItemId, &str),
    (base, read): (&str, &Crdt),
    runs: &[(u32, u32)],
    approver: &Approver,
) -> Result<Vec<String>> {
    let reviewer = match approver {
        Approver::Operator => Reviewer::Operator,
        Approver::Claude(_) => Reviewer::Claude,
    };
    let mut made = Vec::new();
    for &(start, end) in runs {
        let selected = read.ids(start, end);
        let words = threads::Words::Range { start, end };
        let written = span_over(conn, meta, uid, base, &words, reviewer, &approver.author())?;
        let span = written
            .span
            .ok_or_else(|| invalid("giving new text its span wrote no span"))?;
        // The approval is made at the version the span was written in, so hold it here to what was
        // read: the span covers exactly the characters `base` showed, none typed inside it since.
        let (after, _) = load(conn, design)?;
        let covers = after
            .range(&span)
            .map(|(a, b)| after.ids(a, b))
            .unwrap_or_default();
        if covers != selected {
            return Err(crate::Error::Stale(format!(
                "the new text {:?} changed after the version you read — re-read with `jkb design \
                 cat` and approve the version you read",
                slice(&read.text(), start, end)
            )));
        }
        approve(conn, meta, &span, &written.version.token(), approver)?;
        made.push(span);
    }
    Ok(made)
}

/// The runs of `text` (UTF-16 offsets) outside every range of `covered` (sorted), each trimmed of
/// the whitespace at its ends; a run of whitespace alone is dropped.
fn uncovered_runs(text: &str, covered: &[(u32, u32)]) -> Vec<(u32, u32)> {
    let len = crdt::utf16_len(text).unwrap_or(0);
    let mut gaps = Vec::new();
    let mut at = 0u32;
    for (s, e) in covered {
        if *s > at {
            gaps.push((at, *s));
        }
        at = at.max(*e);
    }
    if at < len {
        gaps.push((at, len));
    }
    gaps.into_iter()
        .filter_map(|(s, e)| {
            let run = slice(text, s, e);
            let units = |t: &str| crdt::utf16_len(t).unwrap_or(0);
            let lead = units(&run[..run.len() - run.trim_start().len()]);
            let trail = units(&run[run.trim_end().len()..]);
            let (s, e) = (s + lead, e.saturating_sub(trail));
            (s < e).then_some((s, e))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{handle, new_text_handle, parse_handle, uncovered_runs, Handle};

    #[test]
    fn a_handle_round_trips_and_refuses_anything_else() {
        let token = handle("span:18f0abc", "123.45");
        assert_eq!(token, "18f0abc.123.45");
        assert_eq!(
            parse_handle(&token).unwrap(),
            Handle::Change {
                span: "span:18f0abc".to_owned(),
                word: "123.45".to_owned()
            }
        );
        for bad in [
            "",
            "18f0abc",
            "18f0abc.123",
            "18F0.1.2",
            "x-y.1.2",
            ".1.2",
            "a.b.c",
            "new.",
            "new.x",
            "new.1",
            "new.1.x",
            "new",
        ] {
            assert!(parse_handle(bad).is_err(), "{bad:?} parsed");
        }
    }

    #[test]
    fn a_new_text_handle_round_trips_as_new_text_and_never_as_a_span() {
        let token = new_text_handle("123.45");
        assert_eq!(token, "new.123.45");
        assert_eq!(
            parse_handle(&token).unwrap(),
            Handle::NewText {
                word: "123.45".to_owned()
            }
        );
        // A span id of lowercase letters and digits is still a span's handle.
        assert!(matches!(
            parse_handle("18f0abc.1.2").unwrap(),
            Handle::Change { .. }
        ));
    }

    #[test]
    fn uncovered_runs_are_trimmed_and_whitespace_alone_is_none() {
        //           0123456789012345678
        let text = "Intro.\n\nSpan.\n\n  🦀 new. \n";
        let span = (8, 13);
        let runs = uncovered_runs(text, &[span]);
        assert_eq!(runs.len(), 2);
        assert_eq!(super::slice(text, runs[0].0, runs[0].1), "Intro.");
        assert_eq!(super::slice(text, runs[1].0, runs[1].1), "🦀 new.");
        assert!(uncovered_runs("\n \n", &[]).is_empty());
        assert!(uncovered_runs("abc", &[(0, 3)]).is_empty());
    }
}
