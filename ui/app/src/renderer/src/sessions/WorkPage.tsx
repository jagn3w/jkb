import { useEffect, useRef, useState } from "react";

import {
  decodeCloseMerged,
  decodeLandTargetSet,
  decodePrObserved,
  decodeTaskDetail,
  describeArgv,
  planOps,
  taskCloseMergedOp,
  taskLandTargetOp,
  taskPrFactsOp,
  type ExecView,
  type Floor,
  type Hold,
  type LandingReason,
  type SessionCard,
  type TaskDetail,
} from "@jkb/core";

import { Explained } from "../Explained";
import { WorkFloor } from "../floor/WorkFloor";
import { EXPLAIN } from "../explain";
import { useShowFinished } from "../finished";
import { ShowFinishedButton } from "../ShowFinished";
import { spanWords } from "./span";
import { FinishedRows, TaskRowView } from "./TaskRows";
import {
  BUCKET_WORDS,
  BUCKETS,
  branchLabel,
  dropReveal,
  earlierHolds,
  followSelection,
  historyWords,
  offerTasks,
  visibleBranches,
  PHASE_WORDS,
  phaseBar,
  readBranches,
  revealKey,
  revealOf,
  stagingFrame,
  stagingStateWords,
  taskRow,
  type BranchRead,
  type FinishedRow,
  type LandTargetOffer,
  type RevealState,
  type StagingBranch,
  type StagingFrame,
  type WorkGroup,
} from "./work";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

/** How a link in the tree goes to a task, and which row a link just went to. */
interface Going {
  readonly onGo: (uid: string) => void;
  readonly flash: string | undefined;
  readonly onTimeline: (uid: string) => void;
}

/**
 * Record a group's open tasks as landed, the operator's action on "already in main": for each, what
 * its landing history says now (`task.pr_facts`), then `task.close_merged` with the repository's proof.
 * A task jkb holds back (put back to work meanwhile) says why.
 */
function RecordLanded({ group }: { readonly group: WorkGroup }): React.JSX.Element {
  const [state, setState] = useState<{ readonly busy: boolean; readonly said?: string }>({ busy: false });
  const proof = group.inTrunk ?? null;
  // Only the tasks the proof names: each open and built itself, never a member not yet built.
  const uids = proof?.tasks ?? [];
  const take = async (): Promise<void> => {
    setState({ busy: true });
    const held: string[] = [];
    for (const uid of uids) {
      const facts = decodePrObserved(await window.jkb.op(taskPrFactsOp(uid)));
      if (!facts.ok) {
        setState({ busy: false, said: facts.error.message });
        return;
      }
      const r = decodeCloseMerged(await window.jkb.op(taskCloseMergedOp(uid, facts.value, proof?.pr ?? facts.value.pr, proof?.commit ?? null)));
      if (!r.ok) {
        setState({ busy: false, said: r.error.message });
        return;
      }
      if (r.value !== null) held.push(r.value);
    }
    setState({ busy: false, ...(held.length === 0 ? {} : { said: held.join("; ") }) });
  };
  return (
    <>
      {" "}
      <button type="button" className="bar-button" aria-description={EXPLAIN.work.recordLanded} disabled={state.busy || uids.length === 0} onClick={() => void take()}>
        Record as landed
      </button>
      {state.said !== undefined && <span className="error">{` ${state.said}`}</span>}
    </>
  );
}

