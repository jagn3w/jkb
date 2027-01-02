import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import {
  NOT_IN_A_REPOSITORY,
  OutputFollow,
  chainStopText,
  decodeExecChain,
  decodeExecDescription,
  decodeExecRequest,
  decodeFollowed,
  decodeWorkflowGraph,
  durationText,
  escapeArg,
  escapeSegments,
  execOps,
  graphsNeeded,
  parseArgv,
  requestView,
  summarize,
  tailText,
  waitsOnOperator,
  type ApprovalPeek,
  type ArgvFacts,
  type ArgvSummary,
  type ExecChainView,
  type ExecView,
  type WorkflowGraph,
} from "@jkb/core";

import type { ExecChainPreview, ExecLog, ExecPreview, ExecStarted, ExecStepPreview } from "../../../shared/bridge";
import { useNavigation } from "../navigation";
import { jumpMorph, useJump } from "../sessions/jump";
import { decideRows, openRow, railSwitch, type DecideRow, type Rail, type RailPosition, type RowOpeners } from "../sessions/work";
import type { WaitingRead } from "../sessions/waiting";
import { WaitingRow } from "../sessions/WaitingForYou";
import { WaitingOnYou } from "../sessions/WaitingOnYou";
import { commandLine, dirTailShown, historyStatus, runDuration } from "./command";
import { DiffPre, EscapedPre, Segments } from "./Escaped";
import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { CHAIN_BASE_CHECKING, ClickGate, chainRunBlocked, chainShown, declineOp, historyEntries } from "./queue";
import { useRequests } from "./RequestsProvider";
import { argvFreshness, baseLine, checkedNote, checkingBase, confirmedAcrossShow, reviewBlocked } from "./review";
import { chainOf } from "./shown";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

/** One gate for the window: a request is run or declined once, whichever view the click came from. */
const GATE = new ClickGate();

// ---- the summary -----------------------------------------------------------------------------

/**
 * A request's command in the operator's words (`describeArgv`): the grammar is applied at once, and
 * the names it needs — `exec.describe`'s lookups, a fired task's graph — are read for it. Until they
 * arrive, or when the grammar does not know the argv, the summary is the uid's or nothing.
 */
export function useArgvSummary(request: ExecView): ArgvSummary | undefined {
  // The argv's text, not its array: every re-read of the lists makes a new array of the same words.
  const words = request.argv.join("\0");
  const parsed = useMemo(() => parseArgv(words.split("\0")), [words]);
  const key = `${request.id}:${request.state}`;
  // A request still open is read again on every change the feed announces, so a card's Peek says
  // "already approved" or "changed since" as soon as the review overlay would.
  const { version } = useRequests();
  const fresh = argvFreshness(request.state, version);
  const [facts, setFacts] = useState<ArgvFacts>(() => FACTS.get(key) ?? {});
  useEffect(() => {
    if (parsed === undefined) return;
    const known = FACTS.get(key);
    if (known !== undefined) {
      setFacts(known);
      return;
    }
    let live = true;
    void (async () => {
      const described = await op(execOps.describe(request.id));
      const description = described.ok ? decodeExecDescription(described.value) : described;
      const graphs = new Map<string, WorkflowGraph>();
      for (const uid of graphsNeeded(parsed)) {
        const g = decodeWorkflowGraph(await op({ op: "workflow.graph", uid }));
        if (g.ok) graphs.set(uid, g.value);
      }
      const read: ArgvFacts = { ...(description.ok ? { description: description.value } : {}), graphs };
      // Only a full answer about a request that ended is kept: a waiting one is read fresh each
      // time, so its peek says whether its passage changed or was approved since; a failed lookup
      // is asked again.
      if (description.ok && request.state !== "pending" && request.state !== "running") remember(key, read);
      if (live) setFacts(read);
    })();
    return () => {
      live = false;
    };
  }, [parsed, key, request.id, request.state, fresh]);
  return parsed === undefined ? undefined : summarize(parsed, facts);
}

/**
 * What each request's argv named, by request and state, so the history's rows are not looked up
 * again on every change the feed announces. A request's state is in the key: once it moves (run,
 * declined), its passage's approval may have too, and it is asked again.
 */
const FACTS = new Map<string, ArgvFacts>();
const FACTS_KEPT = 500;
function remember(key: string, facts: ArgvFacts): void {
  FACTS.set(key, facts);
  if (FACTS.size > FACTS_KEPT) FACTS.delete(FACTS.keys().next().value as string);
}

function Target({ target }: { readonly target: string }): React.JSX.Element {
  return (
    <Explained text={EXPLAIN.requests.target(target)}>
      <span className="target-badge" data-target={target === "host" ? "host" : "container"}>
        {target === "host" ? "HOST" : "container"}
      </span>
    </Explained>
  );
}

/** An approval's peek: the passage as the request read it, flagged when it changed or is already approved. */
export function Peek({ peek }: { readonly peek: ApprovalPeek }): React.JSX.Element {
  return (
    <div className="request-peek" aria-label="The passage at the request's version">
      <p className="request-peek-flags">
        <span className="span-state" data-state={peek.state}>
          {peek.state.toLowerCase()}
        </span>{" "}
        in {escapeArg(peek.designTitle)}
        {peek.changedSince && <strong className="request-unverified"> changed since the request</strong>}
        {peek.alreadyApproved && <strong> already approved</strong>}
      </p>
      {peek.text === null ? (
        <p className="muted">The passage was not anchored at the request's version.</p>
      ) : (
        <EscapedPre text={peek.text} className="request-peek-text" />
      )}
    </div>
  );
}

// ---- the needs-you rail ------------------------------------------------------------------------

/**
 * The needs-you rail beside a session's terminal (the Sessions tab design, "A session is a page of
 * sub-tabs, and a rail keeps what needs you beside the terminal"): only what needs the operator now.
 * A switch at its top moves between two positions, each with its count (`railSwitch`):
 * - **Run requests**, in `railOf`'s order: each pending run request as two lines (its command, and
 *   where it runs) with *Review & run* opening the full review over the terminal; each other task
 *   waiting on the operator (a landing), opening the task in the Work sub-tab; each failed run not yet
 *   opened, with its dot; then, folded, the requests waiting in other sessions, each naming its
 *   session, whose *Review & run* picks that session and opens its review there; then, below a quiet
 *   divider, the running and recent runs.
 * - **Read & decide**: every design waiting on you, in any session or none (`decideRows`), this
 *   session's first, each drawn as the Decisions page draws it (`WaitingRow`), *Read & decide* opening
 *   it in its own tab of the session shown.
 * Which position shows is the host's (`railPicked`): the one picked, else where something waits;
 * once shown it is reported (`onOpened`), so it never flips by itself. With nothing, Run requests
 * says "No pending requests" and the rail keeps its width.
 */
