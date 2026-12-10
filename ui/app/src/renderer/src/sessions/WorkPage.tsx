import { useEffect, useState } from "react";

import { decodeTaskDetail, planOps, type Hold, type SessionCard, type TaskDetail } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { PHASE_WORDS, landedLine, phaseBar, waitsOnWords, workTree, type PhaseBar, type TaskRow, type WorkGroup } from "./work";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

/** The five-step progress bar, from the strategy's phases. */
export function PhaseBarView({ bar }: { readonly bar: PhaseBar }): React.JSX.Element {
  return (
    <span className="phase-bar" aria-hidden="true">
      {bar.steps.map((s, i) => (
        <span key={s} className="phase-step" data-done={i < bar.done || undefined} data-current={i === bar.current || undefined} />
      ))}
    </span>
  );
}

/**
 * One task row, the anatomy of the approved header rows: the claim glyph, the title (a link: it opens
 * the task's detail beside the tree), the phase bar, the phase in plain words (the raw phase and the
 * strategy in its explanation), and on the right "waiting on you: <what>" in the alert colour, else
 * the agent on it with ← when it is in a tool call. A task a dependency blocks says what it waits on.
 */
export function TaskRowView({
  row,
  selected,
  onOpen,
}: {
  readonly row: TaskRow;
  readonly selected: boolean;
  readonly onOpen: (uid: string) => void;
}): React.JSX.Element {
  const waits = waitsOnWords(row);
  return (
    <li className="task-row" data-claimed={row.claimed ? "true" : "false"} data-selected={selected || undefined}>
      <span className="task-glyph" aria-label={row.claimed ? "claimed" : "worked by an agent"}>
        <Explained text={EXPLAIN.work.glyph} mark>
          {row.glyph}
        </Explained>
      </span>
      <button type="button" className="link task-title" onClick={() => onOpen(row.uid)} aria-current={selected || undefined}>
        {row.title}
      </button>
      <PhaseBarView bar={row.bar} />
      <span className="task-phase">
        <Explained text={EXPLAIN.work.phase(row.rawPhase, row.strategy)}>{row.phase}</Explained>
      </span>
      <span className="task-right">
        {row.right.kind === "you" && (
          <span className="needs-text">
            <Explained text={EXPLAIN.work.you}>waiting on you</Explained>: {row.right.what}
          </span>
        )}
        {row.right.kind === "agent" && (
          <span className="muted">
            <Explained text={EXPLAIN.work.agentOnIt}>
              {row.right.name}
              {row.right.live && " ←"}
            </Explained>
          </span>
        )}
      </span>
      {waits !== undefined && (
        <span className="task-waits muted">
          <Explained text={EXPLAIN.work.waits}>{waits}</Explained>
        </span>
      )}
    </li>
  );
}

function Group({ group, selected, onOpen }: { readonly group: WorkGroup; readonly selected: string | undefined; readonly onOpen: (uid: string) => void }): React.JSX.Element {
  return (
    <div className="work-group">
      <p className="work-group-head">
        {group.branch === null ? (
          <span className="muted">
            <Explained text={EXPLAIN.work.noBranch}>no branch recorded</Explained>
          </span>
        ) : (
          <code>{group.branch}</code>
        )}
        {group.state !== "" && (
          <span className="muted">
            {" · "}
            <Explained text={EXPLAIN.work.groupState}>{group.state}</Explained>
          </span>
        )}
      </p>
      <ul className="task-rows">
        {group.rows.map((r) => (
          <TaskRowView key={r.uid} row={r} selected={r.uid === selected} onOpen={onOpen} />
        ))}
      </ul>
    </div>
  );
}

/** A task's detail beside the tree: its phase path with the current step marked, its review findings, and its links. */
function TaskDetailView({
  hold,
  onDesign,
  onTimeline,
}: {
  readonly hold: Hold;
  readonly onDesign: (uid: string) => void;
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
  const bar = phaseBar(hold.strategy?.phases, hold.phase);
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
        <p className="muted">{hold.review_rounds === 0 ? "No review recorded." : "No findings."}</p>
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
      {hold.waits_on.length > 0 && (
        <>
          <h4>Waits on</h4>
          <ul className="work-findings">
            {hold.waits_on.map((t) => (
              <li key={t.uid}>{t.title}</li>
            ))}
          </ul>
        </>
      )}
    </aside>
  );
}

/**
 * The Work sub-tab: the session's in-flight tree, full page (the Sessions tab design, "A session is a
 * page of sub-tabs"): each landing branch its work lands on, with its pull request; then each group's
 * branch with its implementer or reviewer state; then the task rows. Landed groups fold into one line.
 * Clicking a task opens its detail beside the tree.
 */
export function WorkPage({
  card,
  selected,
  onSelect,
  onDesign,
  onTimeline,
}: {
  readonly card: SessionCard | undefined;
  /** The task whose detail is open. */
  readonly selected: string | undefined;
  /** Open a task's detail: a jump through navigation.ts, recorded for *Back*. */
  readonly onSelect: (uid: string) => void;
  /** Open a task in its design (a jump: it leaves the tab). */
  readonly onDesign: (uid: string) => void;
  /** Show a task's timeline in the History sub-tab. */
  readonly onTimeline: (uid: string) => void;
}): React.JSX.Element {
  if (card === undefined) return <p className="muted plan-hint">Reading this session&apos;s work…</p>;
  const tree = workTree(card);
  const held = selected === undefined ? undefined : card.holds.find((h) => h.uid === selected);
  return (
    <div className="work-page" data-detail={held !== undefined || undefined}>
      <div className="work-tree">
        {tree.length === 0 && <p className="muted plan-hint">This session has claimed no task, and none of its agents works on one.</p>}
        {tree.map((l) => (
          <section key={l.onto ?? ""} className="work-landing" aria-label={l.onto === null ? "Not landing yet" : `Landing on ${l.onto}`}>
            <h3 className="work-landing-head">
              {l.onto === null ? (
                <Explained text={EXPLAIN.work.noLanding}>Not landing anywhere yet</Explained>
              ) : (
                <>
                  <Explained text={EXPLAIN.work.landing}>Lands on</Explained> <code>{l.onto}</code>
                </>
              )}
              {l.pr !== null && (
                <span className="muted">
                  {" · "}
                  <Explained text={EXPLAIN.work.pr}>PR #{l.pr}</Explained>
                </span>
              )}
            </h3>
            {l.groups.map((g) => (
              <Group key={g.key} group={g} selected={selected} onOpen={onSelect} />
            ))}
            {l.landed.length > 0 && (
              <p className="work-landed muted">
                <Explained text={EXPLAIN.work.landed}>{landedLine(l.landed)}</Explained>
              </p>
            )}
          </section>
        ))}
        {tree.length > 0 && (
          <p className="muted work-legend">
            <Explained text={EXPLAIN.work.glyph}>● claimed · ○ an agent&apos;s</Explained> ·{" "}
            <Explained text={EXPLAIN.work.you}>waiting on you</Explained>
          </p>
        )}
      </div>
      {held !== undefined && <TaskDetailView key={held.uid} hold={held} onDesign={onDesign} onTimeline={onTimeline} />}
    </div>
  );
}
