//! The design document as a CRDT (design D53.4), over `yrs` — the Rust port of Yjs by its authors,
//! so an update the app's `yjs` writes is an update this reads, byte for byte.
//!
//! Everything in this module is pure: a [`Crdt`] is a throwaway in-memory document built from the
//! stored updates, asked a question, and dropped. The table of updates is the source of truth
//! ([`super`]); nothing here survives a call.
//!
//! **Offsets are UTF-16 code units**, as they are in Yjs. `yrs` defaults to bytes, and the clock of
//! a string item counts UTF-16 units whatever the offset kind is — so a byte-offset document
//! resolves a sticky index into a non-ASCII paragraph to the wrong character. Every offset a caller
//! sees from here is UTF-16, and [`utf16_to_byte`] / [`byte_to_utf16`] are the one place either is
//! turned into the other.
//!
//! **Garbage collection is off** in every document built here. Two questions need deleted content:
//! a revert re-inserts what an update deleted (the `UndoManager` copies it from the tombstone), and
//! span state compares the text now with the text at approval, which a collected tombstone no
//! longer has.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use jkb_types::Error as TypeError;
use yrs::types::text::{ChangeKind, YChange};
use yrs::undo::{Options as UndoOptions, StackItem, UndoManager};
use yrs::updates::decoder::Decode;
use yrs::updates::encoder::Encode;
use yrs::{
    Any, Assoc, ClientID, Doc, GetString, IdSet, IndexedSequence, Map, MapRef, OffsetKind, Options,
    Out, ReadTxn, Snapshot, StateVector, StickyIndex, Text, TextRef, Transact, TransactionMut,
    Update, ID,
};

use crate::Result;

/// The root `Y.Text` holding the document body — `ydoc.getText("body")` on the app's side.
pub const BODY: &str = "body";
/// The root `Y.Map` holding each span's anchors, keyed by the span's uid.
pub const SPANS: &str = "spans";
/// The root map comment threads are anchored in.
pub const THREADS: &str = "threads";
/// A span entry's start anchor: an encoded `RelativePosition` (`Y.encodeRelativePosition`).
const START: &str = "start";
/// A span entry's end anchor.
const END: &str = "end";

fn invalid(why: impl Into<String>) -> crate::Error {
    TypeError::Validation(why.into()).into()
}

/// How many UTF-16 code units `s` is.
///
/// # Errors
/// A document past `u32::MAX` units, which `yrs` cannot address either.
pub fn utf16_len(s: &str) -> Result<u32> {
    u32::try_from(s.encode_utf16().count())
        .map_err(|_| invalid("the text is longer than a design document can address"))
}

/// The UTF-16 offset of byte offset `byte` in `s` (a char boundary).
///
/// # Errors
/// As [`utf16_len`].
pub fn byte_to_utf16(s: &str, byte: usize) -> Result<u32> {
    utf16_len(&s[..byte])
}

/// The byte offset of UTF-16 offset `unit` in `s`, clamped to the end. An offset inside a
/// surrogate pair rounds up to the character's end.
#[must_use]
pub fn utf16_to_byte(s: &str, unit: u32) -> usize {
    let mut seen = 0u32;
    for (byte, c) in s.char_indices() {
        if seen >= unit {
            return byte;
        }
        // A char is one or two UTF-16 units; `len_utf16` is at most 2.
        seen += if c.len_utf16() == 2 { 2 } else { 1 };
    }
    s.len()
}

/// A piece of a span's text and whether it is the words that were approved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Piece {
    /// UTF-16 start in the current text.
    pub start: u32,
    /// UTF-16 end; equal to `start` for text removed since the approval.
    pub end: u32,
    /// What kind of piece.
    pub kind: PieceKind,
    /// Its text — for a removed piece, the words that were removed.
    pub text: String,
}

/// What a [`Piece`] is, relative to the approval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PieceKind {
    /// Present at approval and present now.
    Approved,
    /// Written since the approval.
    Added,
    /// Present at approval, deleted since.
    Removed,
}

/// One run of a span's diff against its approval ([`Crdt::span_diff`]): a [`Piece`] that also
/// knows the Yjs id of its first character, so a change made of it can be named and settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    /// The piece.
    pub piece: Piece,
    /// The id of its first character, for added and removed words; `None` for approved words (the
    /// diff does not carry their ids, and nothing needs them).
    pub first: Option<ID>,
}

/// A span's text against its approval, run by run, unmerged ([`Crdt::span_diff`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpanDiff {
    /// The span's UTF-16 range now.
    pub range: (u32, u32),
    /// Its runs, in sequence order — removed words where their tombstones are.
    pub runs: Vec<Run>,
    /// As [`Pieces::displaced`].
    pub displaced: bool,
}

