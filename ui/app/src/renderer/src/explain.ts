//! Every plain hover explanation in the app, said once (the shell design, "Every derived word
//! explains itself, for operators at every level"). Anything the app derives, counts or names in
//! jkb's own terms — a time, a count, a state, a phase, a role, a dot, a badge, a glyph, a dimmed row,
//! a jkb word — explains itself here, in one or two plain sentences: what it means; what it counts,
//! and what it does not; where it comes from; and what to do about it, when there is something to do.
//!
//! The UI never writes an explanation inline: it asks this module (`EXPLAIN.<tab>.<term>`), and an
//! `Explained` (`Explained.tsx`) shows it behind the dotted underline. A test (`explain.test.mjs`)
//! checks that every key the renderer asks for is here, and that the text reads without jkb jargon.
//!
//! A button's description (`aria-description`) lives here too: a button acts and opens no hover
//! card, but a screen reader still says what it does.

import { times, type JournalChip, type SessionName, type SpanState } from "@jkb/core";

import type { Badge, SubTab } from "./sessions/work";
import type { ContainerNeed } from "./setup/containerNeeds";

/** `ms` as the operator's local clock shows it: `14:02` (as `executions/review.ts` says it). */
const clock = (ms: number): string => {
  const d = new Date(ms);
  return `${String(d.getHours()).padStart(2, "0")}:${String(d.getMinutes()).padStart(2, "0")}`;
};

/** A detail jkb or the system gave (an error, a reason), as the sentence after an explanation. */
const detail = (said: string | undefined): string => {
  if (said === undefined || said.trim() === "") return "";
  const s = said.trim();
  return ` ${s}${/[.!?]$/.test(s) ? "" : "."}`;
};

/** What about the container needs the operator, and what to do: the Setup dots' sentence. */
const CONTAINER_NEED: Record<ContainerNeed, string> = {
  docker: "Docker is not reachable, so the container cannot run. Start Docker, then press Refresh.",
  missing: "there is no container, so no agent can run in it. Build creates and starts it.",
  stopped: "it is not running, so no agent can run in it. Build starts it again.",
  verify: "the last Verify failed. Its row's Output says what failed; Verify again once it is fixed.",
};

/** What a changed file's status letter means (`jkb code changes`' statuses). */
function statusWords(status: string): string {
  switch ((status[0] ?? "").toUpperCase()) {
    case "A":
      return "Added: a new file, not in the base.";
    case "M":
      return "Modified: changed since the base.";
    case "D":
      return "Deleted: in the base, and no longer here. Open it to see what was removed.";
    case "R":
      return "Renamed: moved from another path since the base, and perhaps changed too.";
    case "C":
      return "Copied: a new file copied from another one, and perhaps changed too.";
    case "T":
      return "Type changed: it was a file and is now a link, or the other way around.";
    case "I":
      return "Ignored here: the base has this file, but this copy's ignore rules hide it, so it is left out of what a run would use.";
    default:
      return `Changed since the base, as git says it: ${status}.`;
  }
}

/** What each line of a repository's onboarding checklist is about (`onboard.status`'s check names). */
const ONBOARD_CHECKS: Readonly<Record<string, string>> = {
  repo: "Whether jkb knows this repository and reads its README and docs, so commands run anywhere in it know which repository they are in.",
  task_files: "Checklists in the repository that jkb reads as tasks. Which files count is your choice, so an unread one is only listed.",
  triage_step: "The inbox where this repository's new work waits until it is placed in a plan.",
  overview: "The top design that describes the whole repository, with the designs for its parts nested under it.",
  proposed: "How much design text is waiting for your approval. Nothing a session writes counts until you approve it.",
  sources: "The repository's documents, and whether each design records the ones it was drafted from and still matches them.",
  inbox: "How many open tasks are still in the inbox, waiting to be placed in a plan.",
  legacy_partition: "Tasks filed in an older place that this repository's views no longer reach. The drafting session proposes where they move.",
  unplanned: "Open tasks of this repository that no plan reaches, so no queue shows them.",
  gate: "The check a task's work must pass before it lands. Only you set it, on this machine.",
  repo_changes: "Whether the repository itself points at jkb and holds its generated docs. That change is filed as one task, never written by the setup.",
  strategy: "How new tasks in this repository move from design to landing: the default way, for now.",
};

/** How a line of the onboarding checklist reads. */
const ONBOARD_STATES: Readonly<Record<string, string>> = {
  done: "Done: this holds.",
  missing: "Missing: the setup or the drafting session adds it.",
  attention: "Needs a look: it holds in a way you may want to change.",
  info: "For your information: never a problem in itself.",
  unknown: "Not known from here: it is read from the repository's files.",
};

/** *Ask a session…* beside a selection, in Code and in a design's document alike. */
const ASK_SELECTION =
  "Asks a Claude session about the selected text: one this app is running, or a new one. Your question is typed in as you, after a note of where the text is and the text itself.";

/** "1 thing" / "2 things". */
const count = (n: number, one: string, many: string): string => (n === 1 ? `1 ${one}` : `${n} ${many}`);

/** What each board column holds: the stage of the work its tasks are at. */
const BOARD_STAGE: Readonly<Record<string, string>> = {
  design: "Being designed: the design is gathered and written.",
  design_review: "Its design waits for approval before any code is written.",
  implement: "Being built: the code is written, first or again after a review found problems.",
  review: "Waiting for, or in, a review round.",
  systemic_review: "Review kept finding problems in the same place, so the cause is being looked for.",
  landable: "The last review was clean: it waits to be landed.",
  landed: "Finished: it landed, or was marked done.",
  cancelled: "It will not be done.",
};

/** What each move does, as the board's confirm says it. */
const BOARD_EVENT: Readonly<Record<string, string>> = {
  submit_design: "Hands the written design on: to approval, or straight to building where the rules skip approval.",
  approve_design: "Approves the design, so building can start.",
  reject_design: "Sends the design back to be written again.",
  submit_work: "Hands the built work to review.",
  submit_systemic: "Records the cause a systemic review found as a fix to the code, and sends the work back to building.",
  systemic_redesign: "Records that the cause found changes the design itself, and sends the work back to design.",
  rework: "Sends work that was ready to land back to building.",
  cancel: "Cancels the work: it will not be done. Any agents working on it lose their access.",
  reopen: "Picks finished or cancelled work back up, in building. The task itself must be reopened first.",
};

