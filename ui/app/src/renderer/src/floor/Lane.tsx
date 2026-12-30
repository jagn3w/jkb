//! One lane of the Work floor: a staging branch, its open tasks in a column per stage, the agents on
//! each card, and its finished work as a count that opens to the newest titles.

import type { FloorCard, FloorLane, FloorWorker } from "@jkb/core";

import { EXPLAIN } from "../explain";
import { Explained } from "../Explained";
import { Sprite } from "./Sprite";
import { verdictSprite } from "./sprites";
import { drawnStages, finishedWords, ontoWords, stageAge, STAGE_WORDS, workerWords, workersInOrder } from "./floor";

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

/** A lane: its branch and where it lands, then a column per stage that holds work. */
export function Lane({ lane, now, onOpen }: { readonly lane: FloorLane; readonly now: number; readonly onOpen: (uid: string) => void }): React.JSX.Element {
  const finished = finishedWords(lane);
  const onto = ontoWords(lane);
  return (
    <section className="floor-lane" aria-label={`Lane ${lane.branch}`}>
      <h4 className="floor-lane-head">
        <Explained text={EXPLAIN.floor.lane(lane.branch, onto)} as="code">
          {lane.branch}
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
