//! Pushing back on a change (D53.5, "Pushing back on a change is a comment, not a revert"): besides
//! approving it, a reviewer may **request changes** — the text is left exactly as written and stays
//! pending, and a comment thread holding the reviewer's note starts on it in the same write — or
//! **undo** it — an ordinary text write back to the approved words, or for new text its removal,
//! the note (if any) becoming a thread on the restored words or beside the place the words left.
//!
//! A change is named as the other change ops name it: a change to approved text by its span and
//! first word ([`Target::Change`]), new text no approval covers by its UTF-16 range in the version
//! read ([`Target::NewText`]) or by its handle's word ([`Target::NewWord`]). *Request changes on all* starts a thread on everything
//! [`super::approve_design`] would approve from the same read, in one transaction, or none.

use rusqlite::Connection;
use yrs::Text as _;

use jkb_types::ItemId;

use super::by_change::{new_text_run, pending, Pending};
use super::{
    analyse, authorship, before_write, commit, crdt, design_id, find_change, invalid, load,
    load_base, resolve_picks, sent_back, span_or_gone, threads, Author, Change, Crdt, Settled,
    SpanState, Version, Write, Written,
};
use crate::store::WriteMeta;
use crate::Result;

/// What a request for changes says when the reviewer wrote no note: a thread needs a first comment.
pub const NO_NOTE: &str = "Changes requested.";

/// A change a reviewer pushes back on, as read at a version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A pending change to approved text: its span and first word (its handle's halves).
    Change {
        /// The span it changes.
        span: String,
        /// Its first word's Yjs id.
        word: String,
    },
    /// New text no approval covers: UTF-16 `[start, end)` in the version read.
    NewText {
        /// Start.
        start: u32,
        /// End.
        end: u32,
    },
    /// A run of new text no span covers, by its handle ([`super::new_text_handle`]): its first
    /// word's Yjs id, resolved against the version read ([`new_text_run`]).
    NewWord {
        /// Its first word's Yjs id, `<client>.<clock>`.
        word: String,
    },
}

/// What an undo did: the text write, and the thread its note started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Undone {
    /// The design.
    pub design: String,
    /// The text write.
    pub written: Written,
    /// The thread the note started, when there was a note.
    pub thread: Option<String>,
}

/// The note, trimmed, or `None` when there is none to say.
fn note_of(note: Option<&str>) -> Option<&str> {
    note.map(str::trim).filter(|n| !n.is_empty())
}

/// The span `span` names, held to design `design` (`uid`): `None` when it is gone — its change
/// settled with it.
fn span_of(conn: &Connection, span: &str, design: ItemId, uid: &str) -> Result<Option<()>> {
    let Some((_, of, of_uid)) = span_or_gone(conn, span)? else {
        return Ok(None);
    };
    if of != design {
        return Err(invalid(format!(
            "that change is a change of {of_uid}, not of {uid}"
        )));
    }
    Ok(Some(()))
}

/// The words beside UTF-16 offset `at` of `text` — the word before it, or at the very start the
/// word after — which a thread on a removal anchors to, since the removed words are not in the text.
///
/// # Errors
/// A text with no word to anchor to.
pub(super) fn beside(text: &str, at: u32) -> Result<(u32, u32)> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let space = |u: u16| char::from_u32(u32::from(u)).is_some_and(char::is_whitespace);
    let at = usize::try_from(at).unwrap_or(usize::MAX).min(units.len());
    let to_u32 = |n: usize| u32::try_from(n).map_err(|_| invalid("the text is too long"));
    let mut i = at;
    while i > 0 && space(units[i - 1]) {
        i -= 1;
    }
    if i > 0 {
        let end = i;
        while i > 0 && !space(units[i - 1]) {
            i -= 1;
        }
        return Ok((to_u32(i)?, to_u32(end)?));
    }
    let mut j = at;
    while j < units.len() && space(units[j]) {
        j += 1;
    }
    let start = j;
    while j < units.len() && !space(units[j]) {
        j += 1;
    }
    if j > start {
        return Ok((to_u32(start)?, to_u32(j)?));
    }
    Err(invalid(
        "there are no words left in the design to put the note beside",
    ))
}

/// Where a thread on `change` (offsets into `text`) goes: on its added words, or beside the place
/// a removal alone took its words from.
fn on_change(text: &str, change: &Change) -> Result<(u32, u32)> {
    if change.end > change.start {
        Ok((change.start, change.end))
    } else {
        beside(text, change.start)
    }
}

