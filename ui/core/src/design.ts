//! Designs as the `design.*` ops answer them (D53.4–5), and the portable halves of the Document
//! pane: decoding those answers, base64 for Yjs updates, a live-update message, and the span-state
//! derivation that tells the editor which colour each piece of text is.
//
// The Rust side is the source of truth: `crates/jkb-api/src/designs.rs` (the shapes) and
// `crates/jkb-core/src/design/` (the rules). Offsets are UTF-16 code units, as Yjs and a JavaScript
// string count them, so a span's `start`/`end` index the editor's text directly.

import type { OpResponse, Outcome } from "./daemon.js";
import { failed } from "./daemon.js";

/** The four states a piece of design text is in (D53.5). Only APPROVED is recorded. */
export type SpanState = "PROPOSED" | "APPROVED" | "STAGED" | "IMPLEMENTED";

export const SPAN_STATES: readonly SpanState[] = ["PROPOSED", "APPROVED", "STAGED", "IMPLEMENTED"];

/** `jkb_api::designs::Design`: a design as `design.list` answers it. */
export interface Design {
  readonly uid: string;
  readonly title: string;
  /** `designs/<repo>`. */
  readonly namespace: string | null;
  readonly seq: number;
  /** The `mq` topic its updates are announced on. */
  readonly topic: string;
  /** The design it is nested under, or `null` at the top level. Absent from a daemon older than nesting. */
  readonly parent?: string | null;
  /** Where `jkb design export` writes it, relative to the repository root. */
  readonly doc_target?: string | null;
  /** Retired (`design.retire`): listed only when the retired ones are asked for. Absent from a daemon older than retiring. */
  readonly retired?: boolean;
  /**
   * Flagged history (`design.history`): its text stays here, but it is left out of its parent's
   * `docs/` export, with everything under it. Absent from a daemon older than the flag.
   */
  readonly history?: boolean;
  /** Non-whitespace characters per span state, when the listing was asked for them. */
  readonly review?: ReviewCounts;
  /**
   * How many tasks under its plans, and its one-offs, are not done or cancelled: listed beside
   * `review`, and absent without it and from an older daemon.
   */
  readonly open_tasks?: number;
  /**
   * How many of its changes were approved by their own author and wait for someone else's approval.
   * Absent when none, and from an older daemon.
   */
  readonly self_approved?: number;
}

/** `jkb_api::designs::ReviewCounts`: how much of a design is in each state. */
export interface ReviewCounts {
  readonly proposed: number;
  readonly approved: number;
  readonly staged: number;
  readonly implemented: number;
}

/** Whether a design has anything left to review: unknown counts are assumed to. */
export function hasUnreviewed(d: Design): boolean {
  return d.review === undefined || d.review.proposed > 0;
}

/** `jkb_api::designs::Piece`. */
export interface SpanPiece {
  readonly start: number;
  readonly end: number;
  readonly state: SpanState;
  /** Words removed since the approval: zero width now. */
  readonly removed: boolean;
  /**
   * Words written inside the span since the approval. A demoted span's pieces are all PROPOSED;
   * this and `removed` say which words changed. Absent from a daemon older than the field.
   */
  readonly added?: boolean;
  readonly text: string;
}

/** `jkb_api::designs::Span`. */
export interface Span {
  readonly uid: string;
  readonly reviewer: string;
  readonly anchored: boolean;
  readonly start: number;
  readonly end: number;
  readonly text: string;
  readonly state: SpanState;
  readonly demoted: boolean;
  readonly pieces: readonly SpanPiece[];
  readonly approved_by: string | null;
  readonly approved_at: string | null;
  readonly steps: readonly string[];
  /**
   * Its pending changes, in text order: what edits did to its approved words that its reviewer has
   * not approved or undone. Absent from a daemon older than the field.
   */
  readonly changes?: readonly Change[];
}

/** `jkb_api::designs::MoveEnd`: the other half of a move. */
export interface MoveEnd {
  /** The span holding it; absent for text no span covers. */
  readonly span?: string;
  readonly word: string;
  readonly start: number;
  readonly end: number;
}

/**
 * `jkb_api::designs::Change`: a pending change to approved text. `handle` names it as one token for
 * `design.approve_changes`; `span` and `word` are its two halves. Neither is shown: the
 * reviewer reviews words, never spans.
 */