export function NeedsRail({
  session,
  rail,
  onReview,
  onOutput,
  onTask,
  onDesign,
  onSession,
  onMore,
  waiting = NO_WAITING,
  kinds,
  picked,
  onPick,
  onOpened,
  ready = true,
  sessionName = shortSession,
  onReviewIn,
}: {
  readonly session: string;
  readonly rail: Rail;
  readonly onReview: (id: string) => void;
  readonly onOutput: (id: string) => void;
  readonly onTask: (uid: string) => void;
  /** A task's design waiting on the operator: opened in its own tab to read and decide on. */
  readonly onDesign: (uid: string, title: string) => void;
  readonly onSession: (session: string) => void;
  /** *Show N more*: twenty more of the session's finished requests. */
  readonly onMore?: () => void;
  /** Every design waiting on you (`workflow.waiting`), as the host read it. */
  readonly waiting?: WaitingRead;
  /** The strategies listing's operator decision kinds, in words, for a row's hover. */
  readonly kinds?: readonly { readonly kind: string; readonly describe: string }[] | undefined;
  /** The position to show (`railPicked`); `undefined` on a session not yet visited in this window. */
  readonly picked?: RailPosition | undefined;
  /** The operator picked a position. */
  readonly onPick?: (p: RailPosition) => void;
  /** The position shown once what decides it has been read, so the host keeps it. */
  readonly onOpened?: (p: RailPosition) => void;
  /** The session's card has been read: until then its tasks are not known. */
  readonly ready?: boolean;
  /** A session's name, for the requests waiting in other sessions. */
  readonly sessionName?: (session: string) => string;
  /** *Review & run* on another session's request: that session picked, its review opened there. */
  readonly onReviewIn?: (session: string, id: string) => void;
}): React.JSX.Element {
  const requests = useRequests();
  const elsewhere = (requests.open ?? []).filter((v) => waitsOnOperator(v) && v.session !== session);
  const designs = waiting.designs ?? [];
  const sw = railSwitch({ rail, waiting: designs, elsewhere, picked });
  // Read enough to say where something waits: the position is then kept, and never flips by itself.
  const settled = ready && requests.open !== undefined && (waiting.designs !== undefined || waiting.error !== undefined);
  useEffect(() => {
    if (picked === undefined && settled) onOpened?.(sw.shown);
  }, [picked, settled, sw.shown, session, onOpened]);
  const own = rail.requests.length + rail.tasks.length + rail.failures.length;
  const reviewIn = (s: string, id: string): void => {
    if (onReviewIn !== undefined) onReviewIn(s, id);
    else onSession(s);
  };
  const positions: readonly { readonly p: RailPosition; readonly label: string; readonly n: number }[] = [
    { p: "requests", label: "Run requests", n: sw.requestsCount },
    { p: "decide", label: "Read & decide", n: sw.decideCount },
  ];
  return (
    <div className="needs-rail-body">
      <div className="segmented rail-switch" role="radiogroup" aria-label="What the rail shows">
        {positions.map(({ p, label, n }) => (
          <button
            key={p}
            type="button"
            role="radio"
            aria-checked={sw.shown === p}
            className="bar-button"
            data-active={sw.shown === p ? "true" : undefined}
            data-position={p}
            aria-description={EXPLAIN.requests.switchPosition(p)}
            onClick={() => onPick?.(p)}
          >
            {label}{" "}
            <Explained text={EXPLAIN.requests.switchCount(p, n)} focusable={false}>
              <span className="rail-switch-count" data-alert={n > 0 ? "true" : undefined}>
                {n}
              </span>
            </Explained>
          </button>
        ))}
      </div>
      {sw.shown === "decide" ? (
        <DecideBody rows={decideRows(rail.designs, designs, session)} waiting={waiting} session={session} kinds={kinds} onDesign={onDesign} onTask={onTask} />
      ) : (
        <>
          {requests.feed !== undefined && <p className="muted plan-hint">{escapeArg(requests.feed)}</p>}
          {requests.failed !== undefined && (
            <p className="requests-failed plan-hint">Cannot read run requests: {escapeArg(requests.failed)}. Whether jkb serve answers is shown in the top bar.</p>
          )}
          {requests.openCut && (
            <p className="request-banner" role="status">
              More requests are waiting than one read takes; the oldest are shown.
            </p>
          )}
          {requests.open === undefined && requests.failed === undefined && <p className="muted plan-hint">Reading run requests…</p>}
          {requests.open !== undefined && own === 0 && <p className="muted rail-empty">No pending requests</p>}
          {rail.requests.map((v) => {
            const chain = chainOf(v);
            return chain === undefined ? (
              <RequestCard key={v.id} request={v} session={session} onReview={() => onReview(v.id)} />
            ) : (
              <ChainCard key={chain} chain={chain} first={v} onReview={() => onReview(chain)} />
            );
          })}
          {rail.tasks.length > 0 && (
            <ul className="rail-tasks" aria-label="Tasks waiting on you">
              {rail.tasks.map((t) => {
                const open = (): void => openRow(t, { onDesign, onTask });
                return (
                  <li key={t.uid}>
                    <button type="button" className="link" onClick={open} data-morph={t.uid}>
                      {t.title}
                    </button>
                    {t.right.kind === "you" && (
                      <span className="needs-text">
                        <WaitingOnYou hold={t.hold} />: {t.right.what}
                      </span>
                    )}
                  </li>
                );
              })}
            </ul>
          )}
          {rail.failures.length > 0 && (
            <ul className="history-rows" aria-label="Failed runs you have not opened">
              {rail.failures.map((v) => (
                <RunRow key={v.id} request={v} onOpen={() => onOutput(v.id)} unseen />
              ))}
            </ul>
          )}
          {elsewhere.length > 0 && (
            <details className="rail-elsewhere">
              <summary>
                <Explained text={EXPLAIN.requests.elsewhere} focusable={false}>
                  {elsewhere.length === 1 ? "1 request waiting in another session" : `${elsewhere.length} requests waiting in other sessions`}
                </Explained>
              </summary>
              <ul className="rail-elsewhere-list" aria-label="Requests waiting in other sessions">
                {elsewhere.map((v) => {
                  const chain = chainOf(v);
                  return (
                    <li key={chain ?? v.id} data-session={v.session}>
                      <p className="rail-elsewhere-session">
                        <Explained text={EXPLAIN.requests.elsewhereSession}>In session</Explained>{" "}
                        <button type="button" className="link" onClick={() => onSession(v.session)}>
                          {sessionName(v.session)}
                        </button>
                      </p>
                      {chain === undefined ? (
                        <RequestCard request={v} session={v.session} onReview={() => reviewIn(v.session, v.id)} />
                      ) : (
                        <ChainCard chain={chain} first={v} onReview={() => reviewIn(v.session, chain)} />
                      )}
                    </li>
                  );
                })}
              </ul>
            </details>
          )}
          {(rail.landings.length > 0 || rail.running.length > 0 || rail.recent.length > 0) && (
            <div className="rail-runs">
              <p className="muted rail-divider">
                <Explained text={EXPLAIN.requests.railRuns}>Running and recent</Explained>
              </p>
              <ul className="history-rows" aria-label="Running and recent runs">
                {rail.landings.map((v) => (
                  <LandingRow key={v.id} request={v} onOpen={() => onOutput(v.id)} />
                ))}
                {rail.running.map((v) => (
                  <RunRow key={v.id} request={v} onOpen={() => onOutput(v.id)} />
                ))}
                {historyEntries(rail.recent).map((e) =>
                  e.kind === "run" ? (
                    <RunRow key={e.request.id} request={e.request} onOpen={() => onOutput(e.request.id)} />
                  ) : (
                    <ChainRunRow key={e.chain} chain={e.chain} steps={e.steps} onOutput={onOutput} />
                  ),
                )}
              </ul>
              {rail.more > 0 && onMore !== undefined && (
                <button type="button" className="bar-button" aria-description={EXPLAIN.requests.showMore} onClick={onMore}>
                  Show {rail.more} more
                </button>
              )}
            </div>
          )}
        </>
      )}
    </div>
  );
}

const NO_WAITING: WaitingRead = { designs: undefined, error: undefined };

/** A session's short name when the host names none: the first eight characters of its id. */
function shortSession(s: string): string {
  return s.slice(0, 8);
}

/** Read & decide: every design waiting on you, as the Decisions page draws each. */
function DecideBody({
  rows,
  waiting,
  session,
  kinds,
  onDesign,
  onTask,
}: {
  readonly rows: readonly DecideRow[];
  readonly waiting: WaitingRead;
  readonly session: string;
  readonly kinds: readonly { readonly kind: string; readonly describe: string }[] | undefined;
} & RowOpeners): React.JSX.Element {
  const now = Date.now();
  return (
    <div className="rail-decide" aria-label="Designs waiting for you">
      {waiting.error !== undefined && <p className="requests-failed plan-hint">Cannot read the designs waiting for you: {escapeArg(waiting.error)}</p>}
      {rows.length === 0 && waiting.designs === undefined && waiting.error === undefined && <p className="muted plan-hint">Reading the designs waiting for you…</p>}
      {rows.length === 0 && (waiting.designs !== undefined || waiting.error !== undefined) && <p className="muted rail-empty">No designs are waiting for you</p>}
      {rows.length > 0 && (
        <ul className="approved-list rail-decide-list">
          {rows.map((d) => (
            <WaitingRow key={d.task.uid} design={d} session={session} now={now} kinds={kinds} onDesign={onDesign} onTask={onTask} />
          ))}
        </ul>
      )}
    </div>
  );
}