/// One change in a span (design D53.5, "A change is the difference between the text and its
/// approved words"): a maximal run of added and removed words between two approved words, read from
/// the attestation against the current text ([`changes`]). Nothing about it is stored.
#[derive(Debug, Clone)]
pub struct RawChange {
    /// The id of its first word, added or removed — with the span, its handle.
    pub first: ID,
    /// UTF-16 start of the change now.
    pub start: u32,
    /// UTF-16 end: the end of its added words, or `start` for a removal alone.
    pub end: u32,
    /// The attested words it removes.
    pub removed: IdSet,
    /// The words it adds.
    pub added: IdSet,
    /// The removed words' text, in sequence order.
    pub removed_text: String,
    /// The added words' text, in text order.
    pub added_text: String,
    /// Which of the diff's runs it is made of.
    pub runs: std::ops::Range<usize>,
}

impl RawChange {
    /// **The one rule**: a change whose removed text equals its added text is not a change — it
    /// reads approved, so sending a change back (or undoing an edit, which puts the words back as
    /// new characters) needs no approval.
    #[must_use]
    pub fn is_noop(&self) -> bool {
        self.removed_text == self.added_text
    }

    /// The handle's word: the first word's id as `<client>.<clock>`.
    #[must_use]
    pub fn word(&self) -> String {
        word_of(&self.first)
    }

    /// Whether `other` is this same change: the same words removed and added.
    #[must_use]
    pub fn same_as(&self, other: &Self) -> bool {
        same_ids(&self.removed, &other.removed) && same_ids(&self.added, &other.added)
    }
}

/// A Yjs id as a change handle's word: `<client>.<clock>`.
#[must_use]
pub fn word_of(id: &ID) -> String {
    format!("{}.{}", id.client, id.clock)
}

/// The id a handle's word names.
///
/// # Errors
/// A word not of the shape [`word_of`] writes.
pub fn parse_word(word: &str) -> Result<ID> {
    let bad = || {
        invalid(format!(
            "`{word}` is not a change's word — use the one `jkb design spans` printed for it"
        ))
    };
    let (client, clock) = word.split_once('.').ok_or_else(bad)?;
    // A Yjs client id is 53 bits; `ClientID::new` asserts it.
    let client = client
        .parse::<u64>()
        .ok()
        .filter(|c| *c < 1 << 53)
        .ok_or_else(bad)?;
    Ok(ID::new(
        ClientID::new(client),
        clock.parse().map_err(|_| bad())?,
    ))
}

/// Whether two id sets name the same ids.
#[must_use]
pub fn same_ids(a: &IdSet, b: &IdSet) -> bool {
    no_ids(&a.diff(b)) && no_ids(&b.diff(a))
}

/// Whether an id set names no id — `IdSet::is_empty` asks only whether it has a client entry, and
/// a difference can leave one holding no range.
#[must_use]
pub fn no_ids(set: &IdSet) -> bool {
    set.iter()
        .all(|(_, ranges)| ranges.iter().all(std::ops::Range::is_empty))
}

/// The changes in a span's diff, in sequence order ([`RawChange`]): each maximal run of added and
/// removed words with no approved word inside it. No-op changes ([`RawChange::is_noop`]) are
/// included, so a reader can tell their words apart; whoever asks what is pending skips them.
///
/// # Errors
/// A document past what UTF-16 offsets address.
pub fn changes(diff: &SpanDiff) -> Result<Vec<RawChange>> {
    let mut out: Vec<RawChange> = Vec::new();
    let mut open: Option<RawChange> = None;
    for (i, run) in diff.runs.iter().enumerate() {
        let Some(first) = run.first.filter(|_| run.piece.kind != PieceKind::Approved) else {
            if let Some(c) = open.take() {
                out.push(c);
            }
            continue;
        };
        let c = open.get_or_insert_with(|| RawChange {
            first,
            start: run.piece.start,
            end: run.piece.start,
            removed: IdSet::new(),
            added: IdSet::new(),
            removed_text: String::new(),
            added_text: String::new(),
            runs: i..i,
        });
        let len = utf16_len(&run.piece.text)?;
        if run.piece.kind == PieceKind::Removed {
            c.removed.insert(first, len);
            c.removed_text.push_str(&run.piece.text);
        } else {
            c.added.insert(first, len);
            c.added_text.push_str(&run.piece.text);
            c.end = c.end.max(run.piece.end);
        }
        c.start = c.start.min(run.piece.start);
        c.runs.end = i + 1;
    }
    if let Some(c) = open {
        out.push(c);
    }
    Ok(out)
}

