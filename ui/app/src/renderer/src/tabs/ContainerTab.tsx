import { useCallback, useEffect, useRef, useState } from "react";

import {
  CONTAINER_ACTIONS,
  availability,
  findings,
  shortCommit,
  type ContainerAction,
  type ContainerStatus,
  type ImageStamp,
} from "@jkb/core";

import { NO_OUTPUT, appendOutput, plainOutput, runRow, type ContainerOutput, type ContainerRunView } from "../../../shared/containerRun";
import { EscapedPre } from "../executions/Escaped";
import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { liveCwds, loadHolders } from "../sessions/data";
import { mergeRecords, reattachPlan, recordAttached, tearsDown, type Attached } from "../sessions/reattach";
import { containerNeed, useContainerNeeds } from "../setup/containerNeeds";
import { useTerminals } from "../terminal/TerminalProvider";
import { ActionGate, hasEnded, runAction, withRunEvent } from "./containerRun";

type Loaded =
  | { readonly kind: "loading" }
  | { readonly kind: "loaded"; readonly value: ContainerStatus }
  | { readonly kind: "failed"; readonly message: string };

/** An image id as the tab shows it: docker's short form. */
function shortId(id: string): string {
  return id.replace(/^sha256:/, "").slice(0, 12);
}

/** When, as the operator's locale reads it; the stored value is the element's `dateTime`. */
function When({ at }: { readonly at: string | null }): React.JSX.Element {
  if (at === null) {
    return (
      <Explained text={EXPLAIN.container.stamped}>
        <span className="muted">not stamped</span>
      </Explained>
    );
  }
  const t = new Date(at);
  return <time dateTime={at}>{Number.isNaN(t.getTime()) ? at : t.toLocaleString()}</time>;
}

/** What an image says about itself: the labels the kit's build stamps (D53.8). */
function Stamp({ image }: { readonly image: ImageStamp | null }): React.JSX.Element {
  if (image === null) return <p className="muted plan-hint">none</p>;
  return (
    <dl className="container-facts">
      <dt>
        <Explained text={EXPLAIN.container.imageId(image.id)}>Image</Explained>
      </dt>
      <dd>
        <Explained text={EXPLAIN.container.imageId(image.id)}>
          <code>{shortId(image.id)}</code>
        </Explained>
      </dd>
      <dt>Built</dt>
      <dd>
        <When at={image.builtAt} />
      </dd>
      <dt>
        <Explained text={EXPLAIN.container.source(image.sourceCommit)}>Source</Explained>
      </dt>
      <dd>
        <Explained text={EXPLAIN.container.source(image.sourceCommit)}>
          <code>{shortCommit(image.sourceCommit)}</code>
        </Explained>
        {image.sourceBranch !== null && <span className="muted"> on {image.sourceBranch}</span>}
      </dd>
    </dl>
  );
}

const DRIFT_TEXT: Record<string, string> = {
  same: "matches",
  differs: "differs",
  unrecorded: "not recorded",
  unknown: "unknown",
};

/**
 * The Container tab (D53.8): what the dev container is, and buttons over the INSTALLED KIT's
 * `run.sh` — never the checkout's. Each button is one `run.sh` flag, which main runs on the host,
 * headless, on the path run requests use (the integrated terminal design, "The drawer is gone: shells
 * have their own tab, and Container actions run headless"): each run is a status row with its exit
 * and duration, and *Output* opens its output on demand, live while it runs. No terminal opens and
 * the tab never switches on its own. Main finds the kit and builds the run, and the tab only names
 * the action. What the container is comes from `run.sh --status`: its state, the
 * image's `jkb.built-at`/`jkb.source-commit`/`jkb.source-branch` labels, and its drift from the
 * declaration, in run.sh's own words.
 *
 * Re-read on demand (the refresh button) and when a button's run ends: nothing announces a change
 * to the container, and D53.1 rules out a poll loop.
 */
