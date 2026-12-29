//! One session's History for the Lanes tests (history-lanes.test.mjs renders it without a window,
//! history-lanes-smoke.test.mjs serves it to the app): 40 tasks over three days, one of them with a
//! title 300 characters long, in the wire shapes `session.summary` and `timeline.session` answer with.

export const HOUR = 3_600_000;

/** A title from before the length limit, 300 characters long, ending in a letter. */
export const LONG = `Work queue: ${"a title from before the length limit, which goes on and on ".repeat(6)}`.slice(0, 299).concat("s");

/**
 * The lanes the Lanes view draws for `lanesFixture(now)` over its default range, the 24 hours to `now`:
 * one per open task (10), and one folded lane for the group finished within the last day; the group
 * finished days ago has no mark in range, so it gets none. history-lanes.test.mjs pins this to
 * `lanesOf`. It holds only while the app's clock reads `now`: a fixture drawn a day before the app
 * reads it has every finished group out of range, and draws 10.
 */
export const LANES_IN_DAY = 11;

/**
 * The session as of `now`: 10 open tasks it holds (the first with the long title; the first five one
 * swarm group), 15 tasks of a finished group worked within the last day, and 15 of a finished group
 * worked two to three days ago. Each task has two events an hour apart.
 */
export function lanesFixture(now, session = "s-lanes") {
  const specs = Array.from({ length: 40 }, (_, i) => {
    const uid = `task:t${String(i).padStart(2, "0")}`;
    if (i < 10) return { uid, title: i === 0 ? LONG : `Open task ${i}`, group: i < 5 ? "lead:task:t00" : `task:${uid}`, phase: "implement", status: "in_progress", claimed: true, at: now - (i + 1) * 2 * HOUR };
    if (i < 25) return { uid, title: `Landed task ${i}`, group: "branch:fleet/one", phase: "landed", status: "done", claimed: false, at: now - (i - 9) * HOUR };
    return { uid, title: `Older landed task ${i}`, group: "branch:fleet/two", phase: "landed", status: "done", claimed: false, at: now - 48 * HOUR - (i - 24) * HOUR };
  });
  const hold = (s) => ({
    uid: s.uid,
    title: s.title,
    status: s.status,
    phase: s.phase,
    claimed: s.claimed,
    claimed_at_ms: s.claimed ? s.at : null,
    bound_agents: [],
    strategy: null,
    unreadable: null,
    branch: null,
    onto: null,
    lead: null,
    pr: null,
    waits_on: [],
    review_rounds: 0,
    group: s.group,
    group_agents: [],
    touched_ms: s.at,
    earlier: false,
  });
  const ev = (s, at_ms, id) => ({
    at_ms, source: "workflow", id, task: s.uid, event: "submit_work", from: "implement", to: "review", actor: "swarm-implementer@agent-x", role: "implementer",
    reason: null, detail: null, refused: false, argv: null, outcome: null, exit: null, duration_ms: null, design: null, subject: null, quote: null,
  });
  const summary = { session, state: "live", cwd: "/w", started_at_ms: now - 72 * HOUR, ended_at_ms: null, claims: 10, last_event_ms: now, stalled: false, stalled_for_ms: null };
  return {
    now,
    card: {
      summary,
      name: { rung: "operator", name: "Build the lanes" },
      branch: "fleet/lanes",
      repo: "jkb",
      prompt: null,
      holds: specs.map(hold),
      agents: [],
      strategy: null,
      process_started_ms: now - 72 * HOUR,
    },
    timeline: {
      summary,
      tasks: specs.map((s) => ({ uid: s.uid, title: s.title, status: s.status, holds_claim: s.claimed, claimed_at_ms: s.claimed ? s.at : null, bound_agents: [] })),
      // Newest first, as the daemon pages them.
      events: specs.flatMap((s, i) => [ev(s, s.at, 2 * i + 1), ev(s, s.at - HOUR, 2 * i + 2)]).sort((a, b) => b.at_ms - a.at_ms),
      next: null,
    },
  };
}