/// A span's text against its approval ([`Crdt::pieces`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pieces {
    /// The span's text in pieces, in text order.
    pub pieces: Vec<Piece>,
    /// Some attested word is present but outside the span's range: its anchors were moved off the
    /// words that were approved. Demotes the span as an edit does.
    pub displaced: bool,
}

/// One in-memory design document.
pub struct Crdt {
    doc: Doc,
    body: TextRef,
    spans: MapRef,
    /// Comment threads' anchors, kept apart from the spans' so a thread never takes part in the
    /// spans' rules (no overlap, one state per character): two threads may cover the same words.
    threads: MapRef,
}

impl Crdt {
    /// An empty document with a random client id.
    #[must_use]
    pub fn new() -> Self {
        Self::with_client(ClientID::random())
    }

    /// An empty document whose writes are made as `client`.
    fn with_client(client: ClientID) -> Self {
        let doc = Doc::with_options(Options {
            client_id: client,
            offset_kind: OffsetKind::Utf16,
            skip_gc: true,
            ..Options::default()
        });
        let body = doc.get_or_insert_text(BODY);
        let spans = doc.get_or_insert_map(SPANS);
        let threads = doc.get_or_insert_map(THREADS);
        Self {
            doc,
            body,
            spans,
            threads,
        }
    }

    /// An empty document whose client id appears nowhere in `known` — what an edit built against an
    /// old version is written as, so its items cannot collide with a peer's since.
    ///
    /// # Errors
    /// An unreadable state vector.
    pub fn writer_for(known: &[u8]) -> Result<Self> {
        let known = StateVector::decode_v1(known)
            .map_err(|e| invalid(format!("unreadable state vector: {e}")))?;
        let mut client = ClientID::random();
        // 2^53 ids: a collision is astronomically unlikely, and a bounded loop costs nothing.
        for _ in 0..16 {
            if !known.contains_client(&client) {
                break;
            }
            client = ClientID::random();
        }
        Ok(Self::with_client(client))
    }

    /// Merge one Yjs v1 update.
    ///
    /// # Errors
    /// Bytes that are not a v1 update, or one `yrs` refuses to integrate.
    pub fn apply(&self, bytes: &[u8]) -> Result<()> {
        let update =
            Update::decode_v1(bytes).map_err(|e| invalid(format!("not a Yjs v1 update: {e}")))?;
        self.doc
            .transact_mut()
            .apply_update(update)
            .map_err(|e| invalid(format!("the update does not apply: {e}")))
    }

    /// Merge one Yjs v1 update and answer what it **changed** — the insertions and deletions this
    /// document did not already have, as one update — or `None` when it changed nothing.
    ///
    /// That delta, not the bytes a peer sent, is what is stored. A peer's sync-step-2 answer
    /// (`Y.encodeStateAsUpdate(doc, sv)`) carries the document's whole delete set; stored verbatim,
    /// `jkb undo` of it reverted every deletion in it — text deleted long before came back.
    ///
    /// # Errors
    /// As [`Crdt::apply`].
    pub fn merge(&self, bytes: &[u8]) -> Result<Option<Vec<u8>>> {
        let update =
            Update::decode_v1(bytes).map_err(|e| invalid(format!("not a Yjs v1 update: {e}")))?;
        let mut txn = self.doc.transact_mut();
        txn.apply_update(update)
            .map_err(|e| invalid(format!("the update does not apply: {e}")))?;
        let wrote = !txn.insert_set().is_empty() || !txn.delete_set().is_empty();
        Ok(wrote.then(|| txn.encode_update_v1()))
    }

    /// Whether something merged here is waiting on changes this document has not seen — an update
    /// built on another peer's text that never reached the table.
    #[must_use]
    pub fn has_missing(&self) -> bool {
        self.doc.transact().has_missing_updates()
    }

    /// The body as plain text.
    #[must_use]
    pub fn text(&self) -> String {
        self.body.get_string(&self.doc.transact())
    }

    /// The state vector, v1-encoded.
    #[must_use]
    pub fn state_vector(&self) -> Vec<u8> {
        self.doc.transact().state_vector().encode_v1()
    }

    /// What is in the document now: its state vector and its deletions.
    #[must_use]
    pub fn snapshot(&self) -> Snapshot {
        self.doc.transact().snapshot()
    }

    /// The whole document as one update — what a compaction stores, and what a new peer loads.
    #[must_use]
    pub fn encode_state(&self) -> Vec<u8> {
        self.doc
            .transact()
            .encode_state_as_update_v1(&StateVector::default())
    }