/// `[start, end)` of `read`, held to being new text: a selection of that version touching no
/// approved words. With `strict`, it touches no span that was ever approved either (an undo deletes
/// it, and deleting once-approved words would be a removal to review, not new text taken back).
fn new_text_in(
    conn: &crate::Conn<'_>,
    design: ItemId,
    read: &Crdt,
    (start, end): (u32, u32),
    strict: bool,
) -> Result<(u32, u32)> {
    let range = threads::Words::Range { start, end }.resolve(&read.text())?;
    for a in analyse(conn, design, read)? {
        if !a.view.anchored || a.view.start >= a.view.end {
            continue;
        }
        let approved = a.view.state != SpanState::Proposed || (strict && a.item.has_approval());
        if approved && a.view.start < range.1 && range.0 < a.view.end {
            return Err(invalid(
                "those words are approved text, not new text — push back on its changes instead",
            ));
        }
    }
    Ok(range)
}

/// The UTF-16 range in `read` a new-text target names: a [`Target::NewText`]'s own range, or the
/// run a [`Target::NewWord`] starts ([`new_text_run`]) — `None` when that run is settled since.
fn new_range(
    conn: &crate::Conn<'_>,
    design: ItemId,
    (now, read): (&Crdt, &Crdt),
    target: &Target,
) -> Result<Option<(u32, u32)>> {
    match target {
        Target::NewText { start, end } => Ok(Some((*start, *end))),
        Target::NewWord { word } => new_text_run(conn, design, (now, read), word),
        Target::Change { .. } => Err(invalid("a change to approved text is not new text")),
    }
}

/// Whether `[s, e)` of `read` is in the text now: all of it (`Some(true)`), none of it — removed
/// since, so nothing is left to push back on (`Some(false)`) — or part, which is refused.
fn still_there(read: &Crdt, now: &Crdt, (s, e): (u32, u32)) -> Result<bool> {
    let ids = read.ids(s, e);
    if now.all_present(&ids) {
        return Ok(true);
    }
    if ids
        .iter()
        .all(|id| !now.all_present(std::slice::from_ref(id)))
    {
        return Ok(false);
    }
    Err(crate::Error::Stale(
        "the text was edited after the version you read — re-read with `jkb design cat` and \
         review the version you read"
            .to_owned(),
    ))
}

/// **Request changes** on design `uid` as read at `base`: on `target`, or with `None` on every
/// change still pending of those read — each change to approved text, each passage reading
/// PROPOSED, each run of new text, as [`super::approve_design`] counts them. The text is left as
/// written; one comment thread per change starts on it, by `by`, holding `note` (or [`NO_NOTE`]),
/// all in this one transaction. A change edited since the read refuses the whole request; one
/// settled since is passed over. Answers the threads started, or [`Settled::Already`] when nothing
/// read is pending any more.
///
/// # Errors
/// An unknown design, a malformed token, a change of another design, a range that is not new text,
/// anything changed since `base`, or a database error.
pub fn request_changes(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    base: &str,
    target: Option<&Target>,
    note: Option<&str>,
    by: &str,
) -> Result<Settled<Vec<String>>> {
    let reader = crate::Conn::of(conn, meta);
    let design = design_id(conn, uid)?;
    let version = Version::parse(base)?;
    let (now, _) = load(conn, design)?;
    let read = load_base(conn, design, &version, &now)?;
    let text = read.text();
    let note = note_of(note).unwrap_or(NO_NOTE);
    let mut ranges: Vec<(u32, u32)> = Vec::new();
    match target {
        Some(Target::Change { span, word }) => {
            crdt::parse_word(word)?;
            if span_of(conn, span, design, uid)?.is_none() {
                return Ok(Settled::Already);
            }
            let now_analysed = analyse(&reader, design, &now)?;
            let read_analysed = analyse(&reader, design, &read)?;
            let (chosen, _) = resolve_picks(
                conn,
                &[(span.clone(), word.clone())],
                (&now_analysed, &now),
                (&read_analysed, &read),
            )?;
            if chosen.is_empty() {
                return Ok(Settled::Already);
            }
            let (i, k) = find_change(&read_analysed, span, word)
                .ok_or_else(|| invalid("the change is not in the version you read"))?;
            ranges.push(on_change(&text, &read_analysed[i].view.changes[k])?);
        }
        Some(target @ (Target::NewText { .. } | Target::NewWord { .. })) => {
            let Some((start, end)) = new_range(&reader, design, (&now, &read), target)? else {
                return Ok(Settled::Already);
            };
            let range = new_text_in(&reader, design, &read, (start, end), false)?;
            if !still_there(&read, &now, range)? {
                return Ok(Settled::Already);
            }
            ranges.push(range);
        }
        None => {
            let Pending {
                changes,
                proposed,
                runs,
            } = pending(&reader, design, (&now, &read))?;
            let picks: Vec<(String, String)> = changes
                .iter()
                .map(|c| (c.span.clone(), c.word.clone()))
                .collect();
            let now_analysed = analyse(&reader, design, &now)?;
            let read_analysed = analyse(&reader, design, &read)?;
            let (chosen, _) =
                resolve_picks(conn, &picks, (&now_analysed, &now), (&read_analysed, &read))?;
            let live: Vec<(&str, &str)> = chosen
                .iter()
                .map(|(i, k)| {
                    let c = &now_analysed[*i].view.changes[*k];
                    (c.span.as_str(), c.word.as_str())
                })
                .collect();
            let mut listed: Vec<&Change> = Vec::new();
            for c in &changes {
                if !live.contains(&(c.span.as_str(), c.word.as_str())) {
                    continue;
                }
                // A move is one change: its other half is listed with it, so it gets one thread.
                let other_half = listed.iter().any(|l| {
                    l.moved
                        .as_ref()
                        .is_some_and(|m| m.span.as_deref() == Some(&c.span) && m.word == c.word)
                });
                if other_half {
                    continue;
                }
                listed.push(c);
                ranges.push(on_change(&text, c)?);
            }
            for range in proposed.into_iter().map(|(_, r, _)| r).chain(runs) {
                if still_there(&read, &now, range)? {
                    ranges.push(range);
                }
            }
        }
    }
    if ranges.is_empty() {
        return Ok(Settled::Already);
    }
    let mut started = Vec::new();
    for range in ranges {
        started.push(threads::start_in(
            conn,
            meta,
            (design, uid),
            (&read, &now),
            range,
            by,
            note,
        )?);
    }
    Ok(Settled::Now(started))
}

