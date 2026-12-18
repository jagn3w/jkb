//! A repo's onboarding state, as `onboard.status` answers it (the repo-onboarding design): the
//! checklist Code Factory's *Onboard* action shows, and the requests it makes.
//
// The Rust side is the source of truth: `jkb_core::onboard::OnboardStatus`, derived from the store
// and never stored. Which checks there are, and how each reads, is decided there; this module only
// carries them.

import type { OpResponse, Outcome } from "./daemon.js";
import { failed } from "./daemon.js";

/** How a check reads (`jkb_core::onboard::CheckState`). */
export type OnboardCheckState = "done" | "missing" | "attention" | "info" | "unknown";

/** One fact of a repo's onboarding state. */
export interface OnboardCheck {
  /** Its stable name (`repo`, `triage_step`, `gate`, …). */
  readonly name: string;
  readonly state: OnboardCheckState;
  /** What it found, in a line. */
  readonly detail: string;
}

/** The part of `jkb_core::onboard::OnboardStatus` the app reads. */
export interface OnboardStatus {
  readonly repo: string;
  readonly namespace: string;
  /** The repo's triage step, `step:inbox@<repo>`. */
  readonly triageStep: string;
  readonly triageExists: boolean;
  /** The top-level designs (the overview), by uid. */
  readonly overview: readonly string[];
  readonly checks: readonly OnboardCheck[];
}

/** The requests, as `jkb_api::Request` serializes them. */
export const onboardOps = {
  /** The store half of `repo`'s onboarding state. */
  status: (repo: string) => ({ op: "onboard.status", repo }),
  /**
   * Register the drafting session the app is about to start as a designer of `repo`'s designs
   * (`designs/<repo>`, made before or after): it creates and edits that repo's designs, and nothing
   * else — it can never approve or land. The operator's op, sent before Claude starts.
   */
  repoDesigner: (session: string, repo: string) => ({ op: "session.role", session, role: "designer", repo }),
} as const;

/** The Open work design every onboarded repo has (`jkb_core::design::plan::triage_design_uid`). */
export function triageDesign(repo: string): string {
  return `design:open-work@${repo}`;
}

const STATES: readonly string[] = ["done", "missing", "attention", "info", "unknown"];

function isObject(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null && !Array.isArray(v);
}

function isCheck(v: unknown): v is OnboardCheck {
  return isObject(v) && typeof v["name"] === "string" && typeof v["state"] === "string" && STATES.includes(v["state"]) && typeof v["detail"] === "string";
}

/** `onboard.status`, checked. */
export function decodeOnboardStatus(o: Outcome<OpResponse>): Outcome<OnboardStatus> {
  if (!o.ok) return o;
  const s: unknown = o.value.result === "onboarding" ? o.value["status"] : undefined;
  if (
    !isObject(s) ||
    typeof s["repo"] !== "string" ||
    typeof s["namespace"] !== "string" ||
    typeof s["triage_step"] !== "string" ||
    typeof s["triage_exists"] !== "boolean" ||
    !Array.isArray(s["overview"]) ||
    !s["overview"].every((u) => typeof u === "string") ||
    !Array.isArray(s["checks"]) ||
    !s["checks"].every(isCheck)
  ) {
    return failed("internal", "jkb serve did not answer with a well-formed `onboarding`");
  }
  return {
    ok: true,
    value: {
      repo: s["repo"],
      namespace: s["namespace"],
      triageStep: s["triage_step"],
      triageExists: s["triage_exists"],
      overview: s["overview"] as readonly string[],
      checks: (s["checks"] as readonly OnboardCheck[]).map((c) => ({ name: c.name, state: c.state, detail: c.detail })),
    },
  };
}

/** Whether the bookkeeping setup (`jkb onboard <dir> --apply`) still has something to add. */
export function setupMissing(status: OnboardStatus): boolean {
  return status.checks.some((c) => (c.name === "repo" || c.name === "triage_step") && c.state === "missing");
}

/**
 * The design a drafting session is recorded under: the overview when the repo has one, else its Open
 * work design, which the setup creates with the triage step.
 */
export function sessionDesign(status: OnboardStatus): string {
  return status.overview[0] ?? triageDesign(status.repo);
}
