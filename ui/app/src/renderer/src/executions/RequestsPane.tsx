import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import {
  NOT_IN_A_REPOSITORY,
  OutputFollow,
  decodeExecDescription,
  decodeExecRequest,
  decodeFollowed,
  decodeWorkflowGraph,
  escapeArg,
  escapeSegments,
  execOps,
  graphsNeeded,
  parseArgv,
  requestView,
  summarize,
  tailText,
  type ApprovalPeek,
  type ArgvFacts,
  type ArgvSummary,
  type ExecView,
  type WorkflowGraph,
} from "@jkb/core";

import type { ExecLog, ExecPreview, ExecStarted } from "../../../shared/bridge";
import { useNavigation } from "../navigation";
import { useJump } from "../sessions/jump";
import type { Rail } from "../sessions/work";
import { commandLine, dirTailShown, historyStatus, runDuration } from "./command";
import { DiffPre, EscapedPre, Segments } from "./Escaped";
import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { ClickGate, declineOp } from "./queue";
import { useRequests } from "./RequestsProvider";
import { argvFreshness, baseLine, checkedNote, confirmedAcrossShow, reviewBlocked } from "./review";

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
 * sub-tabs, and a rail keeps what needs you beside the terminal"): only what needs the operator now,
 * in `railOf`'s order — each pending run request as two lines (its command, and where it runs) with
 * *Review & run* opening the full review over the terminal; each task waiting on the operator, which
 * opens in the Work sub-tab; and each failed run not yet opened, with its dot. Finished runs are read
 * in the History sub-tab. With nothing, it says "No pending requests" and keeps its width. A line at the
 * bottom counts requests waiting in other sessions.
 */
export function NeedsRail({
  session,
  rail,
  onReview,
  onOutput,
  onTask,
  onSession,
  onMore,
}: {
  readonly session: string;
  readonly rail: Rail;
  readonly onReview: (id: string) => void;
  readonly onOutput: (id: string) => void;
  readonly onTask: (uid: string) => void;
  readonly onSession: (session: string) => void;
  /** *Show N more*: twenty more of the session's finished requests. */
  readonly onMore?: () => void;
}): React.JSX.Element {
  const requests = useRequests();
  const elsewhere = (requests.open ?? []).filter((v) => v.state === "pending" && v.session !== session);
  return (
    <div className="needs-rail-body">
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
      {requests.open !== undefined && rail.count === 0 && <p className="muted rail-empty">No pending requests</p>}
      {rail.requests.map((v) => (
        <RequestCard key={v.id} request={v} session={session} onReview={() => onReview(v.id)} />
      ))}
      {rail.tasks.length > 0 && (
        <ul className="rail-tasks" aria-label="Tasks waiting on you">
          {rail.tasks.map((t) => (
            <li key={t.uid}>
              <button type="button" className="link" onClick={() => onTask(t.uid)}>
                {t.title}
              </button>
              {t.right.kind === "you" && <span className="needs-text">waiting on you: {t.right.what}</span>}
            </li>
          ))}
        </ul>
      )}
      {rail.failures.length > 0 && (
        <ul className="history-rows" aria-label="Failed runs you have not opened">
          {rail.failures.map((v) => (
            <RunRow key={v.id} request={v} onOpen={() => onOutput(v.id)} unseen />
          ))}
        </ul>
      )}
      {(rail.running.length > 0 || rail.recent.length > 0) && (
        <div className="rail-runs">
          <p className="muted rail-divider">
            <Explained text={EXPLAIN.requests.railRuns}>Running and recent</Explained>
          </p>
          <ul className="history-rows" aria-label="Running and recent runs">
            {rail.running.map((v) => (
              <RunRow key={v.id} request={v} onOpen={() => onOutput(v.id)} />
            ))}
            {rail.recent.map((v) => (
              <RunRow key={v.id} request={v} onOpen={() => onOutput(v.id)} />
            ))}
          </ul>
          {rail.more > 0 && onMore !== undefined && (
            <button type="button" className="bar-button" aria-description={EXPLAIN.requests.showMore} onClick={onMore}>
              Show {rail.more} more
            </button>
          )}
        </div>
      )}
      {elsewhere.length > 0 && (
        <p className="requests-elsewhere">
          <button type="button" className="link" aria-description={EXPLAIN.requests.elsewhere} onClick={() => onSession((elsewhere[0] as ExecView).session)}>
            {elsewhere.length === 1 ? "1 request waiting in another session" : `${elsewhere.length} requests waiting in other sessions`}
          </button>
        </p>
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
    <article className="request-card" aria-label={`Run request ${request.id}`} data-state={request.state}>
      <p className="request-command">
        <Explained as="code" text={EXPLAIN.full.command(view.argv.map((a) => a.text).join(" "))}>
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
            <button type="button" className="bar-button" aria-expanded={peeking} onClick={() => setPeeking(!peeking)}>
              Peek
            </button>
          )}
          {summary?.jump !== undefined && (
            <button type="button" className="link" data-leaves onClick={() => void jump(summary.jump as NonNullable<ArgvSummary["jump"]>)}>
              Jump
            </button>
          )}
          <button type="button" className="bar-button primary" onClick={onReview}>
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
              <span className="needs-dot" />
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
          <Explained text={EXPLAIN.requests.status} focusable={false}>
            {status.text}
          </Explained>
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
          <button type="button" className="link" data-leaves onClick={() => void jump(summary.jump as NonNullable<ArgvSummary["jump"]>)}>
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
  onCode,
}: {
  readonly preview: ExecPreview | undefined;
  readonly error: string | undefined;
  /** Whether the remote is being asked for the base now (`baseLine`'s `asking`). */
  readonly askingBase: boolean;
  /** Open the diff's directory in the Code tab, at one changed path when `path` names one. */
  readonly onCode: (diff: ShownDiff, path?: string) => void;
}): React.JSX.Element {
  if (error !== undefined) return <p className="request-said">Could not read what would run: {escapeArg(error)}</p>;
  if (preview === undefined) return <p className="muted">Pinning the tree and reading its diff…</p>;
  const { verdict, diff, programFile } = preview;
  const said = baseLine(preview.base, askingBase, Date.now());
  // The Code tab reads the directory the diff was read in, against the commit it was taken against:
  // a diff that names neither cannot be opened there.
  const codeable = diff?.state === "shown" && diff.top !== "" && /^(?:[0-9a-f]{40}|[0-9a-f]{64})$/.test(diff.against);
  return (
    <div className="request-preview">
      {verdict?.state === "changed" && <p className="request-verdict" role="alert">{escapeArg(verdict.message)}</p>}
      {verdict?.state === "no_repo" && <p className="muted">{NOT_IN_A_REPOSITORY}</p>}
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
