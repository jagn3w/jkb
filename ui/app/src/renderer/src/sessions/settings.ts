//! A session's *Settings* as one form with a draft (the Sessions tab design, "Settings change only on
//! an explicit Save"): its strategy and the repositories it applies in, how its landings are checked,
//! and whether it works autonomously. Editing a control only changes the draft; nothing is written
//! until the operator reviews the changes and presses Apply. Kept apart from React so its rules are
//! tested without a window.
//
// What jkb holds is read from the session's card and `session.gate`; the ops that write it are
// `session.strategy`, `session.gate.set` and `session.autonomy`, all the operator's (`rbac.rs`). Only
// `applyChanges` calls them, and only the confirmation panel's Apply calls it.

import {
  AUTONOMY_IDLE_DEFAULT_MIN,
  decodeSessionAutonomy,
  decodeSessionGate,
  decodeSessionStrategy,
  sessionAutonomyOp,
  sessionGateOp,
  sessionStrategyOp,
  strategyLabel,
  type Outcome,
  type OpResponse,
  type SessionCard,
  type SessionGate,
  type StrategyWiden,
} from "@jkb/core";

import { initialScope } from "./work";

/** Whether a session works autonomously, and after how many idle minutes jkb reminds it. */
export interface AutonomySetting {
  readonly on: boolean;
  readonly idleMin: number;
}

/** A session's settings: `strategy` `null` is the app default, which names no repository. */
export interface SessionSettings {
  readonly strategy: string | null;
  readonly repos: readonly string[];
  readonly gate: SessionGate;
  readonly autonomy: AutonomySetting;
}

/** Only the fields the operator touched. What the form shows is `{ ...saved, ...draft }`. */
export type SettingsDraft = Partial<SessionSettings>;

/** One setting that would change on Apply, from what jkb holds to what the draft says. */
export type SettingChange =
  | { readonly kind: "strategy"; readonly from: string | null; readonly to: string | null; readonly repos: readonly string[] }
  | { readonly kind: "repos"; readonly strategy: string; readonly from: readonly string[]; readonly to: readonly string[] }
  | { readonly kind: "gate"; readonly from: SessionGate; readonly to: SessionGate }
  | { readonly kind: "autonomy"; readonly from: AutonomySetting; readonly to: AutonomySetting };

export type SettingKind = SettingChange["kind"];

/**
 * The order Apply calls the ops in: the strategy (with its repositories, or the repositories alone —
 * both one `session.strategy` call), then the landing check, then autonomy. It stops at the first
 * refusal.
 */
export const APPLY_ORDER: readonly SettingKind[] = ["strategy", "repos", "gate", "autonomy"];

/** The draft fields a change of `kind` came from, which leave the draft once it applied. */
export const DRAFT_FIELDS: Readonly<Record<SettingKind, readonly (keyof SessionSettings)[]>> = {
  strategy: ["strategy", "repos"],
  repos: ["repos"],
  gate: ["gate"],
  autonomy: ["autonomy"],
};

/**
 * What jkb holds now: the strategy and its repositories from the card (`initialScope`: the ones it
 * applies in, else the session's own repository when jkb knows it), the landing check from
 * `session.gate`, and autonomy from the card (its idle time while on, else the default).
 */
export function savedSettings(card: Pick<SessionCard, "strategy" | "grant" | "repo" | "autonomy">, gate: SessionGate, known: readonly string[]): SessionSettings {
  const watch = card.autonomy;
  const idle = watch?.on === true && watch.idle_after_ms !== null ? Math.round(watch.idle_after_ms / 60_000) : AUTONOMY_IDLE_DEFAULT_MIN;
  return {
    strategy: card.strategy,
    repos: initialScope(card, known),
    gate,
    autonomy: { on: watch?.on ?? false, idleMin: idle },
  };
}

/** What the form shows: jkb's values, with each touched field the draft's. */
export function shownSettings(saved: SessionSettings, draft: SettingsDraft): SessionSettings {
  return { ...saved, ...draft };
}

const sameRepos = (a: readonly string[], b: readonly string[]): boolean => a.length === b.length && a.every((r) => b.includes(r));

/** Switched off, the idle time is not a setting: only on, it is. */
const sameAutonomy = (a: AutonomySetting, b: AutonomySetting): boolean => a.on === b.on && (!a.on || a.idleMin === b.idleMin);

