//! Execute from the Tasks tab, and its in-flight refusal shown in place. Execute is the Design tab's
//! *Play*: a Claude session on a plan, on one of its steps, or on a task in its own checkout. jkb
//! refuses it in the op (`design.prompt` answers `in_flight`) when any of that work is being worked
//! on or held by a live session; the refusal is drawn under the row that asked, naming who is on what,
//! with "Open that session", "Send to that session", and the two explicit opt-ins jkb accepts only
//! while they still match the facts: start only the waiting tasks, and take over from ended sessions.

import { useCallback, useRef, useState } from "react";

import { decodePlanList, planOps, type ExecuteOpts, type InFlight } from "@jkb/core";

import { EXPLAIN } from "../explain";
import { pinThenPrompt, planTarget, playPlanSpec, playTaskSpec, taskTarget, type PlayTarget } from "../design/play";
import { useNavigation } from "../navigation";
import { useTerminals } from "../terminal/TerminalProvider";
import { inFlightView, launchStarted, whileHeld } from "./inFlight";
import { SendTo, type SendWork } from "./SendPicker";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

/** What an Execute starts. */
export type ExecTarget =
  | { readonly kind: "plan"; readonly design: string; readonly plan: string; readonly repo: string }
  | { readonly kind: "step"; readonly design: string; readonly plan: string; readonly step: string; readonly repo: string }
  | { readonly kind: "task"; readonly design: string; readonly uid: string; readonly repo: string };

/** The uid a target's refusal is drawn under. */
export const targetKey = (t: ExecTarget): string => (t.kind === "plan" ? t.plan : t.kind === "step" ? t.step : t.uid);

/** A refusal on screen: the target that asked, jkb's words and detail, and the tasks' titles. */
export interface Refusal {
  readonly target: ExecTarget;
  readonly message: string;
  readonly detail: InFlight;
  readonly titles: ReadonlyMap<string, string>;
}

/** A step's *Play* target: its tasks. */
function stepTarget(design: string, plan: string, step: string): PlayTarget {
  return {
    design,
    what: step,
    tasks: (list) => list.plans.find((p) => p.uid === plan)?.steps.find((s) => s.uid === step)?.tasks,
  };
}

/** Narrow a target's pins to the tasks an opt-in starts, so nothing else is pinned. */
function narrowed(target: PlayTarget, only: readonly string[] | undefined): PlayTarget {
  if (only === undefined) return target;
  return { ...target, tasks: (list) => target.tasks(list)?.filter((t) => only.includes(t.uid)) };
}

