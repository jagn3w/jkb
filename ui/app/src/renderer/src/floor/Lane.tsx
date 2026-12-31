//! One lane of the Work floor: a staging branch, its open tasks in a column per stage, the agents on
//! each card, and its finished work as a count that opens to the newest titles.

import type { FloorCard, FloorLane, FloorWorker } from "@jkb/core";

import { EXPLAIN } from "../explain";
import { Explained } from "../Explained";
import { Sprite } from "./Sprite";
import { verdictSprite } from "./sprites";
import { drawnStages, finishedWords, ontoWords, stageAge, STAGE_WORDS, workerWords, workersInOrder } from "./floor";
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

/** One open task: its title (which opens it), how long it has been at its stage, and its agents. */
export function CardView({ card, now, onOpen }: { readonly card: FloorCard; readonly now: number; readonly onOpen: (uid: string) => void }): React.JSX.Element {
  const age = stageAge(card, now);
  return (
    <li className="floor-card" data-task={card.uid} data-stage={card.stage}>
      <button type="button" className="link floor-card-title" onClick={() => onOpen(card.uid)} data-morph={card.uid}>
        {card.title}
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
      {card.workers.length > 0 && (
        <ul className="floor-workers" aria-label={`Who is on ${card.title}`}>
          {workersInOrder(card).map((w) => (
            <WorkerChip key={`${w.session}:${w.agent_id ?? "main"}`} worker={w} now={now} />
          ))}
        </ul>
      )}
    </li>
  );
}

/**
 * A lane: `<repo> · <branch>` and where it lands, its state line (ahead of trunk, not pushed, its pull
 * request, CI), then a column per stage that holds work.
 */
export function Lane({ lane, read, now, onOpen }: { readonly lane: FloorLane; readonly read?: RepoRead | undefined; readonly now: number; readonly onOpen: (uid: string) => void }): React.JSX.Element {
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
                <CardView key={c.uid} card={c} now={now} onOpen={onOpen} />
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
