//! The words every screen uses for how a task moves and who acts: phases and statuses, roles, the
//! moves of a workflow (its events), and the operator-reserved decisions a strategy hands to a role or
//! keeps for the operator. One module, so the Workflows tab, *Agents & rules* and the Work tab never
//! word the same fact two ways; nothing else renders a raw phase, role or event id outside a detail
//! fold or a hover.
//
// The words are presentation, the app's (the design's open question 2): jkb keeps its own ids, which
// the CLI prints, and every id this module does not know is shown spaced (`needs_review` → "needs
// review"), never dropped.

/** An id this module has no words for, readable: its underscores spaced. */
export function spaced(id: string): string {
  return id.replaceAll("_", " ");
}

// ---- phases and statuses -----------------------------------------------------------------------

/** A workflow phase in plain words. */
export const PHASE_WORDS: Readonly<Record<string, string>> = {
  design: "designing",
  design_review: "awaiting design approval",
  implement: "implementing",
  review: "in review",
  systemic_review: "in systemic review",
  landable: "ready to land",
  landed: "landed",
  cancelled: "cancelled",
};

/** A task lifecycle status in plain words. */
export const STATUS_WORDS: Readonly<Record<string, string>> = {
  open: "not started",
  in_progress: "in progress",
  needs_review: "awaiting review",
  done: "done",
  cancelled: "cancelled",
};

/** A phase in plain words; one this app does not know, spaced. */
export function phaseWord(phase: string): string {
  return PHASE_WORDS[phase] ?? spaced(phase);
}

/** A lifecycle status in plain words; one this app does not know, spaced. */
export function statusWord(status: string): string {
  return STATUS_WORDS[status] ?? spaced(status);
}

/** A state of either machine in plain words: `workflow` states are phases, `lifecycle` ones statuses. */
export function stateWord(machine: "workflow" | "lifecycle", state: string): string {
  return machine === "workflow" ? phaseWord(state) : statusWord(state);
}

// ---- roles -------------------------------------------------------------------------------------

/** A role as a newcomer reads it: the operator is always "you". */
export const ROLE_WORDS: Readonly<Record<string, string>> = {
  operator: "you",
  coordinator: "coordinator",
  designer: "designer",
  implementer: "implementer",
  reviewer: "reviewer",
  systemic_reviewer: "systemic reviewer",
  investigator: "investigator",
  advocate: "advocate",
  judge: "judge",
};

/** One role in words; one this app does not know, spaced. */
export function roleWord(role: string): string {
  return ROLE_WORDS[role] ?? spaced(role);
}

/** Who a list of roles names, the operator read as "you": "you, coordinator"; "nobody" for none. */
export function whoWords(roles: readonly string[]): string {
  return roles.length === 0 ? "nobody" : roles.map(roleWord).join(", ");
}

/** The same as alternatives, for "who may": "you or coordinator"; "nobody" for none. */
export function whoOr(roles: readonly string[]): string {
  const words = roles.map(roleWord);
  if (words.length === 0) return "nobody";
  if (words.length === 1) return words[0] as string;
  return `${words.slice(0, -1).join(", ")} or ${words.at(-1) as string}`;
}

/** Who a toggle names, each with whether it is the operator (shown as **you**). */
export function toggleWho(t: { readonly roles: readonly string[] }): readonly { readonly name: string; readonly you: boolean }[] {
  return t.roles.map((r) => (r === "operator" ? { name: "you", you: true } : { name: roleWord(r), you: false }));
}

/**
 * Who acts at a step, as the graph's node prints it: the roles other than the operator, who may
 * always act; "you" when only the operator does; empty when nobody acts (an ending). The full list,
 * "you" included, is the step's hover and its panel.
 */
export function actorsLine(actors: readonly string[]): string {
  if (actors.length === 0) return "";
  const others = actors.filter((r) => r !== "operator");
  return others.length === 0 ? "you" : whoOr(others);
}

// ---- moves -------------------------------------------------------------------------------------