export interface Change {
  readonly handle: string;
  readonly span: string;
  readonly word: string;
  /** UTF-16 start in the text: where its removed words were, and its added words begin. */
  readonly start: number;
  /** The end of its added words, or `start` for a removal alone. */
  readonly end: number;
  /** The approved words it removes. */
  readonly removed: string;
  /** The words it adds. */
  readonly added: string;
  /** The other half, when one write moved these words: settled with it. */
  readonly moved?: MoveEnd;
}

/**
 * `jkb_api::designs::Settled`: what `design.approve_change`, `design.approve_changes` and
 * `design.send_back` did. The lists are absent when empty.
 */
export interface DesignSettled {
  /** It was settled already, and nothing was written. */
  readonly already: boolean;
  readonly spans?: readonly Span[];
  readonly gone?: readonly string[];
  readonly made?: readonly string[];
  readonly written?: DesignWritten;
  readonly warnings?: readonly string[];
}

/** `jkb_api::designs::DesignDoc`: a design's text at one version, as `design.cat` answers it. */
export interface DesignDoc {
  readonly uid: string;
  readonly title: string;
  readonly text: string;
  readonly marked: string;
  /** The version token an edit's `base` (and a *Discuss*) takes. */
  readonly version: string;
  readonly seq: number;
  readonly topic: string;
  readonly spans: readonly Span[];
  /**
   * Its text no approval covers, each new or edited since approved, as jkb decides it. Absent from
   * a daemon older than the field.
   */
  readonly unapproved?: readonly Unapproved[];
  /**
   * Changes approved by their own author, waiting for someone else's approval: shown in *Review
   * changes* until confirmed. Absent when none, and from an older daemon.
   */
  readonly self_approved?: readonly SelfApproved[];
}

/**
 * `jkb_api::designs::SelfApproved`: a change approved by one of its own authors under a strategy
 * that marks such an approval rather than refusing it. Its words are a snapshot of what was
 * approved: an approved removal leaves nothing in the text to show it by.
 */
export interface SelfApproved {
  /** The change's handle, or the passage's span when it was approved whole. */
  readonly handle: string;
  readonly approved_by: string;
  readonly authors: readonly string[];
  readonly added: string;
  readonly removed: string;
  /** The passage around it, as approved. */
  readonly context: string;
  readonly at: string;
}

/**
 * `jkb_api::designs::Unapproved`: a passage no approval covers — new text, or one `edited` since its
 * approval. Only new text can be undone (removed).
 */
export interface Unapproved {
  readonly start: number;
  readonly end: number;
  readonly text: string;
  /** Approved once and edited since: not new text. */
  readonly edited: boolean;
  /** The span over it, when one covers it: what approving it whole names. Never shown. */
  readonly span?: string;
}

/** `design.state`: what a peer lacks, base64, and the version it brings the peer to. */
export interface DesignUpdate {
  readonly update: string;
  readonly version: string;
  readonly seq: number;
}

/** `jkb_api::designs::Written`. */
export interface DesignWritten {
  readonly uid: string;
  readonly seq: number | null;
  readonly version: string;
  readonly demoted: readonly string[];
}

/** `jkb_api::designs::Prompt`: a prompt for a Claude session, and what it was built from. */
export interface DesignPrompt {
  readonly kind: string;
  readonly uid: string;
  readonly title: string;
  readonly version: string;
  readonly start: number;
  readonly end: number;
  readonly quote: string;
  readonly occurrence: number | null;
  readonly spans: readonly string[];
  readonly prompt: string;
}

// ---- requests ---------------------------------------------------------------------------------

