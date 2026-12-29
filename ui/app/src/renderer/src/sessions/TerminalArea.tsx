import { useEffect, useState } from "react";

import { isSessionUuid, type DesignPromptRecord, type ExecView, type SessionCard, type SessionRow } from "@jkb/core";

import { titled } from "../design/launch";
import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { commandLine } from "../executions/command";
import { useTerminals } from "../terminal/TerminalProvider";
import { HOST_SESSION_NOTE, owningTerminals, sessionAction } from "./resume";
import { OpenAndFinished } from "./TaskRows";
import { endedSummary, sessionWork, type SessionWork } from "./work";
import { areaOf, directoryGone, paneToShow, shortSpan, type Area } from "./workspace";

/** Whether the session's directory is gone, read from git's files by main (`window.jkb.sessions.place`). */
function useDirectoryGone(cwd: string, ask: boolean): boolean | undefined {
  const [gone, setGone] = useState<boolean | undefined>(undefined);
  useEffect(() => {
    setGone(undefined);
    if (!ask || cwd === "") return;
    let live = true;
    void window.jkb.sessions.place(cwd).then((p) => {
      if (live) setGone(!p.ok && directoryGone(cwd, p.error));
    });
    return () => {
      live = false;
    };
  }, [cwd, ask]);
  return gone;
}

/**
 * The terminal area, in one of three states (the Sessions tab design):
 * - **Here**: the app runs the session's terminal. The Sessions pane (`TerminalPane`, mounted
 *   underneath for as long as the tab is) shows it, and this draws nothing over it -- only once the
 *   pane's selected terminal is that one (`paneToShow`); until then it covers the pane, and the
 *   Sessions tab brings that terminal forward (`paneStep`).
 *
 * The other two states are drawn as a cover over the pane, never in its place: the pane is never
 * unmounted, so its size, and every session it holds, is never touched by what is shown here.
 * - **Live elsewhere**: the registry holds it live and the app has no terminal for it. Its tasks (open
 *   rows, then the finished ones folded: `OpenAndFinished`), requests and agents' last recorded steps;
 *   Resume is not offered while it has been seen in the last 30 minutes, and after that *Resume here
 *   anyway* sits behind a confirm naming its directory. *Check again* runs the container's session
 *   sweep and re-reads: a session it proves ended becomes Ended.
 * - **Ended**: one line of *Resume here*, through `sessionResumeSpec` (`sessionAction`), and beside it
 *   the summary: when it ended, what landed on which branch with its PR, what was cancelled, what is
 *   open. Then the open tasks a resume picks up, then the finished ones folded — the same
 *   `OpenAndFinished` as Live elsewhere. A session whose directory is gone is greyed, its gone note in
 *   Resume's place: `claude --resume` finds a session by its directory.
 */