export const EXPLAIN = {
  // ---- a value shown cut short ---------------------------------------------------------------------
  /** A name, a command or a path the layout cuts off: the card has all of it. */
  full: {
    name: (value: string) => `The full name: ${value}${/[.!?)]$/.test(value) ? "" : "."}`,
    command: (value: string) => `The whole command, as it will run: ${value}${/[.!?)]$/.test(value) ? "" : "."}`,
    dir: (value: string) => `The directory it runs in, as the session named it: ${value}${/[.!?)]$/.test(value) ? "" : "."}`,
    where: (subject: string | null, dir: string) =>
      `${subject === null ? "" : `What it was started on: ${subject}. `}Where it ran: ${dir}${/[.!?)]$/.test(dir) ? "" : "."}`,
  },

  // ---- the top bar -------------------------------------------------------------------------------
  app: {
    /** The red dot on the Sessions tab. */
    tabDot: (n: number) =>
      `${count(n, "session needs", "sessions need")} you: a run request waiting for your review, Claude waiting for your answer or permission, or a failed run you have not opened.`,
    /** The red dot on the Setup tab: the container needs the operator. */
    setupDot: (need: ContainerNeed) => `The container needs you: ${CONTAINER_NEED[need]} Open Setup's Container section to act on it.`,
  },

  // ---- Sessions: the strip and the header --------------------------------------------------------
  sessions: {
    chipDot:
      "This session needs you: a run request is waiting for your review, Claude is waiting for your answer or permission, or one of its runs failed and you have not opened it.",
    chipStalled:
      "This session has a task but has recorded no step for 30 minutes or more. Typing and tool calls in its terminal don't count. Look at its terminal: it may be waiting on you, or stuck.",
    chipDrop: "Takes the chip off the strip. The session itself is left as it is.",
    notSeenSince:
      "These are still listed as running, but none has been seen for 7 days. Nothing proves they ended: a session stops being seen when its Claude process stops reporting.",
    moreLive: "Running now, past the ones the strip has room for.",
    need: "How many things in this session wait on you now: run requests to review, tasks whose next step only you can take, and failed runs you have not opened. They are listed beside the terminal.",
    branches:
      "This session's checkout was not read, and its tasks are on these branches. One of them is not the session's branch: a coordinator's tasks land one after another.",
    branch: "The git branch checked out where this session runs.",
    /** The branch, with when it was read: re-read on every refresh, and every 30 s for the session shown. */
    branchRead: (at: number, failed: boolean) =>
      failed
        ? `The git branch last seen checked out where this session runs, read at ${clock(at)}. Reading it again failed: its directory may be gone, so it may have changed since.`
        : `The git branch checked out where this session runs, read at ${clock(at)}. It is read again on every refresh, and every 30 seconds while this session is shown.`,
    /** The branch's card: when it was read, and whether that read failed; plain when it was never timed. */
    branchSeen: (seen: { readonly at: number; readonly current: boolean } | undefined) =>
      seen === undefined ? EXPLAIN.sessions.branch : EXPLAIN.sessions.branchRead(seen.at, !seen.current),
    /** The session's strategy, and its open tasks that run another. */
    strategy: (own: string, differ: readonly { readonly title: string; readonly runs: string | null; readonly why: string }[]) =>
      `This session's strategy is ${own}: what its unlanded tasks and the tasks it takes on from now get. ${
        differ.length === 0
          ? "Every open task of it runs that one."
          : `${count(differ.length, "open task follows", "open tasks follow")} other rules: ${differ
              .map((d) => (d.runs === null ? `${d.title} (its strategy cannot be read: ${d.why})` : `${d.title} runs ${d.runs} (${d.why})`))
              .join("; ")}. Click to see how their rules differ, in Agents & rules.`
      } Finished tasks ran what they ran and are not counted.`,
    ownStrategy:
      "The strategy this session's work follows: who approves designs, who lands, and what the reviews must show. Its version is the newest one. Agents & rules says what it lets this session decide alone.",
    role: "Opens Agents & rules: the role this session acts as, how many helper agents are running now (named by their kind when they are all one kind, like implementers), and the strategy its tasks follow. A helper runs from when it starts until it finishes, and runs again if it is sent more work after that. Helpers that have finished are listed there, folded.",
    /** Where a session's name came from (Rust picks the source; this only says which). */
    name: (n: SessionName, shown: string, landings: readonly { readonly onto: string | null; readonly landed: number; readonly pr: number | null }[] = []) =>
      `${shown}${/[.!?)]$/.test(shown) ? "" : "."} ${nameSource(n)}${n.rung === "work" && landings.length > 0 ? ` ${EXPLAIN.sessions.landedBranches(landings)}` : ""}`,
    needWords: "What Claude in this terminal is waiting for, as it reported it: your answer to a question, or your permission to use a tool.",
    lastStep:
      "The last time this session or its agents moved a task, recorded a review, or filed a run request. Typing and tool calls in the terminal don't count.",
    renameField: "Enter keeps this name, Escape leaves it as it was. An empty name goes back to the name it would have had.",
    rename: "Gives this session a name of your own, over the one it is given.",
    shellHere: "Opens a login shell in the container, in this session's checkout, in the Shells tab.",
    copyId: "Copies the session's id, which claude --resume takes.",
    endSession: "Stops this session's Claude process, after asking.",
    endNoTerminal: "This app runs no terminal for this session, so it cannot end it.",
    endEnded: "Its program has already ended.",
    requestTab:
      "A run request you opened, its review or its output. It stays here while you look at the other sub-tabs, and closes itself once the request has ended and you have seen how. A session keeps three; opening a fourth closes the oldest.",
    requestTabClose: "Closes this tab. The request itself is not touched: a waiting one stays in the list beside the terminal, and a finished one is in History.",
    /** The sub-tab badges: a count or a dot. */
    badge: (tab: SubTab, b: Badge) => badgeWords(tab, b),
    // The terminal area, for a session this app does not run.
    elsewhere:
      "jkb lists this session as running, but this app has no terminal for it: it runs in an earlier run of the app, or in another editor.",
    seen: "When this session's Claude process last reported in. It stops reporting when it ends, or when it is stuck.",
    checkAgain:
      "Looks in the container for this session's process: if it is gone, the session is marked ended. Then reads the list again.",
    resume: "Starts claude --resume for this session in the container, in its own directory, here in this pane.",
    resumeNotUuid: "Only a session whose id is a lowercase uuid can be resumed.",
    // The Ended state's summary line, beside Resume here.
    endedAt: (ago: string) => `When this session ended, as jkb recorded it: ${ago} ago.`,
    landedOn: (n: number, onto: string | null) =>
      onto === null
        ? `${count(n, "of its tasks has", "of its tasks have")} landed, with no landing branch recorded.`
        : `${count(n, "of its tasks has", "of its tasks have")} landed on ${onto}, the branch the work joins before it reaches main.`,
    landedPr: (pr: number) => `The pull request that branch reaches main through, as its tasks recorded it: #${pr}.`,
    landedBranches: (landings: readonly { readonly onto: string | null; readonly landed: number; readonly pr: number | null }[]) =>
      `Its finished work landed on these branches: ${landings
        .map((l) => `${l.onto ?? "no branch recorded"}, ${l.landed} landed${l.pr === null ? "" : ` (pull request #${l.pr})`}`)
        .join("; ")}.`,
    cancelledCount: "Its tasks that were cancelled: they will not be done. They are listed with the finished work.",
    openCount: "Its tasks not finished yet. They are listed first below: what resuming this session picks up.",
    ended:
      "How the session ended, as jkb recorded it: exited or cleared from inside Claude, closed, its process gone (found by a check, often after a rebuild), or you ended it here with End session.",
  },

  // ---- Sessions: the Work sub-tab ------------------------------------------------------------------
  work: {
    landing:
      "The branch this work lands on, as its tasks last recorded: usually a staging or integration branch, which reaches main by a pull request. How many commits it is ahead of main is not shown: jkb does not read git.",
    noLanding: "These tasks record no branch to land on yet: no session has started their work with a target.",
    noBranch: "None of this group's tasks records the branch its work is on.",
    pr: "The pull request this branch lands through, as its tasks recorded it.",
    glyph: "● this session has claimed the task, so it is its work. ○ one of its agents works on it, and the session has not claimed it.",
    you: "Its current step is a decision only you can make under its strategy: approving its design, or landing it.",
    landed: "Tasks that have finished, landed or cancelled, folded away so the open work comes first. Open it to list them, one line each; a title opens that task.",
    earlier:
      "Open tasks this session does not hold now: it has no claim on them, no agent of it is on them, and nothing has happened on them since this session's current Claude process started. Left by an earlier run, they are listed apart so they are not read as its work; nothing here releases or changes them.",
    notStarted: "Its design is approved and no helper agent is building it yet. The session holding its claim is not the same as someone building it.",
    /** A row's phase words: not started, else the step it is at. */
    rowPhase: (notStarted: boolean, phase: string, workflow: string | null) => (notStarted ? EXPLAIN.work.notStarted : EXPLAIN.work.phase(phase, workflow)),
    end: (end: string) =>
      end === "cancelled" ? "Cancelled: this task will not be done." : "Landed: this task's work is in its landing branch.",
    resume: "No agent works on this task now: the session that claimed it has ended. Resume this session and it picks the task up.",
    groupState:
      'Who is on this group\'s work: each agent working on one of its tasks, by role, with ← while it is in a tool call. ' +
      '"no implementer on it" or "no reviewer on it": a task is being built or reviewed, and no agent of this session works on it. ' +
      '"review round N": how many review rounds are recorded for its tasks.',
    phase: (phase: string, workflow: string | null) =>
      `The step this task is at${workflow === null ? "" : ` under its strategy, ${workflow}`}: jkb calls it "${phase}". The bar beside it shows how far along that is.`,
    agentOnIt: "The agent working on this task. ← means it is in a tool call right now.",
    waits: "Another task has to finish first: this one cannot move until it does.",
    mustFix: "A review finding that has to be fixed before the task can land.",
    findingStatus: "Where this finding stands. A finding is a task of its own: open, in progress, done or cancelled.",
  },

  // ---- Sessions: Agents & rules ----------------------------------------------------------------------
  agents: {
    toolCall: "← this agent is in a tool call right now.",
    finished:
      "Helper agents this session started that have finished: Claude Code reported each one's stop, or the session itself ended. They keep their task and their review records.",
    lastStep:
      "When this agent last recorded a step in jkb: a task move, a claim, a review round, a run request. Typing and tool calls in its terminal don't count.",
    started: "When jkb first saw this helper agent: when it started.",
    lastActiveColumn:
      "The latest time jkb saw this agent at work: when it started or was sent more work, or the last step it recorded, whichever is later. A running agent that has recorded nothing yet still shows when it started.",
    /** A row's last-active time, with its last recorded step. */
    lastActive: (step: string | undefined) =>
      step === undefined
        ? "It has recorded no step in jkb yet: no task move, review round or run request. That is normal for a reviewer, which reads and reports, and for an agent that has just started."
        : `Its last recorded step in jkb, a task move, a review round or a run request, was ${step}.`,
    noTask:
      "Not on a task: an agent is tied to a task when it first changes one in jkb. A code reviewer reviews a change, not a task, so it never is. The main agent works for the whole session.",
    /** The decisions a strategy hands out, each said once. */
    decision: {
      approve_design: "Approving a task's design, so building it can start.",
      land: "Landing a task: merging its reviewed work onto its target branch.",
      edit_design: "Changing the text of a task's design after it was written.",
      run_outside: "Running a command outside the sandbox, such as a push: the session files a run request and you run it. No strategy changes this.",
      grant_reviewer: "Starting a reviewer with its own credential. Only you may, so no session reviews its own work. No strategy changes this.",
    },
    mayAlone: "Decisions this session's strategy lets its main agent make without asking you.",
    waitsForYou: "Decisions that wait for you under this session's strategy. Run requests and granting reviewers always do.",
    appDefault:
      "The strategy every task follows unless something else is chosen. Choosing it here means this session follows the app default, and follows it again if the default changes later.",
    pinnedDefault: "This session chose the default strategy by name, so it keeps it even if the app default changes later. Follow the app default switches it back to following whatever the default is.",
    followDefault: "Makes this session follow the app default again: its new work then runs whatever the default strategy is, now and after it changes.",
    followsDefault: "This session chose nothing, so its new work follows the app default strategy, set in Setup › Workflows.",
    sameDecisions: "Its decisions are the same as this session's: the difference is elsewhere, such as its review rules or an older version.",
    moveOnto: "Asks jkb what would change, shows you how many tasks move, and moves only these tasks onto this session's strategy if you confirm. Tasks you pinned by hand are never moved.",
    pinnedByYou: "You pinned these tasks to this strategy by hand, so they keep it. Change one from its own task page.",
    /** Where the main agent's role comes from, and what it may grant. */
    actsAs: (from: string, grants: readonly string[] | undefined) =>
      `${from}.${grants === undefined ? "" : grants.length === 0 ? " It may start no other agents." : ` It may start ${grants.join(" and ")} agents for its own work${grants.includes("reviewer") ? "" : ", never a reviewer"}.`}`,
    role: (from: string) => `Where this role comes from: ${from}.`,
    rules:
      "A task's strategy is its workflow: it decides who approves its design, who lands it, and what its reviews must show first. Each strategy is shown once, with how many of this session's tasks follow it.",
    sessionStrategy:
      "The strategy this session's work runs. Choosing one pins it now to every task this session holds that has not landed, and later to each task it or its helper agents file or claim that has no strategy of its own. It never changes a task another session holds, a landed one, or one you pinned by hand. App default clears the choice; the app-wide default is changed in Setup › Workflows.",
    reviewGate: "What the reviews must show before the task can land: the last review round found nothing, and an area flagged again and again goes to you.",
  },

  // ---- Sessions: History (and a task's or plan's timeline) --------------------------------------------
  history: {
    stalled:
      "This session has a task but has recorded no step in jkb for 30 minutes or more. Typing and tool calls in its terminal don't count. Look at its terminal: it may be waiting on you, or stuck.",
    state: "Whether the session is running now, or how it ended, as jkb last recorded it.",
    asOf: "When this history was read. It is not live: Refresh, or opening it again, reads it anew.",
    tasks:
      "The tasks this session has claimed, each with the step it is at and when the claim was taken. Click one to show only that task's history.",
    quiet: "Nothing was recorded in jkb for this long: no task moved, no review, no run request. The session may still have been working in its terminal.",
    fold: "The session's own comings and goings: when a Claude process started or ended it, and the tasks it claimed.",
    /** A muted line: [`processes`] when it holds a folded run of process starts and ends, else `fold`. */
    muted: (runs: { readonly started: number; readonly ended: number } | null) =>
      runs === null ? EXPLAIN.history.fold : EXPLAIN.history.processes(runs.started, runs.ended),
    /** A muted line holding a folded run of process starts and ends. */
    processes: (started: number, ended: number) =>
      `This session's Claude process ${[started > 0 ? `started ${times(started)}` : "", ended > 0 ? `ended ${times(ended)}` : ""].filter((s) => s !== "").join(" and ")} here, ` +
      "with nothing else recorded in between, so they are shown as one line. " +
      "Before 11 Dec 2026 jkb recorded each hook event as a process of its own, so a session from before then can show thousands.",
    views:
      "The same events three ways. Journal: every event, newest first. By task: one block per task. Lanes: one line per task over time, to see when things happened.",
    lanes: "Each mark is one event. Drag across the lanes to list the events of a time range below.",
    range:
      "How much of the session's time the lanes show, ending now for a running session or at its last event for an ended one. The axis covers only that range, so recent work fills the width.",
    outside: (n: number) => `${count(n, "event lies", "events lie")} outside the range shown. All shows the whole session.`,
    hiddenLanes: (n: number) =>
      `${count(n, "finished task has", "finished tasks have")} no event in this range and nothing open in its group, so ${n === 1 ? "it gets" : "they get"} no lane. All brings them back.`,
    folded: (landed: number, titles: readonly string[]) =>
      `A finished group, folded into one lane with all its events: ${count(landed, "task", "tasks")} finished. ${titles.join("; ")}. Click to show a lane for each.`,
    zoom: "Shows only the time range you selected, across the whole width.",
    lane: (title: string) => `${title}${/[.!?)]$/.test(title) ? "" : "."} Click to show only this task's events.`,
    /** The strip's chip for the task shown alone when this session does not hold it. */
    filtered: (title: string) => `Showing only the events of ${title}${/[.!?)]$/.test(title) ? "" : "."} Click to show every task's events again.`,
    chips: {
      moves: "A task moving between steps or statuses, and the session claiming tasks.",
      reviews: "Review rounds recorded on a task, and reviews waived.",
      runs: "Commands this session asked you to run for it, and how each ended.",
      prompts: "The design prompt this session was started with.",
      problems: "A move jkb refused, and a run that failed, was refused or did not exit 0. Shown in red, whatever their kind.",
    } satisfies Record<JournalChip, string>,
    chipLabels: (labels: Readonly<Record<JournalChip, string>>, chips: readonly JournalChip[]) =>
      chips.map((c) => `${labels[c]}: ${EXPLAIN.history.chips[c]}`).join(" "),
    /** A lane's mark: the event's own sentence, as the history says it. */
    event: (sentence: string) => `${sentence.trim()}${/[.!?)]$/.test(sentence.trim()) ? "" : "."}`,
    planChart:
      "Each bar is a stretch of time: how many of the plan's tasks were open, in progress and done then. Cancelled tasks are counted apart and not drawn.",
  },

  // ---- Sessions: run requests -------------------------------------------------------------------------
  requests: {
    target: (target: string) =>
      target === "host"
        ? "Runs on this machine, outside the container, with your account's full access."
        : "Runs inside the dev container, the agents' own sandbox.",
    id: "This request's number. Sessions name a request by it, as in \"approve exec-323\".",
    expires: "A request not run by then expires: Run is no longer offered, and the session has to ask again.",
    dir: "The directory it runs in, as the session named it.",
    state: "Where this request stands: pending waits for your review, then running, then how it ended.",
    unseen: "A failure you have not opened. Opening its output clears the dot.",
    status: "How the run ended: its exit code, or the signal that stopped it. Exit 0 is success.",
    took: "How long the run took, from start to end.",
    elsewhere: "Run requests other sessions are waiting on. The link opens the oldest one's session.",
    railRuns:
      "This session's running requests and its most recent finished ones, wherever they run. They need nothing of you and are not counted; a row opens its output, even after you closed its tab.",
    showMore: "Lists twenty more of this session's finished requests, going back through its whole history.",
    /** The preview's "checked 14:02": what that check covered. */
    checked: (c: { readonly confirmed: boolean; readonly checkedAt: number; readonly computedAt: number }) => {
      const checked = clock(c.checkedAt);
      const computed = clock(c.computedAt);
      if (!c.confirmed) {
        return `Computed ahead, at ${checked}: the tree pinned and compared with the request's pin, the program file read, and the diff taken. Run waits while it is checked again that the tree is still the pinned one and the program file is unchanged.`;
      }
      if (c.computedAt !== c.checkedAt) {
        return `At ${checked} the tree was checked to be still the one this preview shows, and the program file unchanged. The base, the diff and the program file shown were computed at ${computed}; Check again computes them anew.`;
      }
      return `At ${checked} the tree was pinned and compared with the request's pin, the program file read, and the diff shown taken. Check again computes them anew.`;
    },
    pin: "The pin is a fingerprint of the files the run will use, recorded with the request. What you review is checked against it, so a later change cannot slip in before Run.",
    base: "The commit the diff is taken against: the branch this work builds on, read by this app rather than taken from the session's word.",
    baseUnverified:
      "The commit the diff is taken against could not be read from the repository itself, so it is the session's own word for it, which it could have changed.",
    baseChecking:
      "This app is asking the remote for the newest commit of its main branch, to compare this work against. Run does not wait for the answer: the files that will run were already checked without the network. If the remote names another commit, the diff is taken again and the review says so.",
    baseNotAsked:
      "The remote was not asked for its newest commit, so the diff is against the one this machine's clean copy of the repository already had. Run does not depend on it. Check again asks the remote.",
    baseUnreached: (why: string) =>
      `The remote gave no newest commit for its main branch (${why}), as when this machine is offline. The diff stands against the commit this machine's clean copy of the repository already had, so it can miss work added since. Run does not wait for the remote: the files that will run were checked without it. Check again asks again.`,
    /** The review's base line, by which one it is (`executions/review.ts`'s `baseLine` facts). */
    baseSaid(f: { readonly kind: "checking" | "not_asked" | "unverified" | "verified" } | { readonly kind: "unreached"; readonly why: string }): string {
      switch (f.kind) {
        case "checking":
          return EXPLAIN.requests.baseChecking;
        case "not_asked":
          return EXPLAIN.requests.baseNotAsked;
        case "unreached":
          return EXPLAIN.requests.baseUnreached(f.why);
        case "unverified":
          return EXPLAIN.requests.baseUnverified;
        case "verified":
          return EXPLAIN.requests.base;
      }
    },
    outsidePin: "This file is not in the snapshot, so it can still change between your review and Run.",
    fileStatus: "How the path changed: A added, M modified, D deleted, R renamed, I ignored here but tracked on the base.",
    /** A changed path in the review, which opens its diff in the Code tab. */
    openPath: (path: string) => `Opens ${path}'s diff in the Code tab, against the same base, with the file around the change.`,
    openInCode:
      "Opens the whole change in the Code tab: this directory against the same base, the changed files listed, each file readable in full. Code shows the files as they are now; a banner says whether they still match the pin. Run stays here.",
    wholePatch: "Every change as one patch, as the review has always shown it.",
    glyphs: "What the characters look like on screen, where some of them are hidden or look like others.",
    runByClick: "Run takes a click: the keyboard does not press it, so a stray Enter cannot run a command.",
    run: "Runs it, on a click: the keyboard does not press Run.",
    escaped: "A character that may not show as itself, such as an invisible or right-to-left one, drawn apart so it cannot hide in the text.",
  },

  // ---- Shells and terminals -----------------------------------------------------------------------------
  terminals: {
    target: (target: string) =>
      target === "host"
        ? "Runs on this machine, outside the container: whatever is typed here runs with your account's full access."
        : "Runs in the dev container, the agents' own sandbox.",
    status: (label: string, error: string | undefined) =>
      label === "may still run"
        ? `The terminal lost its program without seeing it end, so it may still be running.${detail(error)}`
        : label === "failed"
          ? `The terminal could not start or follow its program.${detail(error)}`
          : label === "ending"
            ? "Its program is being ended."
            : label === "starting"
              ? "Its program is starting."
              : `Its program has ended: ${label}. Exit 0 is success; Restart runs it again.`,
    closeShell: "Closes it: at once when the shell is idle at its prompt; it asks first when a program runs in it.",
    closeEnded: "Takes the tab away. Its program has already ended.",
    newShell: (root: string | undefined) => `Opens a login shell in the container${root === undefined ? "" : `, in ${root}`}.`,
    newHostShell: "Opens a login shell on this machine, outside the container: whatever is typed into it runs with your account's full access.",
  },

  // ---- Design --------------------------------------------------------------------------------------------
  design: {
    spanState: {
      PROPOSED: "Proposed: written, and not yet approved. The review bar steps through these.",
      APPROVED: "Approved: you have accepted this passage, and no plan step builds it yet.",
      STAGED: "Staged: approved, and a plan step is building it.",
      IMPLEMENTED: "Implemented: the work that builds it has landed.",
    } satisfies Record<SpanState, string>,
    reviewBar: (unreviewedPct: number) =>
      `The coloured bar shows this design and the designs under it by passage state. ${unreviewedPct}% of its text is still proposed: written, and not yet approved.`,
    sync: (kind: string, problem: string | undefined) =>
      `${kind === "live" ? "Your edits are saved as you type, and others' edits appear here live." : kind === "saving" ? "Saving your last edit." : kind === "retrying" ? "The connection to jkb dropped; edits are kept and saved once it is back." : kind === "failed" ? "Editing stopped: this document could not be saved." : "Loading the document."}${detail(problem)}`,
    viewCount: {
      design: "Passages still proposed: written, and not yet approved.",
      plans: "Plans still being worked: not archived.",
      tasks: "Tasks not yet done or cancelled.",
      prompts: "Claude sessions started from this design.",
    },
    unplanned: (n: number) =>
      `${count(n, "open task is", "open tasks are")} under no plan step. Every task belongs under a step of a plan, so it is clear what work it is part of.`,
    unplannedElsewhere: (n: number) => `${count(n, "open task is", "open tasks are")} in no repository and under no plan step.`,
    designCount: "How many designs this repository has.",
    retire: "Retires this design: it leaves the list, and nothing is deleted.",
    restore: (withChildren: boolean) => (withChildren ? "Restores it and the designs retired under it." : "Restores it."),
    newDesign: "Starts a new design.",
    resize: "Drag to resize; double-click for the default width.",
    removed: "Words removed since this passage was approved. It reads as proposed until it is approved again.",
    /** The selection's actions in the editor. */
    selection: {
      comment: "Starts a comment thread on the selected words.",
      approve: "Approves exactly the selected words.",
      discuss: "Opens a Claude session to discuss the selected text.",
      ask: ASK_SELECTION,
    },
    /** *Review changes*: every proposed change, each in its sentence. */
    review: {
      open: "Lists every change to this design still waiting for your review, each in its sentence, to approve, ask about or undo.",
      count: "Changes waiting for your review: edits to approved text, and new text not yet approved. Added words are underlined and removed words struck through.",
      approveAll:
        "Approves every change listed here, as you see them now, new text included. If any of them changed since this list was read, nothing is approved and you read them again.",
      requestAll:
        "Leaves every change listed here as written and still waiting for review, and starts a comment thread on each with your note, so the writer revises them. Nothing in the text changes.",
      approve: "Approves this change as shown: its added words become approved text, and its removed words are gone for good.",
      approveNew: "Approves this new text exactly as shown: it becomes approved text.",
      approveEdited: "Approves this passage as it reads now, all of it: it becomes approved text again.",
      request:
        "Leaves the text exactly as written and still waiting for review, and starts a comment thread on it with your note, so the writer revises it. Nothing in the text changes.",
      undo: "Puts the text back as it was approved: the added words are deleted and the removed words written back. A note becomes a comment thread beside it.",
      undoNew: "Removes this new text from the design. A note becomes a comment thread beside the place it was.",
      note: "Optional. Your note starts the comment thread the writer answers in.",
      show: "Shows this change in the document.",
      close: "Closes the list of changes.",
      newText: "Text written here and not yet approved. Approve it, ask for changes to it, or remove it.",
      edited:
        "This passage was approved once and edited since in a way that is reviewed as a whole. Approve it as it reads now, or ask for changes to it. It has no single change to undo.",
      moved: "These words were moved from one place to another. Approving or undoing settles both places together.",
      staged:
        "This change is in text a plan step is building. Until it is approved or undone, the step shows it as changed, and the step's open tasks are told. Approving it adds it to what the step builds.",
      selfApproved:
        "Changes approved by the agent that wrote them. The task's strategy allows that but flags it: the change counts as approved, and stays listed here until someone else approves it too.",
      confirmSelfApproved: "Approves this change too, so it is no longer approved only by the agent that wrote it.",
    },
    previous: "The previous passage still to review.",
    next: (design: string | undefined) => (design === undefined ? "The next passage still to review." : `Opens ${design}, the next design with passages to review.`),
    // Plans and tasks.
    taskStatus: "Where the task stands: open, in progress, waiting for review, done or cancelled.",
    claimed: "An agent or a session has claimed this task: it is working on it.",
    claim: "Who is working on this task. A task is claimed by the session that takes it, so two never work on it at once.",
    finding: "A review finding: something a review of the task above found, filed as a task of its own.",
    workflow: "Its strategy is the workflow it follows: the steps it goes through, who approves its design and who lands it.",
    playPins: (strategy: string | undefined) => `Play sets this task to the ${strategy ?? "chosen"} strategy before it starts.`,
    strategyPicker:
      "The strategy (workflow) Play sets its tasks to. Each task's own keeps the one it has, or the default when it has none.",
    timeline: "Opens its history over time in the Sessions tab.",
    planTimeline: "Opens, in the Sessions tab, how many of its tasks were open, in progress and done over time.",
    play: (pinned: string | undefined) =>
      pinned === undefined ? "Opens the task's own checkout with Claude." : `Sets the task to follow ${pinned}, then opens its own checkout with Claude.`,
    keepDraft: "Merge what you need from the text above into your draft first: the next Save replaces it.",
    round: "What reviews of this task found, each filed as a task of its own, grouped by the review round that found it.",
    launch: "How this Claude session was started from the design: Play builds a task, Discuss talks over a passage, a prompt asks anything.",
    resumePrompt: "Starts claude --resume for this session, in its own directory.",
    detached: "The words this thread was started on were deleted, so it is no longer pinned to a place in the text.",
    dimmedParent: "Dimmed: listed only as the parent of the task under it, which is the one that matches.",
    unreviewed:
      "Passages still proposed: written, and not yet approved. Previous and Next step through them, and so do the keys p and n.",
  },

  // ---- Queue ----------------------------------------------------------------------------------------------
  queue: {
    what: "The order to work in: each repository's plans and its Open work tasks, best first. Claude proposes the order and a reason for each place; you accept it, pin and move. Nothing starts until you press Execute.",
    picker:
      "Which queue to show: one repository's, or every repository's together. Together keeps each repository's own order, and only decides whose work comes next.",
    position: "Its place in the queue, counted from the top.",
    pinned: "Pinned by you: a new ranking from Claude does not move it. Unpin it to let the next ranking you accept place it.",
    moved: (dir: "up" | "down" | "new", by: number) =>
      dir === "new"
        ? "New since the last ranking you accepted: listed at the bottom, oldest first, until a ranking places it."
        : `Moved ${dir} ${count(by, "place", "places")} at the last ranking you accepted, or when you moved it.`,
    kind: (kind: "plan" | "task") =>
      kind === "plan"
        ? "A plan: a design's stages of work, each with its tasks. A roadmap plan is one too."
        : "A task waiting in its repository's Open work list, planned under no design of its own.",
    stub: "Not on this machine: shown as it was last seen. It keeps its place until it is here again or you move it.",
    progress: (done: number, total: number) =>
      `${done} of ${count(total, "step is", "steps are")} finished: every task under a finished step is done or cancelled.`,
    facts: (unblocks: number, mustFix: number, open: number, created: string) =>
      `It unblocks ${count(unblocks, "task", "tasks")} elsewhere, has ${count(mustFix, "must-fix review finding", "must-fix review findings")} open and ${count(open, "unfinished task", "unfinished tasks")}, and was created ${created}. Claude's reasons cite these; they do not set the order.`,
    reason: "Claude's reason for this place, from the ranking you accepted. You decide the order; the reason only explains it.",
    stale:
      "Work was added, finished or reordered since you last accepted an order, so the order may be out of date. Re-rank asks Claude for a new one; nothing changes until you accept it.",
    rerank:
      "Opens a Claude session that reads this queue and proposes a new order with a reason for each place. The order changes only when you accept it.",
    proposal: (by: string) =>
      `A new order proposed by ${by}. Accept takes it and keeps what you pinned where it is; Reject drops it.`,
    accept: "Takes the proposed order, as shown here. Pinned entries keep their places.",
    reject: "Drops the proposed order. The queue stays as it is.",
    diffMove: (change: "up" | "down" | "same", by: number, now: number) =>
      change === "same" ? `Stays at ${now}.` : `Moves ${change} ${count(by, "place", "places")} from ${now}.`,
    pin: "Pins it where it is, so no ranking moves it.",
    unpin: "Unpins it: it stays here until the next ranking you accept places it.",
    up: "Moves it up one place and pins it there.",
    down: "Moves it down one place and pins it there.",
    execute:
      "Starts its work: a Claude session on the plan, or on the task in its own checkout, as Play does in the Design tab. The strategy picker chooses what its tasks follow.",
    expand: "Shows its steps and their tasks.",
    refresh: "Reads the queues again.",
    changed: "The queue changed since it was read, so nothing was done. It has been read again: look, then try once more.",
  },

  // ---- Board and List: the work manager's other views ------------------------------------------------
  board: {
    view: (kind: "queue" | "board" | "list") =>
      kind === "queue"
        ? "The order to work in: plans and Open work tasks, ranked."
        : kind === "board"
          ? "Every task as a card, one column per stage of its work. Drag a card, or use its menu, to move it on; jkb checks each move before it happens."
          : "The same tasks and stages as the board, as rows under each stage: easier to read when a column is long. Each row's menu moves it the same way.",
    column: (stage: string, queueRead: boolean) =>
      `${BOARD_STAGE[stage] ?? "A stage of the work."} ${queueRead ? "The cards here are in the queue's order." : "The queue could not be read, so the cards here are by priority, then age."}`,
    systemicEmpty:
      "No task is in a systemic review. One goes there when review keeps finding problems in the same place, so the cause is looked for before more fixes.",
    settled: (landed: number, cancelled: number) =>
      `Finished work: ${count(landed, "task", "tasks")} landed (or marked done) and ${count(cancelled, "task", "tasks")} cancelled. Show it to list the most recent ones; a finished task can only be reopened.`,
    unreadable:
      "Tasks whose rules were written by a newer jkb than this one, so their stage cannot be read. They are shown, never guessed at, and cannot be moved until jkb is updated.",
    priority: (p: number) => `Priority ${p}: lower is more urgent.`,
    claim: (who: string) => `${who} has taken this task and is working on it. Only the one holding a task starts or gives it up.`,
    holder: (who: string | null) =>
      who === null
        ? "No one has taken this task yet. An agent takes it when it starts the work."
        : `${who} has taken this task and is working on it. Only the one holding a task starts or gives it up.`,
    stage: (stage: string) => `${BOARD_STAGE[stage] ?? "The stage of the work this task is at."}`,
    queueUnreadable: (why: string) =>
      `The work queue could not be read, so these tasks are not in its order: they are listed by priority, then age. jkb said: ${why}${/[.!?)]$/.test(why) ? "" : "."}`,
    place: "The plan and step this task belongs to.",
    you: "Waiting on a decision only you can make. The menu or a drag makes it.",
    deps: "Waiting on these tasks to finish first.",
    next: (role: string) => `Waiting on the ${role.replaceAll("_", " ")} to act next, by the task's rules.`,
    strategy: (name: string) => `Follows the "${name}" rules, not the app default: they decide who may make each move.`,
    menu: "The moves this task can make from where it stands. A move you may not make says why.",
    droppable: "A move you may make lands here. Drop to choose and confirm it.",
    refusedRole: (why: string) => `Your role may not make this move: ${why}${/[.!?)]$/.test(why) ? "" : "."}`,
    noEdge: (from: string, to: string, moves: readonly string[]) =>
      `Nothing goes straight from "${from}" to "${to}" under this task's rules.${moves.length === 0 ? "" : ` From here it can: ${moves.join(", ")}.`}`,
    refused: "jkb refused the move, so nothing changed. This is why; the board has been read again.",
    stale: "The task moved since the board was read, so nothing was done. The board has been read again: look, then try once more.",
    event: (name: string) => BOARD_EVENT[name] ?? `The move "${name}".`,
    reason: "This move needs a written reason: it decides who sees the work next. It is kept with the task's history.",
    choose: "More than one move lands in that column. Choose which one you mean.",
    confirm: "Makes the move. jkb checks it again as it happens and refuses it if it may not be made.",
    keep: "Leaves the task where it is.",
    filter: {
      plan: "Show only the tasks of one plan, or those under no plan. Each choice says how many tasks it shows.",
      step: "Show only the tasks of one step of the chosen plan.",
      strategy: "Show only the tasks following one set of rules.",
      claimed: "Show every task, only those someone has taken, or only those no one has.",
      settled: "Also show the most recently finished tasks.",
    },
    truncated: (n: number) => `${count(n, "more task", "more tasks")} not shown. Choose a plan, step or rule set to see fewer at once.`,
    refresh: "Reads the board again.",
  },

  // ---- Code -----------------------------------------------------------------------------------------------
  code: {
    readOnly: "Code is for reading and reviewing: nothing here changes a file. Agents write the code; you read it here.",
    repo: "The repositories in your repos folder on this machine. Pick one to read its files.",
    checkout:
      "Which copy of the repository's files to read: its own folder, or another copy checked out beside it for a branch. Only copies this machine can see are listed; one made in the container's private folders is not.",
    refresh: "Reads the folder, its changed files and the open file again. Code shows the files as they are now, not a copy.",
    /** What the changes are measured against: for a review's change (`review`, its request), the review's base. */
    base: (base: string, fork: boolean, review?: string) =>
      review !== undefined
        ? `Changes are shown against commit ${base}: the base ${review}'s review compared the run's files with.`
        : fork
          ? `Changes are shown against commit ${base}: where this branch left the repository's main branch, as checked against its remote.`
          : `Changes are shown against commit ${base}.`,
    unverified: (why: string) =>
      `The repository's main branch could not be checked, so no changes are shown: there is nothing trusted to compare against.${detail(why)}`,
    changesFailed: (why: string) => `The changed files could not be read.${detail(why)}`,
    changedOnly: "Shows only the files changed against the base, deleted ones included, with the folders that hold them.",
    truncated: "There are more changed files than are listed here: only the first ones are shown.",
    dirTruncated: "This folder holds more entries than are listed here: only the first ones are shown.",
    /** A changed file's one-letter status in the tree, and where a rename or copy came from. */
    status: (status: string, from?: string) => `${statusWords(status)}${from === undefined ? "" : ` From ${from}.`}`,
    holdsChanges: "This folder holds changed files.",
    mask: "An empty placeholder file the agents' sandbox creates and covers here, so nothing an agent runs can write a file of this name. It is not part of the change and is not counted.",
    /** The note beside the changes when placeholder files were left out of them. */
    masks: (n: number) =>
      `${n === 1 ? "One empty placeholder file" : `${n} empty placeholder files`} the agents' sandbox leaves at fixed names (such as .bashrc) ${n === 1 ? "is" : "are"} on disk here, and not counted as changes.`,
    /** The picker's sections. */
    ownCheckout: "The repository's own folder: the copy it was cloned into.",
    otherCheckouts: "Other copies of the repository checked out beside it, each on a branch or at a commit.",
    agentCopies:
      "Copies Claude Code made for its agents to work in. It keeps any whose agent changed or committed something, so they pile up; they are folded here so they do not bury the rest.",
    agentsLanded: "How many of these copies hold nothing that is not already on the main branch.",
    agentsHidden:
      "How many of these copies this machine cannot find: made in a folder only the container sees, or deleted. They cannot be opened from here.",
    landed: "Every commit in this copy is already on the repository's main branch, so it holds no work that is not there, apart from any files changed and not yet committed.",
    /** A link the tree does not follow: one that leads out of the folder, or to nothing. */
    link: (where: "outside" | "missing") =>
      where === "outside"
        ? "A link that leads out of this folder. It is not followed, so nothing outside the folder is read."
        : "A link to something that does not exist.",
    layout: (unified: boolean) =>
      unified
        ? "Shows the change as one column: removed lines above the lines that replaced them. Remembered for every file."
        : "Shows the base on the left and the file now on the right. Remembered for every file.",
    viewDiff: "Shows what changed in this file since the base.",
    viewFile: "Shows the whole file as it is now.",
    /** The banner over a directory opened from a review. */
    pinBanner: (id: string) =>
      `Code shows this directory as it is now, not a copy. When ${id} was asked for, its files were fingerprinted (its pin). This says whether they still match, checked again every few seconds while you look. If they changed, Run refuses the request. Run is only in the review, which checks again itself.`,
    backToReview: (id: string) => `Opens ${id}'s review again, in its session, where Run is.`,
    ask: ASK_SELECTION,
  },

  // ---- Onboard a repository ------------------------------------------------------------------------------
  onboard: {
    action:
      "Shows what this repository still needs to be developed with jkb, asks for its setup, and starts the session that drafts its designs with you.",
    /** One line of the checklist, by the check's name. */
    check: (name: string) => ONBOARD_CHECKS[name] ?? "A fact about how far this repository is set up with jkb.",
    /** How a line of the checklist reads. */
    state: (state: string) => ONBOARD_STATES[state] ?? "How this line reads.",
    setup:
      "Asks for the setup as a run request, which you run in Requests: it gives the repository its place in jkb, a read-only copy of its README and docs for search, and an inbox for unplanned work. Nothing in the repository is changed, except that a task checklist you choose to import gets an identity mark appended to each line, once.",
    draft:
      "Starts a Claude session in this repository that proposes its designs, plans and task placements with you. It may write this repository's designs and nothing else, and approves nothing: you approve each design.",
    draftWaits: "The drafting session starts once the setup has run, because it records itself under the repository's designs.",
    refresh: "Reads the checklist again, after a setup or a drafting session has changed it.",
  },

  // ---- Container ------------------------------------------------------------------------------------------
  container: {
    /** The red dot on Setup's Container section. */
    sectionDot: (need: ContainerNeed) => `The container needs you: ${CONTAINER_NEED[need]}`,
    stamped: "When the image was built, as the kit's build recorded it. Not stamped: the image was built some other way.",
    imageId: (id: string) => `The image's own id, shortened here; in full, ${id}. Two images with the same id are the same image.`,
    source: (commit: string | null) =>
      commit === null ? "The image does not record the commit of the kit it was built from." : `The commit of the kit the image was built from: ${commit}.`,
    args: (have: string | null, want: string) =>
      `Whether the container was started with the settings the kit asks for now; each side is a fingerprint of those settings. It was started with ${have ?? "none recorded"}, and the kit asks for ${want}. If they differ, Build starts it again with them.`,
    image: "Whether the container runs the image the tag names now. If it differs, the image was rebuilt since, and Build starts the container on it.",
    state: "What Docker says the container is doing: running, exited, or paused.",
    kit: "The kit is the set of scripts that builds and starts the container, installed apart from this checkout so nothing an agent changes here runs outside its sandbox.",
    kitChanged: "Files of the kit that changed since the image was built. Build takes them in.",
    /** What each action in the bar does, and why one cannot run now. */
    actions: (all: readonly { readonly label: string; readonly summary: string; readonly why: string | undefined }[]) =>
      all.map((a) => `${a.label}: ${a.summary}${a.why === undefined ? "" : detail(`Not now: ${a.why}`)}`).join(" "),
    runState:
      "How the action stands: running (or stopping, after you pressed Stop), then how it ended — its exit code, stopped by you, ended by a signal, or that it did not start. Exit 0 is success.",
    stop: "Stops it: asks it to end, then forces it after 10 s. The next action can run once it has ended.",
    action: (summary: string, why: string | undefined) => (why === undefined ? summary : `${summary}${detail(`Not now: ${why}`)}`),
  },

  // ---- Workflows --------------------------------------------------------------------------------------------
  workflows: {
    toggle: (label: string) => `Under this strategy, this role ${label}. Another strategy may leave that to someone else.`,
    toggleOff: (label: string) => `Under this strategy, another role ${label}, not this one.`,
    agentType: "An agent type, as Claude Code names it, that you have set to act as this role.",
    agentSource:
      "packaged: shipped with jkb, read-only. copy: your copy of a packaged one, which replaces it. operator's: one you wrote. v: its version.",
    openRole: "Opens this role in the Roles view.",
    contribute: (state: "dirty" | "same" | "ready") =>
      state === "dirty"
        ? "Save first: the contribution sends the saved copy."
        : state === "same"
          ? "This copy is the packaged text: there is nothing to contribute."
          : "Sends your copy to jkb's packaged templates, as a pull request made from the container.",
    graphPath: (path: string) => `The steps a task goes through, in order: ${path}.`,
    agentSet:
      "A set of agent templates that work together: who builds, who reviews, who coordinates. Pick one to see its agents and how they hand work to each other.",
    strategy:
      "A strategy is a workflow: the steps a task goes through, and who may approve its design and land it. A task follows one strategy.",
    /** jkb's own sentence on the steps a strategy's tasks go through. */
    strategyGraph: (graph: string) => `How its tasks move: ${graph}`,
    fragments: "Shared pieces of text the agent templates include. They are not agents themselves.",
    /** The Roles table's columns. */
    columns: {
      mayRun: "The kinds of jkb commands a role may run: reading, writing tasks, recording reviews and so on. Hover one for what it covers.",
      mayFire: "The moves a role may make on a task's workflow under this strategy, such as submitting work or approving a design.",
      lands: "Whether this role may land a task: merge its finished work onto its target branch.",
      actsNext: "The steps of the workflow where this role makes the next move.",
      agents: "The agent templates that act as this role, and the agent types you have set to act as it.",
    },
    /** The Lifecycle pane's two pictures. */
    machine: {
      workflow: "The steps a task goes through under this strategy, and who acts at each one.",
      lifecycle:
        "The status jkb keeps for every task: whether someone has claimed it, whether its work waits for review, and whether it landed. It is what claiming and landing read.",
    },
    sideMoves:
      "Shows the moves off the main path: loops back for more work, and the ways out (cancelled, reopened). Turn it off to see only where a task starts, the main path, and where it ends.",
    /** The key under the picture. */
    key: {
      spine: "The main path: the steps a task takes when nothing sends it back.",
      loop: "A loop back: a move that sends the task to an earlier step for more work.",
      side: "A side exit: one move a task can make from any of several steps, drawn once under the main path.",
      jkb: "A dashed line is a move jkb makes on its own when it sees what it waits for, such as a review round recorded or work landed. Nobody presses a button for it.",
      changed: "A dot on a step: this strategy changes who acts there from the default strategy. Hover the step to see who would act under the default.",
    },
    start: "Where a task enters: a task starts here when it is filed.",
    startStatus: "Where a task enters: a new task is not started until someone claims it.",
    startsHere: "A task starts here when it is filed.",
    endsHere: "The success ending: the task is finished and its work has landed.",
    sideEnding: "A side ending: the task stops here without landing.",
    stepPlain: "A step on the way. Click it to see who acts here and where it can go next.",
    stepUnknown: "A step this app has no record of. Click it to see what jkb says about it.",
    actsHere: (who: string) => `Who acts here under this strategy: ${who}.`,
    changedFrom: (who: string) => `This strategy changes that: under the default strategy, ${who} would act here.`,
    fold: "jkb's own names for what this panel says in words: the table's rows, the move names, and the commands an agent runs. You need them only to work from the command line.",
    /** The panel's lists of moves. */
    moves: {
      main: "Moves along the main path, towards landing.",
      back: "Moves that send the task back to an earlier step, for more work.",
      out: "Moves off the main path: to a step that ends the task, or to a step aside from it.",
    },
    stays: (moves: readonly string[]) => `Some moves leave the task at this step: ${moves.join(", ")}.`,
    byHand: "You can always move a task to any step by hand.",
    bundle: (n: number) => `The same move from any of ${n} steps, drawn once under the main path.`,
  },
} as const;