/** The `design.*` requests the Document pane makes, as `jkb_api::Request` serializes them. */
export const designOps = {
  /**
   * The live designs, or with `retired` the retired ones instead. `review` and `retired` are never
   * sent when false, so a daemon that predates them (and refuses unknown fields) still lists.
   */
  list: (repo?: string, review = false, retired = false) => ({
    op: "design.list",
    ...(repo === undefined ? {} : { repo }),
    ...(review ? { review: true } : {}),
    ...(retired ? { retired: true } : {}),
  }),
  /** Retire a design and every design under it (the operator's): answered as `designs`, each as it lists now. */
  retire: (uid: string) => ({ op: "design.retire", uid }),
  /** Restore a retired design and every design under it; refused under a retired parent. */
  restore: (uid: string) => ({ op: "design.restore", uid }),
  cat: (uid: string) => ({ op: "design.cat", uid }),
  state: (uid: string, since?: string) =>
    since === undefined ? { op: "design.state", uid } : { op: "design.state", uid, since },
  apply: (uid: string, update: string) => ({ op: "design.apply", uid, update }),
  discuss: (uid: string, base: string, start: number, end: number) => ({
    op: "design.prompt",
    ask: { kind: "discuss", uid, base, start, end },
  }),
  /**
   * A new design of `repo`, nested under the design `under` when one is named. The nesting is the
   * same write as the creation, so a refused parent creates nothing; `under` is never sent when
   * absent, so a top-level design is still made by a daemon that predates the field.
   */
  create: (repo: string, title: string, under?: string) => ({
    op: "design.create",
    repo,
    title,
    ...(under === undefined ? {} : { under }),
  }),
  /**
   * Approve design `uid` as read at `base`: the one change `change` names by its handle, or —
   * without it — every change still pending of those read, new text included.
   */
  approveChanges: (uid: string, base: string, change?: string) => ({
    op: "design.approve_changes",
    uid,
    base,
    ...(change === undefined ? {} : { change }),
  }),
  /** Approve a span whole, as read at `base`: a passage edited since its approval. */
  approve: (span: string, base: string) => ({ op: "design.approve", span, base }),
  /**
   * Request changes, as read at `base`: the text is left as written, and a comment thread holding
   * `note` starts on the change `target` names — or, without one, on every change read.
   */
  requestChanges: (uid: string, base: string, target?: PushTarget, note?: string) => ({
    op: "design.request_changes",
    uid,
    base,
    ...(target ?? {}),
    ...(note === undefined || note.trim() === "" ? {} : { note }),
  }),
  /**
   * Undo the change `target` names, as read at `base`: back to its approved words, or new text
   * removed; a `note` becomes a comment thread on what is left.
   */
  undoChange: (uid: string, base: string, target: PushTarget, note?: string) => ({
    op: "design.undo_change",
    uid,
    base,
    ...target,
    ...(note === undefined || note.trim() === "" ? {} : { note }),
  }),
} as const;

/**
 * What a push-back names: a change to approved text by its handle, or new text by its UTF-16 range
 * in the version read.
 */
export type PushTarget = { readonly change: string } | { readonly start: number; readonly end: number };

/** `jkb_api::designs::Pushed`: what `design.request_changes` and `design.undo_change` did. */
export interface DesignPushed {
  /** Nothing read was pending any more, and nothing was written. */
  readonly already: boolean;
  /** The comment threads it started. */
  readonly threads?: readonly string[];
  /** The text write an undo made. */
  readonly written?: DesignWritten;
}

// ---- decoding answers -------------------------------------------------------------------------