export function TerminalArea({
  row,
  card,
  prompt,
  requests,
  shown,
  name,
  onTask,
  onDesign,
  onCheckAgain,
}: {
  readonly row: SessionRow;
  readonly card: SessionCard | undefined;
  readonly prompt: DesignPromptRecord | null;
  readonly requests: readonly ExecView[];
  /** Whether the pane is on screen: the terminal is attached only while it is. */
  readonly shown: boolean;
  readonly name: string;
  readonly onTask: (uid: string) => void;
  /** Open a design waiting on you in its own tab: an open-work row's title does, as the rail's does. */
  readonly onDesign: (uid: string, title: string) => void;
  /**
   * *Check again*: the container's sweep, then a re-read of the registry (`checkAgain`). Answers what
   * to say when the session is still live; a session it proved ended comes back Ended.
   */
  readonly onCheckAgain: () => Promise<string | undefined>;
}): React.JSX.Element {
  const terminals = useTerminals();
  // The rule re-attach records by: only a terminal starting or running the session owns it.
  const owner = owningTerminals(terminals.state.entries).get(row.session);
  const [now, setNow] = useState(() => Date.now());
  // The quiet clock moves while the area is shown, so *Resume here anyway* appears when it is due.
  useEffect(() => {
    if (!shown) return;
    setNow(Date.now());
    const t = setInterval(() => setNow(Date.now()), 60_000);
    return () => clearInterval(t);
  }, [shown, row.session]);
  const area: Area = areaOf(row, owner, now);
  // Here shows the session's own terminal, never another: while the pane shows another (a re-attach
  // relaunched this one with `focus: false`), the area covers it. This only draws: the Sessions tab
  // brings the owner forward (`paneStep`), in the one place that also follows the pane.
  const misplaced = paneToShow(area, terminals.state.pane);
  // Drawn only once the card is read: no zero counts before then.
  const work = card === undefined ? undefined : sessionWork(card);
  const gone = useDirectoryGone(row.cwd, area.kind === "ended");
  const [notice, setNotice] = useState<string | undefined>(undefined);
  const [checking, setChecking] = useState(false);
  useEffect(() => setNotice(undefined), [row.session]);
  const check = (): void => {
    setChecking(true);
    setNotice(undefined);
    void onCheckAgain()
      .then((note) => setNotice(note))
      .finally(() => setChecking(false));
  };

  const resume = (anyway: boolean): void => {
    const roots = terminals.roots;
    if (roots === undefined) {
      setNotice("The terminal is not ready yet.");
      return;
    }
    const action = sessionAction(row, prompt, terminals.state.entries, roots, titled("Resume", name));
    if (action.kind === "refused") {
      setNotice(`Cannot resume: ${action.why}`);
      return;
    }
    if (action.kind === "host") {
      // Said, and nothing more: the app runs no program on the host, and offers none to run (D53.9).
      setNotice(HOST_SESSION_NOTE);
      return;
    }
    if (action.kind === "show") return;
    if (
      anyway &&
      !window.confirm(
        `This session was last seen ${shortSpan(now - (row.seenAt ?? now))} ago and the registry still holds it live in ${row.cwd || "an unknown directory"}. Resume it here anyway? If it is still running, two processes would write one transcript.`,
      )
    ) {
      return;
    }
    setNotice(undefined);
    // An ended terminal of this session is started again in place by `open` (`planOpen`).
    terminals.open(action.spec, "pane");
  };

  return (
    <div
      className="terminal-area"
      data-area={area.kind}
      data-misplaced={misplaced !== undefined || undefined}
      hidden={area.kind === "here" && misplaced === undefined && notice === undefined}
    >
      {notice !== undefined && (
        <p className="design-notice" role="status">
          {notice}
        </p>
      )}
      {misplaced !== undefined && <p className="muted plan-hint">Bringing this session's terminal forward…</p>}
      {area.kind === "elsewhere" && (
        <div className="area-elsewhere">
          <p>
            <strong>
              <Explained text={EXPLAIN.sessions.elsewhere}>Live elsewhere.</Explained>
            </strong>{" "}
            This app has no terminal for this session: it runs in a previous run of the app, or another editor.
          </p>
          {/* The actions come before the session's lists: a coordinator holds dozens of tasks, and
              listed first they pushed these out of sight. */}
          <button
            type="button"
            className="bar-button"
            disabled={checking}
            onClick={check}
            aria-description={EXPLAIN.sessions.checkAgain}
          >
            {checking ? "Checking…" : "Check again"}
          </button>
          {area.resumable ? (
            <button type="button" className="bar-button" disabled={!isSessionUuid(row.session)} onClick={() => resume(true)}>
              Resume here anyway…
            </button>
          ) : (
            <p className="muted">
              <Explained text={EXPLAIN.sessions.seen}>Seen {area.quietMs === null ? "at an unknown time" : `${shortSpan(area.quietMs)} ago`}</Explained>
              : it may still be running, so Resume is not offered until it has been silent for 30 minutes.
            </p>
          )}
          {work !== undefined && <OpenAndFinished work={work} onTask={onTask} onDesign={onDesign} />}
          <Waiting requests={requests} />
          <LastSteps card={card} />
        </div>
      )}
      {area.kind === "ended" && (
        <div className="area-ended" data-gone={gone === true || undefined}>
          <div className="area-summary">
            {gone === true ? (
              <p className="muted area-gone">
                Its directory <code>{row.cwd}</code> is gone, and <code>claude --resume</code> finds a session by its directory: it cannot be
                resumed. Start a fresh session for anything new.
              </p>
            ) : (
              <button
                type="button"
                className="bar-button primary"
                disabled={!isSessionUuid(row.session)}
                onClick={() => resume(false)}
                aria-description={isSessionUuid(row.session) ? EXPLAIN.sessions.resume : EXPLAIN.sessions.resumeNotUuid}
              >
                Resume here
              </button>
            )}
            <EndedLine endedAt={row.endedAt} work={work} now={now} />
          </div>
          {work !== undefined && <OpenAndFinished work={work} onTask={onTask} onDesign={onDesign} />}
        </div>
      )}
    </div>
  );
}

/**
 * The Ended summary, beside *Resume here*: when it ended, how many tasks landed on each landing branch
 * with that branch's pull request (more than two branches: their number, each in the explanation),
 * how many were cancelled when any were, and how many are open. Before the session's card is read,
 * only when it ended: no count is drawn that is not known.
 */
function EndedLine({ endedAt, work, now }: { readonly endedAt: number | null; readonly work: SessionWork | undefined; readonly now: number }): React.JSX.Element {
  const s = work === undefined ? undefined : endedSummary(endedAt, work);
  return (
    <p className="area-summary-text">
      <strong>Ended</strong>
      {endedAt !== null && (
        <>
          {" "}
          <Explained text={EXPLAIN.sessions.endedAt(shortSpan(Math.max(0, now - endedAt)))}>{new Date(endedAt).toLocaleString()}</Explained>
        </>
      )}
      {s !== undefined && s.landings.length > 2 && (
        <>
          {" · "}
          <Explained text={EXPLAIN.sessions.landedBranches(s.landings)}>
            {s.landed} landed on {s.landings.length} branches
          </Explained>
        </>
      )}
      {s !== undefined &&
        s.landings.length <= 2 &&
        s.landings.map((l) => (
          <span key={l.onto ?? ""}>
            {" · "}
            <Explained text={EXPLAIN.sessions.landedOn(l.landed, l.onto)}>
              {l.landed} landed{l.onto !== null && <> on {l.onto}</>}
            </Explained>
            {l.pr !== null && (
              <>
                {" ("}
                <Explained text={EXPLAIN.sessions.landedPr(l.pr)}>PR #{l.pr}</Explained>
                {")"}
              </>
            )}
          </span>
        ))}
      {s !== undefined && s.cancelled > 0 && (
        <>
          {" · "}
          <Explained text={EXPLAIN.sessions.cancelledCount}>{s.cancelled} cancelled</Explained>
        </>
      )}
      {s !== undefined && (
        <>
          {" · "}
          <Explained text={EXPLAIN.sessions.openCount}>{s.open} open</Explained>
        </>
      )}
    </p>
  );
}

function Waiting({ requests }: { readonly requests: readonly ExecView[] }): React.JSX.Element | null {
  if (requests.length === 0) return null;
  return (
    <ul className="area-requests" aria-label="Its run requests">
      {requests.map((v) => (
        <li key={v.id}>
          <code>{commandLine(v.argv, undefined, 80)}</code>{" "}
          <span className="muted">
            <Explained text={EXPLAIN.requests.state}>{v.state}</Explained>
          </span>
        </li>
      ))}
    </ul>
  );
}

function LastSteps({ card }: { readonly card: SessionCard | undefined }): React.JSX.Element | null {
  if (card === undefined) return null;
  const now = Date.now();
  const seen = card.agents.filter((a) => a.last_event_ms !== null);
  return (
    <ul className="area-events" aria-label="Last recorded steps">
      {card.summary.last_event_ms !== null && (
        <li>
          <Explained text={EXPLAIN.sessions.lastStep}>last recorded step</Explained> {shortSpan(now - card.summary.last_event_ms)} ago
        </li>
      )}
      {seen.map((a) => (
        <li key={a.agent_id ?? "main"}>
          {a.agent_id === null ? "main agent" : (a.agent_type ?? "subagent")}: {shortSpan(now - (a.last_event_ms as number))} ago
          {a.task_title !== null && <span className="muted"> on {a.task_title}</span>}
        </li>
      ))}
    </ul>
  );
}