/// **Undo** `target` of design `uid` as read at `base`: a change to approved text is sent back to
/// its approved words ([`super::send_back`]); new text is removed. Nothing rewinds a passage: one
/// edited since its approval has each of its changes undone on its own, and is otherwise approved
/// whole or has changes requested (D53.5, "Undo inverts one change"). With a `note`, a comment thread
/// by `by` starts in the same transaction on the restored words, or beside the place the words
/// left. A change settled since answers [`Settled::Already`]. The thread is started as `author`.
///
/// **A held author retracts only a change written for its task** ([`authorship::hold_retraction`]).
///
/// # Errors
/// An unknown design, a malformed token, a change of another design, a range that is not new text
/// (or touches words once approved), anything changed since `base`, a held author's retraction of
/// a change not written for its task, or a database error.
pub fn undo_change(
    conn: &Connection,
    meta: &WriteMeta,
    uid: &str,
    base: &str,
    target: &Target,
    note: Option<&str>,
    author: &Author,
) -> Result<Settled<Undone>> {
    let by = author.label();
    let design = design_id(conn, uid)?;
    authorship::hold_design(&crate::Conn::of(conn, meta), design, author)?;
    let note = note_of(note);
    let (written, read, now, at) = match target {
        Target::Change { span, word } => {
            if span_of(conn, span, design, uid)?.is_none() {
                return Ok(Settled::Already);
            }
            let Settled::Now(s) = sent_back(conn, meta, span, word, base, author)? else {
                return Ok(Settled::Already);
            };
            (s.written, s.read, s.now, s.restored)
        }
        Target::NewText { .. } | Target::NewWord { .. } => {
            let version = Version::parse(base)?;
            let (now, _) = load(conn, design)?;
            let read = load_base(conn, design, &version, &now)?;
            let reader = crate::Conn::of(conn, meta);
            let Some((start, end)) = new_range(&reader, design, (&now, &read), target)? else {
                return Ok(Settled::Already);
            };
            let (s, e) = new_text_in(&reader, design, &read, (start, end), true)?;
            if !still_there(&read, &now, (s, e))? {
                return Ok(Settled::Already);
            }
            let mut ids = yrs::IdSet::new();
            for id in read.ids(s, e) {
                ids.insert(id, 1);
            }
            authorship::hold_retraction(
                &crate::Conn::of(conn, meta),
                design,
                author,
                &ids,
                "that new text",
            )?;
            let before = before_write(&crate::Conn::of(conn, meta), design, &now)?;
            let ((), update) = read.change(|txn, body, _| {
                body.remove_range(txn, s, e - s);
                Ok(())
            })?;
            let update = update.ok_or_else(|| invalid("removing the new text wrote nothing"))?;
            now.apply(&update)?;
            let written = commit(
                conn,
                meta,
                (design, uid),
                &now,
                &before,
                update,
                (Write::Edit(None), author),
            )?;
            (written, read, now, (s, 0))
        }
    };
    let thread = match note {
        Some(note) => {
            let range = if at.1 > 0 {
                (at.0, at.0 + at.1)
            } else {
                beside(&read.text(), at.0)?
            };
            Some(threads::start_in(
                conn,
                meta,
                (design, uid),
                (&read, &now),
                range,
                by,
                note,
            )?)
        }
        None => None,
    };
    Ok(Settled::Now(Undone {
        design: uid.to_owned(),
        written,
        thread,
    }))
}