export function ContainerTab(): React.JSX.Element {
  const terminals = useTerminals();
  const [status, setStatus] = useState<Loaded>({ kind: "loading" });
  const [notice, setNotice] = useState<string | undefined>(undefined);
  /** The run of a button's action, until it ends. */
  const [running, setRunning] = useState<{ readonly id: number; readonly action: ContainerAction } | undefined>(undefined);
  /** The runs' rows, newest first, as main's events move them. */
  const [runs, setRuns] = useState<readonly ContainerRunView[]>([]);
  /** The run whose *Output* is open. */
  const [output, setOutput] = useState<number | undefined>(undefined);
  /** One action at a time, taken on the click itself (`ActionGate`); `busy` redraws the buttons. */
  const gate = useRef(new ActionGate());
  const [busy, setBusy] = useState(false);
  const live = useRef(true);

  /** Read `--status`; resolves to what it said (`undefined` when it could not be read). */
  const load = useCallback(async (): Promise<ContainerStatus | undefined> => {
    setStatus((s) => (s.kind === "loaded" ? s : { kind: "loading" }));
    const answer = await window.jkb.container.status();
    if (!live.current) return undefined;
    setStatus(answer.ok ? { kind: "loaded", value: answer.value } : { kind: "failed", message: answer.error });
    return answer.ok ? answer.value : undefined;
  }, []);

  useEffect(() => {
    live.current = true;
    void load();
    return () => {
      live.current = false;
    };
  }, [load]);

  // The rows: every run main kept, then each start and end as main says it (`withRunEvent`).
  useEffect(() => {
    let on = true;
    const off = window.jkb.container.onEvent((event) => setRuns((rows) => withRunEvent(rows, event)));
    void window.jkb.container.runs().then(
      (kept) => {
        // Oldest first, so each goes on top and the newest ends up first; a row an event already
        // brought is replaced by main's word, which is no older.
        if (on) setRuns((rows) => [...kept].reverse().reduce((acc, run) => (acc.some((r) => r.id === run.id) ? acc : withRunEvent(acc, { kind: "run", run })), rows));
      },
      () => undefined,
    );
    return () => {
      on = false;
      off();
    };
  }, []);

  // A button's run has ended: read what it left.
  const ended = running !== undefined && hasEnded(runs, running.id);
  // Re-attach (D53.9): the app's own container sessions, recorded before a teardown, relaunched as
  // `claude --resume` in their terminals once the container runs again — after the run that tore it
  // down, or a later one (a Stop, then a Build), or on demand. Asked when a run ends, not on every
  // render, with the record and the terminals as they stand then (refs, so a closure is never stale).
  const [attached, setAttached] = useState<readonly Attached[]>([]);
  const attachedRef = useRef(attached);
  attachedRef.current = attached;
  const terminalsRef = useRef(terminals);
  terminalsRef.current = terminals;
  const reattach = useCallback((now: ContainerStatus | undefined): void => {
    const t = terminalsRef.current;
    const recorded = attachedRef.current;
    if (recorded.length === 0 || t.roots === undefined) return;
    const plan = reattachPlan(recorded, t.state.entries, now?.container?.state === "running", t.roots);
    if (plan === undefined) return;
    for (const step of plan) {
      if (step.kind === "relaunch" && !t.relaunch(step.key, step.spec)) t.open(step.spec, "pane", { focus: false });
      else if (step.kind === "open") t.open(step.spec, "pane", { focus: false });
    }
    setAttached([]);
  }, []);

  useEffect(() => {
    if (!ended) return;
    setRunning(undefined);
    gate.current.release();
    setBusy(false);
    void load().then(reattach);
  }, [ended, load, reattach]);

  const run = async (action: ContainerAction): Promise<void> => {
    setBusy(true);
    // Every run of an action comes through here, one at a time (`ActionGate`), and runs once: there
    // is no Restart that would re-run a Remove past its confirmation (review s8 round 1).
    const pending: { record?: ReturnType<typeof recordAttached> } = {};
    const started = await runAction(action, gate.current, {
      confirm: (message) => window.confirm(message),
      start: (a) => window.jkb.container.run(a),
      notice: setNotice,
      beforeRun: async (a) => {
        if (!tearsDown(a)) return;
        // Recorded before the run starts: where each session really runs is the registry's word (a
        // task's Play moves into its worktree after its terminal opened), read now while it is live.
        const holders = await loadHolders((r) => window.jkb.op(r), false);
        const cwds = holders.ok ? liveCwds(holders.value.holders) : new Map<string, string>();
        pending.record = recordAttached(terminalsRef.current.state.entries, (s) => cwds.get(s), holders.ok ? undefined : holders.error.message);
      },
    });
    if (started === undefined) {
      if (!gate.current.busy) setBusy(false);
      return;
    }
    // Kept only for a run main started: one it refused tears nothing down.
    if (pending.record !== undefined) {
      const { attached: kept, dropped } = pending.record;
      setAttached((older) => mergeRecords(older, kept));
      // Exactly what was not recorded, each with its reason: those sessions are not re-attached.
      if (dropped.length > 0) setNotice(`Not re-attached after this run: ${dropped.map((d) => `${d.title} (${d.why})`).join("; ")}.`);
    }
    if (started.endedAt !== null) {
      // It failed to start: its row says why, and nothing runs.
      setBusy(false);
      void load();
      return;
    }
    setRunning({ id: started.id, action });
  };

  const current = status.kind === "loaded" ? status.value : undefined;
  const said = current === undefined ? [] : findings(current);

  // Whether the container needs the operator, for Setup's dots: this tab is a section of Setup now,
  // so being on screen no longer says it (setup/containerNeeds.ts).
  const { report } = useContainerNeeds();
  useEffect(() => {
    report(containerNeed(current, runs));
  }, [current, runs, report]);

  return (
    <div className="container-tab">
      <header className="design-bar">
        <h1>Container</h1>
        {current !== undefined && (
          <span className="muted">
            <code>{current.name}</code> from image <code>{current.image}</code>
          </span>
        )}
        <span className="spacer" />
        {CONTAINER_ACTIONS.map((a) => {
          const can = availability(a.id, current);
          return (
            <button
              key={a.id}
              type="button"
              className="bar-button"
              data-action={a.id}
              data-ends={a.ends ? "true" : undefined}
              aria-description={EXPLAIN.container.action(a.summary, can.enabled ? undefined : (can.why ?? ""))}
              disabled={!can.enabled || running !== undefined || busy}
              onClick={() => void run(a.id)}
            >
              {running?.action === a.id ? `${a.label}…` : a.label}
            </button>
          );
        })}
        <Explained
          text={EXPLAIN.container.actions(
            CONTAINER_ACTIONS.map((a) => {
              const can = availability(a.id, current);
              return { label: a.label, summary: a.summary, why: can.enabled ? undefined : (can.why ?? "") };
            }),
          )}
        >
          <span className="muted">what these do</span>
        </Explained>
        <button type="button" className="bar-button" onClick={() => void load()} disabled={status.kind === "loading"}>
          Refresh
        </button>
      </header>
      {notice !== undefined && (
        <p className="design-notice" data-kind="failed" role="status">
          {notice}
          <span className="spacer" />
          <button type="button" className="bar-button" onClick={() => setNotice(undefined)} aria-label="Dismiss">
            ×
          </button>
        </p>
      )}
      {attached.length > 0 && running === undefined && (
        <p className="design-notice" role="status" data-kind="reattach">
          {attached.length === 1 ? "1 session" : `${attached.length} sessions`} this app ran in the container will be
          resumed in {attached.length === 1 ? "its terminal" : "their terminals"} when the container runs again.
          <span className="spacer" />
          <button type="button" className="bar-button" onClick={() => void load().then(reattach)} disabled={status.kind === "loading"}>
            Re-attach now
          </button>
          <button type="button" className="bar-button" onClick={() => setAttached([])}>
            Forget
          </button>
        </p>
      )}
      {runs.length > 0 && <RunRows runs={runs} onOutput={setOutput} />}
      {output !== undefined && (
        <RunOutput key={output} run={runs.find((r) => r.id === output)} id={output} onClose={() => setOutput(undefined)} />
      )}
      <div className="container-body">
        {status.kind === "loading" ? (
          <p className="muted plan-hint">Asking the kit's run.sh…</p>
        ) : status.kind === "failed" ? (
          <p className="container-error" role="status">
            {status.message}
          </p>
        ) : (
          <>
            <ul className="container-findings" aria-label="Standing">
              {said.map((f) => (
                <li key={f.text} data-level={f.level}>
                  {f.text}
                </li>
              ))}
            </ul>
            {current !== undefined && current.docker === "reachable" && (
              <div className="container-grid">
                <section aria-label="The container">
                  <h2>Container</h2>
                  {current.container === null ? (
                    <p className="muted plan-hint">none</p>
                  ) : (
                    <>
                      <dl className="container-facts">
                        <dt>
                          <Explained text={EXPLAIN.container.state}>State</Explained>
                        </dt>
                        <dd>{current.container.state}</dd>
                        <dt>
                          <Explained text={EXPLAIN.container.args(current.container.argsHash, current.wantArgsHash)}>Start settings</Explained>
                        </dt>
                        <dd data-drift={current.drift.args ?? undefined}>
                          {DRIFT_TEXT[current.drift.args ?? "unknown"]}
                          <span className="muted">
                            {" "}
                            (
                            <Explained text={EXPLAIN.container.args(current.container.argsHash, current.wantArgsHash)}>
                              <code>{current.container.argsHash?.slice(0, 12) ?? "none"}</code> vs <code>{current.wantArgsHash.slice(0, 12)}</code>
                            </Explained>
                            )
                          </span>
                        </dd>
                        <dt>
                          <Explained text={EXPLAIN.container.image}>Image</Explained>
                        </dt>
                        <dd data-drift={current.drift.image ?? undefined}>{DRIFT_TEXT[current.drift.image ?? "unknown"]} the tag</dd>
                      </dl>
                      <h3>Its image</h3>
                      <Stamp image={current.container.image} />
                    </>
                  )}
                </section>
                <section aria-label="The image on disk">
                  <h2>
                    Image <code>{current.image}</code>
                  </h2>
                  <Stamp image={current.imageOnDisk} />
                </section>
                <section aria-label="The kit">
                  <h2>
                    <Explained text={EXPLAIN.container.kit}>Kit</Explained>
                  </h2>
                  <dl className="container-facts">
                    <dt>Kit</dt>
                    <dd>
                      <code>{current.kit ?? "none"}</code>
                    </dd>
                    <dt>Checkout</dt>
                    <dd>
                      <code>{current.checkout ?? "none"}</code>
                    </dd>
                    <dt>
                      <Explained text={EXPLAIN.container.kitChanged}>Changed since</Explained>
                    </dt>
                    <dd>{current.kitChanged.length === 0 ? "nothing" : current.kitChanged.join(", ")}</dd>
                  </dl>
                </section>
              </div>
            )}
          </>
        )}
      </div>
    </div>
  );
}