/**
 * The changes Apply would make, in `APPLY_ORDER`: one per field whose drafted value differs from
 * jkb's (a touched field set back to its saved value is no change). A strategy change carries its
 * repositories, since they are one `session.strategy` call; the repositories alone change only for a
 * strategy other than the app default, which names none.
 */
export function changesOf(saved: SessionSettings, draft: SettingsDraft): readonly SettingChange[] {
  const shown = shownSettings(saved, draft);
  const out: SettingChange[] = [];
  if (shown.strategy !== saved.strategy) {
    out.push({ kind: "strategy", from: saved.strategy, to: shown.strategy, repos: shown.strategy === null ? [] : shown.repos });
  } else if (shown.strategy !== null && !sameRepos(shown.repos, saved.repos)) {
    out.push({ kind: "repos", strategy: shown.strategy, from: saved.repos, to: shown.repos });
  }
  if (shown.gate !== saved.gate) out.push({ kind: "gate", from: saved.gate, to: shown.gate });
  if (!sameAutonomy(shown.autonomy, saved.autonomy)) out.push({ kind: "autonomy", from: saved.autonomy, to: shown.autonomy });
  return out;
}

/** Why Save cannot go on, checked before any call; `undefined` when it can. */
export function saveRefusal(settings: Pick<SessionSettings, "strategy" | "repos">): string | undefined {
  if (settings.strategy !== null && settings.repos.length === 0) return "Choose at least one repository this strategy applies in.";
  return undefined;
}

/** The draft once the changes of `applied` kinds are in jkb: their fields leave it. */
export function withoutApplied(draft: SettingsDraft, applied: readonly SettingKind[]): SettingsDraft {
  const next: Record<string, unknown> = { ...draft };
  for (const kind of applied) for (const field of DRAFT_FIELDS[kind]) delete next[field];
  return next as SettingsDraft;
}

/** What the change preview asks jkb (`session.strategy` with `preview`), when the strategy or its repositories change. */
export function previewOf(session: string, changes: readonly SettingChange[]): ReturnType<typeof sessionStrategyOp> | undefined {
  for (const c of changes) {
    if (c.kind === "strategy") return sessionStrategyOp(session, c.to, c.repos, true);
    if (c.kind === "repos") return sessionStrategyOp(session, c.strategy, c.to, true);
  }
  return undefined;
}

/** A strategy as the review names it: its label, or the app default with its name. */
function strategyWords(s: string | null, defaultName: string): string {
  return s === null ? `the app default (${defaultName})` : strategyLabel(s);
}

const reposWords = (repos: readonly string[]): string => (repos.length === 0 ? "none" : repos.join(", "));

const gateWords = (g: SessionGate): string => (g === "local" ? "the whole check, before every landing" : "the quick check now, the full set on CI");

const autonomyLine = (a: AutonomySetting): string => (a.on ? `on, after ${a.idleMin} idle minutes` : "off");

/** What the landing check's change to CI means, said in the review. */
export const GATE_CI_WORDS =
  "Each landing will run only the quick check of what it changed. The full set runs on CI when the staging branch is pushed, so a failure is found later. " +
  "While CI is failing on a staging branch, jkb pauses this session's quick landings onto it.";

/** The tasks waiting on you now that the preview says would stop waiting. */
export function freedTasks(widens: readonly StrategyWiden[]): readonly StrategyWiden[] {
  return widens.filter((w) => w.now === "operator" && w.after !== "operator");
}

/** One change in the review: "Strategy: a → b.", what it means, and the tasks that would stop waiting on you. */
export interface ReviewLine {
  readonly kind: SettingKind;
  readonly change: string;
  readonly detail: string;
  /** The titles of the tasks waiting on you now that would stop waiting (a strategy or scope change). */
  readonly tasks: readonly string[];
}

/** The review's parts: the question naming the session, then one line per change. */
export interface ReviewParts {
  readonly head: string;
  readonly lines: readonly ReviewLine[];
}

/** What a strategy (or its repositories) widens, from jkb's preview, and the tasks that would stop waiting on you. */
function widenLine(strategy: string | null, repos: readonly string[], widens: readonly StrategyWiden[], defaultName: string): { detail: string; tasks: readonly string[] } {
  if (strategy === null) {
    return {
      detail: `This session's coordinator then approves designs and lands only where each task's own strategy lets it (${defaultName} for a task that chose none).`,
      tasks: [],
    };
  }
  const head =
    `This session's coordinator may then approve designs and land as ${strategyLabel(strategy)} allows, in ${reposWords(repos)}. ` +
    "Each task's own strategy still applies on top; tasks you pinned by hand, and designs that need your decision, are left to you.";
  const freed = freedTasks(widens);
  if (freed.length === 0) return { detail: `${head} No task waiting on you now would stop waiting.`, tasks: [] };
  const n = freed.length === 1 ? "1 task waiting on you now" : `${freed.length} tasks waiting on you now`;
  return { detail: `${head} ${n} would stop waiting:`, tasks: freed.map((w) => w.title) };
}