    /// What a peer at state vector `since` lacks, as one update.
    ///
    /// # Errors
    /// An unreadable state vector.
    pub fn encode_since(&self, since: &[u8]) -> Result<Vec<u8>> {
        let sv = StateVector::decode_v1(since)
            .map_err(|e| invalid(format!("unreadable state vector: {e}")))?;
        Ok(self.doc.transact().encode_state_as_update_v1(&sv))
    }

    /// Run `f` in one transaction and return what it answered and the update it wrote — `None`
    /// when it wrote nothing.
    ///
    /// # Errors
    /// What `f` answers.
    pub fn change<T>(
        &self,
        f: impl FnOnce(&mut TransactionMut<'_>, &TextRef, &MapRef) -> Result<T>,
    ) -> Result<(T, Option<Vec<u8>>)> {
        let mut txn = self.doc.transact_mut();
        let out = f(&mut txn, &self.body, &self.spans)?;
        let wrote = !txn.insert_set().is_empty() || !txn.delete_set().is_empty();
        let update = wrote.then(|| txn.encode_update_v1());
        Ok((out, update))
    }

    /// The uids of every span the document anchors, sorted.
    #[must_use]
    pub fn span_uids(&self) -> Vec<String> {
        let txn = self.doc.transact();
        let mut uids: Vec<String> = self.spans.keys(&txn).map(str::to_owned).collect();
        uids.sort();
        uids
    }

    /// Run `f` over the body and the threads map in one transaction, as [`Crdt::change`] does over
    /// the spans map.
    ///
    /// # Errors
    /// What `f` answers.
    pub fn change_threads<T>(
        &self,
        f: impl FnOnce(&mut TransactionMut<'_>, &TextRef, &MapRef) -> Result<T>,
    ) -> Result<(T, Option<Vec<u8>>)> {
        let mut txn = self.doc.transact_mut();
        let out = f(&mut txn, &self.body, &self.threads)?;
        let wrote = !txn.insert_set().is_empty() || !txn.delete_set().is_empty();
        let update = wrote.then(|| txn.encode_update_v1());
        Ok((out, update))
    }

    /// Where a comment thread's anchor lies now, as [`Crdt::range`] reads a span's.
    #[must_use]
    pub fn thread_range(&self, uid: &str) -> Option<(u32, u32)> {
        let (start, end) = Self::anchors_in(&self.doc, &self.threads, uid)?;
        let txn = self.doc.transact();
        let s = start.get_offset(&txn)?.index;
        let e = end.get_offset(&txn)?.index;
        Some((s, e.max(s)))
    }

    /// A span's two anchors, if the document has an entry for it that reads as one.
    #[must_use]
    pub fn anchors(&self, uid: &str) -> Option<(StickyIndex, StickyIndex)> {
        Self::anchors_in(&self.doc, &self.spans, uid)
    }

    fn anchors_in(doc: &Doc, map: &MapRef, uid: &str) -> Option<(StickyIndex, StickyIndex)> {
        let txn = doc.transact();
        let Some(Out::Any(Any::Map(entry))) = map.get(&txn, uid) else {
            return None;
        };
        let read = |key: &str| match entry.get(key) {
            Some(Any::Buffer(b)) => StickyIndex::decode_v1(b).ok(),
            _ => None,
        };
        Some((read(START)?, read(END)?))
    }

    /// Where a span lies in the text now, as UTF-16 `[start, end)`; `None` for no entry, or anchors
    /// that resolve to nothing (text from a peer this document has not seen).
    #[must_use]
    pub fn range(&self, uid: &str) -> Option<(u32, u32)> {
        let (start, end) = self.anchors(uid)?;
        let txn = self.doc.transact();
        let s = start.get_offset(&txn)?.index;
        let e = end.get_offset(&txn)?.index;
        Some((s, e.max(s)))
    }

    /// Anchor a span over `[start, end)` in `txn`: the start sticks to the first character (text
    /// typed before it stays outside) and the end to the last (text typed after it stays outside),
    /// so only an insertion strictly inside the range lands in the span.
    ///
    /// # Errors
    /// An empty range, or one past the end of the text.
    pub fn anchor(
        txn: &mut TransactionMut<'_>,
        body: &TextRef,
        spans: &MapRef,
        uid: &str,
        start: u32,
        end: u32,
    ) -> Result<()> {
        if start >= end {
            return Err(invalid("a span covers at least one character"));
        }
        let (Some(s), Some(e)) = (
            body.sticky_index(txn, start, Assoc::After),
            body.sticky_index(txn, end, Assoc::Before),
        ) else {
            return Err(invalid("the span runs past the end of the text"));
        };
        let mut entry = HashMap::new();
        entry.insert(START.to_owned(), Any::Buffer(Arc::from(s.encode_v1())));
        entry.insert(END.to_owned(), Any::Buffer(Arc::from(e.encode_v1())));
        spans.insert(txn, uid, Any::Map(Arc::new(entry)));
        Ok(())
    }

    /// The Yjs ids of the characters in UTF-16 `[start, end)` — what a quote resolved against an old
    /// version names, independent of where that text has moved since.
    #[must_use]
    pub fn ids(&self, start: u32, end: u32) -> Vec<ID> {
        let txn = self.doc.transact();
        (start..end)
            .filter_map(|i| {
                self.body
                    .sticky_index(&txn, i, Assoc::After)
                    .and_then(|s| s.id().copied())
            })
            .collect()
    }

    /// Whether every id in `ids` is a character this document has and has not deleted.
    #[must_use]
    pub fn all_present(&self, ids: &[ID]) -> bool {
        let snap = self.snapshot();
        ids.iter().all(|id| visible(&snap, id))
    }

    /// What an approval of UTF-16 `[start, end)` attests to: a snapshot in which the body's only
    /// visible characters are the ones in that range now.
    ///
    /// Approval attests to *words*, so the record is the words' Yjs ids, not the anchors and not
    /// the whole document. Diffing the text against this (in [`Crdt::pieces`]) reads a character as
    /// approved only when it is one of those ids and still present: text written inside the span
    /// since, and text an anchor was moved over, both read as not approved. The record is a
    /// [`Snapshot`] — the state vector now, with every id *outside* the range counted deleted — so
    /// it is stored, decoded and diffed exactly as a plain snapshot is.
    ///
    /// # Errors
    /// A document past what UTF-16 offsets address.
    pub fn attest(&self, start: u32, end: u32) -> Result<Snapshot> {
        let mut txn = self.doc.transact_mut();
        let now = txn.snapshot();
        let words = self.words_in(&mut txn, &now, start, end)?;
        Ok(Snapshot::new(
            now.state_map.clone(),
            everything(&now.state_map).diff(&words),
        ))
    }

    /// The Yjs ids of the visible characters in UTF-16 `[start, end)` of `now`, as an id set.
    fn words_in(
        &self,
        txn: &mut TransactionMut<'_>,
        now: &Snapshot,
        start: u32,
        end: u32,
    ) -> Result<IdSet> {
        // Against an empty snapshot every visible character reads as added, item by item, each
        // chunk carrying its item's first id — the ids of the characters, in text order.
        let diff = self.body.diff_range(
            txn,
            Some(now),
            Some(&Snapshot::default()),
            YChange::identity,
        );
        let mut words = IdSet::new();
        let mut at = 0u32;
        for chunk in diff {
            let Out::Any(Any::String(s)) = &chunk.insert else {
                continue;
            };
            let len = utf16_len(s)?;
            if let Some(YChange { id, .. }) = chunk.ychange {
                let (lo, hi) = (at.max(start), (at + len).min(end));
                if lo < hi {
                    words.insert(ID::new(id.client, id.clock + (lo - at)), hi - lo);
                }
            }
            at += len;
        }
        Ok(words)
    }

    /// A span's text in pieces, against the words its approval attested to (`attested`, from
    /// [`Crdt::attest`]): the attested words still present, the words written inside it since, and
    /// the attested words deleted since. `None` when the span is not anchored.
    ///
    /// A removed piece has no width now; it is placed where the words were, clamped into the span.
    /// Every one belongs to the span, wherever its anchors are now: the attested ids are the span's
    /// words by construction, so no anchor is consulted to decide it.
    ///
    /// # Errors
    /// A document past what UTF-16 offsets address.
    pub fn pieces(&self, uid: &str, attested: &Snapshot) -> Result<Option<Pieces>> {
        let Some(diff) = self.span_diff(uid, attested)? else {
            return Ok(None);
        };
        let mut out = Pieces {
            pieces: Vec::new(),
            displaced: diff.displaced,
        };
        for run in diff.runs {
            push_merged(&mut out.pieces, run.piece);
        }
        Ok(Some(out))
    }

    /// [`Crdt::pieces`], run by run and unmerged, each added or removed run carrying the id of its
    /// first character — what [`changes`] reads a span's changes from.
    ///
    /// # Errors
    /// A document past what UTF-16 offsets address.
    pub fn span_diff(&self, uid: &str, attested: &Snapshot) -> Result<Option<SpanDiff>> {
        let Some((start, end)) = self.range(uid) else {
            return Ok(None);
        };
        let mut out = SpanDiff {
            range: (start, end),
            runs: Vec::new(),
            displaced: false,
        };
        for chunk in self.chunks(attested)? {
            if chunk.kind == PieceKind::Removed {
                // Removed words sit where their tombstones are, which is inside the anchors unless
                // the anchors were rewritten elsewhere: then they no longer hold the words that
                // were approved, removed or not.
                if chunk.at < start || chunk.at > end {
                    out.displaced = true;
                }
                let p = chunk.at.clamp(start, end);
                out.runs.push(Run {
                    piece: Piece {
                        start: p,
                        end: p,
                        kind: PieceKind::Removed,
                        text: chunk.text,
                    },
                    first: chunk.first,
                });
                continue;
            }
            let len = utf16_len(&chunk.text)?;
            let at = chunk.at;
            // Attested words outside the span's range: its anchors no longer hold the words that
            // were approved, which only a rewrite of the anchors does.
            if chunk.kind == PieceKind::Approved && (at < start || at + len > end) {
                out.displaced = true;
            }
            let (lo, hi) = (at.max(start), (at + len).min(end));
            if lo < hi {
                let from = utf16_to_byte(&chunk.text, lo - at);
                let to = utf16_to_byte(&chunk.text, hi - at);
                out.runs.push(Run {
                    piece: Piece {
                        start: lo,
                        end: hi,
                        kind: chunk.kind,
                        text: chunk.text[from..to].to_owned(),
                    },
                    first: chunk
                        .first
                        .map(|id| ID::new(id.client, id.clock + (lo - at))),
                });
            }
        }
        Ok(Some(out))
    }

    /// The whole body diffed against `attested`, chunk by chunk in sequence order: every visible
    /// character (approved when `attested` names it, added otherwise) and every attested character
    /// deleted since (removed, at the offset its tombstone sits at). Added and removed chunks are
    /// one Yjs item each, so their characters' ids run on from `first`.
    fn chunks(&self, attested: &Snapshot) -> Result<Vec<Chunk>> {
        let mut txn = self.doc.transact_mut();
        let now = txn.snapshot();
        let diff = self
            .body
            .diff_range(&mut txn, Some(&now), Some(attested), YChange::identity);
        let mut out = Vec::new();
        let mut at = 0u32;
        for chunk in diff {
            let Out::Any(Any::String(s)) = &chunk.insert else {
                continue;
            };
            let (kind, first) = match chunk.ychange {
                Some(YChange {
                    kind: ChangeKind::Removed,
                    id,
                }) => (PieceKind::Removed, Some(id)),
                Some(YChange {
                    kind: ChangeKind::Added,
                    id,
                }) => (PieceKind::Added, Some(id)),
                None => (PieceKind::Approved, None),
            };
            out.push(Chunk {
                kind,
                at,
                text: s.to_string(),
                first,
            });
            if kind != PieceKind::Removed {
                at += utf16_len(s)?;
            }
        }
        Ok(out)
    }

    /// The ids of the deleted characters between span `uid`'s anchors — every tombstone whose place
    /// is inside its range, its edges included — whoever deleted them and whenever. What a passage
    /// approved whole lets go besides the words it shows ([`super::self_approval`]): a principal who
    /// only deleted words in it is one of its authors. A tombstone just outside an edge, at the
    /// same offset, counts too, which errs toward counting an author, never toward missing one.
    ///
    /// # Errors
    /// A document past what UTF-16 offsets address.
    pub fn removed_within(&self, uid: &str) -> Result<IdSet> {
        let mut out = IdSet::new();
        let Some((start, end)) = self.range(uid) else {
            return Ok(out);
        };
        let all = Snapshot::new(self.doc.transact().state_vector(), IdSet::new());
        for chunk in self.chunks(&all)? {
            if chunk.kind != PieceKind::Removed || chunk.at < start || chunk.at > end {
                continue;
            }
            if let Some(first) = chunk.first {
                out.insert(first, utf16_len(&chunk.text)?);
            }
        }
        Ok(out)
    }

    /// The words an attestation names ([`Crdt::attest`]): every id its state vector covers that it
    /// does not count deleted.
    #[must_use]
    pub fn attested_words(attested: &Snapshot) -> IdSet {
        everything(&attested.state_map).diff(&attested.delete_set)
    }

    /// An attestation of exactly `words`, as [`Crdt::attest`] records one: the state vector now,
    /// with every other id counted deleted. What approving a change writes — the old words less the
    /// change's removed words plus its added words — so the record is never anything but words.
    #[must_use]
    pub fn attestation(&self, words: &IdSet) -> Snapshot {
        let sv = self.doc.transact().state_vector();
        let all = everything(&sv);
        let words = words.intersect(&all);
        Snapshot::new(sv, all.diff(&words))
    }

    /// Every visible character's id and UTF-16 offset, in text order, as maximal runs of
    /// consecutive ids: `(offset, first id, text)`.
    ///
    /// # Errors
    /// A document past what UTF-16 offsets address.
    pub fn visible_runs(&self) -> Result<Vec<(u32, ID, String)>> {
        Ok(self
            .chunks(&Snapshot::default())?
            .into_iter()
            .filter_map(|c| c.first.map(|id| (c.at, id, c.text)))
            .collect())
    }

    /// **The edge rule** (D53.5): text that replaces a span's first or last words lands just
    /// outside its anchors — a Yjs insertion goes before the tombstones at its index, and the start
    /// anchor sits on the first (now deleted) word. So the span's range is widened over the text
    /// `inserted` (the write's own insertions) that touches a removed attested word at the span's
    /// edge, with nothing visible between. Answers the widened `(start, end)`, or `None` when no
    /// edge moves. The one place anchors and ids can disagree, so it asks the ids, never the text.
    ///
    /// # Errors
    /// A document past what UTF-16 offsets address.
    pub fn widened(
        &self,
        uid: &str,
        attested: &Snapshot,
        inserted: &IdSet,
    ) -> Result<Option<(u32, u32)>> {
        let Some((start, end)) = self.range(uid) else {
            return Ok(None);
        };
        let chunks = self.chunks(attested)?;
        let attested_at = |c: &Chunk| c.kind != PieceKind::Added;
        let (Some(first), Some(last)) = (
            chunks.iter().position(attested_at),
            chunks.iter().rposition(attested_at),
        ) else {
            return Ok(None);
        };
        // The inserted characters of `chunk` that run up to its end (`back`) or from its start, as
        // a UTF-16 count — the whole chunk, a part of it, or none.
        let run_of = |chunk: &Chunk, back: bool| -> Result<u32> {
            let Some(id) = chunk.first.filter(|_| chunk.kind == PieceKind::Added) else {
                return Ok(0);
            };
            let len = utf16_len(&chunk.text)?;
            let mut n = 0;
            while n < len {
                let i = if back { len - 1 - n } else { n };
                if !inserted.contains(&ID::new(id.client, id.clock + i)) {
                    break;
                }
                n += 1;
            }
            Ok(n)
        };
        let mut new_start = start;
        if chunks[first].kind == PieceKind::Removed && chunks[first].at == start {
            for chunk in chunks[..first].iter().rev() {
                let len = utf16_len(&chunk.text)?;
                let n = run_of(chunk, true)?;
                new_start -= n;
                if n < len {
                    break;
                }
            }
        }
        let mut new_end = end;
        if chunks[last].kind == PieceKind::Removed && chunks[last].at == end {
            for chunk in &chunks[last + 1..] {
                let len = utf16_len(&chunk.text)?;
                let n = run_of(chunk, false)?;
                new_end += n;
                if n < len {
                    break;
                }
            }
        }
        Ok(((new_start, new_end) != (start, end)).then_some((new_start, new_end)))
    }

    /// Re-anchor a span's start at `start` and its end at `end` (UTF-16), leaving an edge given as
    /// `None` where it is — an edge left alone keeps its anchor's bytes, so a span whose end sits
    /// on a removed word's tombstone keeps it there.
    ///
    /// # Errors
    /// An offset past the end of the text.
    pub fn set_edges(
        txn: &mut TransactionMut<'_>,
        body: &TextRef,
        spans: &MapRef,
        uid: &str,
        start: Option<u32>,
        end: Option<u32>,
    ) -> Result<()> {
        let Some(Out::Any(Any::Map(entry))) = spans.get(txn, uid) else {
            return Err(invalid(format!("span {uid} is not anchored")));
        };
        let mut entry = (*entry).clone();
        if let Some(s) = start {
            let s = body
                .sticky_index(txn, s, Assoc::After)
                .ok_or_else(|| invalid("the span runs past the end of the text"))?;
            entry.insert(START.to_owned(), Any::Buffer(Arc::from(s.encode_v1())));
        }
        if let Some(e) = end {
            let e = body
                .sticky_index(txn, e, Assoc::Before)
                .ok_or_else(|| invalid("the span runs past the end of the text"))?;
            entry.insert(END.to_owned(), Any::Buffer(Arc::from(e.encode_v1())));
        }
        spans.insert(txn, uid, Any::Map(Arc::new(entry)));
        Ok(())
    }

    /// Where a span's start anchor sits in the whole sequence of characters, deleted ones included:
    /// what orders two spans at one offset (two emptied spans side by side) as their words were.
    #[must_use]
    pub fn sequence_key(&self, uid: &str) -> Option<u64> {
        let (start, _) = self.anchors(uid)?;
        let id = *start.id()?;
        // Against a snapshot that sees every item, every character — tombstones too — reads as
        // added, item by item, in sequence order.
        let sv = self.doc.transact().state_vector();
        let all = Snapshot::new(sv, IdSet::new());
        let mut txn = self.doc.transact_mut();
        let diff = self.body.diff_range(
            &mut txn,
            Some(&all),
            Some(&Snapshot::default()),
            YChange::identity,
        );
        let mut n = 0u64;
        for chunk in diff {
            let (Out::Any(Any::String(s)), Some(YChange { id: first, .. })) =
                (&chunk.insert, chunk.ychange)
            else {
                continue;
            };
            let len = utf16_len(s).ok()?;
            if first.client == id.client && (first.clock..first.clock + len).contains(&id.clock) {
                return Some(n + u64::from(id.clock - first.clock));
            }
            n += u64::from(len);
        }
        None
    }

    /// One forward update that reverts the update `bytes` — deletes what it inserted, puts back what
    /// it deleted — merged over everything since. `None` when there is nothing left to revert (its
    /// insertions are all deleted and its deletions all restored already).
    ///
    /// This is the Yjs `UndoManager` construction, seeded with the one stack item the update is
    /// rather than with a session's history: the manager knows how to restore a deleted run next to
    /// text written after it, which is the hard part.
    ///
    /// # Errors
    /// Bytes that are not a v1 update.
    pub fn revert(&self, bytes: &[u8]) -> Result<Option<Vec<u8>>> {
        let update =
            Update::decode_v1(bytes).map_err(|e| invalid(format!("not a Yjs v1 update: {e}")))?;
        let item: StackItem<()> = StackItem::new(
            self.doc.guid(),
            update.delete_set().clone(),
            update.insertions(true),
        );
        let mut manager: UndoManager<()> = UndoManager::with_options(UndoOptions {
            init_undo_stack: vec![item],
            ..UndoOptions::default()
        });
        manager.expand_scope(&self.doc, &self.body);
        manager.expand_scope(&self.doc, &self.spans);
        manager.expand_scope(&self.doc, &self.threads);
        let written: Rc<RefCell<Option<Vec<u8>>>> = Rc::default();
        let sink = Rc::clone(&written);
        self.doc
            .observe_update_v1("jkb-revert", move |_, e| {
                *sink.borrow_mut() = Some(e.update.clone());
            })
            .map_err(|e| invalid(format!("cannot observe the document: {e}")))?;
        let changed = manager.undo_blocking();
        drop(manager);
        self.doc
            .unobserve_update_v1("jkb-revert")
            .map_err(|e| invalid(format!("cannot observe the document: {e}")))?;
        let out = written.borrow_mut().take();
        Ok(out.filter(|_| changed))
    }
}

impl Default for Crdt {
    fn default() -> Self {
        Self::new()
    }
}

/// Every id a state vector covers, as an id set.
fn everything(sv: &StateVector) -> IdSet {
    let mut all = IdSet::new();
    for (client, clock) in sv.iter() {
        all.insert(ID::new(*client, 0), *clock);
    }
    all
}

/// `Snapshot::is_visible`, which `yrs` keeps crate-private.
fn visible(snap: &Snapshot, id: &ID) -> bool {
    snap.state_map.get(&id.client) > id.clock && !snap.delete_set.contains(id)
}

/// One chunk of the body diffed against an attestation ([`Crdt::chunks`]).
struct Chunk {
    kind: PieceKind,
    /// UTF-16 offset in the current text; a removed chunk has no width there.
    at: u32,
    text: String,
    /// Its first character's id (added and removed chunks only).
    first: Option<ID>,
}

/// Append `piece`, joining it to the last one when they touch and are the same kind — the diff
/// splits text at every item boundary, which is noise to a reader.
fn push_merged(pieces: &mut Vec<Piece>, piece: Piece) {
    if let Some(last) = pieces.last_mut() {
        if last.kind == piece.kind && last.end == piece.start && piece.kind != PieceKind::Removed {
            last.end = piece.end;
            last.text.push_str(&piece.text);
            return;
        }
    }
    pieces.push(piece);
}

/// Decode a stored approval snapshot.
///
/// # Errors
/// Bytes that are not a v1 snapshot.
pub fn decode_snapshot(bytes: &[u8]) -> Result<Snapshot> {
    Snapshot::decode_v1(bytes).map_err(|e| invalid(format!("unreadable approval snapshot: {e}")))
}

/// Encode a snapshot for storage.
#[must_use]
pub fn encode_snapshot(snap: &Snapshot) -> Vec<u8> {
    snap.encode_v1()
}
