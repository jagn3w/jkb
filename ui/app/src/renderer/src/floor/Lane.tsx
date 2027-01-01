//! One lane of the Work floor: a staging branch, its open tasks in a column per stage, the agents on
//! each card, and its finished work as a count that opens to the newest titles.

import { useState } from "react";

import type { FloorCard, FloorLane, FloorWorker } from "@jkb/core";

import { EXPLAIN } from "../explain";
import { Explained } from "../Explained";
import { RecordLanded } from "./RecordLanded";
import { Sprite } from "./Sprite";
import { verdictSprite } from "./sprites";
import { cardFlags, drawnChips, releaseWords, drawnStages, finishedWords, ontoWords, shownWorkers, stageAge, STAGE_WORDS, workerWords, type CardFlag } from "./floor";
import { laneState, type RepoRead, type StatePart } from "./trunk";

/** One part of a lane's state line, with its explanation. */
function StateWords({ part }: { readonly part: StatePart }): React.JSX.Element {
  return (
    <span className="floor-state-part" data-kind={part.kind} data-ci={part.kind === "ci" ? part.ci : undefined}>
      <Explained text={EXPLAIN.floor.statePart(part)}>{part.words}</Explained>
    </span>
  );
}

/** One agent on a card: who it is and what it is doing, explained. */
export function WorkerChip({ worker, now }: { readonly worker: FloorWorker; readonly now: number }): React.JSX.Element {
  return (
    <li className="floor-worker" data-verdict={worker.verdict}>
      <Sprite kind={verdictSprite(worker.verdict)} />
      <Explained text={EXPLAIN.floor.worker(worker.session_name, worker.verdict, worker.basis)}>{workerWords(worker, now)}</Explained>
    </li>
  );
}

/** "Let it go": release one card's claim, after a one-line confirm. */
function LetGo({ uid, owner }: { readonly uid: string; readonly owner: string }): React.JSX.Element {
  const [state, setState] = useState<{ readonly asking: boolean; readonly busy: boolean; readonly said?: string }>({ asking: false, busy: false });
  const release = async (): Promise<void> => {
    setState({ asking: false, busy: true });
    const said = releaseWords(await window.jkb.op({ op: "task.release", uid, owner }));
    setState({ asking: false, busy: false, ...(said === undefined ? {} : { said }) });
  };
  return (
    <>
      {" "}
      {state.asking ? (
        <span className="floor-confirm" role="group" aria-label="Let it go?">
          {EXPLAIN.floor.letGoConfirm}{" "}
          <button type="button" className="bar-button" onClick={() => void release()}>
            Let it go
          </button>{" "}
          <button type="button" className="bar-button" onClick={() => setState({ asking: false, busy: false })}>
            Keep it
          </button>
        </span>
      ) : (
        <button type="button" className="bar-button" aria-description={EXPLAIN.floor.letGo} disabled={state.busy} onClick={() => setState({ asking: true, busy: false })}>
          Let it go
        </button>
      )}
      {state.said !== undefined && <span className="error">{` ${state.said}`}</span>}
    </>
  );
}

/** One flag on a card, with the action that settles it. */
function FlagLine({ uid, flag }: { readonly uid: string; readonly flag: CardFlag }): React.JSX.Element {
  return (
    <p className="floor-card-flag" data-flag={flag.kind}>
      {flag.kind === "stale_claim" ? (
        // The claim's chip above already says it is held with nobody on it: the flag adds only how
        // long nothing moved, and the action.
        <>
          <Explained text={EXPLAIN.floor.staleClaim}>{flag.words}</Explained>
          {flag.owner !== null && <LetGo uid={uid} owner={flag.owner} />}
        </>
      ) : (
        <>
          <Explained text={EXPLAIN.floor.merged}>{flag.words}</Explained>
          <RecordLanded uids={[uid]} pr={flag.pr} commit={flag.commit} />
        </>
      )}
    </p>
  );
}

/**
 * One open task: its title (which opens it), how long it has been at its stage, the one agent on it
 * now (or the last one) with the rest behind "+N earlier", and any flag its bookkeeping raised. Compact
 * draws it on one line, with no "+N".
 */