/** Where a session's name came from, in one plain sentence. Only says which source jkb chose; never chooses one. */
export function nameSource(n: SessionName): string {
  switch (n.rung) {
    case "operator":
      return "The name you gave this session. Rename it from the ⋯ menu; an empty name goes back to the name it would have had.";
    case "work":
      return `Named by the work it coordinates: its tasks fall in ${n.groups} groups${n.open > 0 ? `, ${n.open} still open` : ""}, ${
        n.onto !== null
          ? `landing on ${n.onto}${n.pr === null ? "" : `, which reaches main through pull request #${n.pr}`}${n.plan === null ? "" : `, in the plan ${n.plan.title}`}`
          : n.plan !== null
            ? `in the plan ${n.plan.title}`
            : "with no landing branch recorded"
      }. The name follows the work as it moves to another branch. Rename it from the ⋯ menu to call it something else.`;
    case "task":
      return n.more > 0
        ? `Named after the task it claims, with ${n.more} more it claims too. Rename it from the ⋯ menu to call it something else.`
        : "Named after the task it claims. Rename it from the ⋯ menu to call it something else.";
    case "prompt":
      return "Named after the design prompt it was started from. Rename it from the ⋯ menu to call it something else.";
    case "claude_title":
      return "Claude Code's own title for this session: the one claude --resume lists, or a /rename inside Claude. Rename it from the ⋯ menu to call it something else.";
    case "first_message":
      return "The first line of your first message, until Claude gives the session a title. Rename it from the ⋯ menu to call it something else.";
    case "branch":
      return "Named after its branch: it claims no task and has no title yet. Rename it from the ⋯ menu to call it something else.";
    case "started":
      return "Named after its repository and when it started: nothing better is known yet. Rename it from the ⋯ menu to call it something else.";
    default:
      return "Named by a newer jkb than this app knows; shown as its directory.";
  }
}