/** A waiting request: its command, and where it runs. Run is never here: only in the review. */
function RequestCard({ request, session, onReview }: { readonly request: ExecView; readonly session: string; readonly onReview: () => void }): React.JSX.Element {
  const summary = useArgvSummary(request);
  const { jump } = useJump(session);
  const [peeking, setPeeking] = useState(false);
  const view = requestView(request, Date.now());
  return (
    <article className="request-card" aria-label={`Run request ${request.id}`} data-state={request.state} data-morph={jumpMorph(summary?.jump)}>
      <p className="request-command">
        <Explained as="code" text={EXPLAIN.full.command(view.argv.map((a) => a.text).join(" "))} data={{ "data-morph-box": "" }}>
          {commandLine(request.argv, summary)}
        </Explained>
      </p>
      <p className="request-where">
        <Explained as="code" className="request-id" text={EXPLAIN.requests.id}>
          {request.id}
        </Explained>{" "}
        <Target target={request.target} />{" "}
        <Explained text={EXPLAIN.full.dir(escapeArg(request.dir))}>{dirTailShown(request.dir)}</Explained>
        {view.expiresIn !== undefined && (
          <span className="muted">
            {" · "}
            <Explained text={EXPLAIN.requests.expires}>{view.expiresIn}</Explained>
          </span>
        )}
        {/* The actions are one group pushed to the right, and the line wraps: in the narrow rail they
            drop below the facts rather than squeezing them into run-together ellipses. */}
        <span className="request-actions">
          {summary?.peek !== undefined && (
            <button type="button" className="bar-button" aria-expanded={peeking} onClick={() => setPeeking(!peeking)} data-morph="">
              Peek
            </button>
          )}
          {summary?.jump !== undefined && (
            <button type="button" className="link" data-leaves onClick={() => void jump(summary.jump as NonNullable<ArgvSummary["jump"]>)}>
              Jump
            </button>
          )}
          {/* Acts here, and goes nowhere: no morph from the card around it. */}
          <button type="button" className="bar-button primary" onClick={onReview} data-morph="">
            Review &amp; run
          </button>
        </span>
      </p>
      {peeking && summary?.peek !== undefined && <Peek peek={summary.peek} />}
    </article>
  );
}

/** A run going or ended: its command, exit code and duration; opening it shows its output. */
function RunRow({ request, onOpen, unseen = false }: { readonly request: ExecView; readonly onOpen: () => void; readonly unseen?: boolean }): React.JSX.Element {
  const summary = useArgvSummary(request);
  const status = request.state === "running" ? { text: "running", alert: false } : historyStatus(request);
  const took = runDuration(request, Date.now());
  return (
    <li className="history-row" data-state={request.state}>
      <button type="button" className="history-open" onClick={onOpen} aria-label={`Output of ${request.id}`}>
        <span className="history-mark" aria-hidden="true">
          {unseen && (
            <Explained text={EXPLAIN.requests.unseen} focusable={false} mark>
              <span className="needs-dot" data-tone="failed" />
            </Explained>
          )}
        </span>
        <code className="history-id">
          <Explained text={EXPLAIN.requests.id} focusable={false}>
            {request.id}
          </Explained>
        </code>
        <code className="history-command">{commandLine(request.argv, summary)}</code>
        <Explained text={EXPLAIN.requests.target(request.target)} focusable={false}>
          <span className="target-badge" data-target={request.target === "host" ? "host" : "container"}>
            {request.target === "host" ? "HOST" : "container"}
          </span>
        </Explained>
        <span className="history-status" data-alert={status.alert || undefined}>
          <Explained text={EXPLAIN.requests.status(request)} focusable={false}>
            {status.text}
          </Explained>
          {request.repin_base !== undefined && (
            <>
              {" · "}
              <Explained text={EXPLAIN.requests.repinned} focusable={false}>
                re-pinned
              </Explained>
            </>
          )}
        </span>
        {took !== undefined && (
          <span className="muted history-took">
            <Explained text={EXPLAIN.requests.took} focusable={false}>
              {took}
            </Explained>
          </span>
        )}
      </button>
    </li>
  );
}

/**
 * A pending landing: what it lands where, its number, that it waits for the land runner, and its age.
 * The dev container's land runner claims it, so nothing here asks the operator to decide: there is no
 * Run and no review, and it is not counted. Its one action is Stop, the operator's kill switch (a
 * decline, with a note for the session), through the window's one click gate. Opening it shows its
 * output pane, as a running landing's row does.
 */
function LandingRow({ request, onOpen }: { readonly request: ExecView; readonly onOpen: () => void }): React.JSX.Element {
  const requests = useRequests();
  const [stopping, setStopping] = useState(false);
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(false);
  const [said, setSaid] = useState<string | undefined>(undefined);
  const branch = request.land?.branch ?? "";
  const onto = request.land?.onto ?? "";
  const age = durationText(Math.max(0, Date.now() - request.created_at));
  const stop = (): void => {
    const d = declineOp(request.id, note);
    if (!d.ok) {
      setSaid(d.error);
      return;
    }
    if (!GATE.take(request.id)) return;
    setBusy(true);
    void (async () => {
      const r = await op(d.request);
      const answered = r.ok ? decodeExecRequest(r.value) : r;
      if (!answered.ok) {
        GATE.release(request.id);
        setBusy(false);
        setSaid(`Stop failed: ${answered.error.message}`);
      }
      requests.reload();
    })();
  };
  return (
    <li className="history-row landing-row" data-state={request.state} data-kind="land">
      <button type="button" className="history-open" onClick={onOpen} aria-label={`Output of ${request.id}`}>
        <span className="history-mark" aria-hidden="true" />
        <code className="history-id">
          <Explained text={EXPLAIN.requests.id} focusable={false}>
            {request.id}
          </Explained>
        </code>
        <span className="history-command">
          Land <code>{escapeArg(branch)}</code> on <code>{escapeArg(onto)}</code>
        </span>
        <span className="history-status">
          <Explained text={EXPLAIN.requests.landingWaits} focusable={false}>
            waiting for the land runner
          </Explained>
        </span>
        <span className="muted history-took">
          <Explained text={EXPLAIN.requests.landingAge} focusable={false}>
            {age}
          </Explained>
        </span>
      </button>
      <span className="request-actions">
        <button type="button" className="bar-button" disabled={busy} aria-expanded={stopping} aria-description={EXPLAIN.requests.landingStop} onClick={() => setStopping(!stopping)}>
          Stop…
        </button>
      </span>
      {stopping && (
        <form
          className="request-decline"
          onSubmit={(e) => {
            e.preventDefault();
            stop();
          }}
        >
          <label>
            Note for the session (required): why this landing stops
            <textarea value={note} required onChange={(e) => setNote(e.target.value)} rows={3} />
          </label>
          <button type="submit" disabled={busy || note.trim() === ""}>
            Stop
          </button>
        </form>
      )}
      {said !== undefined && <p className="request-said">{escapeArg(said)}</p>}
    </li>
  );
}

// ---- chains --------------------------------------------------------------------------------------

/** The chains read, by id: only one that ended is kept, as for `FACTS`; a live one is read again. */
const CHAINS = new Map<string, ExecChainView>();
const CHAINS_KEPT = 200;
const CHAIN_ENDED = ["finished", "stopped", "declined", "expired"];

/**
 * Chain `id`, read with `exec.chain.status` — again each time `fresh` changes while it is live; a
 * chain that ended is read once and kept.
 */
function useChain(id: string, fresh: number): { readonly chain: ExecChainView | undefined; readonly error: string | undefined } {
  const [chain, setChain] = useState<ExecChainView | undefined>(() => CHAINS.get(id));
  const [error, setError] = useState<string | undefined>(undefined);
  useEffect(() => {
    const known = CHAINS.get(id);
    if (known !== undefined) {
      setChain(known);
      return;
    }
    let live = true;
    void (async () => {
      const r = await op(execOps.chainStatus(id));
      const d = r.ok ? decodeExecChain(r.value) : r;
      if (!live) return;
      if (!d.ok) {
        setError(d.error.message);
        return;
      }
      setError(undefined);
      setChain(d.value);
      if (CHAIN_ENDED.includes(d.value.state)) {
        CHAINS.set(id, d.value);
        if (CHAINS.size > CHAINS_KEPT) CHAINS.delete(CHAINS.keys().next().value as string);
      }
    })();
    return () => {
      live = false;
    };
  }, [id, fresh]);
  return { chain, error };
}

/** One step of a chain as its card lists it: its position, where it runs, and its command. */
function ChainStepLine({ step }: { readonly step: ExecView }): React.JSX.Element {
  const summary = useArgvSummary(step);
  const view = requestView(step, Date.now());
  return (
    <li className="chain-step" data-state={step.state}>
      <span className="chain-pos">{step.chain_pos}</span> <Target target={step.target} />{" "}
      <Explained as="code" text={EXPLAIN.full.command(view.argv.map((a) => a.text).join(" "))}>
        {commandLine(step.argv, summary)}
      </Explained>
      {step.pin_mode === "base" && (
        <span className="muted">
          {" "}
          <Explained text={EXPLAIN.requests.pinBase}>on the verified base</Explained>
        </span>
      )}
    </li>
  );
}