/** What a move (a workflow or lifecycle event) does, in a short phrase. */
export const MOVE_WORDS: Readonly<Record<string, string>> = {
  // the workflow
  submit_design: "design submitted",
  approve_design: "design approved",
  reject_design: "design sent back",
  submit_work: "work submitted",
  review_passed: "review passed",
  review_failed: "review failed",
  review_repeated: "same problems again",
  submit_systemic: "cause found",
  systemic_redesign: "needs a redesign",
  rework: "sent back for rework",
  observed_landed: "landed",
  observed_cancelled: "cancelled elsewhere",
  cancel: "cancelled",
  reopen: "reopened",
  override: "moved by hand",
  revisit_design: "design sent back to you",
  declare: "your decisions named",
  // the task lifecycle
  start: "work started",
  submit_for_review: "sent for review",
  request_changes: "changes asked for",
  land: "landed",
  abandon: "put back",
  observed_owner_gone: "its owner went away",
  set_from_file: "set from its file",
};

/** A move in words; one this app does not know, its id spaced. */
export function moveWord(event: string): string {
  return MOVE_WORDS[event] ?? spaced(event);
}

/** A row as the words need it: `jkb_api::workflows::GraphEdge`'s fields. */
export interface MoveRow {
  readonly event: string;
  readonly reconciled: boolean;
  readonly roles: readonly string[];
  readonly fired_by: string;
  readonly guarded: boolean;
  readonly guard: string | null;
}

/**
 * Who makes a move, in words: jkb on its own when the fact it waits for is recorded (an
 * observation), jkb as part of the step that moves the task (`applied`), or the roles that may.
 */
export function moverWords(t: MoveRow): string {
  if (t.reconciled) return "jkb, on its own, when it sees the fact";
  if (t.fired_by === "applied") return "jkb, as part of the step that makes it";
  // `fired_by` is the roles joined, as jkb words them; a row that lists no roles still names them there.
  if (t.roles.length === 0) return t.fired_by === "no one" || t.fired_by === "" ? "no one under this strategy" : whoOr(t.fired_by.split(", "));
  return whoOr(t.roles);
}

/** Whether jkb makes a move on its own (an observation), rather than a person or an agent. */
export function madeByJkb(t: Pick<MoveRow, "reconciled">): boolean {
  return t.reconciled;
}

/** What must hold for a move, in words; `undefined` for one that needs nothing. */
export function conditionWords(t: Pick<MoveRow, "guarded" | "guard">): string | undefined {
  if (!t.guarded) return undefined;
  return t.guard ?? "a check jkb makes first";
}

// ---- decisions ---------------------------------------------------------------------------------

/** The operator-reserved decisions a strategy can hand to a role, or keep for the operator. */
export type DecisionKey = "approve_design" | "approve_operator_design" | "land" | "edit_design" | "run_outside" | "grant_reviewer";

/** One decision and its toggle (`null`: no strategy hands it to anyone). */
const DECISIONS: readonly { readonly key: DecisionKey; readonly toggle: string | null; readonly words: string }[] = [
  { key: "approve_design", toggle: "approves_design", words: "approve designs" },
  // jkb keeps a design that touches one of the operator's decisions (security, cost, a reversal of
  // theirs, a flagged screen) for the operator whatever the strategy says: the exception to the row
  // above, listed only where that row is handed to the role (`decisionsFor`).
  { key: "approve_operator_design", toggle: null, words: "approve designs that touch your decisions" },
  { key: "land", toggle: "lands", words: "land" },
  { key: "edit_design", toggle: "edits_design", words: "edit designs" },
  { key: "run_outside", toggle: null, words: "run anything outside the sandbox (run requests)" },
  { key: "grant_reviewer", toggle: null, words: "grant reviewers" },
];

/** A strategy toggle as the decisions read it (`workflow.strategies`' and `session.summary`'s). */
export interface DecisionToggle {
  readonly name: string;
  readonly roles: readonly string[];
  /** For a phase-valued toggle (`edits_design`): where its holder holds it. */
  readonly phases?: readonly string[];
}

/** Whether a role may make one operator-reserved decision without asking, under one strategy. */
export interface Decision {
  readonly key: DecisionKey;
  /** The decision, in words: "approve designs". */
  readonly words: string;
  /** The role may make it without asking the operator. */
  readonly may: boolean;
  /** For `edit_design`: the phases where it may (its words already plain). Empty otherwise. */
  readonly phases: readonly string[];
  /** No strategy hands it to anyone: always the operator's. */
  readonly always: boolean;
  /** Every role the strategy lets make it, the operator first; `["operator"]` for an `always`. */
  readonly holders: readonly string[];
  /** The toggles were not answered (an older jkb): `may` is then `false`, never guessed. */
  readonly unknown: boolean;
}