/** What a sub-tab's badge means, said on the badge itself: every derived count explains itself. */
export function badgeWords(tab: SubTab, b: Badge): string {
  if (b.kind === "dot") return "A run of this session failed and you have not opened its output. Its row in History, under Runs, has the same dot.";
  const n = b.n;
  switch (tab) {
    case "terminal":
      return `${n === 1 ? "1 thing waits" : `${n} things wait`} on you, listed in the rail beside the terminal: run requests to review, tasks whose next step only you can take, and failed runs you have not opened.`;
    case "work":
      return `${n === 1 ? "1 task waits" : `${n} tasks wait`} on a decision only you can make under its strategy: approving its design, or landing it.`;
    default:
      return `${n} new here.`;
  }
}

/**
 * The labels of the Workflows side panel's facts (a step or a move of a state machine), each said
 * plainly. A label with no entry is shown as it is.
 */
export const FACTS: Readonly<Record<string, string>> = {
  "who acts here": "Who makes the move that takes a task on from this step, under this strategy. You may always act too.",
  "under the default": "Who would act here under the default strategy: this strategy changes it.",
  "what they do": "What whoever acts here does, in a sentence.",
  "agent template": "The agent templates that act as this role.",
  "step of": "The task that is at this step now.",
  "status of": "The task whose status this is.",
  from: "The step the move leaves.",
  to: "The step the move arrives at.",
  "who makes it": "Who makes this move: a person, an agent, or jkb on its own when it sees what it waits for.",
  "only when": "What must be true before jkb lets the move happen.",
  also: "What else happens when the move is made.",
  taken: "How many times this task has made this move.",
  state: "jkb's own name for this step.",
  "next step": "What an agent at this step is told to do, as the command line says it.",
  role: "jkb's own name for the role that acts here.",
  "may run": "The kinds of jkb commands this role may run.",
  "may fire": "The moves this role may make on a task under this strategy, by jkb's own names.",
  event: "jkb's own name for this move.",
  "fired by": "Who makes this move, as jkb's own listing says it.",
  guard: "The check jkb makes before the move, as jkb words it.",
  command: "The jkb command that makes this move.",
};

/** A fact label's explanation, or `undefined` when it has none. */
export function explainFact(name: string): string | undefined {
  return Object.hasOwn(FACTS, name) ? FACTS[name] : undefined;
}