/** Execute, and the refusal it last drew. `strategy` is the Strategy picker's pick. */
export function useExecute(strategy: string | undefined, setNotice: (n: string | undefined) => void) {
  const terminals = useTerminals();
  const [busy, setBusy] = useState(false);
  // Set from the click itself, before `busy` re-renders the button disabled: a second click in the
  // same window is dropped, never a second session.
  const running = useRef(false);
  const [refusal, setRefusal] = useState<Refusal | undefined>(undefined);
  // Send to's picker, open under the row (by its key) that asked.
  const [sendOpen, setSendOpen] = useState<{ readonly key: string; readonly work: SendWork } | undefined>(undefined);

  const execute = useCallback(
    async (target: ExecTarget, opts?: ExecuteOpts) => {
      const roots = terminals.roots;
      if (roots === undefined) {
        setNotice("The terminal is not ready yet.");
        return;
      }
      await whileHeld(running, async () => {
        setBusy(true);
        setNotice(undefined);
        setRefusal(undefined);
        try {
          const only = opts?.onlyWaiting === true && refusal !== undefined ? [...refusal.detail.waiting, ...(opts.takeOver ?? [])] : undefined;
          const [playTarget, request] =
            target.kind === "plan"
              ? [planTarget(target.design, target.plan), planOps.play(target.plan, strategy, opts)]
              : target.kind === "step"
                ? [stepTarget(target.design, target.plan, target.step), planOps.playStep(target.step, strategy, opts)]
                : [taskTarget(target.design, target.uid), planOps.playTask(target.uid, opts?.takeOver)];
          const answer = await pinThenPrompt(op, narrowed(playTarget, only), strategy, request);
          if (!answer.ok) {
            const detail = answer.error.code === "in_flight" ? answer.error.in_flight : undefined;
            if (detail === undefined) return setNotice(answer.error.message);
            // The titles of the tasks it names, from the design's listing: a uid alone says nothing.
            const listed = decodePlanList(await op(planOps.plans(target.design)));
            const titles = new Map<string, string>();
            if (listed.ok) {
              for (const t of [...listed.value.plans.flatMap((p) => p.steps.flatMap((s) => s.tasks)), ...listed.value.tasks]) titles.set(t.uid, t.title);
              // A session's row is under the plan it was launched on.
              for (const p of listed.value.plans) titles.set(p.uid, p.title);
            }
            setRefusal({ target, message: answer.error.message, detail, titles });
            return;
          }
          const spec = target.kind === "task" ? playTaskSpec : playPlanSpec;
          const session = crypto.randomUUID();
          terminals.open(spec(answer.value, target.design, target.repo, roots, session), "pane");
          // Execute stays disabled until the launched session reads live (or ended): only then does
          // jkb refuse a second Execute on this work. This covers this window only; another window
          // or the CLI in that gap is not (`launchStarted`).
          await launchStarted(op, session);
        } finally {
          setBusy(false);
        }
      });
    },
    [terminals, strategy, setNotice, refusal],
  );

  const openSend = useCallback((key: string, work: SendWork) => {
    setRefusal(undefined);
    setSendOpen({ key, work });
  }, []);
  const closeSend = useCallback(
    (sent: string | undefined) => {
      setSendOpen(undefined);
      if (sent !== undefined) setNotice(sent);
    },
    [setNotice],
  );

  return { execute, busy, refusal, dismiss: () => setRefusal(undefined), sendOpen, openSend, closeSend };
}

/** Execute as `useExecute` gives it: start a target, and the refusal it last drew. */
export type Execution = ReturnType<typeof useExecute>;

/** The opt-in waiting for its confirm: which one, and the tasks it starts. */
type Confirm = { readonly kind: "waiting"; readonly takeOver: boolean } | { readonly kind: "take_over" };

/**
 * A refusal, drawn in place under the row whose Execute asked: who is on what, the sessions to open
 * or send the work to, and the opt-ins (each shown as the list of tasks it starts before it is sent).
 * `sendTo` is Send to's picker opened on that session; absent where Send to is not offered.
 */