/** What the approve-designs line says where a role may approve designs but not those touching your decisions. */
export const APPROVE_EXCEPT = ", except those that touch your decisions";

/**
 * For each operator-reserved decision — approve a design, land, edit a design (and where), run
 * something outside the sandbox, grant a reviewer — whether `role` may make it under a strategy whose
 * toggles are `toggles`, or must ask the operator. The one derivation the header's "waiting on you",
 * the Work tab's, *Agents & rules*' Decisions and the graph's "who acts" read: a rule every caller
 * re-derived is how they came to disagree. The operator may make every one; `role === null` (no role
 * known) may make none.
 *
 * Where `role` (not the operator) may approve designs, approving one that touches the operator's
 * decisions is still the operator's (jkb refuses it whatever the strategy says): the approve-designs
 * line then says so, and `approve_operator_design` is listed, always the operator's. Anywhere else it
 * is no exception, and is left out.
 */
export function decisionsFor(toggles: readonly DecisionToggle[] | undefined, role: string | null): readonly Decision[] {
  const out = DECISIONS.map((d): Decision => {
    if (d.toggle === null) {
      return { key: d.key, words: d.words, may: role === "operator", phases: [], always: true, holders: ["operator"], unknown: false };
    }
    const t = toggles?.find((x) => x.name === d.toggle);
    const holders = t === undefined ? ["operator"] : t.roles.includes("operator") ? [...t.roles] : ["operator", ...t.roles];
    const phases = (t?.phases ?? []).map(phaseWord);
    const may = role === "operator" || (role !== null && t !== undefined && t.roles.includes(role) && (d.key !== "edit_design" || (t.phases ?? []).length > 0));
    return { key: d.key, words: d.words, may, phases: role === "operator" ? [] : phases, always: false, holders, unknown: t === undefined };
  });
  const excepted = role !== "operator" && out.some((d) => d.key === "approve_design" && d.may);
  return out
    .filter((d) => d.key !== "approve_operator_design" || excepted)
    .map((d) => (excepted && d.key === "approve_design" ? { ...d, words: `${d.words}${APPROVE_EXCEPT}` } : d));
}

/** Whether only the operator may make decision `key` under `toggles`: what "waiting on you" means. */
export function onlyYou(toggles: readonly DecisionToggle[] | undefined, key: DecisionKey): boolean {
  const d = decisionsFor(toggles, null).find((x) => x.key === key);
  return d !== undefined && !d.unknown && d.holders.every((r) => r === "operator");
}

/** What whoever acts at a step does there, in one plain sentence; the CLI's instruction is the step's `next_step`. */
const DOING: Readonly<Record<string, string>> = {
  "workflow:design": "Writes the design into the task, then submits it.",
  "workflow:design_review": "Reads the design, then approves it or sends it back.",
  "workflow:implement": "Builds the change and commits it, then submits the work for review.",
  "workflow:review": "Reviews the change. jkb moves the task on when the review round is recorded.",
  "workflow:systemic_review": "Finds why the same problems keep coming back, then sends the task back with the cause, or back to its design.",
  "workflow:landable": "Lands the reviewed work onto its target branch.",
  "workflow:landed": "Nothing: the work has landed.",
  "workflow:cancelled": "Nothing: the task was stopped without landing.",
  "lifecycle:open": "Nothing yet: the task waits for someone to claim it and start.",
  "lifecycle:in_progress": "Whoever claimed the task works on it.",
  "lifecycle:needs_review": "The work waits for its review.",
  "lifecycle:done": "Nothing: the work has landed.",
  "lifecycle:cancelled": "Nothing: the task was stopped without landing.",
};

/** What happens at a step, in a sentence; a step this app does not know says so. */
export function stateDoing(machine: "workflow" | "lifecycle", state: string): string {
  return DOING[`${machine}:${state}`] ?? "This app has no words for this step yet; the fold below has jkb's own.";
}

/** A decision's line in a grid: who holds it, with the phases where one is phase-limited. */
export function holderWords(d: Decision): string {
  const who = whoWords(d.holders);
  return d.key === "edit_design" && d.phases.length > 0 ? `${who} (others in ${d.phases.join(", ")})` : who;
}