/** A clock that moves each second while `on`: a running row's duration. */
function useTicking(on: boolean): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!on) return;
    setNow(Date.now());
    const t = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(t);
  }, [on]);
  return now;
}

/** The runs' status rows, newest first: the action, its state and duration (`runRow`), and *Output*. */
function RunRows({ runs, onOutput }: { readonly runs: readonly ContainerRunView[]; readonly onOutput: (id: number) => void }): React.JSX.Element {
  const now = useTicking(runs.some((r) => r.endedAt === null));
  return (
    <ul className="container-runs" aria-label="Runs">
      {runs.map((r) => {
        const row = runRow(r, now);
        return (
          <li key={r.id} data-state={row.state}>
            <span className="run-label">{r.label}</span>
            <span className="run-state" data-alert={row.state === "failed" || undefined}>
              <Explained text={EXPLAIN.container.runState}>{row.text}</Explained>
            </span>
            <time className="muted" dateTime={new Date(r.startedAt).toISOString()}>
              {new Date(r.startedAt).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}
            </time>
            <span className="spacer" />
            {r.endedAt === null && (
              <button
                type="button"
                className="bar-button"
                disabled={r.stopped}
                aria-description={EXPLAIN.container.stop}
                onClick={() => void window.jkb.container.stop(r.id)}
              >
                {r.stopped ? "Stopping…" : "Stop"}
              </button>
            )}
            {r.error === null && (
              <button type="button" className="bar-button" onClick={() => onOutput(r.id)}>
                Output
              </button>
            )}
          </li>
        );
      })}
    </ul>
  );
}

