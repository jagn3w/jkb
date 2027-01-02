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

import { times, type DecisionKey, type JournalChip, type SessionName, type SpanState } from "@jkb/core";

import type { Measure } from "./design/measure";
import type { ExecuteBlock } from "./queue/inFlight";
import type { WorkFacts } from "./queue/workState";
import { spanAgo } from "./sessions/span";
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
  building: "it is being built. Nothing is wrong: agents can run in it once the build ends, and its row's Output shows how far it has got.",
  build: "the last Build failed, so the container may be missing or out of date. Its row's Output says what failed; Build again once it is fixed.",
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
  task_files:
    "Checklists in the repository, and whether each is migrated into milestones: done once a design records the file it was drafted from, needs a look when the file changed since, missing until then.",
  triage_step: "The inbox where this repository's new work waits until it is placed in a sprint of a milestone.",
  overview: "The top design that describes the whole repository, with the designs for its parts nested under it.",
  proposed: "How much design text is waiting for your approval. Nothing a session writes counts until you approve it.",
  sources: "The repository's documents, and whether each design records the ones it was drafted from and still matches them.",
  inbox: "How many open tasks are still in the inbox, waiting to be placed in a sprint of a milestone.",
  legacy_partition: "Tasks filed in an older place that this repository's views no longer reach. The drafting session proposes where they move.",
  unplanned: "Open tasks of this repository that no milestone's sprint reaches, so no queue shows them.",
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
    /** The needs-you mark on the Sessions tab. */
    tabDot: (n: number) =>
      `${count(n, "session needs", "sessions need")} you: a run request waiting for your review, Claude waiting for your answer or permission, or a failed run you have not opened.`,
    /** The needs-you mark on the Setup tab: the container needs the operator. */
    setupDot: (need: ContainerNeed) =>
      need === "building"
        ? `The container is being built: ${CONTAINER_NEED[need]} Open Setup's Container section to follow it.`
        : `The container needs you: ${CONTAINER_NEED[need]} Open Setup's Container section to act on it.`,
    /** The top bar's "jkb · schema N". */
    schema:
      "The version of the database layout of the jkb this app talks to, the one running outside the container. It is not this checkout's: when this checkout's code expects a newer one, the app's jkb is behind it.",
  },

  // ---- find in page (the top bar's find bar, a terminal's find row) -------------------------------
  find: {
    /** The bar's count: how many matches, and how many of them are inside closed sections. */
    count: (total: number, folded: number, capped: boolean) => {
      if (total === 0)
        return "Nothing on this page matches. Find searches the text this tab shows, including text inside closed sections, and not the other tabs.";
      const counted = capped ? `More than ${total} matches in the text this tab shows: find stops counting there.` : `${count(total, "match", "matches")} in the text this tab shows.`;
      if (folded === 0) return counted;
      if (total === 1) return `${counted} It is inside a closed section, which opens when you reach it.`;
      const which = folded === total ? "All of them are" : `${folded} of them ${folded === 1 ? "is" : "are"}`;
      return `${counted} ${which} inside closed sections, which open when you reach a match there.`;
    },
    /** The query field. */
    field: (open: string, next: string, prev: string) =>
      `Type to find text on this tab. ${next} goes to the next match, ${prev} to the one before, and Escape closes find. ${open} opens it from anywhere.`,
    prev: (keys: string) => `Goes to the match before this one (${keys}).`,
    next: (keys: string) => `Goes to the next match (${keys}).`,
    matchCase: "Match case: when on, capital and small letters count as different, so \"Task\" does not find \"task\".",
    close: "Closes find and takes the highlights away (Escape).",
    /** The page has text find leaves to editors and terminals, which search their own. */
    elsewhere: (editors: number, terminals: number, editorKey: string, terminalKey: string) => {
      const own = (n: number, what: string, key: string): string =>
        n === 1 ? `The ${what} on this page searches its own text: press ${key} inside it.` : `The ${n} ${what}s on this page search their own text: press ${key} inside one.`;
      const said = [editors === 0 ? "" : own(editors, "editor", editorKey), terminals === 0 ? "" : own(terminals, "terminal", terminalKey)].filter((x) => x !== "");
      return `${said.join(" ")} Find skips ${editors + terminals === 1 ? "it" : "them"} here, because only the lines on screen are drawn.`;
    },
    searchEditor:
      "Opens the editor's own search with this text. The page's find skips the editor, which draws only the lines on screen: its own search covers the whole document.",
    /** A terminal's find row. */
    terminalField: (prev: string) =>
      `Searches this terminal's output, scrollback included. Enter goes to the next match, ${prev} to the one before, and Escape closes it.`,
    /** A terminal's find row says found or not: the terminal cannot count its matches. */
    terminalResult: (found: boolean) =>
      found ? "Found: the match is selected in the terminal. Enter goes to the next one." : "Nothing in this terminal's output and scrollback matches.",
    terminalClose: "Closes the terminal's find and clears its selection (Escape).",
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
    /** The header's "lands on": where the session's open work lands. */
    landsOn: (repo: string | null, branch: string) =>
      `This session's open work lands on ${branch}${repo === null ? "" : ` in ${repo}`}: the staging branch its tasks were started onto. The branch its checkout is on is under Agents & rules.`,
    landsOnMany: (n: number) =>
      `This session's open tasks land on ${n} different staging branches. The Work tab shows each as its own lane. The branch its checkout is on is under Agents & rules.`,
    checkout: "The git branch checked out where this session runs: where its files are, which is not where its work lands.",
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
      `This session's strategy is ${own}, for its unlanded tasks and those it takes on. ${
        differ.length === 0
          ? "Every open task of it runs that one."
          : `${count(differ.length, "open task follows", "open tasks follow")} other rules: ${differ
              .map((d) => (d.runs === null ? `${d.title} (its strategy cannot be read: ${d.why})` : `${d.title} runs ${d.runs} (${d.why})`))
              .join("; ")}. Other rules: another strategy than the session's. Click to compare them in Decisions.`
      } Only tasks it holds now count: not finished ones, nor one only a finished agent worked on.`,
    approved:
      "Designs this session approved on its own since you last looked, because its strategy lets it. Nothing waited on you. Click to read them, and what changed, in Decisions.",
    ownStrategy:
      "The strategy this session's work follows: who approves designs, who lands, and what the reviews must show. Its version is the newest one. Click to change it in Settings; Decisions says what it lets this session decide alone.",
    /** The header's running count: each helper running now, the most recently active first. */
    running: (
      entries: readonly { readonly name: string; readonly task: string | null; readonly started_ms: number | null; readonly last_active_ms: number | null; readonly live: boolean }[],
      now: number,
    ): string => {
      // At most a few, so the card stays readable; Agents lists every one.
      const SHOWN = 5;
      const ago = (ms: number): string => spanAgo(now - ms);
      const one = (e: (typeof entries)[number]): string =>
        `${e.name}${e.task === null ? "" : ` on ${e.task}`}${e.started_ms === null ? "" : `, started ${clock(e.started_ms)}`}${e.last_active_ms === null ? "" : `, last active ${ago(e.last_active_ms)}`}${e.live ? ", in a tool call now" : ""}`;
      const rest = entries.slice(SHOWN);
      const quietest = rest.reduce<number | null>((m, e) => (e.last_active_ms !== null && (m === null || e.last_active_ms < m) ? e.last_active_ms : m), null);
      const more = rest.length === 0 ? "" : `; ${rest.length} more${quietest === null ? "" : `, the quietest last active ${ago(quietest)}`}`;
      return `Running now, most recently active first: ${entries.slice(0, SHOWN).map(one).join("; ")}${more}. A helper runs until jkb hears it finish; a quiet one is never called finished for its age.`;
    },
    lastActivity:
      "When anything last happened on this session's open tasks, by anyone: a task moved on or back, its status changed, a review round, a claim taken or let go, an agent tied to it. Shown, never judged: nothing is marked stuck by how long ago it was.",
    role: "Opens Agents: the role this session acts as, and how many helper agents are running now (named by their kind when they are all one kind, like implementers). A helper runs from when it starts until it finishes, and runs again if it is sent more work after that. Helpers that have finished are listed there, folded.",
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
    openSettings:
      "Opens this session's Settings: its strategy, the repositories it applies in, how its landings are checked, and whether it works autonomously. Nothing there changes until you save.",
    /** What each of the session's own pages holds, on its sub-tab. */
    subTab: {
      decisions:
        "What this session's main agent may decide without asking you and what waits for you, the designs it approved without you, and its tasks that follow other rules.",
      agents: "The role this session acts as, the agents working for it now, and the ones that have finished.",
      settings: "This session's strategy, where it applies, how its landings are checked and whether it works autonomously. A change waits until you save it.",
    } as Readonly<Record<string, string>>,
    autonomy:
      "While this is on, jkb reminds the session to keep queueing work when it has sat idle with ready tasks: never while you or it is mid-turn, never while a subagent or run request runs, at most once every half hour (longer while nothing changes), and at most 24 times a day. The reminder grants nothing: no approval, no landing.",
    autonomyIdle: "How long the session must sit idle, with nothing running, before jkb reminds it: 5 to 240 minutes.",
    autonomyNoInbox: "jkb can only remind a session through its inbox, which sessions in the dev container have. This one has none: it runs on the host, or is not running.",
    autonomyState: (state: string, why: string | null): string =>
      state === "nudged"
        ? `jkb reminded this session in the last half hour.${why === null ? "" : ` Now: ${why}.`}`
        : `jkb is watching this session to remind it when it sits idle with ready work.${why === null ? "" : ` Not now: ${why}.`}`,
    endSession: "Stops this session's Claude process, after asking.",
    endNoTerminal: "This app runs no terminal for this session, so it cannot end it.",
    endEnded: "Its program has already ended.",
    /** A request tab's hover: a design's, or a run request's (`requestTab`). */
    tabOf: (kind: string): string => (kind === "design" ? EXPLAIN.sessions.designTab : EXPLAIN.sessions.requestTab),
    requestTab:
      "A run request you opened, its review or its output. It stays here while you look at the other sub-tabs, and closes itself once the request has ended and you have seen how. A session keeps three; opening a fourth closes the oldest.",
    requestTabClose: "Closes this tab. The request itself is not touched: a waiting one stays in the list beside the terminal, and a finished one is in History.",
    /** *Read & decide*, and the design tab's Approve and Reject. */
    decideDesign: "Opens this task's design. Approving it moves the task to implement, so a builder can start. Rejecting sends it back to the designer with your note.",
    approveDesign: "Approves the design as it is on screen: the task moves to implement, so a builder can start. If it changed since you opened it, nothing is approved and the new text is shown.",
    rejectDesign: "Sends the design back to the designer with your note. If it changed since you opened it, nothing is sent and the new text is shown.",
    /** A declared operator decision's chip, said in jkb's own clause for it. */
    declaredKind: (describe: string) => `Only you may approve this design: ${describe}.`,
    designTab:
      "A task's design waiting on your approval, as you opened it from the list beside the terminal. It closes itself once the task is no longer waiting on that and you have seen it. A session keeps three such tabs, with its run requests.",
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
    /**
     * Why only you can approve a design, for the hover of "waiting on you": each kind jkb named
     * (`operator_only`) in the words the strategies listing serves for it (`operator_kinds`, the text
     * *Waits for you* uses), `undeclared` and `revisit` in words of their own, and a kind neither
     * knows by its name.
     */
    onlyYou: (kinds: readonly string[], listed: readonly { readonly kind: string; readonly describe: string }[] | undefined): string => {
      const words = kinds.map((k) => {
        if (k === "undeclared") return "it did not say which of your decisions it touches";
        if (k === "revisit") return "you asked to see it again";
        return listed?.find((x) => x.kind === k)?.describe ?? `it touches one of your decisions (${k.replaceAll("_", " ")})`;
      });
      const last = words[words.length - 1] ?? "it touches one of your decisions";
      const joined = words.length <= 1 ? last : `${words.slice(0, -1).join("; ")}; and ${last}`;
      return `Only you can approve this design: ${joined}, so the session's rules cannot approve it for you.`;
    },
    /** "waiting on you" on hover: why only you, when jkb named kinds (`onlyYouKinds`); else what it means. */
    youWhy: (kinds: readonly string[], listed: readonly { readonly kind: string; readonly describe: string }[] | undefined): string =>
      kinds.length > 0 ? EXPLAIN.work.onlyYou(kinds, listed) : EXPLAIN.work.you,
    landed: "Tasks that have finished, landed or cancelled, folded away so the open work comes first. Open it to list them, one line each; a title opens that task.",
    earlier:
      "Open tasks this session does not hold now: it has no claim on them, no agent of it is on them, and nothing has happened on them since this session's current Claude process started. Left by an earlier run, they are listed apart so they are not read as its work; nothing here releases or changes them.",
    notStarted: "Its design is approved, and it waits to be scheduled: no implementer is building it yet. The session holding its claim, or a designer that worked on it earlier, is not someone building it.",
    /** A row's phase words: not started, else the step it is at. */
    rowPhase: (notStarted: boolean, phase: string, workflow: string | null) => (notStarted ? EXPLAIN.work.notStarted : EXPLAIN.work.phase(phase, workflow)),
    end: (end: string) =>
      end === "cancelled" ? "Cancelled: this task will not be done." : "Landed: this task's work is in its landing branch.",
    resume: "No agent works on this task now: the session that claimed it has ended. Resume this session and it picks the task up.",
    groupState:
      'Who is on this group\'s work now: the agents working on its tasks at this moment, by role ("2 designers on it" when two of one role are), with ← while one is in a tool call. Agents that worked on it earlier are in its history. ' +
      '"no implementer on it" or "no reviewer on it": a task is being built or reviewed, and nobody works on it now. ' +
      '"review round N": how many review rounds are recorded for its tasks.',
    historyLink: "Opens History on this group's lead task: every agent that worked on it, each review round and each move, with when.",
    /** A row's time line: the exact times behind it. */
    time: (at: { readonly step: number | null; readonly touched: number | null; readonly claimed: number | null }) =>
      `How long this task has been where it is, from the times jkb recorded${at.step === null ? "" : `: it reached this step at ${clock(at.step)}`}${at.touched === null ? "" : `${at.step === null ? ":" : ","} the last thing happened on it at ${clock(at.touched)}`}${at.claimed === null ? "" : `, and it was claimed at ${clock(at.claimed)}`}. Shown, never judged: nothing is marked slow by its age.`,
    holdsUp: "Open tasks that cannot move until this one is finished: each waits on it. Click one to go to it.",
    waitsLink: "A task this one waits on: it cannot move until that one is finished. Click it to go to it.",
    /** A row whose status is ahead of its workflow record. */
    lag: (step: string) =>
      `Its status was moved by hand, so jkb's record of its workflow step was not moved with it. The bar shows where its status says it is; its workflow record still says ${step}.`,
    /** A branch Claude Code made for the agent, with its raw name and where it lands. */
    adopted: (branch: string, onto: string | null) =>
      `This work is on a checkout Claude Code made for the agent, not on a named branch ("${branch}"). It lands on ${onto ?? "its staging branch"} like any other.`,
    inTrunk: (pr: number | null) =>
      `Its branch is already in the default branch${pr === null ? "" : `, through pull request #${pr}`}, but jkb has not recorded its built tasks as landed: those reviewed, or in review or ready to land. Recording it closes only those, with that as the proof; nothing does it without you.`,
    recordLanded: "Records this group's built open tasks as landed (not one still being designed or built), with the repository's proof that their branch is already in the default branch. A task put back to work meanwhile is held, not closed.",
    /** Its number in the ready-to-land list. */
    position:
      "Its place in the order these land in: the order the scheduler set when it has one, else the order each reached ready to land, oldest first, which is the order the land runner takes them.",
    /** Why a ready group waits, from what jkb records. */
    landingReason: (r: { readonly kind: string; readonly state?: string; readonly by_branch?: string; readonly task?: { readonly title: string }; readonly round?: number; readonly for?: string }) => {
      switch (r.kind) {
        case "landing_now":
          return `Its landing is ${r.state === "running" ? "running" : "queued"}${r.for === undefined ? "" : `, for ${r.for}`}: the land runner merges its reviewed work onto this branch.`;
        case "slot_held":
          return `Another branch, ${r.by_branch ?? "another"}, is landing in this repository${r.for === undefined ? "" : `, for ${r.for}`}. A repository lands one branch at a time, so this one waits for that to finish.`;
        case "waits_on":
          return `A task of it waits on "${r.task?.title ?? "another task"}", which is not finished yet. It cannot land before that one is.`;
        case "you":
          return "Landing it is a decision only you can make under its strategy.";
        case "review_not_clean":
          return `"${r.task?.title ?? "A task"}" of this group has had ${r.round ?? 0} review rounds and is not ready to land: its last round found something to fix, or another is owed. Every task of a group needs a clean last round first.`;
        default:
          return "Nothing jkb records holds it back: it is next to land when a landing runs.";
      }
    },
    phase: (phase: string, workflow: string | null) =>
      `The step this task is at${workflow === null ? "" : ` under its strategy, ${workflow}`}: jkb calls it "${phase}". The bar beside it shows how far along that is.`,
    agentOnIt: "The agent working on this task. ← means it is in a tool call right now.",
    waits: "Another task has to finish first: this one cannot move until it does.",
    mustFix: "A review finding that has to be fixed before the task can land.",
    findingStatus: "Where this finding stands. A finding is a task of its own: open, in progress, done or cancelled.",
    /** The Work tab's frame: staging branches and what lands on them. */
    staging:
      "A staging branch: where this session's finished work collects before it reaches the default branch through a pull request. What it says of the branch is read from the repository and GitHub, not stored.",
    checkout: "This session's checkout is on this branch.",
    /** A staging branch's state, in plain words. */
    state: (state: string) => {
      switch (state) {
        case "open":
          return "Open: it has work the default branch does not have yet. Its pull request, when it has one, is how that work gets there.";
        case "new":
          return "New: it starts where the default branch is and nothing has landed on it yet, so it is where new work goes.";
        case "closed":
          return "Its newest pull request was closed without being merged. Its work is not in the default branch: decide whether to open a new pull request or give the branch up.";
        case "merged":
          return "Merged: everything on it is in the default branch, so it is history, not current work.";
        case "gone":
          return "This branch exists neither on this machine nor on GitHub any more.";
        case "retired":
          return "Retired: this branch shares no history with the default branch. It was cut before the history was rewritten, so nothing on it can merge, and how many commits it has is not counted. Its unfinished tasks are reopened by `jkb staging retire`.";
        default:
          return "Its state could not be read just now, so it is shown as it was first used, neither as open nor as merged. The reason follows when there is one.";
      }
    },
    ahead:
      "Commits on this branch whose change is not in the default branch yet. A commit whose change already reached it another way, such as a copy of the same fix, does not count.",
    unpushed: "Commits on this machine's copy of the branch that the copy on GitHub does not have yet. A push sends them.",
    pushDue: "It has commits that are not on GitHub yet, and no push of it is waiting for you: one is still to do before a pull request can include them.",
    /** The pull request's state. */
    prState: (state: string) =>
      state === "open"
        ? "Its newest pull request on GitHub, still open: merging it is what brings this branch's work into the default branch."
        : state === "merged"
          ? "The pull request that merged this branch into the default branch."
          : state === "closed"
            ? "Its newest pull request on GitHub, closed without being merged."
            : "A pull request its tasks recorded. Whether it is open or merged could not be asked of GitHub just now.",
    noPr: "No pull request on GitHub is known for this branch yet. You open one there when its work is ready.",
    prUnknown: (why: string) => `Whether it has a pull request could not be asked of GitHub: ${why.replace(/[.\s]+$/, "")}.`,
    pendingLanding:
      "A landing of reviewed work onto this branch, queued or running. The dev container's land runner does it; it does not wait on you.",
    pendingRequest: "A command this session asked you to run that names this branch: a push of it, or a merge queue run onto it. Open it to review and run it.",
    /** A landing-order bucket. */
    bucket: (bucket: string) => {
      switch (bucket) {
        case "landable":
          return "Reviewed and ready: these can be landed on this branch now.";
        case "review":
          return "Built, and being reviewed before they may land.";
        case "building":
          return "An implementer is building these now.";
        case "waiting":
          return "Their designs are approved, and nobody is building them yet: they wait to be scheduled.";
        default:
          return "Their designs are still being written or waiting for approval.";
      }
    },
    slated: "The work set to land on this branch, in the order it will land: ready first, then in review, being built, waiting, and still in design. A group of tasks built together stays together, under its furthest task.",
    untargeted: "These tasks record no branch to land on yet, so they cannot be landed. Choosing one records where they land.",
    offer: "Records this branch as where these tasks land, the same record starting them onto it makes. Nothing is claimed, started or moved, and Undo takes it back.",
    noOffer: "No open staging branch is known to offer. Start work onto one, or create one, and it is offered here.",
    stranded: (state: string) =>
      state === "gone"
        ? "These open tasks are set to land on a branch that no longer exists. Choose another branch for them."
        : state === "retired"
          ? "These open tasks are set to land on a retired branch: it shares no history with the default branch, so nothing on it can land. Choose an open branch for them, or have the coordinator run `jkb staging retire` to reopen them."
          : "These open tasks are set to land on a branch that is already merged. Choose an open branch for them, so their work is not left behind.",
    history: "Staging branches whose work is done: merged into the default branch, retired (sharing no history with it), or no longer existing. Each line says how its tasks ended; open one to list them.",
    /** How a branch is known to be merged. */
    evidence: (evidence: string) =>
      evidence === "merge_commit"
        ? "A merge commit on the default branch brought this branch in."
        : evidence === "content"
          ? "Merging it would change nothing: its changes reached the default branch as a squashed commit."
          : evidence === "at_trunk"
            ? "It points at a commit on the default branch itself, and a landing onto it is recorded: it was fast-forwarded in."
            : "GitHub says its pull request was merged.",
  },

  // ---- Sessions: Decisions, Agents and Settings -------------------------------------------------------
  // ---- the Work floor: what is happening now, by repository and staging branch -------------------------
  floor: {
    intro:
      "What is happening now: each repository's staging branches as lanes, their open tasks in the stage they are at, and who is on each. Finished work is a count, never a row. It reads again every few seconds while it is on screen.",
    lane: (name: string, onto: string) =>
      `The repository and staging branch ${name}: work started onto it lands here first, and it lands on ${onto} in its turn. The line under it says how far it is ahead of ${onto}, what is not pushed, its pull request and its CI; its open tasks are in the column of the stage each is at.`,
    trunk: (repo: string) => `The repository ${repo}: its lanes, one per staging branch, then its trunk strip, where every lane lands in the end.`,
    landsOn: "The lane this one lands on, when it is not the repository's trunk: its work goes on from there.",
    stage: (stage: string) =>
      stage === "design"
        ? "Design: its design is being written or waits for approval. No code is written yet."
        : stage === "waiting"
          ? "Waiting: its design is approved and nobody builds it yet."
          : stage === "building"
            ? "Building: an implementer is writing its code, or it is claimed for that."
            : stage === "review"
              ? "Review: its code waits for, or is in, a review round."
              : stage === "ready"
                ? "Ready: reviewed clean and able to land on its staging branch."
                : "Landing: its landing is queued or running now.",
    landed:
      "How many of this lane's tasks landed, and how many were cancelled, in the last 24 hours. Open it to list the newest that landed; a title opens that task.",
    unbranched:
      "Not on a branch yet: open tasks of this repository that record no staging branch to land on. They have no lane until a session starts them onto one.",
    released:
      "Released without finishing: tasks this session worked on that it no longer holds and no agent of it is on, still open. Someone else may take them up; nothing here releases or changes them. Folded, since nobody is moving them.",
    now: "What is moving right now: each task an agent is working on, with who and for how long, and each run request waiting for you to answer it. A title opens that task; a request opens it for review.",
    nowEmpty: "No agent is working on any task here, and no run request waits for you.",
    nowRequest: "A run request from this session that waits for you to review it and press Run, or decline it.",
    older:
      "Branches and tasks nobody is working on and that have not moved for three days: no agent on them, no stage change, nothing landed in the last 24 hours. Folded so the work moving now comes first; nothing in here is changed.",
    earlier:
      "Every agent that worked on this task. The one shown first is the one on it now, or the last one.",
    staleClaim:
      "A session holds this task's claim, but no agent of it has been on the task for over a day. While the claim stands, no other agent can pick the task up.",
    letGo:
      "Release this claim, so another agent can take the task. The task itself is not changed, and the session can claim it again.",
    letGoConfirm: "Free this task so another agent can claim it?",
    merged:
      "The repository's git says this task's own branch is already in trunk, but the task is still open as if it had not landed. Record as landed closes it as landed, with that proof.",
    inTrunk:
      "Every commit on this branch is already in trunk: nothing is left to bring in, so no pull request or CI run is still to come.",
    unrelatedLane:
      "Git says this branch shares no history with trunk: it was cut before trunk's history was rewritten, so nothing on it can land as it is. It is still drawn as a lane because an agent is working on it or a run request waits on it; otherwise it would be under Retired branches.",
    compact: "Draw each task on one line: its title, its age and the one agent on it.",
    trunkStrip: (repo: string, trunk: string) =>
      `${repo}'s trunk, ${trunk}: where every lane of it lands in the end. It names the pull requests open from its staging branches into ${trunk}, and how many tasks landed straight onto ${trunk} in the last 24 hours.`,
    prsInto: (trunk: string) =>
      `The pull request on GitHub from each staging branch above into ${trunk}, and its state: open ones first. Merging one is what brings that branch's work into ${trunk}.`,
    reached: (trunk: string) =>
      `Tasks landed onto ${trunk} itself, not onto a staging branch, in the last 24 hours. Work that reaches ${trunk} when a staging branch's pull request merges is not counted here: that shows as the pull request's merged state above. Open it to list them; a title opens that task.`,
    ci: (ci: "green" | "red" | "pending") =>
      ci === "green"
        ? "CI on GitHub ran green on every landing on this branch."
        : ci === "red"
          ? "CI on GitHub failed on a landing on this branch, and nothing waives it: the failing jobs are named. Land nothing more onto it until it is fixed."
          : "CI on GitHub has not yet verified every landing on this branch: a run may still be going, or not have started.",
    unread: (why: string) => `This repository's own git could not say this: ${why.replace(/[.\s]+$/, "")}.`,
    /** One part of a lane's state line (`floor/trunk.ts`'s `StatePart`). */
    statePart: (p: { readonly kind: string; readonly state?: string; readonly why?: string; readonly ci?: "green" | "red" | "pending" }): string =>
      p.kind === "ahead"
        ? EXPLAIN.work.ahead
        : p.kind === "in_trunk"
          ? EXPLAIN.floor.inTrunk
          : p.kind === "unrelated"
            ? EXPLAIN.floor.unrelatedLane
          : p.kind === "unpushed"
          ? EXPLAIN.work.unpushed
          : p.kind === "pr"
            ? EXPLAIN.work.prState(p.state ?? "unknown")
            : p.kind === "no_pr"
              ? EXPLAIN.work.noPr
              : p.kind === "pr_unknown"
                ? EXPLAIN.work.prUnknown(p.why ?? "GitHub did not say")
                : p.kind === "ci"
                  ? EXPLAIN.floor.ci(p.ci ?? "pending")
                  : EXPLAIN.floor.unread(p.why ?? "it did not answer"),
    retired:
      "Retired branches: staging branches that share no history with trunk. They were cut before trunk's history was rewritten, so nothing on them can land, and they are never drawn as lanes. Their open tasks are listed here; retiring a branch (jkb staging retire) puts them back to open.",
    retiredBranch: (branch: string, readAt: string) =>
      `${branch} shares no history with trunk, as git said when the staging branches were last listed (${readAt}). Open it to list the tasks still landing on it; a title opens that task.`,
    why: (why: "held" | "bound" | "launched") =>
      why === "held"
        ? "This session holds this task's claim."
        : why === "bound"
          ? "One of this session's agents is working on this task."
          : "This session launched the work this task belongs to.",
    verdict: (verdict: string, basis: string) =>
      `${
        verdict === "working"
          ? "Working: active right now."
          : verdict === "waiting_on_you"
            ? "Waiting on you: it asked you something, or waits for you to allow a tool call."
            : verdict === "quiet"
              ? "Quiet: nothing has moved for between a minute and a half and half an hour. It may be thinking through a long step."
              : verdict === "stuck"
                ? "Stuck?: nothing has moved for over half an hour, and it still holds the task. Worth a look."
                : verdict === "stopped"
                  ? "Stopped: this agent has ended. A claim it left is held by nobody working; the coordinator can take it back."
                  : verdict === "abandoned"
                    ? "Abandoned: claimed by a session that has ended, so nobody is on it."
                    : "Held, nobody on it: a live session holds the claim, and none of its agents works on it now."
      } ${
        basis === "tool_call"
          ? "Read from the tool call it is running now."
          : basis === "transcript"
            ? "Read from whether its transcript is growing (its size and time only, never its content)."
            : basis === "steps"
              ? "Read from the steps jkb recorded only: whether its transcript grows could not be read, so a long step reads as quiet."
              : "Read from who holds the task's claim."
      }`,
    /** A worker chip: its session's name, then its verdict and what it rests on. */
    worker: (session: string, verdict: string, basis: string) => `${session}: ${EXPLAIN.floor.verdict(verdict, basis)}`,
    busy: (secs: number) => `jkb is busy, so the floor is read less often for now: the next try is in ${secs} s. What is shown is the last reading.`,
    list: "Everything this session holds as one list, branch by branch, with what landed: the view this tab had before the floor.",
    floorView: "The floor: what this session's work is doing now, lane by lane.",
  },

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
      approve_operator_design:
        "Approving a design that touches one of your decisions. jkb keeps these for you whatever the strategy lets this session do: no strategy changes this.",
      land: "Landing a task: merging its reviewed work onto its target branch.",
      edit_design: "Changing the text of a task's design after it was written.",
      run_outside: "Running a command outside the sandbox, such as a push: the session files a run request and you run it. No strategy changes this.",
      grant_reviewer: "Starting a reviewer with its own credential. Only you may, so no session reviews its own work. No strategy changes this.",
    },
    /** The exception's hover: the kinds of decision that keep a design for you, as jkb words each. */
    operatorDecisions: (kinds: readonly { readonly kind: string; readonly describe: string }[] | undefined) =>
      kinds === undefined || kinds.length === 0
        ? "Approving a design that touches one of your decisions. jkb keeps these for you whatever the strategy lets this session do: no strategy changes this."
        : `jkb keeps a design for you, whatever the strategy lets this session do, when ${kinds.map((k) => k.describe).join("; or ")}. A design that says nothing about your decisions counts as touching them, and so does one that reverses a decision of yours.`,
    /** A decision's hover: the exception's lists the kinds jkb serves, every other one is `decision`'s. */
    decisionText: (key: DecisionKey, kinds: readonly { readonly kind: string; readonly describe: string }[] | undefined): string =>
      key === "approve_operator_design" ? EXPLAIN.agents.operatorDecisions(kinds) : EXPLAIN.agents.decision[key],
    approvedWithoutYou:
      "Designs this session approved on its own, because its strategy lets it. Nothing waited on you. Read them when you like; Revisit sends one back to you, or files a change if building has begun.",
    approvedNew: "You have not seen this approval before: it was made since you last opened this page.",
    approvedDecided:
      "Approvals you have already seen, and none sent back to you: nothing here waits on you. They stay folded so what needs you is on top; open it to read them or to Revisit one.",
    /** A waiting design whose kinds jkb did not name: its strategy lets only you approve designs. */
    waitingStrategyOnly: "Only you can approve this design: the strategy its task follows lets nobody else approve designs.",
    /** Why only you may decide a waiting design: jkb's kinds in words, else its strategy's toggle. */
    waitingWhy: (kinds: readonly string[], listed: readonly { readonly kind: string; readonly describe: string }[] | undefined): string =>
      kinds.length > 0 ? EXPLAIN.work.onlyYou(kinds, listed) : EXPLAIN.agents.waitingStrategyOnly,
    /** Where a waiting design came from, as its row says it. */
    waitingFrom: (from: string): string =>
      from === "from this session"
        ? "This session's designer submitted it."
        : from === "from another session"
          ? "A designer of another session submitted it. It waits on you all the same."
          : "No running session submitted it: a designer run by hand, or one whose session jkb cannot tell. It waits on you all the same.",
    whyWithoutYou: "The strategy this task follows lets this role approve designs, so the approval did not wait for you.",
    revisit:
      "Revisit asks to see this design again. While nothing is built it goes back to design review for you, and only you can approve it. Once building has begun, a change task is filed instead and the work carries on.",
    mayAlone: "Decisions this session's strategy lets its main agent make without asking you.",
    waitsForYou: "Decisions that wait for you under this session's strategy. Run requests and granting reviewers always do.",
    landingLocal:
      "Every landing this session asks for runs the whole check locally before the staging branch moves: the build, every test, every shell suite and the Electron smokes. Slower, and nothing is left for CI to find.",
    landingCi:
      "Each landing runs only the quick check of what it changed; the full set runs on CI when the staging branch is pushed. Landings finish sooner. If CI then fails, jkb pauses this session's quick landings onto that branch until CI is green again or you waive the failure, and the fix lands with the whole check.",
    appDefault:
      "The strategy every task follows unless something else is chosen. Choosing it here means this session follows the app default, and follows it again if the default changes later.",
    pinnedDefault: "This session chose the default strategy by name, so it keeps it even if the app default changes later. Follow the app default switches it back to following whatever the default is.",
    followDefault: "Makes this session follow the app default again: its new work then runs whatever the default strategy is, now and after it changes.",
    followsDefault: "This session chose nothing, so its new work follows the app default strategy, set in Setup › Workflows.",
    sameDecisions: "Its decisions are the same as this session's: the difference is elsewhere, such as its review rules or an older version.",
    strategyScope:
      "The repositories this session's strategy applies in. Its coordinator may approve designs and land only for tasks of these repositories, and only landings into them. Choose at least one; the session's own repository is picked to start with.",
    grantApplies:
      "Whether this session's strategy lets its coordinator approve this task's design or land it now. It does not when the task is in another repository, another session holds it, you pinned its strategy by hand, or its design needs your decision.",
    pinnedByYou: "You pinned these tasks to this strategy by hand, so they keep it. Change one from its own task page.",
    /** Where the main agent's role comes from, and what it may grant. */
    actsAs: (from: string, grants: readonly string[] | undefined) =>
      `${from}.${grants === undefined ? "" : grants.length === 0 ? " It may start no other agents." : ` It may start ${grants.join(" and ")} agents for its own work${grants.includes("reviewer") ? "" : ", never a reviewer"}.`}`,
    role: (from: string) => `Where this role comes from: ${from}.`,
    rules:
      "A task's strategy is its workflow: it decides who approves its design, who lands it, and what its reviews must show first. Each strategy is shown once, with how many of this session's tasks follow it.",
    sessionStrategy:
      "In the repositories it names, this session's coordinator may approve designs and land as this strategy allows, on top of each task's own strategy. Tasks another session holds, tasks you pinned by hand and designs that need your decision are left to you.",
    strategyNeedsScope:
      "This strategy was chosen before a strategy named the repositories it applies in, so it lets the coordinator do nothing more. Choose it again with its repositories.",
    reviewGate: "What the reviews must show before the task can land: the last review round found nothing, and an area flagged again and again goes to you.",
  },

  // ---- Sessions: Settings ----------------------------------------------------------------------------
  settings: {
    unsaved:
      "Changes you made on this page that jkb does not hold yet. Save… shows what they would change before anything is written; Cancel puts every setting back as it is. Leaving the page drops them.",
    save: "Shows what these changes would do, naming the session, each change, the repositories and the tasks that would stop waiting on you. Nothing is written until you press Apply there.",
    cancel: "Drops your changes: every setting on this page goes back to what jkb holds now.",
    apply: "Writes these changes, in order: the strategy, then the landing check, then autonomy. If jkb refuses one, the ones after it are not written and stay on the page as changes, with the reason.",
    back: "Goes back to your changes without writing anything.",
    scopeOfDefault: "The app default applies wherever each task's own strategy does, so it names no repository.",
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
    before: (n: number) => `${count(n, "event happened", "events happened")} before the time shown here, so ${n === 1 ? "it has" : "they have"} no mark. All shows the whole session.`,
    after: (n: number) => `${count(n, "event happened", "events happened")} after the time zoomed in on. Clear the zoom, or pick All, to see ${n === 1 ? "it" : "them"}.`,
    hiddenLanes: (n: number) =>
      `${count(n, "finished task had", "finished tasks had")} no activity in this range and nothing open in its group, so ${n === 1 ? "it gets" : "they get"} no lane. All brings them back.`,
    sessionLane: (summary: string) =>
      summary === ""
        ? "What the session did itself, apart from any one task. Nothing of it falls in this range."
        : `What the session did itself, apart from any one task, in this range: ${summary}. An open problem is one nothing later put right.`,
    /** A drawn mark's card: its event's sentence, or for several merged into one, each of theirs. */
    mark: (marks: readonly { readonly text: string; readonly problem: "open" | "resolved" | null }[]) =>
      marks.length === 1 && marks[0] !== undefined ? EXPLAIN.history.event(marks[0].text, marks[0].problem) : EXPLAIN.history.merged(marks.map((m) => m.text)),
    merged: (texts: readonly string[]) => `${count(texts.length, "event", "events")} too close together to draw apart: ${texts.slice(0, 6).join("; ")}${texts.length > 6 ? "; and more" : ""}.`,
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
    event: (sentence: string, problem: "open" | "resolved" | null = null) =>
      `${sentence.trim()}${/[.!?)]$/.test(sentence.trim()) ? "" : "."}${
        problem === "open" ? " Still open: nothing later put it right." : problem === "resolved" ? " Resolved: the same thing went through later." : ""
      }`,
    planChart:
      "Each bar is a stretch of time: how many of the milestone's tasks were open, in progress and done then. Cancelled tasks are counted apart and not drawn.",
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
    /** A history row's status: what it means for this request, by how it ended. */
    status: (v: { readonly state: string; readonly refuse_reason?: string; readonly expire_reason?: string }): string => {
      const told = "Nothing ran, and the session that asked has been told.";
      switch (v.state) {
        case "running":
          return "It is running now. Opening the row shows its output as it arrives.";
        case "declined":
          return "You declined it, so it never ran. The session that asked was told, with your note.";
        case "not_run":
          return EXPLAIN.requests.notRun;
        case "refused":
          switch (v.refuse_reason) {
            case "tree_changed":
              return `This app stopped it before it ran: the files changed after the session asked, so what you would have reviewed is not what it asked to run. The one change a request survives is its folder becoming an exact copy of the main branch's checked commit, as after you pull it; this was not that. ${told} It can ask again.`;
            case "audit_refused":
              return `This app stopped it before it ran: the repository's git settings failed jkb's safety check. ${told}`;
            default:
              return `This app stopped it before it ran: its directory is gone, or this machine cannot reach it. ${told}`;
          }
        case "expired":
          switch (v.expire_reason) {
            case "withdrawn":
              return "The session that asked withdrew it before it was run, because it no longer needed it. Nothing ran.";
            case "superseded":
              return "The session asked for the same command again, so this older request was retired and the newer one waits in its place. Nothing ran.";
            case "session_ended":
              return "The session that asked ended before it was run, so it was retired. Nothing ran.";
            default:
              return `Nobody ran it within a day, so it expired. ${told}`;
          }
        default:
          return "How the run ended: its exit code, or the signal that stopped it. Exit 0 is success.";
      }
    },
    took: "How long the run took, from start to end.",
    elsewhere:
      "Run requests other sessions are waiting on, folded here so they are one click away. Review & run on one picks its session and opens its review there; it runs only from that review.",
    elsewhereSession: "The session that asked for this run request. Its name opens that session.",
    /** A position of the rail's switch: what it shows. */
    switchPosition: (p: "requests" | "decide"): string =>
      p === "requests"
        ? "Shows this session's run requests, its landings waiting on you and its failed runs you have not opened, then its running and recent runs and the requests waiting in other sessions."
        : "Shows every design waiting for your approval, from this session, another session or none, this session's first. Read & decide opens one, with Approve and Reject.",
    /** A position's count on the rail's switch. */
    switchCount: (p: "requests" | "decide", n: number): string =>
      p === "requests"
        ? n === 0
          ? "Nothing under Run requests needs you now."
          : `${n} ${n === 1 ? "thing needs" : "things need"} you under Run requests: this session's run requests, landings and unopened failures, and the run requests waiting in other sessions.`
        : n === 0
          ? "No design is waiting for your approval."
          : `${n} ${n === 1 ? "design is" : "designs are"} waiting for your approval, in every session. The header's "need you" counts only this session's.`,
    landingWaits:
      "A landing on a staging branch. The dev container's land runner takes it, runs the merge queue's checks, and moves the staging branch if they pass. You do not run it. Unclaimed, it expires in a day.",
    landingAge: "How long ago the session asked for this landing.",
    landingStop:
      "Stops this landing before the land runner takes it. The session is told, with your note. Nothing is landed.",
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
    chain:
      "Several run requests a session asked for together, to run one after another. You review every step at once, and one Run approves them all. Each step starts only after the one before it succeeded; a step that fails stops the rest.",
    chainId: "This chain's number. Each of its steps also has a request number of its own, which its output is kept under.",
    pinBase:
      "This step runs only on an exact copy of the main branch's newest commit, the one this app confirmed with the remote. If its files do not match that commit when its turn comes, as they should after the steps before it, it is refused and the chain stops.",
    pinFiled: "This step's files were fingerprinted when the chain was asked for. It runs only if they still match when its turn comes.",
    /** How a chain step's files are checked before it runs. */
    pinMode: (mode: string): string => (mode === "base" ? EXPLAIN.requests.pinBase : EXPLAIN.requests.pinFiled),
    notRun: "The chain stopped before this step's turn, so it never ran. The session that asked was told.",
    repin:
      "The files changed after the session asked, but the folder is now an exact copy of the main branch's checked commit, as after you pull it. Nothing in it is unreviewed, so Run runs the request on these files instead of refusing it, and records both the files it was asked from and the commit it ran on.",
    repinned:
      "Its files changed after the session asked, and it ran on an exact copy of the main branch's checked commit instead, as after you pull it. The session was told which commit it ran on.",
    baseCheck:
      "Some steps run only on the main branch's newest commit, so this app asks the remote which commit that is before Run. This is the one check Run waits on the network for: until the remote answers, Run stays off.",
    stopChain:
      "Stops the chain: the step running now is left to finish, and no later step begins. The session that asked is told.",
    runChain: "Approves every step and runs them one after another, on a click: the keyboard does not press Run.",
    /** A chain's state, in the history and on its review. */
    chainState: (state: string): string => {
      switch (state) {
        case "pending":
          return "Waiting for your review. Nothing in it has run.";
        case "approved":
          return "You approved it: its steps are running one after another.";
        case "finished":
          return "Every step ran and succeeded.";
        case "stopped":
          return "It stopped before its last step: the step named failed, was refused, or was stopped by you, and the steps after it never ran.";
        case "declined":
          return "You declined it, so none of its steps ran. The session that asked was told, with your note.";
        case "expired":
          return "Nobody ran it in time, or the session that asked withdrew it or ended. None of its steps ran.";
        default:
          return "Where this chain stands.";
      }
    },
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

  // ---- Previews (in the Shells tab) -----------------------------------------------------------------------
  previews: {
    strip:
      "Dev servers running in the container. Open forwards one to this Mac, where only programs on this Mac can reach it, and opens it in your browser. Every forward closes when Code Factory quits.",
    toggle: "Shows or hides the dev servers running in the container. The list is read again every 5 s while it is shown.",
    refresh: "Reads again which programs listen in the container. It is also read every 5 s while this list is shown.",
    group: (repo: string | null, checkout: string | null) =>
      repo === null
        ? "Programs the container did not say more about: they run as another user, or outside every repository."
        : checkout === null
          ? `Programs running in the ${repo} repository.`
          : `Programs running in ${checkout}, a session's own copy of the ${repo} repository.`,
    process: (command: string | null, pid: number | null, cwd: string | null) =>
      command === null && pid === null
        ? "The container did not say which program this is: it runs as another user."
        : `The program listening here: ${command ?? "unnamed"}${pid === null ? "" : `, process ${pid}`}${cwd === null ? "" : `, running in ${cwd}`}.`,
    forwarded: (hostPort: number, containerPort: number) =>
      `Forwarded: 127.0.0.1:${hostPort} on this Mac reaches port ${containerPort} in the container.${hostPort === containerPort ? "" : " The same port was taken on this Mac, so another was chosen."} Only programs on this Mac can connect to it, and it closes when you press Close or quit Code Factory.`,
    connections: (open: number, refused: number) =>
      `Connections carried to the container now: ${open}. At most 64 at a time; one more is closed at once${refused === 0 ? "." : `, which has happened ${refused} ${refused === 1 ? "time" : "times"}.`}`,
    lastError: (error: string) => `The last connection carried to the container ended with an error.${detail(error)} The dev server may have stopped.`,
    unreachable: (address: string) =>
      `It listens only on ${address}, the container's own network address. A preview reaches only the container's loopback, so this one cannot be forwarded.`,
    stray: "Still forwarded, but nothing in the container listens on this port now. Start the dev server again, or Close the forward.",
    open: "Forwards this port to this Mac's 127.0.0.1 and opens it in your browser.",
    openAgain: "Opens the forwarded address in your browser again.",
    copy: "Copies the address on this Mac to the clipboard.",
    close: "Stops forwarding this port and ends its connections.",
  },

  // ---- Design --------------------------------------------------------------------------------------------
  design: {
    // A pull request number recorded before the repository moved to a new GitHub repository.
    oldRepositoryPr: (pr: number) =>
      `Pull request #${pr} of the repository this one was before it moved to a new GitHub repository, where numbers start again at 1. It is not a link, and jkb never looks it up in the new repository.`,
    spanState: {
      PROPOSED: "Proposed: written, and not yet approved. The review bar steps through these.",
      APPROVED: "Approved: you have accepted this passage, and no sprint builds it yet.",
      STAGED: "Staged: approved, and a sprint is building it.",
      IMPLEMENTED: "Implemented: the work that builds it has landed.",
    } satisfies Record<SpanState, string>,
    history:
      "History: this design keeps what was decided before and why. It stays here and in search, but it is not written into the docs/ file agents read, and neither is anything under it.",
    rowCounts: (unreviewedPct: string | undefined, openTasks: number | undefined) =>
      [
        "What is left in this design and the designs under it.",
        unreviewedPct === undefined ? undefined : `${unreviewedPct}% of its text is still proposed: written, and not yet approved.`,
        openTasks === undefined ? undefined : `${openTasks === 1 ? "1 task" : `${openTasks} tasks`} in its milestones ${openTasks === 1 ? "is" : "are"} not yet done or cancelled.`,
      ]
        .filter((s) => s !== undefined)
        .join(" "),
    sync: (kind: string, problem: string | undefined) =>
      `${kind === "live" ? "Your edits are saved as you type, and others' edits appear here live." : kind === "saving" ? "Saving your last edit." : kind === "retrying" ? "The connection to jkb dropped; edits are kept and saved once it is back." : kind === "failed" ? "Editing stopped: this document could not be saved." : "Loading the document."}${detail(problem)}`,
    viewCount: {
      design: "Passages still proposed: written, and not yet approved.",
      plans: "Milestones still being worked: not archived.",
      tasks: "Tasks not yet done or cancelled.",
      prompts: "Claude sessions started from this design.",
    },
    milestones:
      "A milestone is a goal of this design that one or more sprints serve. A sprint is a small, finishable batch of tasks toward it, worked in order. When a sprint fills, the next sprint is added to the same milestone.",
    milestone: "A milestone: a goal of this design, served by its sprints in order. jkb calls it a plan.",
    milestoneProgress:
      "How far this milestone has got: with two sprints or more, how many are done (every task in them landed or cancelled); with one, how many of its tasks are.",
    sprint: "A sprint: a small, finishable batch of tasks toward the milestone, worked in order. jkb calls it a step.",
    moveToSprint:
      "Moves this task under another sprint: the repository's inbox, or a sprint of one of its designs' milestones. A sprint marked full takes it only with a reason, so this refuses it.",
    sprintSize: (open: number, cap: number | null) =>
      cap === null
        ? `${count(open, "open task waits", "open tasks wait")} here. This is the repository's inbox, which has no size limit: each task in it is moved to the sprint it belongs to.`
        : open >= cap
          ? `Full: ${count(open, "open task", "open tasks")}, and a sprint holds at most ${cap}. A new task needs a reason to go here. Cut it in two with jkb design milestone split, or add the next sprint to this milestone.`
          : `${count(open, "open task", "open tasks")} of the ${cap} a sprint holds. A new task past ${cap} needs a reason.`,
    unplanned: (n: number) =>
      `${count(n, "open task is", "open tasks are")} under no sprint of any milestone. Every task belongs under a sprint, so it is clear what work it is part of.`,
    unplannedElsewhere: (n: number) => `${count(n, "open task is", "open tasks are")} in no repository and under no sprint of any milestone.`,
    designCount: "How many designs this repository has.",
    retire: "Retires this design: it leaves the list, and nothing is deleted.",
    restore: (withChildren: boolean) => (withChildren ? "Restores it and the designs retired under it." : "Restores it."),
    newDesign: "Starts a new design.",
    resize: "Drag to resize; double-click for the default width.",
    /** The Document view's reading measure: how long a line of prose may run. */
    measure: {
      narrow: "Narrow: lines of text stop at about 80 characters, the easiest length to read. Code blocks and tables may still run wider.",
      wide: "Wide, the default: lines of text stop at about 100 characters. Code blocks and tables may still run wider.",
      full: "Full: lines of text run the whole width of the page, however wide the window is. Code blocks and tables do too.",
    } satisfies Record<Measure, string>,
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
        "This change is in text a sprint is building. Until it is approved or undone, the sprint shows it as changed, and the sprint's open tasks are told. Approving it adds it to what the sprint builds.",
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
    waitingOnYouDesign:
      "Only you can approve this design: the task's workflow leaves design approval to you. Approve lets it be built; Reject sends it back to the designer with your note. Your decision is checked against the text you read: if the design changed since, nothing moves, the task's text below is read again, and Approve waits until it shows the new design.",
    readTheDesign: "Scrolls the task's text below to its design, the last section headed Design, which is the one you approve.",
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
    what: "The order to work in: each repository's milestones and its Open work tasks, best first. Claude proposes the order and a reason for each place; you accept it, pin and move. Nothing starts until you press Execute.",
    picker:
      "Which repository's work to show, or every repository's together. Together keeps each repository's own order, and only decides whose work comes next. It opens on the one you last picked, else the one your most recent session works in.",
    staleCount: (why: "added" | "changed" | "gone" | "reordered") =>
      why === "added"
        ? "New since you last accepted an order: not placed by any ranking yet, so listed at the bottom, oldest first."
        : why === "changed"
          ? "Changed since you last accepted an order: the number of its unfinished tasks went up or down (work was added, or landed)."
          : why === "gone"
            ? "Finished, archived or retired since you last accepted an order: no longer in the queue."
            : "Moved in its own repository's queue since you last accepted this combined order.",
    unranked:
      "Not placed by any order you accepted, so it has no reason beside it: it is listed at the bottom, oldest first, until you accept a ranking that places it.",
    position: "Its place in the queue, counted from the top.",
    pinned: "Pinned by you: a new ranking from Claude does not move it. Unpin it to let the next ranking you accept place it.",
    moved: (dir: "up" | "down" | "new", by: number) =>
      dir === "new"
        ? "New since the last ranking you accepted: listed at the bottom, oldest first, until a ranking places it."
        : `Moved ${dir} ${count(by, "place", "places")} at the last ranking you accepted, or when you moved it.`,
    kind: (kind: "plan" | "task") =>
      kind === "plan"
        ? "A milestone: a goal of a design, served by sprints in order, each a small batch of tasks. jkb calls it a plan."
        : "A task waiting in its repository's Open work list, planned under no design of its own.",
    stub: "Not on this machine: shown as it was last seen. It keeps its place until it is here again or you move it.",
    /** `tasks` is `undefined` from a daemon too old to count them: the sprints alone are said. */
    progress: (sprints: number, sprintsDone: number, tasks: number | undefined, tasksDone: number) =>
      tasks === undefined
        ? `${sprintsDone} of ${count(sprints, "sprint is", "sprints are")} finished: every task in a finished sprint is done or cancelled.`
        : tasks === 0
        ? "None of its sprints holds a task yet."
        : sprints >= 2
          ? `${sprintsDone} of ${count(sprints, "sprint is", "sprints are")} finished: every task in a finished sprint is done or cancelled.`
          : `It has one sprint, so its progress is counted in tasks: ${tasksDone} of ${count(tasks, "task is", "tasks are")} done or cancelled.`,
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
    executeRefused: (why: "elsewhere" | "no_design") =>
      why === "elsewhere"
        ? "It is not on this machine, so there is nothing here to start. It runs where it is."
        : "It belongs to no design here, so there is no milestone to play. Open it in the Design tab to give it one.",
    stateFilter:
      "Show only entries in one state: being worked on now, claimed by a session nobody is working in right now, or waiting for someone to start them. A milestone shows when any of its tasks is in that state.",
    execute:
      "Starts its work: a Claude session on this milestone, or on the task in its own checkout, as Play does in the Design tab. The strategy picker chooses what its tasks follow.",
    expand: "Shows its sprints and their tasks.",
    refresh: "Reads the queues again.",
    changed: "The queue changed since it was read, so nothing was done. It has been read again: look, then try once more.",
  },

  // ---- Execute's in-flight refusal -------------------------------------------------------------------------
  execute: {
    refused:
      "Not started: some of this work is already in flight. Starting it again would put a second session on the same tasks.",
    openSession: (name: string) => `Opens session '${name}' in the Sessions tab, to see what it is doing with this work.`,
    sendTo: (name: string) =>
      `Sends this work to session '${name}' as a request from you, instead of starting a second session on it. It takes the work or declines it.`,
    onlyWaiting:
      "Starts a session on only the tasks nobody holds, and leaves the ones in flight to the sessions on them. You see the list before anything starts.",
    takeOver:
      "Every task here is held by a session that has ended, so nobody can be working on it. Taking over moves each claim to you and starts the work. You see the list before anything starts.",
    confirmWaiting: "Start a session on these tasks only. The others stay with the sessions that hold them.",
    /** The waiting-only confirm when a session is already running the plan: it names that session. */
    confirmWaitingAlongside: (names: readonly string[]) =>
      `Start a session on these tasks only, alongside ${names.map((n) => `session '${n}'`).join(" and ")}, which ${names.length === 1 ? "is" : "are"} already running this work. The other tasks stay with the sessions that hold them.`,
    confirmTakeOver: "Take these over from the ended sessions that held them, and start a session on them.",
    step: "Starts a session on this sprint only: the milestone's prompt, narrowed to this sprint's tasks.",
    /** Execute's hover: what it starts, and, before it is clicked, why jkb would refuse it. */
    hover: (base: string, block: ExecuteBlock | undefined): string =>
      block === undefined ? base : `${base} ${EXPLAIN.execute.wouldRefuse(block)}`,
    wouldRefuse: (b: ExecuteBlock): string => {
      switch (b.kind) {
        case "active":
          return `Right now it would be refused: ${b.who} is working on it. Open that session, or send the work to it.`;
        case "claimed":
          return `Right now it would be refused: ${b.holder} holds it, though nobody is working on it now. Open that session, or send the work to it.`;
        case "ended":
          return `${b.holder} held it and has ended, so nobody is working on it: Execute offers to take it over.`;
        case "sent":
          return "Right now it would be refused: it was sent to a session that has not taken or declined it yet.";
        case "plan":
          return `Right now it would be refused: ${count(b.inFlight, "of its tasks is", "of its tasks are")} already being worked on or claimed.${b.waiting > 0 ? ` You can start only the ${b.waiting} waiting.` : ""}`;
        case "session":
          return `A session is already running this milestone: session '${b.name}'${b.since === null ? "" : `, since ${b.since}`}. Open it or send it work instead.${b.waiting > 0 ? ` Execute starts a second one only for the ${count(b.waiting, "task", "tasks")} nobody holds, after you confirm.` : ""}`;
      }
    },
  },

  // ---- Send to a running session ---------------------------------------------------------------------------
  sendTo: {
    what: "Hands this work to a session that is already running, instead of starting a second session on it. jkb tells that session which tasks are yours for it, and it takes them or says why not.",
    none: "No session is running. Execute starts one instead.",
    choice: (holds: readonly string[], running: number, otherRepo: boolean, unknownRepo: boolean) =>
      `${holds.length === 0 ? "It holds no task now." : `It holds ${count(holds.length, "task", "tasks")} now: ${holds.slice(0, 3).join("; ")}${holds.length > 3 ? "; and more" : ""}.`} ${running === 0 ? "Nothing in it is running now." : `${count(running, "agent is", "agents are")} running in it now.`}${otherRepo ? " It works in another repository, so jkb will not send this work to it." : ""}${unknownRepo ? " It works in no single repository jkb knows: none of its tasks names one, or they name more than one. So jkb will not send work to it: Execute starts a session instead." : ""}`,
    note: "Words of yours that go with the request, shown to the session as you wrote them. At most 2,000 characters.",
    send: "Sends it. jkb records the work as sent to that session, so nothing else starts it, and the session takes each task or declines it with a reason.",
    button: "Sends this work to a session that is already running, instead of starting a second one on it.",
  },

  // ---- Tasks › Plans ------------------------------------------------------------------------------------
  plans: {
    stages: (parts: readonly string[]) =>
      parts.length === 0
        ? "This sprint has no tasks: nothing has been planned under it yet, or its tasks were moved."
        : `Its tasks by the stage their work is at: ${parts.join(", ")}. The bar beside it is the same, longest where most tasks are.`,
  },

  // ---- Where each task stands: being worked on, claimed, waiting --------------------------------------
  workState: {
    active: (who: string, since: string | null, inCall: boolean, more: number) =>
      `Being worked on now: ${who}${since === null ? " is on it" : ` has been on it since ${since}`}${inCall ? " and is making a tool call" : ""}.${more > 0 ? ` ${count(more, "other is", "others are")} on it too.` : ""}`,
    claimed: (holder: string, idle: string | null) =>
      `Claimed by ${holder}, but nobody is working on it now.${idle === null ? "" : ` Its last activity on this task was ${idle} ago.`} How long it has been quiet is shown, never judged.`,
    ended: (holder: string) =>
      `Claimed by ${holder}, which has ended: nobody can be working on it. You can take it over.`,
    sent: (session: string, ago: string) =>
      `Sent to session ${session} ${ago} ago: it has not taken or declined it yet, so nothing else may start it.`,
    waiting: "Waiting: nobody has claimed it. It is in the queue, untouched.",
    /** The sentence for one task's state, from the facts `workFacts` read off it. */
    of: (f: WorkFacts): string =>
      f.state === "active"
        ? EXPLAIN.workState.active(f.who, f.since, f.inCall, f.more)
        : f.state === "waiting"
          ? EXPLAIN.workState.waiting
          : f.sentTo !== null && f.sentAgo !== null
            ? EXPLAIN.workState.sent(f.sentTo, f.sentAgo)
            : f.ended
              ? EXPLAIN.workState.ended(f.holder)
              : EXPLAIN.workState.claimed(f.holder, f.idle),
    plan: (active: number, claimed: number, waiting: number) =>
      `Its unfinished tasks: ${count(active, "is", "are")} being worked on now, ${claimed} claimed by a session that is not working on them right now, and ${waiting} waiting for someone to start them.`,
    filter:
      "Show only work in one state: being worked on now (an agent or session is on it), claimed (someone holds it but nobody is working on it now), or waiting (nobody has started it).",
  },

  // ---- Board and List: the work manager's other views ------------------------------------------------
  board: {
    view: (kind: "queue" | "plans" | "board" | "list" | "floor") =>
      kind === "floor"
        ? "What is happening now: each repository's staging branches as lanes, their open tasks by stage, and who is on each, read again every few seconds."
        : kind === "plans"
        ? "Milestones: each goal of the repository's designs, in the queue's order, opened into its sprints (small, finishable batches of tasks, worked in order) and each sprint into its tasks: how far each sprint has got, and who is on it."
        : kind === "queue"
        ? "The order to work in: milestones and Open work tasks, ranked."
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
    place: "The milestone and sprint this task belongs to.",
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
      plan: "Show only the tasks of one milestone, or those under no milestone. Each choice says how many tasks it shows.",
      step: "Show only the tasks of one sprint of the chosen milestone.",
      strategy: "Show only the tasks following one set of rules.",
      claimed: "Show every task, only those someone has taken, or only those no one has.",
    },
    truncated: (n: number) =>
      `${count(n, "more task is", "more tasks are")} not drawn: only the first 500 are, so the screen stays quick. Narrow by milestone, sprint or state, or show the next 500.`,
    nextPage: "Draws the next 500 tasks, after the ones shown now.",
    groupBy:
      "Stage puts every task in the column of the stage its work is at. Sprint puts each sprint of a milestone in a row of its own, with the same stage columns inside it, then Open work, then the tasks in no milestone.",
    groupByStage: "One column per stage of the work, every task in the column of the stage it is at.",
    groupBySprint:
      "One row per sprint: a small, finishable batch of a milestone's tasks, worked in order. The same stage columns run inside each row, then Open work, then the tasks in no milestone.",
    lane: (kind: "step" | "open_work" | "no_plan") =>
      kind === "no_plan"
        ? "Tasks that are in no milestone, or are in the Open work inbox and nobody has started: they have never been designed, claimed or moved. Most are older than the workflow."
        : kind === "open_work"
          ? "Tasks in this repository's Open work list that someone has started: designed, claimed or moved on at least once. They belong to no milestone yet."
          : "One sprint of a milestone: its tasks, in the stage columns. A sprint with no tasks left shows empty.",
    laneMore: (n: number) =>
      `${count(n, "more task", "more tasks")} in this row ${n === 1 ? "is" : "are"} not drawn yet: only 500 are drawn at a time. Show the next 500 draws more.`,
    refresh: "Reads the board again.",
  },

  // ---- Show finished: the one saved choice the Tasks tab and a session's Work sub-tab share ------------
  finished: {
    /**
     * The "Show finished" button's hover, for the view it sits in: how many finished tasks it holds
     * back (and, in Plans, the plans and steps; in Work, the branches), and what pressing it does.
     */
    button: (view: "queue" | "plans" | "board" | "list" | "work", shown: boolean, tasks: number, plans: number, steps: number, branches: number) => {
      const more =
        view === "plans" && plans + steps > 0
          ? `, and ${[plans > 0 ? count(plans, "milestone", "milestones") : "", steps > 0 ? count(steps, "sprint", "sprints") : ""].filter((w) => w !== "").join(" and ")} whose every task did`
          : view === "work" && branches > 0
            ? `, on ${count(branches, "branch", "branches")} whose work has all landed`
            : "";
      const where =
        view === "queue"
          ? shown
            ? " It is listed under each milestone's sprints when you open the milestone (▸)."
            : " With this on, it is listed under each milestone's sprints when you open the milestone (▸)."
          : view === "work"
            ? " Work landing on a branch is not the branch reaching main, which jkb does not record."
            : " At most the 50 most recently finished are listed.";
      const press = shown ? "Press again to hide it." : view === "queue" ? "Press to turn it on." : "Press to list it after the work still in play.";
      return `Finished work is ${shown ? "shown" : "hidden"}: ${count(tasks, "task", "tasks")} that landed on ${tasks === 1 ? "its" : "their"} branch or ${tasks === 1 ? "was" : "were"} cancelled${more}.${where} ${press} jkb decides what is finished; this app remembers your choice.`;
    },
    stepsHidden: (n: number) =>
      `${count(n, "sprint", "sprints")} of this milestone ${n === 1 ? "is" : "are"} finished: every task in ${n === 1 ? "it" : "them"} landed or was cancelled. ${n === 1 ? "It is" : "They are"} hidden, so the sprint numbers skip ${n === 1 ? "it" : "them"}. Show finished, at the top, lists ${n === 1 ? "it" : "them"}.`,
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

  // ---- Ask a session: who is asked ----------------------------------------------------------------
  ask: {
    running:
      "A Claude session this app is running in the Sessions tab, named as the Sessions tab names it. Your question is typed into its input, and you send it with Enter in its terminal.",
    /** Why a choice is suggested: it was started on this design, or it is this repository's most recent. */
    suggested: (why: "design" | "recent") =>
      why === "design"
        ? "Suggested because it was started on this design, so it already has the design at hand."
        : "Suggested because it is the session of this repository that worked most recently and is not waiting for you.",
    thisRepo: "Sessions working in the repository the selected text comes from.",
    otherRepos: "Sessions working in a different repository. Their checkout is another one, so they may not have this file or design at hand.",
    unknownRepo: "Sessions whose repository is not known: what the Sessions tab knows of them could not be read, so they are not said to be in this repository or another.",
    /** What a choice's state word means. */
    state: (state: "working" | "waiting" | "idle" | "unknown") =>
      state === "working"
        ? "Working: one of its agents is live, or it recorded a step in the last 5 minutes."
        : state === "waiting"
          ? "Waiting for you: it needs your input in its terminal, so it is not suggested. Your question, typed there, would be its answer."
          : state === "idle"
            ? "Idle: none of its agents is live and it recorded no step in the last 5 minutes."
            : "Unknown: what the Sessions tab knows of this session could not be read, so whether it is working is not known.",
  },

  // ---- Appearance: the app's own preferences (jkb ▸ Appearance…) ----------------------------------
  appearance: {
    scheme:
      "The colours every window of this app draws in. System follows your computer's light or dark setting; Light and Dark keep one whatever it is set to.",
    schemeChoice: (choice: "system" | "light" | "dark") =>
      choice === "system"
        ? "Follow your computer's light or dark setting, and change with it."
        : choice === "light"
          ? "Dark text on a paper-coloured ground, whatever your computer is set to."
          : "Light text on a near-black ground, whatever your computer is set to.",
    motion:
      "Whether things move when they change. When a link opens a place showing the same task, design or session, a box carrying its words flies there and flashes once. Nothing ever waits for it: a click or a key ends it at once.",
    motionChoice: (choice: "system" | "on" | "reduced" | "off", system: "on" | "reduced") =>
      choice === "system"
        ? `Follow your computer's reduce-motion setting: ${system === "reduced" ? "it asks for less motion, so this is Reduced now" : "it does not ask for less motion, so this is On now"}.`
        : choice === "on"
          ? "A link's box flies to where its words land, and flashes once there."
          : choice === "reduced"
            ? "Nothing moves: where a link lands flashes once in place, a change of colour only."
            : "Nothing moves and nothing flashes: a link jumps at once.",
    sound:
      "Quiet sounds made by the app itself: a short chirp when a link's box lands, two notes when a landing succeeds, a low buzz when a run you ran fails, and two pulses when something starts needing you. With the window in the background only the last two play.",
    volume: "How loud every sound is. It never plays on a keystroke, a hover or a scroll.",
    sample: "Plays the link sound, then the needs-you sound, at the volume set here.",
    stored: "Kept on this computer for this app only, and shared by all of its windows. They are not kept in jkb.",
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
      "Asks for the setup as a run request, which you run in Requests: it gives the repository its place in jkb, a read-only copy of its README and docs for search, and an inbox for unplanned work. Nothing in the repository is changed.",
    draft:
      "Starts a Claude session in this repository that proposes its designs, milestones and task placements with you. It may write this repository's designs and nothing else, and approves nothing: you approve each design.",
    draftWaits: "The drafting session starts once the setup has run, because it records itself under the repository's designs.",
    refresh: "Reads the checklist again, after a setup or a drafting session has changed it.",
  },

  // ---- Container ------------------------------------------------------------------------------------------
  container: {
    /** The needs-you mark on Setup's Container section. */
    sectionDot: (need: ContainerNeed) => (need === "building" ? `The container is being built: ${CONTAINER_NEED[need]}` : `The container needs you: ${CONTAINER_NEED[need]}`),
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
          ? `landing on ${n.onto}${n.pr === null ? "" : `, which reaches main through pull request #${n.pr}`}${n.plan === null ? "" : `, in the milestone ${n.plan.title}`}`
          : n.plan !== null
            ? `in the milestone ${n.plan.title}`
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
  if (b.kind === "dot" && tab === "settings") return "You have changed settings on this page that are not saved yet. Save… or Cancel.";
  if (b.kind === "dot") return "A run of this session failed and you have not opened its output. Its row in History, under Runs, has the same dot.";
  const n = b.n;
  switch (tab) {
    case "terminal":
      return `${n === 1 ? "1 thing waits" : `${n} things wait`} on you, listed in the rail beside the terminal: run requests to review, tasks whose next step only you can take, and failed runs you have not opened.`;
    case "work":
      return `${n === 1 ? "1 task waits" : `${n} tasks wait`} on a decision only you can make under its strategy: approving its design, or landing it.`;
    case "decisions":
      return `${n === 1 ? "1 design" : `${n} designs`} this session approved without you since you last looked, because its strategy lets it. Nothing waited on you.`;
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