/**
 * The review before Apply, in parts: the question naming the session, then each change as "from →
 * to"; for the strategy or its repositories, where it applies and what it widens (jkb's preview: the
 * tasks waiting on you now that would stop waiting, by title); for the landing check moving to CI,
 * what that means; for autonomy switched on, its idle minutes. An unchanged field is not named.
 */
export function reviewOf(session: string, changes: readonly SettingChange[], widens: readonly StrategyWiden[], defaultName: string): ReviewParts {
  const lines = changes.map((c): ReviewLine => {
    switch (c.kind) {
      case "strategy":
        return { kind: c.kind, change: `Strategy: ${strategyWords(c.from, defaultName)} → ${strategyWords(c.to, defaultName)}.`, ...widenLine(c.to, c.repos, widens, defaultName) };
      case "repos":
        return { kind: c.kind, change: `Applies in: ${reposWords(c.from)} → ${reposWords(c.to)}.`, ...widenLine(c.strategy, c.to, widens, defaultName) };
      case "gate":
        return { kind: c.kind, change: `How landings are checked: ${gateWords(c.from)} → ${gateWords(c.to)}.`, detail: c.to === "ci" ? GATE_CI_WORDS : "", tasks: [] };
      case "autonomy":
        return {
          kind: c.kind,
          change: `Work autonomously: ${autonomyLine(c.from)} → ${autonomyLine(c.to)}.`,
          detail: c.to.on ? `jkb will remind this session to keep working once it has sat idle with ready work for ${c.to.idleMin} minutes.` : "",
          tasks: [],
        };
    }
  });
  return { head: `Change these settings of session ${session}?`, lines };
}

/** The review as text: the question, then a paragraph per change, its tasks named in it. */
export function confirmWords(session: string, changes: readonly SettingChange[], widens: readonly StrategyWiden[], defaultName: string): string {
  const { head, lines } = reviewOf(session, changes, widens, defaultName);
  const para = (l: ReviewLine): string => [l.change, l.detail === "" ? "" : ` ${l.detail}`, l.tasks.length === 0 ? "" : ` ${l.tasks.join("; ")}.`].join("");
  return [head, ...lines.map(para)].join("\n\n");
}

/** What Apply did: the kinds that are now in jkb, and the first refusal, beside the field it refused. */
export interface Applied {
  readonly applied: readonly SettingKind[];
  readonly refused?: { readonly kind: SettingKind; readonly message: string };
}

type Call = (request: Parameters<typeof window.jkb.op>[0]) => Promise<Outcome<OpResponse>>;

/**
 * Apply: each change's op, in `APPLY_ORDER`, stopping at the first refusal, so what did not apply
 * stays a draft. `repo` is the one autonomy reminds about (the session's checkout's). The only caller
 * that writes a session's settings.
 */
export async function applyChanges(session: string, changes: readonly SettingChange[], repo: string | null, call: Call): Promise<Applied> {
  const applied: SettingKind[] = [];
  for (const kind of APPLY_ORDER) {
    const c = changes.find((x) => x.kind === kind);
    if (c === undefined) continue;
    let refused: string | undefined;
    switch (c.kind) {
      case "strategy": {
        const d = decodeSessionStrategy(await call(sessionStrategyOp(session, c.to, c.repos, false)));
        refused = d.ok ? undefined : d.error.message;
        break;
      }
      case "repos": {
        const d = decodeSessionStrategy(await call(sessionStrategyOp(session, c.strategy, c.to, false)));
        refused = d.ok ? undefined : d.error.message;
        break;
      }
      case "gate": {
        const d = decodeSessionGate(await call(sessionGateOp(session, c.to)));
        refused = d.ok ? undefined : d.error.message;
        break;
      }
      case "autonomy": {
        const d = decodeSessionAutonomy(await call(sessionAutonomyOp(session, c.to.on, repo, c.to.idleMin)));
        refused = d.ok ? undefined : d.error.message;
        break;
      }
    }
    if (refused !== undefined) return { applied, refused: { kind, message: refused } };
    applied.push(kind);
  }
  return { applied };
}