/**
 * A waiting chain: one card for all its steps — "chain of n", the reason, and a line per step (its
 * position, target and command). Its one action is *Review & run*, which reviews every step at once.
 */
function ChainCard({ chain, first, onReview }: { readonly chain: string; readonly first: ExecView; readonly onReview: () => void }): React.JSX.Element {
  const { version } = useRequests();
  const { chain: view, error } = useChain(chain, version);
  const steps = view?.steps ?? [first];
  const expiresIn = durationText(Math.max(0, (view?.expires_at ?? first.expires_at) - Date.now()));
  return (
    <article className="request-card chain-card" aria-label={`Run chain ${chain}`} data-state={first.state}>
      <p className="request-command">
        <Explained text={EXPLAIN.requests.chain}>{view === undefined ? "chain" : `chain of ${view.steps.length}`}</Explained>
        {view !== undefined && view.reason !== "" && (
          <span className="chain-reason">
            {": "}
            <Segments segments={escapeSegments(view.reason)} />
          </span>
        )}
      </p>
      <ol className="chain-steps" aria-label={`Steps of ${chain}`}>
        {steps.map((st) => (
          <ChainStepLine key={st.id} step={st} />
        ))}
      </ol>
      <p className="request-where">
        <Explained as="code" className="request-id" text={EXPLAIN.requests.chainId}>
          {chain}
        </Explained>
        <span className="muted">
          {" · "}
          <Explained text={EXPLAIN.requests.expires}>{expiresIn}</Explained>
        </span>
        <span className="request-actions">
          <button type="button" className="bar-button primary" onClick={onReview}>
            Review &amp; run
          </button>
        </span>
      </p>
      {error !== undefined && <p className="request-said">Cannot read {chain}: {escapeArg(error)}</p>}
    </article>
  );
}

/**
 * A chain's ended steps in the history, as one row: the chain, how it ended (naming the step that
 * stopped it, read from the chain), and on a click each step with its outcome, opening its output.
 */
function ChainRunRow({ chain, steps, onOutput }: { readonly chain: string; readonly steps: readonly ExecView[]; readonly onOutput: (id: string) => void }): React.JSX.Element {
  const [open, setOpen] = useState(false);
  const { chain: view } = useChain(chain, 0);
  const stopped = view === undefined ? undefined : chainStopText(view);
  const status = view === undefined ? "…" : (stopped ?? view.state);
  return (
    <li className="history-row chain-row" data-state={view?.state}>
      <button type="button" className="history-open" aria-expanded={open} aria-label={`Steps of ${chain}`} onClick={() => setOpen(!open)}>
        <span className="history-mark" aria-hidden="true" />
        <code className="history-id">
          <Explained text={EXPLAIN.requests.chainId} focusable={false}>
            {chain}
          </Explained>
        </code>
        <span className="history-command">
          <Explained text={EXPLAIN.requests.chain} focusable={false}>
            chain of {view?.steps.length ?? steps.length}
          </Explained>
        </span>
        <span className="history-status" data-alert={view?.state === "stopped" || undefined}>
          <Explained text={EXPLAIN.requests.chainState(view?.state ?? "")} focusable={false}>
            {status}
          </Explained>
        </span>
      </button>
      {open && (
        <ul className="history-rows chain-step-rows" aria-label={`The steps of ${chain}`}>
          {steps.map((st) => (
            <RunRow key={st.id} request={st} onOpen={() => onOutput(st.id)} />
          ))}
        </ul>
      )}
    </li>
  );
}

/** What the chain's review says of the base its `base` steps run on, in one line. */
function ChainBase({ preview, asking }: { readonly preview: ExecChainPreview; readonly asking: boolean }): React.JSX.Element | null {
  if (!preview.steps.some((s) => s.pinMode === "base")) return null;
  const b = preview.base;
  if (asking) {
    const url = b?.state === "not_asked" && b.offline.state === "verified" ? b.offline.url : b?.state === "verified" ? b.url : undefined;
    return (
      <p className="muted" role="status">
        <Explained text={EXPLAIN.requests.baseCheck}>{checkingBase(url)}</Explained> {CHAIN_BASE_CHECKING}
      </p>
    );
  }
  if (preview.baseSha !== undefined && b?.state === "verified") {
    return (
      <p className="muted" role="status">
        <Explained text={EXPLAIN.requests.baseCheck}>Base</Explained> {preview.baseSha.slice(0, 12)} ({escapeArg(b.ref)} of {escapeArg(b.url)}, verified by {escapeArg(b.source)}): each step
        marked so runs only on a clean checkout of it.
      </p>
    );
  }
  const why = b?.state === "unreached" ? b.why : b?.state === "unverified" ? b.message : "the remote has not been asked";
  return (
    <p className="request-unverified" role="alert">
      <strong>
        <Explained text={EXPLAIN.requests.baseCheck}>base not verified</Explained>
      </strong>
      : {escapeArg(why)}. Run waits until it is: Check again asks again.
    </p>
  );
}

