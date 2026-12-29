//! *Ask a session…*'s choices, without a window: each running session the dialog offers, described by
//! what the Sessions tab knows of it (its name, its repository, whether it is working, when it last
//! worked), the sessions of the asked-about repository first, and the one the dialog suggests.
//
// A terminal's title is never the description: for a session resumed from the Sessions tab it is
// "Resume · <name>", and a coordinator's name is where its work lands and how many groups are open
// ("Resume · fleet/deps · 8 of 8 groups open"), which names neither the session nor its repository.
// The facts are read once, when the dialog opens: each checkout through main, then one
// `session.summary`, as the Sessions tab reads them. A failed read leaves the dialog on what it has.
//
// Pure but for the two calls `loadAskFacts` is handed, so every rule is pinned by tests.

import { decodeSessionSummaries, sessionLabel, sessionSummaryOp, type NotifyRecord, type SessionCard } from "@jkb/core";

import type { Op } from "../sessions/data";
import { hintOf, PlaceReader, type PlaceAnswer } from "../sessions/places";
import { dirTail, distinctNames, mainAgent, WORKING_WITHIN_MS } from "../sessions/workspace";
import { notifyBlocked, type AskTarget } from "./ask";

/** The two calls the facts are read through: the daemon's ops, and main's read of a checkout. */
export interface AskFactsReads {
  readonly op: Op;
  readonly place: (cwd: string) => Promise<PlaceAnswer>;
}

/**
 * The Sessions tab's cards for `targets`, by session: each distinct checkout read once, then one
 * `session.summary` told each session's branch and repository as read. One round, no polling. Any
 * failure gives an empty map, never a throw, so the dialog keeps working on the terminal titles.
 */
export async function loadAskFacts(targets: readonly Pick<AskTarget, "session" | "cwd">[], reads: AskFactsReads): Promise<ReadonlyMap<string, SessionCard>> {
  if (targets.length === 0) return new Map();
  try {
    const reader = new PlaceReader(reads.place);
    const places = await reader.reread(targets.map((t) => t.cwd));
    const seen = new Set<string>();
    const hints = targets.flatMap((t) => {
      if (seen.has(t.session)) return [];
      seen.add(t.session);
      return [hintOf(t, places.get(t.cwd))];
    });
    const answer = decodeSessionSummaries(await reads.op(sessionSummaryOp(hints)));
    if (!answer.ok) return new Map();
    return new Map(answer.value.map((c) => [c.summary.session, c]));
  } catch {
    return new Map();
  }
}

/**
 * What a session is doing, as a choice says it: `unknown` when the Sessions tab's facts about it were
 * not read (no card yet, or a failed read), never a guess of `idle`.
 */
export type AskState = "working" | "waiting" | "idle" | "unknown";

/** Why the dialog suggests a choice. */
export type SuggestedWhy = "design" | "recent";

/** One running session the dialog offers. */
export interface AskChoice {
  /** Its terminal. */
  readonly key: number;
  readonly session: string;
  /** As the Sessions tab names it, told apart from the others offered. */
  readonly name: string;
  readonly repo: string | null;
  /** Its checkout's branch, when its name does not already say it. */
  readonly branch: string | null;
  readonly state: AskState;
  /** When it last worked: the later of its main agent's last activity and its newest recorded step. */
  readonly lastWorkedMs: number | null;
  /** Why it is not typed into now (`notifyBlocked`), or `undefined`. */
  readonly blocked: string | undefined;
  /** In the asked-about repository. */
  readonly mine: boolean;
  readonly suggested: boolean;
}

/** What `askChoices` reads. */
export interface AskChoicesInput {
  readonly targets: readonly AskTarget[];
  /** The Sessions tab's cards, by session (`loadAskFacts`); empty until they arrive. */
  readonly cards: ReadonlyMap<string, SessionCard>;
  readonly records: readonly NotifyRecord[];
  /** The asked-about repository, or `undefined` when it is not known. */
  readonly repo: string | undefined;
  /** The design asked about, for a design's passage. */
  readonly design: string | undefined;
  readonly now: number;
  /** A start time in words, for a name that says when it started. */
  readonly time?: (ms: number) => string;
}

/** The choices in their order, and the one suggested: a running session's terminal, or a new session. */
export interface AskChoices {
  readonly choices: readonly AskChoice[];
  readonly suggestedKey: number | "new";
  readonly suggestedWhy: SuggestedWhy | undefined;
}

const clock = (ms: number): string => new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });

/** A launch's prefix on a terminal's title: "Resume · ", "Ask · ", "Re-rank · ". */
const LAUNCH_PREFIX = /^\p{Lu}[\p{L}-]* · /u;

/** A session's name with no card: its terminal's title without the launch word, else its directory's tail. */
export function fallbackName(target: Pick<AskTarget, "title" | "cwd">): string {
  const title = target.title.replace(LAUNCH_PREFIX, "").trim();
  if (title !== "") return title;
  return target.cwd === "" ? "session" : dirTail(target.cwd);
}