export function InFlightNotice({
  refusal,
  busy,
  onExecute,
  onDismiss,
  sendTo,
}: {
  readonly refusal: Refusal;
  readonly busy: boolean;
  readonly onExecute: (target: ExecTarget, opts: ExecuteOpts) => void;
  readonly onDismiss: () => void;
  readonly sendTo?: (session: string, target: ExecTarget) => void;
}): React.JSX.Element {
  const nav = useNavigation();
  const [confirm, setConfirm] = useState<Confirm | undefined>(undefined);
  const v = inFlightView(refusal.detail);
  const title = (uid: string): string => refusal.titles.get(uid) ?? uid;
  const canNarrow = refusal.target.kind !== "task";
  const starts =
    confirm === undefined ? [] : confirm.kind === "take_over" ? v.ended : confirm.takeOver ? [...v.waiting, ...v.ended] : v.waiting;
  return (
    <div className="queue-notice in-flight" role="alert">
      <p>{EXPLAIN.execute.refused}</p>
      <ul className="in-flight-rows">
        {v.rows.map((r) => (
          <li key={`${r.uid}|${r.session ?? ""}`} data-ended={r.ended || undefined}>
            <span className="in-flight-title">{title(r.uid)}</span> <span className="muted">{r.words}</span>
          </li>
        ))}
      </ul>
      {confirm === undefined ? (
        <div className="in-flight-actions">
          {v.sessions.map((s) => (
            <span key={s.session} className="in-flight-session">
              <button
                type="button"
                className="bar-button"
                onClick={() => nav.openSession(s.session)}
                aria-description={EXPLAIN.execute.openSession(s.name)}
                data-morph={`session:${s.session}`}
              >
                Open session '{s.name}'
              </button>
              {sendTo !== undefined && (
                <button type="button" className="bar-button" onClick={() => sendTo(s.session, refusal.target)} aria-description={EXPLAIN.execute.sendTo(s.name)}>
                  Send to '{s.name}'
                </button>
              )}
            </span>
          ))}
          {canNarrow && v.waiting.length > 0 && (
            <button type="button" className="bar-button" disabled={busy} onClick={() => setConfirm({ kind: "waiting", takeOver: false })} aria-description={EXPLAIN.execute.onlyWaiting}>
              Start only the {v.waiting.length} waiting…
            </button>
          )}
          {v.takeOverStartsAll && (
            <button type="button" className="bar-button" disabled={busy} onClick={() => setConfirm({ kind: "take_over" })} aria-description={EXPLAIN.execute.takeOver}>
              Take over and start…
            </button>
          )}
          <span className="spacer" />
          <button type="button" className="bar-button" onClick={onDismiss} aria-label="Dismiss">
            ✕
          </button>
        </div>
      ) : (
        <div className="in-flight-confirm">
          <p>
            {confirm.kind === "take_over"
              ? EXPLAIN.execute.confirmTakeOver
              : v.launched.length > 0
                ? EXPLAIN.execute.confirmWaitingAlongside(v.launched.map((s) => s.name))
                : EXPLAIN.execute.confirmWaiting}
          </p>
          <ul>
            {starts.map((uid) => (
              <li key={uid}>
                {title(uid)}
                {v.ended.includes(uid) ? <span className="muted"> (taken over from an ended session)</span> : null}
              </li>
            ))}
          </ul>
          {confirm.kind === "waiting" && canNarrow && v.ended.length > 0 && (
            <label>
              <input type="checkbox" checked={confirm.takeOver} onChange={(e) => setConfirm({ kind: "waiting", takeOver: e.target.checked })} /> Also take over the {v.ended.length} held by ended sessions
            </label>
          )}
          <div className="in-flight-actions">
            <button
              type="button"
              className="bar-button play-button"
              disabled={busy || starts.length === 0}
              onClick={() =>
                onExecute(
                  refusal.target,
                  confirm.kind === "take_over" ? { takeOver: v.ended } : { onlyWaiting: true, takeOver: confirm.takeOver ? v.ended : [] },
                )
              }
            >
              ▶ Start {starts.length === 1 ? "it" : `these ${starts.length}`}
            </button>
            <button type="button" className="bar-button" onClick={() => setConfirm(undefined)}>
              Cancel
            </button>
          </div>
        </div>
      )}
    </div>
  );
}

/** A target as Send to sends it: its uid, in its repository. */
export function sendWorkOf(target: ExecTarget, what: string, session?: string): SendWork {
  return { targets: [targetKey(target)], what, repo: target.repo, ...(session === undefined ? {} : { session }) };
}

/**
 * What is drawn under a row: its in-flight refusal, or Send to's picker, when either was asked for
 * this row (`key`). `what` names the row's work in Send to's heading.
 */
export function RowNotices({ ex, rowKey, what }: { readonly ex: Execution; readonly rowKey: string; readonly what: string }): React.JSX.Element | null {
  if (ex.sendOpen !== undefined && ex.sendOpen.key === rowKey) return <SendTo work={ex.sendOpen.work} onDone={ex.closeSend} />;
  const r = ex.refusal;
  if (r === undefined || targetKey(r.target) !== rowKey) return null;
  return (
    <InFlightNotice
      refusal={r}
      busy={ex.busy}
      onExecute={(t, opts) => void ex.execute(t, opts)}
      onDismiss={ex.dismiss}
      sendTo={(session, target) => ex.openSend(rowKey, sendWorkOf(target, what, session))}
    />
  );
}