/** One step of a chain's review: everything it would run, shown before the chain's one Run. */
function ChainReviewStep({ step, baseSha }: { readonly step: ExecStepPreview; readonly baseSha: string | undefined }): React.JSX.Element {
  const view = requestView(step.request, Date.now());
  return (
    <li className="chain-review-step" aria-label={`Step ${step.pos}: ${step.request.id}`}>
      <p className="chain-review-step-head">
        <strong>Step {step.pos}</strong> <Target target={step.request.target} />{" "}
        <Explained as="code" className="request-id" text={EXPLAIN.requests.id}>
          {step.request.id}
        </Explained>{" "}
        <span className="muted">
          <Explained text={EXPLAIN.requests.pinMode(step.pinMode)}>
            {step.pinMode === "base" ? (baseSha === undefined ? "runs on the verified base" : `runs on ${baseSha.slice(0, 12)}`) : "pinned when filed"}
          </Explained>
        </span>
      </p>
      <dl className="request-facts">
        <dt>Directory</dt>
        <dd>
          <code>{view.dir}</code> <span className="muted">({view.dirSide}'s path)</span>
          {step.hostDir !== undefined && (
            <>
              {" → on this side "}
              <code>{escapeArg(step.hostDir)}</code>
            </>
          )}
        </dd>
        <dt>Timeout</dt>
        <dd>{view.timeout}</dd>
        <dt>Command</dt>
        <dd>
          <ol className="request-argv" aria-label={`argv of step ${step.pos}`}>
            {view.argv.map((a, i) => (
              <li key={i}>
                <code>{a.text}</code>
                {a.glyphs !== undefined && (
                  <span className="muted request-glyphs">
                    {" "}
                    <Explained text={EXPLAIN.requests.glyphs}>looks like</Explained>: {a.glyphs}
                  </span>
                )}
              </li>
            ))}
          </ol>
          {step.programShown !== undefined && (
            <p className="muted">
              runs <code>{step.programShown}</code>
            </p>
          )}
        </dd>
      </dl>
      <Preview preview={step} error={undefined} askingBase={false} />
    </li>
  );
}

/**
 * A chain's review (mounted by `reviewKey`'s `chain:<id>`): every step in order, all of it shown
 * before Run — position, target, resolved directory, the argv one argument per line, the timeout and
 * how its tree is pinned; a `filed` step's diff, a `base` step's verified base and its program read
 * from that commit. The chain's problem and its base check are at the top. Run approves the whole
 * chain, and is enabled only by `chainRunBlocked` (pointer only, as a request's). Decline takes a
 * note. Once the chain left `pending` (Run was clicked, or it was answered elsewhere), the review is
 * its output: each step a row opening its output, and *Stop chain* while it is approved.
 */
export function ChainReview({ id, onClose, shown = true }: { readonly id: string; readonly onClose: () => void; readonly shown?: boolean }): React.JSX.Element {
  const requests = useRequests();
  const { chain, error: chainError } = useChain(id, requests.version);
  const [preview, setPreview] = useState<ExecChainPreview | undefined>(undefined);
  const [previewError, setPreviewError] = useState<string | undefined>(undefined);
  const [confirmed, setConfirmed] = useState(false);
  const [changed, setChanged] = useState<readonly string[] | undefined>(undefined);
  const [askingBase, setAskingBase] = useState(false);
  const [declining, setDeclining] = useState(false);
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(GATE.holds(id));
  const [said, setSaid] = useState<string | undefined>(undefined);
  const [ran, setRan] = useState<ExecStarted | undefined>(undefined);
  const [declined, setDeclined] = useState(false);
  const [stopping, setStopping] = useState(false);
  const [outputOf, setOutputOf] = useState<string | undefined>(undefined);
  const [lastShown, setLastShown] = useState(shown);
  if (lastShown !== shown) {
    setLastShown(shown);
    setConfirmed((c) => confirmedAcrossShow(c, lastShown, shown));
  }
  const asks = useRef(0);

  // The base its `base` steps run on, asked live: Run waits for it.
  const askBase = useCallback(
    async (mine: number, p: ExecChainPreview) => {
      if (p.nonce === undefined || !p.steps.some((s) => s.pinMode === "base")) return;
      setAskingBase(true);
      const r = await window.jkb.exec.chainAskBase(id, p.nonce);
      if (mine !== asks.current) return;
      setAskingBase(false);
      if (!r.ok) setSaid(r.error);
      else if (r.value.state === "checked") setPreview(r.value.preview);
    },
    [id],
  );

  const check = useCallback(async () => {
    const mine = ++asks.current;
    setPreview(undefined);
    setPreviewError(undefined);
    setConfirmed(false);
    setChanged(undefined);
    setAskingBase(false);
    const p = await window.jkb.exec.chainPreview(id);
    if (mine !== asks.current) return;
    if (!p.ok) {
      setPreviewError(p.error);
      return;
    }
    setPreview(p.value);
    setConfirmed(true);
    void askBase(mine, p.value);
  }, [id, askBase]);

  const open = useCallback(async () => {
    const mine = ++asks.current;
    const kept = await window.jkb.exec.chainPrefetched(id);
    if (mine !== asks.current) return;
    if (!kept.ok || kept.value === null || kept.value.nonce === undefined) {
      void check();
      return;
    }
    setPreview(kept.value);
    setConfirmed(false);
    setAskingBase(false);
    const r = await window.jkb.exec.chainRecheck(id, kept.value.nonce);
    if (mine !== asks.current) return;
    if (!r.ok) {
      setPreview(undefined);
      setPreviewError(r.error);
      return;
    }
    setPreview(r.value.preview);
    setChanged(r.value.holds ? undefined : r.value.changed);
    setConfirmed(true);
    void askBase(mine, r.value.preview);
  }, [id, check, askBase]);

  const state = chain?.state;
  useEffect(() => {
    if (state === "pending") void open();
  }, [open, state]);
  const wasShown = useRef(shown);
  useEffect(() => {
    if (shown && !wasShown.current && state === "pending") void open();
    wasShown.current = shown;
  }, [shown, open, state]);

  const reviewing = state === "pending" && ran === undefined && !declined;
  // Run waits for the base its `base` steps run on: `chainRunBlocked` holds it until it is verified.
  const blocked = reviewing ? chainRunBlocked(preview, confirmed) : `${id} is ${state ?? "being read"}`;
  const checked = checkedNote(preview, confirmed);

  const run = (): void => {
    if (preview === undefined || preview.chain.id !== id || preview.nonce === undefined) return;
    if (blocked !== undefined || !GATE.take(id)) return;
    setBusy(true);
    void (async () => {
      const r = await window.jkb.exec.chainRun(id, chainShown(preview));
      if (r.ok) setRan(r.value);
      else {
        GATE.release(id);
        setBusy(false);
        setSaid(r.error);
      }
      requests.reload();
    })();
  };

  const decline = (): void => {
    if (note.trim() === "") {
      setSaid("A decline needs a note for the session: say what to ask for instead.");
      return;
    }
    if (!GATE.take(id)) return;
    setBusy(true);
    void (async () => {
      const r = await window.jkb.exec.chainDecline(id, note);
      if (r.ok) setDeclined(true);
      else {
        GATE.release(id);
        setBusy(false);
        setSaid(`Decline failed: ${r.error}`);
      }
      requests.reload();
    })();
  };

  const stop = (): void => {
    setStopping(false);
    void (async () => {
      const r = await window.jkb.exec.chainStop(id);
      setSaid(r.ok ? "Stopped: the step running now finishes, and no later step begins." : `Stop failed: ${r.error}`);
      requests.reload();
    })();
  };

  const steps = chain?.steps ?? [];
  const stoppedText = chain === undefined ? undefined : chainStopText(chain);
  return (
    <div className="review-run chain-review" aria-label={`Review run chain ${id}`}>
      <header className="overlay-head">
        <strong>{id}</strong>{" "}
        <Explained text={EXPLAIN.requests.chain}>{chain === undefined ? "chain" : `chain of ${steps.length}`}</Explained>{" "}
        <span className="muted">
          <Explained text={EXPLAIN.requests.chainState(state ?? "")}>{stoppedText ?? state ?? "…"}</Explained>
        </span>
        {chain !== undefined && state === "pending" && (
          <span className="muted">
            {" · "}
            <Explained text={EXPLAIN.requests.expires}>expires in {durationText(Math.max(0, chain.expires_at - Date.now()))}</Explained>
          </span>
        )}
        <span className="spacer" />
        {state === "approved" && (
          <button type="button" className="bar-button" aria-expanded={stopping} aria-description={EXPLAIN.requests.stopChain} onClick={() => setStopping(!stopping)}>
            Stop chain…
          </button>
        )}
        <button type="button" className="bar-button" onClick={onClose} aria-label="Close the review">
          ×
        </button>
      </header>
      <div className="overlay-body">
        {chainError !== undefined && <p className="request-said">Cannot read {id}: {escapeArg(chainError)}</p>}
        {stopping && state === "approved" && (
          <p className="request-verdict" role="alert">
            Stop {id}? The step running now finishes; no later step begins, and the session is told.{" "}
            <button type="button" className="bar-button" onClick={stop}>
              Stop chain
            </button>{" "}
            <button type="button" className="bar-button" onClick={() => setStopping(false)}>
              Keep it running
            </button>
          </p>
        )}
        {chain !== undefined && (
          <dl className="request-facts">
            <dt>Asked by</dt>
            <dd>
              {escapeArg(chain.role)}
              {chain.agent_type !== undefined && `, ${escapeArg(chain.agent_type)}`}
            </dd>
            <dt>Reason</dt>
            <dd>{chain.reason === "" ? <span className="muted">none given</span> : <Segments segments={escapeSegments(chain.reason)} />}</dd>
          </dl>
        )}
        {reviewing && (
          <>
            {checked !== undefined && (
              <p className="muted request-checked">
                <Explained text={EXPLAIN.requests.checked(checked.facts)}>{checked.text}</Explained>
              </p>
            )}
            {previewError !== undefined && <p className="request-said">Could not read what would run: {escapeArg(previewError)}</p>}
            {preview === undefined && previewError === undefined && <p className="muted">Pinning each step's tree and reading its diff…</p>}
            {preview?.problem !== undefined && (
              <p className="request-verdict" role="alert">
                {escapeArg(preview.problem)}
              </p>
            )}
            {preview !== undefined && <ChainBase preview={preview} asking={askingBase} />}
            {changed !== undefined && (
              <div className="request-verdict" role="alert">
                Changed since it was checked, so it was computed again:
                <ul>
                  {changed.map((c, i) => (
                    <li key={i}>{escapeArg(c)}</li>
                  ))}
                </ul>
              </div>
            )}
            {preview !== undefined && (
              <ol className="chain-review-steps" aria-label={`The steps of ${id}`}>
                {preview.steps.map((st) => (
                  <ChainReviewStep key={st.request.id} step={st} baseSha={preview.baseSha} />
                ))}
              </ol>
            )}
          </>
        )}
        {!reviewing && chain !== undefined && (
          <>
            {ran !== undefined && (
              <p className="request-started" role="status">
                Approved: step 1 started, headless. Each later step begins once the one before it exits 0.
              </p>
            )}
            {declined && (
              <p className="request-started" role="status">
                Declined, every step with it. The note goes back to the session.
              </p>
            )}
            <ul className="history-rows chain-step-rows" aria-label={`The steps of ${id}`}>
              {steps.map((st) => (
                <RunRow key={st.id} request={st} onOpen={() => setOutputOf(st.id)} />
              ))}
            </ul>
            {outputOf !== undefined && <OutputView key={outputOf} id={outputOf} onClose={() => setOutputOf(undefined)} />}
          </>
        )}
        {said !== undefined && <p className="request-said">{escapeArg(said)}</p>}
      </div>
      {reviewing && (
        <footer className="overlay-foot">
          <button
            type="button"
            className="primary"
            tabIndex={-1}
            disabled={busy || blocked !== undefined}
            aria-description={blocked === undefined ? EXPLAIN.requests.runChain : escapeArg(blocked)}
            onClick={(e) => {
              if (e.detail > 0) run();
            }}
            onKeyDown={(e) => e.preventDefault()}
          >
            Run
          </button>
          <button type="button" disabled={busy} aria-expanded={declining} onClick={() => setDeclining(!declining)}>
            Decline…
          </button>
          <button type="button" disabled={busy} onClick={() => void check()}>
            Check again
          </button>
          {blocked !== undefined && preview !== undefined && <span className="request-blocked">{escapeArg(blocked)}</span>}
          {blocked === undefined && (
            <span className="muted">
              <Explained text={EXPLAIN.requests.runByClick}>Run takes a click</Explained>
            </span>
          )}
          {declining && (
            <form
              className="request-decline"
              onSubmit={(e) => {
                e.preventDefault();
                decline();
              }}
            >
              <label>
                Note for the session (required): what to ask for instead
                <textarea value={note} required onChange={(e) => setNote(e.target.value)} rows={3} />
              </label>
              <button type="submit" disabled={busy || note.trim() === ""}>
                Decline
              </button>
            </form>
          )}
        </footer>
      )}
    </div>
  );
}

// ---- the review --------------------------------------------------------------------------------

/**
 * *Review & run*: everything Run would run — the full escaped argv, the reason, the expiry, and the
 * whole preview (the verdict, the base, the program file and whether the pin covers it, the glyph
 * warnings, the timeout and the diff). It opens on the preview main prefetched, marked with when it
 * was checked, and re-checks it (the tree, the program file); with none kept, it computes one. Run is
 * here only, enabled once the preview on screen is confirmed — computed now, or re-checked — and
 * pressed by pointer only: it takes no keyboard focus, and a keyboard press of it does nothing.
 * Nothing advances to the next request on its own. Decline needs a note.
 *
 * Its state is one request's: mount it with `key={request.id}`, so a review of another request
 * never shows this one's start, error, note or busy buttons. `onStarted`: the run began (show its
 * output); `onDeclined`: the request as declined, which has left the open list. `shown`: whether it is
 * on screen — kept mounted while hidden, it re-checks its preview each time it is shown again, so
 * the preview Run takes is current.
 */
export function ReviewRun({
  request,
  onClose,
  onStarted,
  onDeclined,
  shown = true,
}: {
  readonly request: ExecView;
  readonly onClose: () => void;
  readonly shown?: boolean;
  readonly onStarted?: (id: string) => void;
  readonly onDeclined?: (request: ExecView) => void;
}): React.JSX.Element {
  const requests = useRequests();
  const summary = useArgvSummary(request);
  const { jump } = useJump(request.session);
  const nav = useNavigation();
  const view = requestView(request, Date.now());
  const [preview, setPreview] = useState<ExecPreview | undefined>(undefined);
  const [previewError, setPreviewError] = useState<string | undefined>(undefined);
  const [declining, setDeclining] = useState(false);
  const [note, setNote] = useState("");
  const [busy, setBusy] = useState(GATE.holds(request.id));
  const [said, setSaid] = useState<string | undefined>(undefined);
  const [started, setStarted] = useState<ExecStarted | undefined>(undefined);
  const [declined, setDeclined] = useState(false);
  // Whether the preview on screen is confirmed current: computed in full now, or a prefetched one the
  // re-check found still holds. Run waits until it is.
  const [confirmed, setConfirmed] = useState(false);
  // What the re-check found changed in the prefetched preview, which was then computed again.
  const [changed, setChanged] = useState<readonly string[] | undefined>(undefined);
  // Hidden or shown again, the preview on screen is unconfirmed at once — adjusted while rendering,
  // so no frame shows Run enabled before the re-check below has even been asked for.
  const [lastShown, setLastShown] = useState(shown);
  if (lastShown !== shown) {
    setLastShown(shown);
    setConfirmed((c) => confirmedAcrossShow(c, lastShown, shown));
  }
  // Whether the remote is being asked for the base now: said on screen, never waited on by Run.
  const [askingBase, setAskingBase] = useState(false);
  const asks = useRef(0);

  // The one live base ask, once the preview on screen is confirmed: the remote is asked within a
  // deadline, and the preview relabelled (the same nonce) or, when the base moved, computed again.
  const askBase = useCallback(
    async (mine: number, p: ExecPreview) => {
      if (p.nonce === undefined || p.base === undefined || p.base.state === "no_repo") return;
      setAskingBase(true);
      const r = await window.jkb.exec.askBase(request.id, p.nonce);
      if (mine !== asks.current) return;
      setAskingBase(false);
      if (!r.ok || r.value.state === "superseded") return;
      setPreview(r.value.preview);
      if (r.value.state === "moved") setChanged(r.value.changed);
    },
    [request.id],
  );

  const check = useCallback(async () => {
    const mine = ++asks.current;
    setPreview(undefined);
    setPreviewError(undefined);
    setConfirmed(false);
    setChanged(undefined);
    setAskingBase(false);
    const p = await window.jkb.exec.preview(request.id);
    if (mine !== asks.current) return;
    if (p.ok) {
      setPreview(p.value);
      setConfirmed(true);
      void askBase(mine, p.value);
    } else setPreviewError(p.error);
  }, [request.id, askBase]);

  // Opening: the preview main prefetched, shown at once, then re-checked — or, with none, computed.
  const open = useCallback(async () => {
    const mine = ++asks.current;
    const kept = await window.jkb.exec.prefetched(request.id);
    if (mine !== asks.current) return;
    if (!kept.ok || kept.value === null || kept.value.nonce === undefined) {
      void check();
      return;
    }
    setPreview(kept.value);
    setConfirmed(false);
    setAskingBase(false);
    const r = await window.jkb.exec.recheck(request.id, kept.value.nonce);
    if (mine !== asks.current) return;
    if (!r.ok) {
      setPreview(undefined);
      setPreviewError(r.error);
      return;
    }
    setPreview(r.value.preview);
    setChanged(r.value.holds ? undefined : r.value.changed);
    setConfirmed(true);
    void askBase(mine, r.value.preview);
  }, [request.id, check, askBase]);

  useEffect(() => {
    if (request.state === "pending") void open();
  }, [open, request.state]);

  // Shown again after being hidden: the same opening — the prefetched preview, re-checked, Run
  // waiting until it is confirmed.
  const wasShown = useRef(shown);
  useEffect(() => {
    if (shown && !wasShown.current && request.state === "pending") void open();
    wasShown.current = shown;
  }, [shown, open, request.state]);

  const blocked = request.state === "pending" ? reviewBlocked(preview, confirmed) : `${request.id} is ${request.state}`;
  const checked = checkedNote(preview, confirmed);

  const run = (): void => {
    // Only this request's own preview: never one still on screen from another.
    if (preview === undefined || preview.request.id !== request.id || preview.nonce === undefined) return;
    if (blocked !== undefined || !GATE.take(request.id)) return;
    setBusy(true);
    void (async () => {
      const r = await window.jkb.exec.run(request.id, {
        hostDir: preview.hostDir ?? "",
        ...(preview.program === undefined ? {} : { program: preview.program }),
        preview: preview.nonce as string,
      });
      if (r.ok) {
        setStarted(r.value);
        onStarted?.(r.value.id);
      } else {
        GATE.release(request.id);
        setBusy(false);
        setSaid(r.error);
        // The tree moved between the preview and the click: nothing began and nothing was refused,
        // and the preview computed again says what becomes of it.
        if ("recheck" in r) void check();
      }
      requests.reload();
    })();
  };

  const decline = (): void => {
    const d = declineOp(request.id, note);
    if (!d.ok) {
      setSaid(d.error);
      return;
    }
    if (!GATE.take(request.id)) return;
    setBusy(true);
    void (async () => {
      const r = await op(d.request);
      const answered = r.ok ? decodeExecRequest(r.value) : r;
      if (answered.ok) {
        setDeclined(true);
        onDeclined?.(answered.value);
      } else {
        GATE.release(request.id);
        setBusy(false);
        setSaid(`Decline failed: ${answered.error.message}`);
      }
      requests.reload();
    })();
  };

  const pending = request.state === "pending" && started === undefined && !declined;
  return (
    <div className="review-run" aria-label={`Review run request ${request.id}`}>
      <header className="overlay-head">
        <strong>{view.id}</strong> <Target target={view.target} />{" "}
        <span className="muted">
          <Explained text={EXPLAIN.requests.state}>{view.state}</Explained>
        </span>
        {view.expiresIn !== undefined && (
          <span className="muted">
            {" · "}
            <Explained text={EXPLAIN.requests.expires}>expires in {view.expiresIn}</Explained>
          </span>
        )}
        <span className="spacer" />
        {summary?.jump !== undefined && (
          <button
            type="button"
            className="link"
            data-leaves
            data-morph={jumpMorph(summary.jump)}
            onClick={() => void jump(summary.jump as NonNullable<ArgvSummary["jump"]>)}
          >
            Jump
          </button>
        )}
        <button type="button" className="bar-button" onClick={onClose} aria-label="Close the review">
          ×
        </button>
      </header>
      <div className="overlay-body">
        {summary !== undefined && <p className="review-summary">{summary.text}</p>}
        {summary?.peek !== undefined && <Peek peek={summary.peek} />}
        <dl className="request-facts">
          <dt>Asked by</dt>
          <dd>
            {view.role}
            {view.agentType !== undefined && `, ${view.agentType}`}
            {view.task !== undefined && <> for {view.task}</>}
          </dd>
          <dt>Reason</dt>
          <dd>{view.reason.length === 0 ? <span className="muted">none given</span> : <Segments segments={view.reason} />}</dd>
          <dt>Directory</dt>
          <dd>
            <code>{view.dir}</code> <span className="muted">({view.dirSide}'s path)</span>
            {preview?.hostDir !== undefined && (
              <>
                {" → on this side "}
                <code>{escapeArg(preview.hostDir)}</code>
              </>
            )}
          </dd>
          <dt>Timeout</dt>
          <dd>{view.timeout}</dd>
          <dt>Command</dt>
          <dd>
            <ol className="request-argv" aria-label="argv">
              {view.argv.map((a, i) => (
                <li key={i}>
                  <code>{a.text}</code>
                  {a.glyphs !== undefined && (
                    <span className="muted request-glyphs">
                      {" "}
                      <Explained text={EXPLAIN.requests.glyphs}>looks like</Explained>: {a.glyphs}
                    </span>
                  )}
                </li>
              ))}
            </ol>
            {preview?.programShown !== undefined && (
              <p className="muted">
                runs <code>{preview.programShown}</code>
              </p>
            )}
          </dd>
        </dl>
        {request.state === "pending" && checked !== undefined && (
          <p className="muted request-checked">
            <Explained text={EXPLAIN.requests.checked(checked.facts)}>{checked.text}</Explained>
          </p>
        )}
        {request.state === "pending" && changed !== undefined && (
          <div className="request-verdict" role="alert">
            Changed since it was checked, so it was computed again:
            <ul>
              {changed.map((c, i) => (
                <li key={i}>{escapeArg(c)}</li>
              ))}
            </ul>
          </div>
        )}
        {request.state === "pending" && (
          <Preview
            preview={preview}
            error={previewError}
            askingBase={askingBase}
            onCode={(diff, path) =>
              nav.openCode({ dir: diff.top, base: diff.against, ...(path === undefined ? {} : { path }), review: { id: request.id, session: request.session } })
            }
          />
        )}
        {started !== undefined && (
          <p className="request-started" role="status">
            Started, headless: <code>{started.argv.map(escapeArg).join(" ")}</code>. Its status is its row in the session's history.
          </p>
        )}
        {declined && (
          <p className="request-started" role="status">
            Declined. The note goes back to the session.
          </p>
        )}
        {said !== undefined && <p className="request-said">{escapeArg(said)}</p>}
      </div>
      {pending && (
        <footer className="overlay-foot">
          <button
            type="button"
            className="primary"
            tabIndex={-1}
            disabled={busy || blocked !== undefined}
            aria-description={blocked === undefined ? EXPLAIN.requests.run : escapeArg(blocked)}
            // Pointer only: a click from the keyboard (Enter, Space) has no pointer detail.
            onClick={(e) => {
              if (e.detail > 0) run();
            }}
            onKeyDown={(e) => e.preventDefault()}
          >
            Run
          </button>
          <button type="button" disabled={busy} aria-expanded={declining} onClick={() => setDeclining(!declining)}>
            Decline…
          </button>
          <button type="button" disabled={busy} onClick={() => void check()}>
            Check again
          </button>
          {blocked !== undefined && preview !== undefined && <span className="request-blocked">{escapeArg(blocked)}</span>}
          {blocked === undefined && (
            <span className="muted">
              <Explained text={EXPLAIN.requests.runByClick}>Run takes a click</Explained>
            </span>
          )}
          {declining && (
            <form
              className="request-decline"
              onSubmit={(e) => {
                e.preventDefault();
                decline();
              }}
            >
              <label>
                Note for the session (required): what to ask for instead
                <textarea value={note} required onChange={(e) => setNote(e.target.value)} rows={3} />
              </label>
              <button type="submit" disabled={busy || note.trim() === ""}>
                Decline
              </button>
            </form>
          )}
        </footer>
      )}
    </div>
  );
}

/** A preview's diff as it was shown: what the Code tab opens, at its top and against its commit. */
type ShownDiff = Extract<NonNullable<ExecPreview["diff"]>, { readonly state: "shown" }>;

/**
 * The preview: the verdict, the base, the program file and the diff. The diff is its list of changed
 * paths, each opening its diff in the Code tab (the Code tab design, "Reached from a review"), and
 * *Open in Code* opening the whole change there, against the base the review used; the whole patch
 * stays here, folded under *Show the whole patch*.
 */
function Preview({
  preview,
  error,
  askingBase,
  onCode: code,
}: {
  readonly preview: ExecPreview | undefined;
  readonly error: string | undefined;
  /** Whether the remote is being asked for the base now (`baseLine`'s `asking`). */
  readonly askingBase: boolean;
  /** Open the diff's directory in the Code tab, at one changed path when `path` names one. Absent: no Code links. */
  readonly onCode?: (diff: ShownDiff, path?: string) => void;
}): React.JSX.Element {
  const onCode = code ?? ((): void => undefined);
  if (error !== undefined) return <p className="request-said">Could not read what would run: {escapeArg(error)}</p>;
  if (preview === undefined) return <p className="muted">Pinning the tree and reading its diff…</p>;
  const { verdict, diff, programFile } = preview;
  const said = baseLine(preview.base, askingBase, Date.now());
  // The Code tab reads the directory the diff was read in, against the commit it was taken against:
  // a diff that names neither cannot be opened there.
  const codeable = code !== undefined && diff?.state === "shown" && diff.top !== "" && /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/.test(diff.against);
  return (
    <div className="request-preview">
      {verdict?.state === "changed" && <p className="request-verdict" role="alert">{escapeArg(verdict.message)}</p>}
      {verdict?.state === "no_repo" && <p className="muted">{NOT_IN_A_REPOSITORY}</p>}
      {preview.repin !== undefined && (
        <p className="request-repin" role="status">
          <strong>
            <Explained text={EXPLAIN.requests.repin}>Re-pinned.</Explained>
          </strong>{" "}
          Asked from the files at <code>{preview.repin.filedPin.head.slice(0, 12)}</code>; they are now an exact copy of the checked main-branch
          commit <code>{preview.repin.base.slice(0, 12)}</code>, so nothing in them is unreviewed. Run runs it on these files.
        </p>
      )}
      {preview.problem !== undefined && verdict?.state !== "changed" && <p className="request-verdict" role="alert">{escapeArg(preview.problem)}</p>}
      {said !== undefined && (
        <p className={said.warn ? "request-unverified" : "muted"} role={said.warn ? "alert" : "status"}>
          {said.warn ? (
            <strong>
              <Explained text={EXPLAIN.requests.baseSaid(said.facts)}>{said.lead}</Explained>
            </strong>
          ) : (
            <Explained text={EXPLAIN.requests.baseSaid(said.facts)}>{said.lead}</Explained>
          )}
          {said.text}
        </p>
      )}
      {programFile !== undefined && (
        <details className="request-program" open={programFile.pinned === true}>
          <summary>
            Program file <code>{escapeArg(programFile.path)}</code>
            {programFile.pinned !== true && (
              <strong className="request-unverified">
                {" "}
                <Explained text={EXPLAIN.requests.outsidePin}>outside the pin</Explained>: can change before Run, so this is not reviewed code
              </strong>
            )}
          </summary>
          {programFile.kind === "file" && (
            <>
              {programFile.truncated && <p className="request-banner">Only its first 256 KiB are shown.</p>}
              <EscapedPre text={programFile.text} />
            </>
          )}
          {programFile.kind === "link" && <p>a link to <code>{escapeArg(programFile.target)}</code> (not followed)</p>}
          {programFile.kind === "absent" && <p className="muted">not there now</p>}
          {programFile.kind === "other" && <p className="muted">not a regular file</p>}
        </details>
      )}
      {diff?.state === "shown" && (
        <details className="request-diff" open>
          <summary>
            Diff of the <Explained text={EXPLAIN.requests.pin}>pinned tree</Explained> against {diff.against.slice(0, 12)}: {diff.files.length}
            {diff.filesTruncated ? "+" : ""} path{diff.files.length === 1 ? "" : "s"}
          </summary>
          {codeable && (
            <p className="request-code">
              <button type="button" className="bar-button" data-leaves aria-description={EXPLAIN.requests.openInCode} onClick={() => onCode(diff)}>
                Open in Code
              </button>
            </p>
          )}
          <ul className="request-files">
            {diff.files.map((f, i) => (
              <li key={i}>
                <Explained text={EXPLAIN.requests.fileStatus}>
                  <code className="file-status">{f.status}</code>
                </Explained>{" "}
                {codeable ? (
                  <button type="button" className="link request-file-open" data-leaves aria-description={EXPLAIN.requests.openPath(escapeArg(f.path))} onClick={() => onCode(diff, f.path)}>
                    <code>{escapeArg(f.path)}</code>
                  </button>
                ) : (
                  <code>{escapeArg(f.path)}</code>
                )}
                {f.status === "I" && <span className="muted"> tracked on the base, ignored here: outside the pin, not shown</span>}
              </li>
            ))}
          </ul>
          {diff.filesTruncated && (
            <p className="request-banner" role="status">
              The list of changed paths was cut: more paths changed than are listed above.
            </p>
          )}
          {diff.truncated && (
            <p className="request-banner" role="status">
              The diff is longer than the 2 MiB shown and was cut.
              {diff.filesTruncated ? " Neither it nor the list of paths is complete." : " The list of paths above is complete."}
            </p>
          )}
          {diff.patch === "" ? (
            <p className="muted">No changes against the base.</p>
          ) : (
            <details className="request-patch">
              <summary>
                <Explained text={EXPLAIN.requests.wholePatch}>Show the whole patch</Explained>
              </summary>
              <DiffPre patch={diff.patch} />
            </details>
          )}
        </details>
      )}
      {diff?.state === "no_repo" && <p className="muted">{NOT_IN_A_REPOSITORY}</p>}
      {diff?.state === "refused" && <p className="request-said">No diff: {escapeArg(diff.message)}</p>}
      {diff?.state === "error" && <p className="request-said">No diff: {escapeArg(diff.message)}</p>}
    </div>
  );
}

// ---- the output ----------------------------------------------------------------------------------

/** How long the Output overlay waits between reads of a live run's topic when nothing arrived. */
export const FOLLOW_IDLE_MS = 1000;
/** The most of a run's output the overlay draws: its last 1 MiB of text. */
export const OUTPUT_SHOWN_CHARS = 1024 * 1024;

/**
 * The Output overlay: a run's output, opened on demand. It replays the stored tail (`exec.status`),
 * follows the request's topic (`exec.follow`) while the run is live, and offers *Open full log* (main
 * reads the log) and *Copy*. Every byte is shown escaped. Opening it marks a failure as seen.
 */
export function OutputView({ id, onClose }: { readonly id: string; readonly onClose: () => void }): React.JSX.Element {
  const requests = useRequests();
  const [view, setView] = useState<ExecView | undefined>(undefined);
  const [text, setText] = useState("");
  const [problem, setProblem] = useState<string | undefined>(undefined);
  const [missed, setMissed] = useState(0);
  const [log, setLog] = useState<ExecLog | undefined>(undefined);
  const [copied, setCopied] = useState(false);
  const { markOpened } = requests;

  useEffect(() => {
    markOpened(id);
  }, [id, markOpened]);

  useEffect(() => {
    let live = true;
    const status = async (): Promise<ExecView | undefined> => {
      const r = await op(execOps.status(id));
      const d = r.ok ? decodeExecRequest(r.value) : r;
      if (!d.ok) {
        if (live) setProblem(d.error.message);
        return undefined;
      }
      if (live) setView(d.value);
      return d.value;
    };
    void (async () => {
      const first = await status();
      if (!live || first === undefined) return;
      if (first.state !== "running" && first.state !== "pending") {
        setText(tailText(first) ?? "");
        return;
      }
      // Live: follow the topic from its start, as `jkb exec request` does, until it ends.
      const follow = new OutputFollow();
      while (live && !follow.ended) {
        const r = await op(execOps.follow(id, follow.after));
        const d = r.ok ? decodeFollowed(r.value) : r;
        if (!live) return;
        if (!d.ok) {
          setProblem(d.error.message);
          await new Promise((res) => setTimeout(res, FOLLOW_IDLE_MS));
          continue;
        }
        const added = follow.push(d.value);
        if (added !== "") setText((t) => (t + added).slice(-OUTPUT_SHOWN_CHARS));
        setMissed(follow.missed);
        if (d.value.length === 0) {
          // Nothing new: confirm with the row, which holds an ending the topic could not carry.
          const now = await status();
          if (now !== undefined && now.state !== "running" && now.state !== "pending") break;
          await new Promise((res) => setTimeout(res, FOLLOW_IDLE_MS));
        }
      }
      if (!live) return;
      const ended = await status();
      // The row's tail is the record: shown in place of what was followed when chunks were lost.
      if (ended !== undefined && follow.missed > 0) setText(tailText(ended) ?? "");
    })();
    return () => {
      live = false;
    };
  }, [id]);

  const openLog = async (): Promise<void> => {
    const r = await window.jkb.exec.log(id);
    if (r.ok) setLog(r.value);
    else setProblem(r.error);
  };

  const shown = log?.text ?? text;
  const copy = (): void => {
    // What is copied is what is shown: escaped, so a control character cannot ride along.
    const escaped = escapeSegments(shown)
      .map((s) => s.text)
      .join("");
    void navigator.clipboard.writeText(escaped).then(
      () => setCopied(true),
      () => setProblem("the clipboard refused the copy"),
    );
  };

  const status = view === undefined ? undefined : view.state === "running" ? { text: "running", alert: false } : historyStatus(view);
  const took = view === undefined ? undefined : runDuration(view, Date.now());
  return (
    <div className="output-view" aria-label={`Output of ${id}`}>
      <header className="overlay-head">
        <strong>{id}</strong>
        {view !== undefined && <code className="history-command">{commandLine(view.argv, undefined)}</code>}
        {status !== undefined && (
          <span className="history-status" data-alert={status.alert || undefined}>
            {status.text}
          </span>
        )}
        {took !== undefined && <span className="muted">{took}</span>}
        <span className="spacer" />
        <button type="button" className="bar-button" onClick={() => void openLog()} disabled={log !== undefined}>
          Open full log
        </button>
        <button type="button" className="bar-button" onClick={copy}>
          {copied ? "Copied" : "Copy"}
        </button>
        <button type="button" className="bar-button" onClick={onClose} aria-label="Close the output">
          ×
        </button>
      </header>
      <div className="overlay-body">
        {problem !== undefined && <p className="request-said">{escapeArg(problem)}</p>}
        {view !== undefined && view.note !== undefined && <EscapedPre text={view.note} className="exec-note" />}
        {log !== undefined && (
          <p className="muted">
            The whole log, <code>{escapeArg(log.path)}</code>
            {log.skippedBytes > 0 && `: its first ${log.skippedBytes} bytes are left out`}.
          </p>
        )}
        {log === undefined && view?.output?.truncated === true && <p className="request-banner">Only the last 256 KiB are kept here; the log has it all.</p>}
        {log === undefined && missed > 0 && (
          <p className="request-banner" role="status">
            {missed} chunk{missed === 1 ? "" : "s"} did not reach the topic; the log has everything.
          </p>
        )}
        {shown === "" ? <p className="muted">{view?.state === "running" ? "Waiting for output…" : "No output."}</p> : <EscapedPre text={shown} />}
      </div>
    </div>
  );
}