/**
 * A run's output, on demand: what main kept, then followed live while the run writes
 * (`appendOutput`, which keeps a chunk the snapshot already held from being added twice).
 */
function RunOutput({ id, run, onClose }: { readonly id: number; readonly run: ContainerRunView | undefined; readonly onClose: () => void }): React.JSX.Element {
  const [output, setOutput] = useState<ContainerOutput>(NO_OUTPUT);
  const [problem, setProblem] = useState<string | undefined>(undefined);
  const [copied, setCopied] = useState(false);
  useEffect(() => {
    let on = true;
    // Heard from before the snapshot is asked for, so nothing written in between is lost.
    const off = window.jkb.container.onEvent((event) => {
      if (event.kind === "output" && event.id === id) setOutput((o) => appendOutput(o, event.from, event.data));
    });
    void window.jkb.container.output(id).then(
      (answer) => {
        if (!on) return;
        if (!answer.ok) setProblem(answer.error);
        // The snapshot is the base; what arrived before it is in it, and what is past it is kept.
        else setOutput((heard) => appendOutput(answer.value, heard.end - heard.text.length, heard.text));
      },
      (e: unknown) => on && setProblem(e instanceof Error ? e.message : String(e)),
    );
    return () => {
      on = false;
      off();
    };
  }, [id]);
  useEffect(() => {
    const onKey = (e: KeyboardEvent): void => {
      if (e.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [onClose]);
  const shown = plainOutput(output.text);
  const row = run === undefined ? undefined : runRow(run, Date.now());
  return (
    <div className="container-output" role="dialog" aria-label={`Output of ${run?.label ?? "the run"}`}>
      <header className="overlay-head">
        <strong>{run?.label ?? "Run"}</strong>
        {row !== undefined && (
          <span className="history-status" data-alert={row.state === "failed" || undefined}>
            {row.text}
          </span>
        )}
        <span className="spacer" />
        <button
          type="button"
          className="bar-button"
          onClick={() =>
            void navigator.clipboard.writeText(shown).then(
              () => setCopied(true),
              () => setProblem("the clipboard refused the copy"),
            )
          }
        >
          {copied ? "Copied" : "Copy"}
        </button>
        <button type="button" className="bar-button" onClick={onClose} aria-label="Close the output">
          ×
        </button>
      </header>
      <div className="overlay-body">
        {problem !== undefined && <p className="request-said">{problem}</p>}
        {output.truncated && <p className="request-banner">Only the last 256 KiB of its output are kept.</p>}
        {shown === "" ? <p className="muted">{run?.endedAt === null ? "Waiting for output…" : "No output."}</p> : <EscapedPre text={shown} />}
      </div>
    </div>
  );
}