function Group({
  group,
  onto,
  selected,
  onOpen,
  going,
}: {
  readonly group: WorkGroup;
  /** Where it lands, for an adopted checkout's hover. */
  readonly onto: string | null;
  readonly selected: string | undefined;
  readonly onOpen: (uid: string) => void;
  readonly going?: Going;
}): React.JSX.Element {
  const label = group.branch === null ? undefined : branchLabel(group.branch);
  const lead = group.lead ?? group.rows[0]?.uid;
  const inTrunk = group.inTrunk ?? null;
  return (
    <div className="work-group">
      <p className="work-group-head">
        {group.branch === null || label === undefined ? (
          <span className="muted">
            <Explained text={EXPLAIN.work.noBranch}>no branch recorded</Explained>
          </span>
        ) : label.adopted ? (
          <Explained text={EXPLAIN.work.adopted(group.branch, onto)}>{label.text}</Explained>
        ) : (
          <code>{group.branch}</code>
        )}
        {group.state !== "" && (
          <span className="muted">
            {" · "}
            <Explained text={EXPLAIN.work.groupState}>{group.state}</Explained>
          </span>
        )}
        {going !== undefined && lead !== undefined && (
          <span className="muted">
            {" · "}
            <button type="button" className="link" aria-description={EXPLAIN.work.historyLink} onClick={() => going.onTimeline(lead)}>
              history
            </button>
          </span>
        )}
      </p>
      {inTrunk !== null && (
        <p className="work-in-trunk">
          <Explained text={EXPLAIN.work.inTrunk(inTrunk.pr)}>{`its branch is already in ${inTrunk.trunk ?? "the default branch"}${inTrunk.pr === null ? "" : ` (PR #${inTrunk.pr})`}, but jkb has not recorded it as landed`}</Explained>
          <RecordLanded group={group} />
        </p>
      )}
      <ul className="task-rows">
        {group.rows.map((r) => (
          <TaskRowView key={r.uid} row={r} selected={r.uid === selected} onOpen={onOpen} land {...(going === undefined ? {} : { onGo: going.onGo, flash: going.flash === r.uid })} />
        ))}
      </ul>
    </div>
  );
}

/** Why a numbered ready group waits, in a few words; its hover says it whole. */
function reasonWords(r: LandingReason, now: number): string {
  switch (r.kind) {
    case "landing_now":
      return `${r.state === "running" ? "landing now" : "landing queued"}, for ${spanWords(now - r.since_ms)}`;
    case "slot_held":
      return `waiting for the landing slot: ${r.by_branch} is landing`;
    case "waits_on":
      return `waits on ${r.task.title}`;
    case "you":
      return "waiting on you";
    case "review_not_clean":
      return `its last review round is not clean (round ${r.round})`;
    case "next":
      return "next";
  }
}

/** Why a numbered ready group waits: its words, with the task it waits on as a link. */
function ReasonView({ reason: r, now, onGo }: { readonly reason: LandingReason; readonly now: number; readonly onGo: (uid: string) => void }): React.JSX.Element {
  if (r.kind === "waits_on") {
    const task = r.task;
    return (
      <span className="muted">
        <Explained text={EXPLAIN.work.landingReason(reasonFacts(r, now))}>waits on</Explained>{" "}
        <button type="button" className="link task-link" aria-description={EXPLAIN.work.waitsLink} onClick={() => onGo(task.uid)}>
          {task.title}
        </button>
      </span>
    );
  }
  return (
    <Explained text={EXPLAIN.work.landingReason(reasonFacts(r, now))} className={r.kind === "you" ? "needs-text" : "muted"}>
      {reasonWords(r, now)}
    </Explained>
  );
}

/** A reason as its hover says it: with its time in words. */
function reasonFacts(r: LandingReason, now: number): LandingReason & { readonly for?: string } {
  return r.kind === "landing_now" || r.kind === "slot_held" ? { ...r, for: spanWords(now - r.since_ms) } : r;
}

/** A task's detail beside the tree: its phase path with the current step marked, its review findings, and its links. */
function TaskDetailView({
  hold,
  onDesign,
  onDecide,
  onTimeline,
}: {
  /** The task: a hold of the session, or a task one of its rows names (what it waits on or holds up). */
  readonly hold: Pick<Hold, "uid" | "title"> & Partial<Hold>;
  readonly onDesign: (uid: string) => void;
  /** Open its design waiting on your approval, in its own tab. */
  readonly onDecide?: ((uid: string, title: string) => void) | undefined;
  readonly onTimeline: (uid: string) => void;
}): React.JSX.Element {
  const [detail, setDetail] = useState<{ readonly uid: string; readonly value: TaskDetail } | { readonly uid: string; readonly failed: string } | undefined>(undefined);
  useEffect(() => {
    let live = true;
    void op(planOps.show(hold.uid)).then((r) => {
      const d = decodeTaskDetail(r);
      if (live) setDetail(d.ok ? { uid: hold.uid, value: d.value } : { uid: hold.uid, failed: d.error.message });
    });
    return () => {
      live = false;
    };
  }, [hold.uid]);
  const shown = detail?.uid === hold.uid ? detail : undefined;
  const bar = phaseBar(hold.strategy?.phases, hold.phase ?? null);
  return (
    <aside className="work-detail" aria-label="Task">
      <h3>{hold.title}</h3>
      <ol className="phase-path" aria-label="Phase path">
        {[...bar.steps, "landed"].map((p) => (
          <li key={p} aria-current={p === hold.phase ? "step" : undefined}>
            {PHASE_WORDS[p] ?? p.replaceAll("_", " ")}
          </li>
        ))}
      </ol>
      <p className="work-detail-links">
        {hold.phase === "design_review" && onDecide !== undefined && (
          <button type="button" className="link" aria-description={EXPLAIN.sessions.decideDesign} onClick={() => onDecide(hold.uid, hold.title)} data-morph={hold.uid}>
            Read the design
          </button>
        )}
        <button type="button" className="link" data-leaves onClick={() => onDesign(hold.uid)}>
          Open in design
        </button>
        <button type="button" className="link" onClick={() => onTimeline(hold.uid)}>
          Its timeline
        </button>
      </p>
      <h4>Review findings</h4>
      {shown === undefined ? (
        <p className="muted">Reading the task…</p>
      ) : "failed" in shown ? (
        <p className="muted">Cannot read the task: {shown.failed}</p>
      ) : shown.value.findings.length === 0 ? (
        <p className="muted">{(hold.review_rounds ?? 0) === 0 ? "No review recorded." : "No findings."}</p>
      ) : (
        <ul className="work-findings">
          {shown.value.findings.map((f) => (
            <li key={f.uid} data-must-fix={f.must_fix || undefined}>
              {f.must_fix && (
                <strong>
                  <Explained text={EXPLAIN.work.mustFix}>must-fix</Explained>{" "}
                </strong>
              )}
              {f.title}{" "}
              <span className="muted">
                · <Explained text={EXPLAIN.work.findingStatus}>{f.status ?? "open"}</Explained>
              </span>
            </li>
          ))}
        </ul>
      )}
      {(hold.waits_on ?? []).length > 0 && (
        <>
          <h4>Waits on</h4>
          <ul className="work-findings">
            {(hold.waits_on ?? []).map((t) => (
              <li key={t.uid}>{t.title}</li>
            ))}
          </ul>
        </>
      )}
      {(hold.blocks ?? []).length > 0 && (
        <>
          <h4>
            <Explained text={EXPLAIN.work.holdsUp}>Holds up</Explained>
          </h4>
          <ul className="work-findings">
            {(hold.blocks ?? []).map((t) => (
              <li key={t.uid}>{t.title}</li>
            ))}
          </ul>
        </>
      )}
    </aside>
  );
}

/**
 * What the repository says of `names`, read by main through the host jkb (`window.jkb.code.branches`):
 * asked again whenever the card changes (main spawns only when a ref moved) and with `refresh` on the
 * page's Refresh. `undefined` until the first answer.
 */
function useBranchRead(root: string | undefined, names: readonly string[], refresh: number, card: SessionCard | undefined): BranchRead | undefined {
  const [read, setRead] = useState<{ readonly key: string; readonly read: BranchRead } | undefined>(undefined);
  const askedRefresh = useRef(refresh);
  const key = `${root ?? ""}\u0000${names.join("\u0000")}`;
  useEffect(() => {
    if (root === undefined) {
      setRead({ key, read: { ok: false, why: "this session's checkout could not be found, so its branches were not read" } });
      return;
    }
    if (names.length === 0) {
      setRead({ key, read: { ok: true, facts: [], trunk: null } });
      return;
    }
    const again = askedRefresh.current !== refresh;
    askedRefresh.current = refresh;
    let live = true;
    void window.jkb.code.branches(root, names, again).then((r) => {
      if (!live) return;
      if (!r.ok) setRead({ key, read: { ok: false, why: r.error } });
      else if (r.value.state === "read") setRead({ key, read: { ok: true, facts: r.value.branches, trunk: r.value.trunk?.name ?? null } });
      else setRead({ key, read: { ok: false, why: r.value.state === "error" ? r.value.message : "the checkout is in no repository" } });
    });
    return () => {
      live = false;
    };
    // The card is a dependency on purpose: a database write redraws it, and main answers from its
    // cache unless a ref moved.
  }, [key, refresh, card]);
  return read?.key === key ? read.read : undefined;
}

/** A pull request as a heading names it, with what its state means. */
function PrWords({ branch }: { readonly branch: StagingBranch }): React.JSX.Element {
  if (branch.pr !== null) {
    const state = branch.pr.state === "unknown" ? "" : ` ${branch.pr.state}`;
    return <Explained text={EXPLAIN.work.prState(branch.pr.state)}>{`PR #${branch.pr.number}${state}`}</Explained>;
  }
  if (branch.prReason !== null) return <Explained text={EXPLAIN.work.prUnknown(branch.prReason)}>pull request not known</Explained>;
  return <Explained text={EXPLAIN.work.noPr}>no pull request yet</Explained>;
}

/** A run request as one line: what it does, in words when a grammar knows it. */
function requestWords(v: ExecView): string {
  return describeArgv(v.argv)?.text ?? v.argv.join(" ");
}

/** One open, new, closed or unknown staging branch: its state, what is pending on it, what lands on it next. */
function BranchSection({
  branch: b,
  trunk,
  fold,
  selected,
  onOpen,
  onRequest,
  going,
  now,
}: {
  readonly branch: StagingBranch;
  readonly trunk: string;
  readonly fold: "none" | "closed" | "open";
  readonly selected: string | undefined;
  readonly onOpen: (uid: string) => void;
  readonly onRequest: ((id: string) => void) | undefined;
  readonly going: Going;
  readonly now: number;
}): React.JSX.Element {
  const slated = BUCKETS.filter((k) => b.slated[k].length > 0);
  const pending = b.pending.landing !== null || b.pending.requests.length > 0 || b.pending.pushDue;
  return (
    <section className="work-landing work-staging" aria-label={`Staging branch ${b.name}`} data-state={b.state}>
      <h3 className="work-landing-head">
        <Explained text={EXPLAIN.work.staging}>Staging branch</Explained> <code>{b.name}</code>
        {b.checkout && (
          <span className="muted">
            {" · "}
            <Explained text={EXPLAIN.work.checkout}>this checkout</Explained>
          </span>
        )}
      </h3>
      <p className="work-staging-state">
        {b.state === "open" ? (
          <>
            <Explained text={EXPLAIN.work.state("open")}>open</Explained>
            {" · "}
            <Explained text={EXPLAIN.work.ahead}>
              {b.ahead === null ? `how far ahead of ${trunk} is not known` : `${b.ahead} ${b.ahead === 1 ? "commit" : "commits"} not in ${trunk} yet`}
            </Explained>
            {b.unpushed !== null && b.unpushed > 0 && (
              <>
                {" · "}
                <Explained text={EXPLAIN.work.unpushed}>{`${b.unpushed} not pushed`}</Explained>
              </>
            )}
          </>
        ) : (
          <Explained text={EXPLAIN.work.state(b.state)}>{stagingStateWords(b, trunk)}</Explained>
        )}
        {" · "}
        <PrWords branch={b} />
        {b.reason !== null && <span className="muted">{` (${b.reason})`}</span>}
      </p>
      {pending && (
        <ul className="work-pending" aria-label={`Pending on ${b.name}`}>
          {b.pending.landing !== null && (
            <li>
              <Explained text={EXPLAIN.work.pendingLanding}>{b.pending.landing.state === "running" ? "landing now" : "landing queued"}</Explained>
              <span className="muted">{` · ${b.pending.landing.land?.branch ?? b.pending.landing.id}`}</span>
            </li>
          )}
          {b.pending.requests.map((v) => (
            <li key={v.id}>
              <Explained text={EXPLAIN.work.pendingRequest}>waiting on you</Explained>
              {": "}
              {onRequest === undefined ? (
                requestWords(v)
              ) : (
                <button type="button" className="link" onClick={() => onRequest(v.id)}>
                  {requestWords(v)}
                </button>
              )}
            </li>
          ))}
          {b.pending.pushDue && (
            <li>
              <Explained text={EXPLAIN.work.pushDue}>a push is still to do</Explained>
            </li>
          )}
        </ul>
      )}
      {slated.length > 0 && (
        <p className="muted work-slated-head">
          <Explained text={EXPLAIN.work.slated}>Lands next, in order</Explained>
        </p>
      )}
      {slated.map((k) => (
        <div key={k} className="work-bucket" data-bucket={k}>
          <h4 className="work-bucket-head">
            <Explained text={EXPLAIN.work.bucket(k)}>{BUCKET_WORDS[k]}</Explained>
          </h4>
          {k === "landable" ? (
            <ol className="work-landables" aria-label={`Ready to land on ${b.name}, in order`}>
              {b.landables.map((l) => (
                <li key={l.group.key} className="work-landable" data-reason={l.reason.kind}>
                  <p className="work-landable-head">
                    <Explained text={EXPLAIN.work.position} className="work-landable-position">{`${l.position}.`}</Explained>{" "}
                    <ReasonView reason={l.reason} now={now} onGo={going.onGo} />
                  </p>
                  <Group group={l.group} onto={b.name} selected={selected} onOpen={onOpen} going={going} />
                </li>
              ))}
            </ol>
          ) : (
            b.slated[k].map((g) => <Group key={g.key} group={g} onto={b.name} selected={selected} onOpen={onOpen} going={going} />)
          )}
        </div>
      ))}
      {fold !== "none" && (
        <div className="work-landed">
          <FinishedRows rows={b.finished} onOpen={onOpen} open={fold === "open"} selected={selected} />
        </div>
      )}
    </section>
  );
}

/**
 * The offer: record the obvious staging branch as where these groups' tasks land (`task.land_target`),
 * the others choosable. The operator's action: it claims and starts nothing.
 */
function Offer({ offer, groups }: { readonly offer: LandTargetOffer | null; readonly groups: readonly WorkGroup[] }): React.JSX.Element {
  const [pick, setPick] = useState<string | undefined>(undefined);
  const [state, setState] = useState<{ readonly busy: boolean; readonly error?: string }>({ busy: false });
  if (offer === null) {
    return (
      <p className="muted work-offer">
        <Explained text={EXPLAIN.work.noOffer}>No open staging branch to offer</Explained>
      </p>
    );
  }
  const choices = [offer.onto, ...offer.others];
  const onto = pick !== undefined && choices.includes(pick) ? pick : offer.onto;
  const uids = offerTasks(groups);
  const take = async (): Promise<void> => {
    setState({ busy: true });
    for (const uid of uids) {
      const r = decodeLandTargetSet(await window.jkb.op(taskLandTargetOp(uid, onto)));
      if (!r.ok) {
        setState({ busy: false, error: r.error.message });
        return;
      }
    }
    setState({ busy: false });
  };
  return (
    <div className="work-offer">
      <Explained text={EXPLAIN.work.offer}>Land these on</Explained>{" "}
      {choices.length > 1 ? (
        <select aria-label="Staging branch to land on" value={onto} onChange={(e) => setPick(e.target.value)} disabled={state.busy}>
          {choices.map((c) => (
            <option key={c} value={c}>
              {c}
            </option>
          ))}
        </select>
      ) : (
        <code>{onto}</code>
      )}{" "}
      <button type="button" className="bar-button" disabled={state.busy || uids.length === 0} onClick={() => void take()}>
        {uids.length === 1 ? "Set for 1 task" : `Set for ${uids.length} tasks`}
      </button>
      {state.error !== undefined && <span className="error">{` ${state.error}`}</span>}
    </div>
  );
}

/** The merged and gone staging branches: one line each with how its tasks ended, each opening to its rows. */
function History({
  frame,
  trunk,
  revealed,
  selected,
  onOpen,
}: {
  readonly frame: StagingFrame;
  readonly trunk: string;
  readonly revealed: string | undefined;
  readonly selected: string | undefined;
  readonly onOpen: (uid: string) => void;
}): React.JSX.Element {
  const open = revealed !== undefined && frame.history.some((b) => b.finished.some((r) => r.uid === revealed));
  return (
    <details className="work-history" open={open || undefined}>
      <summary>
        <Explained text={EXPLAIN.work.history}>{frame.history.length === 1 ? "1 finished staging branch" : `${frame.history.length} finished staging branches`}</Explained>
      </summary>
      <ul className="work-history-rows" aria-label="Finished staging branches">
        {frame.history.map((b) => (
          <li key={b.name} className="work-history-row">
            <code>{b.name}</code>
            <span className="muted">
              {" · "}
              <Explained text={EXPLAIN.work.state(b.state)}>{stagingStateWords(b, trunk)}</Explained>
              {b.pr !== null && ` · PR #${b.pr.number}`}
              {b.checkout && " · this checkout"}
              {` · ${historyWords(b)}`}
            </span>
            <FinishedRows rows={b.finished} onOpen={onOpen} open={revealed !== undefined && b.finished.some((r) => r.uid === revealed)} selected={selected} />
          </li>
        ))}
      </ul>
    </details>
  );
}

/**
 * The Work sub-tab, full page (the Sessions tab design, "A session is a page of sub-tabs", and the Work
 * tab design): the session's staging branches as the frame — each open one with its state as the
 * repository and GitHub tell it, what is pending on it, and what lands on it next in landing order;
 * then open work whose target merged or went away, and work with no target, each with the offer of
 * where to land it; then one history fold of the merged and gone branches; then earlier work.
 * Finished work follows the saved "Show finished" choice (`finished.ts`): off, a branch's finished
 * fold is not drawn; on, it is, closed. A jump to a finished task draws its fold open, until another
 * task is selected or the button is pressed. Clicking a task opens its detail beside the tree.
 */
export function WorkPage({
  card,
  root,
  requests = [],
  refresh = 0,
  onRequest,
  read: given,
  selected,
  onSelect,
  onDesign,
  onDecide,
  onTimeline,
  landings,
  floor,
}: {
  readonly card: SessionCard | undefined;
  /** What the repository said, given rather than read through main: a render with no window. */
  readonly read?: BranchRead;
  /** The session's checkout (its top), as main read it: where its branches are read. */
  readonly root?: string | undefined;
  /** The session's open run requests and landings: what is pending on each branch. */
  readonly requests?: readonly ExecView[];
  /** Bumped by the page's Refresh: the branches are read again. */
  readonly refresh?: number;
  /** Open a run request for review. */
  readonly onRequest?: (id: string) => void;
  /** The task whose detail is open. */
  readonly selected: string | undefined;
  /** Open a task's detail: a jump through navigation.ts, recorded for *Back*. */
  readonly onSelect: (uid: string) => void;
  /** Open a task in its design (a jump: it leaves the tab). */
  readonly onDesign: (uid: string) => void;
  /** Open a task's design waiting on your approval in its own tab of the session. */
  readonly onDecide?: (uid: string, title: string) => void;
  /** Show a task's timeline in the History sub-tab. */
  readonly onTimeline: (uid: string) => void;
  /** Every open landing of the repository, any session's: who holds its one landing slot. */
  readonly landings?: readonly ExecView[];
  /** The session's floor, given rather than read through main: a render with no window. */
  readonly floor?: Floor;
}): React.JSX.Element {
  const [show, setShow] = useShowFinished();
  // The floor first, where the window can read it; "Everything as a list" keeps the tree as it was.
  const [asList, setAsList] = useState<boolean>(floor === undefined && (typeof window === "undefined" || window.jkb?.floor === undefined));
  // A row a link went to, highlighted for a moment.
  const [flash, setFlash] = useState<string | undefined>(undefined);
  const tree = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (flash === undefined) return;
    const t = setTimeout(() => setFlash(undefined), 1600);
    return () => clearTimeout(t);
  }, [flash]);
  // Whether the selected task's reveal still stands: a press drops it for this selection, and a new
  // selection or session starts it again (adjusted while rendering, so no frame draws the old one).
  const key = revealKey(card?.summary.session, selected);
  const [kept, setKept] = useState<RevealState>({ key, dropped: false });
  const reveal = followSelection(kept, key);
  if (reveal !== kept) setKept(reveal);
  const names = card === undefined || given !== undefined ? [] : readBranches(card);
  const fetched = useBranchRead(root, names, refresh, card);
  const read = given ?? fetched;
  if (card === undefined) return <p className="muted plan-hint">Reading this session&apos;s work…</p>;
  const now = Date.now();
  const frame = stagingFrame(card, read, requests, landings ?? requests, now);
  // A task a row names: its row when the tree draws it (scrolled to, and highlighted), else its detail.
  const going: Going = {
    onGo: (uid) => {
      const row = tree.current?.querySelector(`[data-task="${CSS.escape(uid)}"]`);
      if (row instanceof HTMLElement) {
        row.scrollIntoView({ block: "center", behavior: "smooth" });
        setFlash(uid);
      } else onSelect(uid);
    },
    flash,
    onTimeline,
  };
  const trunk = read?.ok === true ? (read.trunk ?? "main") : "main";
  // What "Show finished" holds back: the finished folds of current branches and of untargeted work.
  // The history is a fold of its own, always drawn: a merged branch is history, never hidden work.
  const finishedRows = [...frame.open.flatMap((b) => b.finished), ...frame.untargeted.finished];
  const revealed = revealOf(reveal, selected);
  const drawn = visibleBranches(frame, show, revealed);
  const foldOf = (rows: readonly FinishedRow[]): "none" | "closed" | "open" => {
    if (rows.length === 0) return "none";
    if (revealed !== undefined && rows.some((r) => r.uid === revealed)) return "open";
    return show ? "closed" : "none";
  };
  const earlier = earlierHolds(card).map((h) => taskRow(h, card.agents));
  // The selected task: a hold, else a task a hold names (what it waits on or holds up).
  const held =
    selected === undefined
      ? undefined
      : (card.holds.find((h) => h.uid === selected) ?? card.holds.flatMap((h) => [...h.waits_on, ...(h.blocks ?? [])]).find((t) => t.uid === selected));
  const empty = frame.open.length === 0 && frame.stranded.length === 0 && frame.untargeted.groups.length === 0 && frame.untargeted.finished.length === 0 && frame.history.length === 0;
  const viewSwitch = (
    <p className="work-view-switch" role="group" aria-label="How to show this session's work">
      <button type="button" className="bar-button" aria-pressed={!asList} data-active={!asList || undefined} onClick={() => setAsList(false)} aria-description={EXPLAIN.floor.floorView}>
        Floor
      </button>
      <button type="button" className="bar-button" aria-pressed={asList} data-active={asList || undefined} onClick={() => setAsList(true)} aria-description={EXPLAIN.floor.list}>
        Everything as a list
      </button>
    </p>
  );
  if (!asList)
    return (
      <div className="work-page" data-detail={held !== undefined || undefined}>
        <div className="work-tree" ref={tree}>
          {viewSwitch}
          <WorkFloor
            ask={{ session: card.summary.session }}
            {...(floor === undefined ? {} : { given: floor })}
            onOpen={onSelect}
            emptyText="None of this session's work is open in a lane: it holds no task, and none of its agents is on one."
          />
        </div>
        {held !== undefined && <TaskDetailView key={held.uid} hold={held} onDesign={onDesign} onDecide={onDecide} onTimeline={onTimeline} />}
      </div>
    );
  return (
    <div className="work-page" data-detail={held !== undefined || undefined}>
      <div className="work-tree" ref={tree}>
        {(floor !== undefined || (typeof window !== "undefined" && window.jkb?.floor !== undefined)) && viewSwitch}
        {(finishedRows.length > 0 || show) && (
          <p className="work-finished-bar">
            <ShowFinishedButton
              view="work"
              shown={show}
              held={{ tasks: finishedRows.length, branches: frame.open.length - drawn.length }}
              onChange={(on) => {
                setKept(dropReveal(reveal));
                setShow(on);
              }}
            />
          </p>
        )}
        {empty && <p className="muted plan-hint">This session has claimed no task, and none of its agents works on one.</p>}
        {drawn.map((b) => (
          <BranchSection key={b.name} branch={b} trunk={trunk} fold={foldOf(b.finished)} selected={selected} onOpen={onSelect} onRequest={onRequest} going={going} now={now} />
        ))}
        {frame.stranded.map((s) => (
          <section key={`stranded:${s.branch.name}`} className="work-landing" aria-label={`Set to land on ${s.branch.name}`}>
            <h3 className="work-landing-head">
              <Explained text={EXPLAIN.work.stranded(s.branch.state)}>Set to land on</Explained> <code>{s.branch.name}</code>
              <span className="muted"> · {stagingStateWords(s.branch, trunk)}</span>
            </h3>
            <Offer offer={s.offer} groups={s.groups} />
            {s.groups.map((g) => (
              <Group key={g.key} group={g} onto={s.branch.name} selected={selected} onOpen={onSelect} going={going} />
            ))}
          </section>
        ))}
        {(frame.untargeted.groups.length > 0 || foldOf(frame.untargeted.finished) !== "none") && (
          <section className="work-landing" aria-label="No land target">
            <h3 className="work-landing-head">
              <Explained text={EXPLAIN.work.untargeted}>No branch to land on yet</Explained>
            </h3>
            {frame.untargeted.groups.length > 0 && <Offer offer={frame.untargeted.offer} groups={frame.untargeted.groups} />}
            {frame.untargeted.groups.map((g) => (
              <Group key={g.key} group={g} onto={null} selected={selected} onOpen={onSelect} going={going} />
            ))}
            {foldOf(frame.untargeted.finished) !== "none" && (
              <div className="work-landed">
                <FinishedRows rows={frame.untargeted.finished} onOpen={onSelect} open={foldOf(frame.untargeted.finished) === "open"} selected={selected} />
              </div>
            )}
          </section>
        )}
        {frame.history.length > 0 && <History frame={frame} trunk={trunk} revealed={revealed} selected={selected} onOpen={onSelect} />}
        {earlier.length > 0 && (
          <details className="work-earlier">
            <summary>
              <Explained text={EXPLAIN.work.earlier}>{earlier.length} earlier, not held now</Explained>
            </summary>
            <ul className="task-rows" aria-label="Earlier work, not held now">
              {earlier.map((r) => (
                <TaskRowView key={r.uid} row={r} selected={selected === r.uid} onOpen={onSelect} onGo={going.onGo} flash={flash === r.uid} land />
              ))}
            </ul>
          </details>
        )}
        {!empty && (
          <p className="muted work-legend">
            <Explained text={EXPLAIN.work.glyph}>● claimed · ○ an agent&apos;s</Explained> ·{" "}
            <Explained text={EXPLAIN.work.you}>waiting on you</Explained>
          </p>
        )}
      </div>
      {held !== undefined && <TaskDetailView key={held.uid} hold={held} onDesign={onDesign} onDecide={onDecide} onTimeline={onTimeline} />}
    </div>
  );
}