export function CardView({
  card,
  now,
  onOpen,
  read,
  compact = false,
}: {
  readonly card: FloorCard;
  readonly now: number;
  readonly onOpen: (uid: string) => void;
  /** What the repository said of its branches: a card's own branch for its flags. */
  readonly read?: RepoRead | undefined;
  readonly compact?: boolean;
}): React.JSX.Element {
  const [open, setOpen] = useState(false);
  const age = stageAge(card, now);
  const { shown, earlier } = shownWorkers(card);
  const facts = read?.kind === "read" && card.branch !== null ? read.facts.get(card.branch) : undefined;
  const flags = cardFlags(card, now, facts, read?.kind === "read" ? read.trunk : null);
  const chips = drawnChips(card, open, compact);
  return (
    <li className="floor-card" data-task={card.uid} data-stage={card.stage} data-compact={compact || undefined}>
      <button type="button" className="link floor-card-title" onClick={() => onOpen(card.uid)} data-morph={card.uid}>
        {/* Cut to two lines (one in Compact); the whole title on hover, as the board's rows do. */}
        <Explained text={EXPLAIN.full.name(card.title)} focusable={false} className="floor-card-name">
          {card.title}
        </Explained>
      </button>
      {(age !== undefined || card.why_here !== null) && (
        <span className="floor-card-meta muted">
          {age}
          {card.why_here !== null && (
            <>
              {age !== undefined && " · "}
              <Explained text={EXPLAIN.floor.why(card.why_here)}>{card.why_here}</Explained>
            </>
          )}
        </span>
      )}
      {chips.length > 0 && (
        <ul className="floor-workers" aria-label={`Who is on ${card.title}`}>
          {chips.map((w) => (
            <WorkerChip key={`${w.session}:${w.agent_id ?? "main"}:${w.verdict}`} worker={w} now={now} />
          ))}
          {!compact && earlier.length > 0 && (
            <li className="floor-earlier">
              <button type="button" className="link" aria-expanded={open} aria-description={EXPLAIN.floor.earlier} onClick={() => setOpen((o) => !o)}>
                {open ? `hide ${earlier.length} earlier` : `+${earlier.length} earlier`}
              </button>
            </li>
          )}
        </ul>
      )}
      {flags.map((f) => (
        <FlagLine key={f.kind} uid={card.uid} flag={f} />
      ))}
    </li>
  );
}

/**
 * A lane: `<repo> · <branch>` and where it lands, its state line (ahead of trunk, not pushed, its pull
 * request, CI), then a column per stage that holds work.
 */
export function Lane({
  lane,
  read,
  now,
  onOpen,
  compact = false,
}: {
  readonly lane: FloorLane;
  readonly read?: RepoRead | undefined;
  readonly now: number;
  readonly onOpen: (uid: string) => void;
  readonly compact?: boolean;
}): React.JSX.Element {
  const finished = finishedWords(lane);
  const trunk = read?.kind === "read" ? read.trunk : null;
  const onto = lane.onto_lane === null && trunk !== null ? trunk : ontoWords(lane);
  const state = laneState(lane, read);
  const name = lane.repo === "" ? lane.branch : `${lane.repo} · ${lane.branch}`;
  return (
    <section className="floor-lane" aria-label={`Lane ${name}`}>
      <h4 className="floor-lane-head">
        <Explained text={EXPLAIN.floor.lane(name, onto)}>
          {lane.repo !== "" && <span className="floor-repo-name">{lane.repo}</span>}
          {lane.repo !== "" && " · "}
          <code>{lane.branch}</code>
        </Explained>{" "}
        <span className="muted">
          →{" "}
          {lane.onto_lane === null ? (
            onto
          ) : (
            <Explained text={EXPLAIN.floor.landsOn}>{onto}</Explained>
          )}
        </span>
      </h4>
      {state.length > 0 && (
        <p className="floor-lane-state">
          {state.map((p, i) => (
            <span key={p.kind}>
              {i > 0 && " · "}
              <StateWords part={p} />
            </span>
          ))}
        </p>
      )}
      <div className="floor-stages">
        {drawnStages(lane).map((s) => (
          <div key={s} className="floor-stage" data-stage={s} role="group" aria-label={STAGE_WORDS[s]}>
            <h5 className="floor-stage-head">
              <Explained text={EXPLAIN.floor.stage(s)}>{STAGE_WORDS[s]}</Explained> <span className="muted">{lane.stages[s].length}</span>
            </h5>
            <ul className="floor-cards">
              {lane.stages[s].map((c) => (
                <CardView key={c.uid} card={c} now={now} onOpen={onOpen} read={read} compact={compact} />
              ))}
            </ul>
          </div>
        ))}
      </div>
      {finished !== "" && (
        <details className="floor-landed">
          <summary>
            <Sprite kind="landed" />
            <Explained text={EXPLAIN.floor.landed}>{finished}</Explained>
          </summary>
          <ul className="floor-landed-list">
            {lane.landed_recent.map((f) => (
              <li key={f.uid}>
                <button type="button" className="link" onClick={() => onOpen(f.uid)}>
                  {f.title}
                </button>
              </li>
            ))}
          </ul>
        </details>
      )}
    </section>
  );
}