function isObject(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

const isString = (v: unknown): v is string => typeof v === "string";
const isNumber = (v: unknown): v is number => typeof v === "number" && Number.isFinite(v);
const isState = (v: unknown): v is SpanState => (SPAN_STATES as readonly unknown[]).includes(v);

function isPiece(v: unknown): v is SpanPiece {
  return (
    isObject(v) &&
    isNumber(v["start"]) &&
    isNumber(v["end"]) &&
    isState(v["state"]) &&
    typeof v["removed"] === "boolean" &&
    (v["added"] === undefined || typeof v["added"] === "boolean") &&
    isString(v["text"])
  );
}

function isMoveEnd(v: unknown): v is MoveEnd {
  return (
    isObject(v) &&
    (v["span"] === undefined || isString(v["span"])) &&
    isString(v["word"]) &&
    isNumber(v["start"]) &&
    isNumber(v["end"])
  );
}

function isChange(v: unknown): v is Change {
  return (
    isObject(v) &&
    isString(v["handle"]) &&
    isString(v["span"]) &&
    isString(v["word"]) &&
    isNumber(v["start"]) &&
    isNumber(v["end"]) &&
    isString(v["removed"]) &&
    isString(v["added"]) &&
    (v["moved"] === undefined || isMoveEnd(v["moved"]))
  );
}

function isSpan(v: unknown): v is Span {
  return (
    isObject(v) &&
    (v["changes"] === undefined || (Array.isArray(v["changes"]) && v["changes"].every(isChange))) &&
    isString(v["uid"]) &&
    isString(v["reviewer"]) &&
    typeof v["anchored"] === "boolean" &&
    isNumber(v["start"]) &&
    isNumber(v["end"]) &&
    isState(v["state"]) &&
    Array.isArray(v["pieces"]) &&
    v["pieces"].every(isPiece)
  );
}

function isCounts(v: unknown): v is ReviewCounts {
  return isObject(v) && ["proposed", "approved", "staged", "implemented"].every((k) => isNumber(v[k]));
}

function isDesign(v: unknown): v is Design {
  return (
    isObject(v) &&
    isString(v["uid"]) &&
    isString(v["title"]) &&
    (v["namespace"] === null || isString(v["namespace"])) &&
    isNumber(v["seq"]) &&
    isString(v["topic"]) &&
    (v["parent"] === undefined || v["parent"] === null || isString(v["parent"])) &&
    (v["doc_target"] === undefined || v["doc_target"] === null || isString(v["doc_target"])) &&
    (v["retired"] === undefined || typeof v["retired"] === "boolean") &&
    (v["history"] === undefined || typeof v["history"] === "boolean") &&
    (v["review"] === undefined || isCounts(v["review"])) &&
    (v["open_tasks"] === undefined || isNumber(v["open_tasks"])) &&
    (v["self_approved"] === undefined || isNumber(v["self_approved"]))
  );
}

function isSelfApproved(v: unknown): v is SelfApproved {
  return (
    isObject(v) &&
    ["handle", "approved_by", "added", "removed", "context", "at"].every((k) => isString(v[k])) &&
    Array.isArray(v["authors"]) &&
    v["authors"].every(isString)
  );
}

function isUnapproved(v: unknown): v is Unapproved {
  return (
    isObject(v) &&
    isNumber(v["start"]) &&
    isNumber(v["end"]) &&
    isString(v["text"]) &&
    typeof v["edited"] === "boolean" &&
    (v["span"] === undefined || isString(v["span"]))
  );
}

function isDoc(v: unknown): v is DesignDoc {
  return (
    isObject(v) &&
    (v["unapproved"] === undefined || (Array.isArray(v["unapproved"]) && v["unapproved"].every(isUnapproved))) &&
    (v["self_approved"] === undefined || (Array.isArray(v["self_approved"]) && v["self_approved"].every(isSelfApproved))) &&
    isString(v["uid"]) &&
    isString(v["title"]) &&
    isString(v["text"]) &&
    isString(v["version"]) &&
    isNumber(v["seq"]) &&
    isString(v["topic"]) &&
    Array.isArray(v["spans"]) &&
    v["spans"].every(isSpan)
  );
}

/**
 * The field `field` of a response tagged `result`, when `test` accepts it. Anything else — another
 * tag, a missing or malformed field — is an `internal` failure naming what was expected, never a
 * value the pane would then misread.
 */
function field<T>(
  outcome: Outcome<OpResponse>,
  result: string,
  pick: (r: OpResponse) => unknown,
  test: (v: unknown) => v is T,
): Outcome<T> {
  if (!outcome.ok) return outcome;
  const value = outcome.value.result === result ? pick(outcome.value) : undefined;
  if (!test(value)) return failed("internal", `jkb serve did not answer with a well-formed \`${result}\``);
  return { ok: true, value };
}

export function decodeDesigns(o: Outcome<OpResponse>): Outcome<readonly Design[]> {
  return field(o, "designs", (r) => r["designs"], (v): v is readonly Design[] => Array.isArray(v) && v.every(isDesign));
}

/** `design.create`'s answer: the new design, naming its parent when it was made under one. */
export function decodeDesignCreated(o: Outcome<OpResponse>): Outcome<Design> {
  return field(o, "design_created", (r) => r["design"], isDesign);
}

export function decodeDesignDoc(o: Outcome<OpResponse>): Outcome<DesignDoc> {
  return field(o, "design_text", (r) => r["design"], isDoc);
}

export function decodeDesignUpdate(o: Outcome<OpResponse>): Outcome<DesignUpdate> {
  return field(
    o,
    "design_update",
    (r) => r,
    (v): v is DesignUpdate => isObject(v) && isString(v["update"]) && isString(v["version"]) && isNumber(v["seq"]),
  );
}

function isWritten(v: unknown): v is DesignWritten {
  return (
    isObject(v) &&
    isString(v["uid"]) &&
    (v["seq"] === null || isNumber(v["seq"])) &&
    isString(v["version"]) &&
    Array.isArray(v["demoted"]) &&
    v["demoted"].every(isString)
  );
}

export function decodeDesignWritten(o: Outcome<OpResponse>): Outcome<DesignWritten> {
  return field(o, "design_written", (r) => r["written"], isWritten);
}

const isStrings = (v: unknown): boolean => v === undefined || (Array.isArray(v) && v.every(isString));

/** What pushing back on a change did (`design.request_changes`, `design.undo_change`). */
export function decodeDesignPushed(o: Outcome<OpResponse>): Outcome<DesignPushed> {
  return field(
    o,
    "design_pushed",
    (r) => r["pushed"],
    (v): v is DesignPushed =>
      isObject(v) && typeof v["already"] === "boolean" && isStrings(v["threads"]) && (v["written"] === undefined || isWritten(v["written"])),
  );
}

/** What settling a change did (`design.approve_changes`, `design.send_back`). */
export function decodeDesignSettled(o: Outcome<OpResponse>): Outcome<DesignSettled> {
  return field(
    o,
    "design_settled",
    (r) => r["settled"],
    (v): v is DesignSettled =>
      isObject(v) &&
      typeof v["already"] === "boolean" &&
      (v["spans"] === undefined || (Array.isArray(v["spans"]) && v["spans"].every(isSpan))) &&
      isStrings(v["gone"]) &&
      isStrings(v["made"]) &&
      isStrings(v["warnings"]) &&
      (v["written"] === undefined || isWritten(v["written"])),
  );
}

/** A span op's answer (`design.approve`, `design.approve_selection`, `design.stage`): the span after it. */
export function decodeDesignSpan(o: Outcome<OpResponse>): Outcome<Span> {
  return field(o, "design_span", (r) => r["span"], isSpan);
}

export function decodeDesignPrompt(o: Outcome<OpResponse>): Outcome<DesignPrompt> {
  return field(
    o,
    "design_prompt",
    (r) => r["prompt"],
    (v): v is DesignPrompt =>
      isObject(v) &&
      isString(v["uid"]) &&
      isString(v["title"]) &&
      isString(v["version"]) &&
      isString(v["quote"]) &&
      isString(v["prompt"]) &&
      v["prompt"] !== "",
  );
}

/** The repo a design's namespace (`designs/<repo>[/…]`) names, or `undefined` for any other. */
export function repoOf(namespace: string | null | undefined): string | undefined {
  const parts = (namespace ?? "").split("/");
  return parts[0] === "designs" && parts[1] !== undefined && parts[1] !== "" ? parts[1] : undefined;
}

/** The repos designs exist for, sorted, each once. */
export function designRepos(designs: readonly Design[]): string[] {
  const repos = new Set<string>();
  for (const d of designs) {
    const repo = repoOf(d.namespace);
    if (repo !== undefined) repos.add(repo);
  }
  return [...repos].sort();
}

// ---- live updates -----------------------------------------------------------------------------

/**
 * Whether `topic` is a design's live-update topic (`design/<uid with ':' spelled '.'>`,
 * `jkb_core::design::topic`). The app subscribes to nothing else on a design's behalf.
 */
export function isDesignTopic(topic: unknown): topic is string {
  return typeof topic === "string" && topic.length <= 256 && /^design\/[A-Za-z0-9._-]+$/.test(topic);
}

/** A `design/<uid>` message's payload: the update inline (base64), or `null` when it was too large. */
export interface DesignAnnouncement {
  readonly design: string;
  readonly seq: number;
  readonly update: string | null;
}

/** The payload of an `update` message on a design topic, or `undefined` when it is not one. */
export function parseAnnouncement(payload: unknown): DesignAnnouncement | undefined {
  if (!isObject(payload) || !isString(payload["design"]) || !isNumber(payload["seq"])) return undefined;
  const update = payload["update"];
  if (update !== null && update !== undefined && !isString(update)) return undefined;
  return { design: payload["design"], seq: payload["seq"], update: isString(update) ? update : null };
}

/**
 * A `span` message on a design topic: an approval or a staging changed a span's state
 * (`jkb_core::design::announce_span`). Neither writes the document, so no `update` carries it;
 * the editor re-reads `design.cat` for the states.
 */
export interface SpanAnnouncement {
  readonly design: string;
  readonly span: string;
  readonly state: string;
}

/** The payload of a `span` message on a design topic, or `undefined` when it is not one. */
export function parseSpanAnnouncement(payload: unknown): SpanAnnouncement | undefined {
  if (!isObject(payload) || !isString(payload["design"]) || !isString(payload["span"]) || !isString(payload["state"]))
    return undefined;
  return { design: payload["design"], span: payload["span"], state: payload["state"] };
}

// ---- base64 -----------------------------------------------------------------------------------
//
// Standard base64 with padding, as the ops carry update bytes and state vectors (`base64`'s
// `STANDARD`). Written out rather than `btoa`/`Buffer`, which are a host's: this package has none.

const ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const DECODE = new Map<string, number>([...ALPHABET].map((c, i) => [c, i]));

export function toBase64(bytes: Uint8Array): string {
  let out = "";
  for (let i = 0; i < bytes.length; i += 3) {
    const a = bytes[i] ?? 0;
    const b = bytes[i + 1];
    const c = bytes[i + 2];
    const n = (a << 16) | ((b ?? 0) << 8) | (c ?? 0);
    out += ALPHABET[(n >> 18) & 63];
    out += ALPHABET[(n >> 12) & 63];
    out += b === undefined ? "=" : ALPHABET[(n >> 6) & 63];
    out += c === undefined ? "=" : ALPHABET[n & 63];
  }
  return out;
}

/** The bytes `text` encodes, or `undefined` when it is not standard padded base64. */
export function fromBase64(text: string): Uint8Array | undefined {
  if (text.length % 4 !== 0) return undefined;
  const pad = text.endsWith("==") ? 2 : text.endsWith("=") ? 1 : 0;
  const out = new Uint8Array((text.length / 4) * 3 - pad);
  let o = 0;
  for (let i = 0; i < text.length; i += 4) {
    let n = 0;
    for (let j = 0; j < 4; j++) {
      const ch = text[i + j] ?? "";
      const last = i + 4 === text.length;
      if (ch === "=" && last && j >= 4 - pad) {
        n <<= 6;
        continue;
      }
      const v = DECODE.get(ch);
      if (v === undefined) return undefined;
      n = (n << 6) | v;
    }
    for (const shift of [16, 8, 0]) {
      if (o < out.length) out[o++] = (n >> shift) & 255;
    }
  }
  return out;
}

// ---- span states ------------------------------------------------------------------------------

/** A run of text in one state: what the editor draws. Runs cover the text, in order, without gaps. */
export interface StateRun {
  readonly from: number;
  readonly to: number;
  readonly state: SpanState;
  /** The span the run is in; `undefined` for text no span covers, which reads PROPOSED. */
  readonly span?: string;
}

/** Words removed from an approved span since its approval: zero width, drawn at `at`. */
export interface RemovedRun {
  readonly at: number;
  readonly text: string;
  readonly span: string;
}

export interface StateMap {
  readonly runs: readonly StateRun[];
  readonly removed: readonly RemovedRun[];
}

/**
 * Which state each piece of a text of `length` UTF-16 units is in, from `design.cat`'s spans
 * (D53.5). Text no span covers is PROPOSED. A span's pieces carry its words' states, and a span with
 * no pieces is drawn whole in its state. **A demoted span is drawn PROPOSED throughout** — its
 * untouched words too, whatever its pieces say — as `render`, `design.stage` and the export read it;
 * the engine answers it that way, and this holds it whatever the answer. Its removed words are drawn
 * as zero-width marks. Unanchored spans are not in the text at all.
 *
 * The engine keeps spans from overlapping; a run that would overlap an earlier one anyway is clipped
 * to start after it, so each unit is drawn exactly once whatever the answer holds.
 */
export function stateRuns(length: number, spans: readonly Span[]): StateMap {
  const clamp = (n: number): number => Math.max(0, Math.min(length, Math.floor(n)));
  const covered: { from: number; to: number; state: SpanState; span: string }[] = [];
  const removed: RemovedRun[] = [];
  for (const s of spans) {
    if (!s.anchored) continue;
    const pieces = s.pieces.length > 0 ? s.pieces : [{ start: s.start, end: s.end, state: s.state, removed: false, text: s.text }];
    for (const p of pieces) {
      if (p.removed) {
        if (p.text !== "") removed.push({ at: clamp(p.start), text: p.text, span: s.uid });
        continue;
      }
      const from = clamp(p.start);
      const to = clamp(p.end);
      if (to > from) covered.push({ from, to, state: s.demoted ? "PROPOSED" : p.state, span: s.uid });
    }
  }
  covered.sort((a, b) => a.from - b.from || a.to - b.to);
  const runs: StateRun[] = [];
  let at = 0;
  for (const c of covered) {
    const from = Math.max(c.from, at);
    if (c.to <= from) continue;
    if (from > at) runs.push({ from: at, to: from, state: "PROPOSED" });
    runs.push({ from, to: c.to, state: c.state, span: c.span });
    at = c.to;
  }
  if (at < length) runs.push({ from: at, to: length, state: "PROPOSED" });
  removed.sort((a, b) => a.at - b.at);
  return { runs, removed };
}