/** The later of two clocks, either of which may be unknown. */
function later(a: number | null, b: number | null): number | null {
  if (a === null) return b;
  if (b === null) return a;
  return Math.max(a, b);
}

/** A character a branch name is made of: a match must not continue into one on either side. */
const BRANCH_CHAR = /[\p{L}\p{N}_\-./]/u;

/**
 * Whether `name` carries `branch` as a whole word: an occurrence not continued by a branch's own
 * characters on either side, so "fleet/deps · 8 groups" carries `fleet/deps` but "fix-parser-v2" does
 * not carry `fix-parser`, nor "domain" `main`.
 */
export function namesWord(name: string, branch: string): boolean {
  if (branch === "") return false;
  for (let at = name.indexOf(branch); at !== -1; at = name.indexOf(branch, at + 1)) {
    const before = Array.from(name.slice(0, at)).at(-1) ?? "";
    const after = Array.from(name.slice(at + branch.length))[0] ?? "";
    if (!BRANCH_CHAR.test(before) && !BRANCH_CHAR.test(after)) return true;
  }
  return false;
}

/** Whether `card` was started on `design`: a *Discuss* or a *Play* of it. */
function startedOn(card: SessionCard | undefined, design: string | undefined): boolean {
  return design !== undefined && card?.name.rung === "prompt" && card.name.design === design;
}

/**
 * The running sessions as the dialog offers them: those of the asked-about repository first, then the
 * rest, each part by when it last worked (most recent first, unknown last). The suggestion is the
 * first by this rank that is neither blocked nor waiting for its operator: a session started on this
 * design, else the most recently working one of this repository, else a new session.
 */
export function askChoices(input: AskChoicesInput): AskChoices {
  const time = input.time ?? clock;
  const read = input.targets.map((t) => {
    const card = input.cards.get(t.session);
    const record = input.records.find((r) => r.session === t.session);
    const main = card === undefined ? undefined : mainAgent(card.agents);
    const lastWorkedMs = card === undefined ? null : later(main?.last_active_ms ?? null, card.summary.last_event_ms);
    const live = card?.agents.some((a) => a.live) ?? false;
    const state: AskState =
      record?.state === "awaiting_user"
        ? "waiting"
        : card === undefined
          ? "unknown"
          : live || (lastWorkedMs !== null && input.now - lastWorkedMs <= WORKING_WITHIN_MS)
            ? "working"
            : "idle";
    const repo = card?.repo ?? null;
    return {
      target: t,
      card,
      rawName: card === undefined ? fallbackName(t) : sessionLabel(card, time),
      rawBranch: card?.branch ?? null,
      repo,
      state,
      lastWorkedMs,
      blocked: notifyBlocked(t.session, input.records),
      mine: input.repo !== undefined && repo === input.repo,
    };
  });
  const names = distinctNames(read.map((r) => ({ session: r.target.session, name: r.rawName, branch: r.rawBranch })));
  const ranked = read
    .map((r, i) => ({ r, i }))
    .sort((x, y) => {
      if (x.r.mine !== y.r.mine) return x.r.mine ? -1 : 1;
      const tx = x.r.lastWorkedMs;
      const ty = y.r.lastWorkedMs;
      if (tx !== ty) {
        if (tx === null) return 1;
        if (ty === null) return -1;
        return ty - tx;
      }
      return x.i - y.i;
    })
    .map((x) => x.r);
  const open = ranked.filter((r) => r.blocked === undefined && r.state !== "waiting");
  const onDesign = open.find((r) => startedOn(r.card, input.design));
  const recent = onDesign === undefined ? open.find((r) => r.mine) : undefined;
  const chosen = onDesign ?? recent;
  const suggestedKey = chosen === undefined ? "new" : chosen.target.key;
  const choices = ranked.map((r): AskChoice => {
    const name = names.get(r.target.session) ?? r.rawName;
    return {
      key: r.target.key,
      session: r.target.session,
      name,
      repo: r.repo,
      branch: r.rawBranch !== null && !namesWord(name, r.rawBranch) ? r.rawBranch : null,
      state: r.state,
      lastWorkedMs: r.lastWorkedMs,
      blocked: r.blocked,
      mine: r.mine,
      suggested: r.target.key === suggestedKey,
    };
  });
  return { choices, suggestedKey, suggestedWhy: onDesign !== undefined ? "design" : recent !== undefined ? "recent" : undefined };
}

/** Who is asked: a running session's terminal, or a new session. */
export type AskPick = { readonly kind: "new" } | { readonly kind: "session"; readonly key: number };

/**
 * The dialog's pick: the operator's own choice once they have made one, which nothing later changes,
 * else the suggestion, which follows the facts as they arrive.
 */
export function pickOf(suggested: number | "new", picked: AskPick | undefined): AskPick {
  if (picked !== undefined) return picked;
  return suggested === "new" ? { kind: "new" } : { kind: "session", key: suggested };
}
