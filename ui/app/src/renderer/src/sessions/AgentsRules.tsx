import { useEffect, useState } from "react";

import { decodeRoles, workflowOps, type RolesView, type SessionCard } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { PHASE_WORDS, agentName, credentialWords, mustAskLine, rulesLine, rulesOf, whoWords } from "./work";
import { finishedAgents, mainAgent, mustAsk, reviewGateWords, roleFromWords, runningAgents, shortSpan } from "./workspace";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

/** The role table (who-grants-whom), read once for the window: it is static. */
let rolesRead: Promise<RolesView | undefined> | undefined;
function readRoles(): Promise<RolesView | undefined> {
  rolesRead ??= op(workflowOps.roles()).then((r) => {
    const d = decodeRoles(r);
    if (!d.ok) rolesRead = undefined;
    return d.ok ? d.value : undefined;
  });
  return rolesRead;
}

/**
 * *Agents & rules*, the full page (the Sessions tab design, "Agents & rules shows each fact once"):
 * - **Acts as**: the role and its credential on one line, the provenance behind an ⓘ;
 * - **Agents**: an aligned grid of agent, role, task and age, with ← on one in a tool call and the
 *   provenance behind the role's explanation;
 * - **Rules**: one block per distinct strategy, collapsed to its name and how many tasks run it,
 *   opened by default when there is one; opened, its phase path in plain words, who approves designs
 *   and who lands, and the review gate. "you" is plain ink here: red is only for "waiting on you";
 * - **Must ask you**: one line.
 * A task whose strategy cannot be read is its own line under Rules, with the reason. Nothing here is
 * guessed: `session.summary` carries the facts, and the role table is jkb's.
 */
export function AgentsRules({ card, onTask }: { readonly card: SessionCard | undefined; readonly onTask: (uid: string) => void }): React.JSX.Element {
  const [roles, setRoles] = useState<RolesView | undefined>(undefined);
  useEffect(() => {
    let live = true;
    void readRoles().then((r) => {
      if (live) setRoles(r);
    });
    return () => {
      live = false;
    };
  }, []);
  if (card === undefined) return <p className="muted plan-hint">Reading who this session is…</p>;
  const now = Date.now();
  const main = mainAgent(card.agents);
  // The main agent and the subagents running now; the finished ones fold away below them (the
  // Sessions design, "A helper agent counts while it runs; finished ones fold away").
  const running = runningAgents(card.agents);
  const finished = finishedAgents(card.agents);
  const role = main?.role ?? null;
  const grants = role === null ? undefined : roles?.roles.find((r) => r.name === role)?.may_grant;
  const { blocks, unreadable } = rulesOf(card.holds);
  return (
    <div className="agents-rules">
      <section aria-label="Acts as">
        <h3>Acts as</h3>
        {main === undefined ? (
          <p className="muted">No call this session made has named its main agent yet.</p>
        ) : (
          <p className="acts-as">
            <strong>{main.role ?? "no role"}</strong>
            <span className="muted"> · {credentialWords(main)}</span>{" "}
            <Explained text={EXPLAIN.agents.actsAs(roleFromWords(main), grants)}>ⓘ</Explained>
          </p>
        )}
      </section>
      <section aria-label="Agents">
        <h3>Agents</h3>
        <div className="agents-grid" role="table" aria-label="Agents">
          <div className="agents-grid-head" role="row">
            <span role="columnheader">Agent</span>
            <span role="columnheader">Role</span>
            <span role="columnheader">Task</span>
            <span role="columnheader">
              <Explained text={EXPLAIN.agents.lastStep}>Last recorded step</Explained>
            </span>
          </div>
          {[...(main === undefined ? [] : [main]), ...running].map((a) => (
            <div key={a.agent_id ?? "main"} className="agents-grid-row" role="row">
              <span role="cell" className="agent-name">
                {agentName(a)}
                {a.live && <span className="agent-live"> ←</span>}
              </span>
              <span role="cell">
                <Explained text={EXPLAIN.agents.role(roleFromWords(a))}>{a.role ?? "no role"}</Explained>
              </span>
              <span role="cell" className="agent-task">
                {a.task === null ? (
                  <span className="muted">—</span>
                ) : (
                  <button type="button" className="link" onClick={() => onTask(a.task as string)}>
                    {a.task_title ?? a.task}
                  </button>
                )}
              </span>
              <span role="cell" className="muted">
                {a.last_event_ms === null ? "none yet" : `${shortSpan(now - a.last_event_ms)} ago`}
              </span>
            </div>
          ))}
        </div>
        {finished.length > 0 && (
          <details className="agents-finished">
            <summary>
              <Explained text={EXPLAIN.agents.finished}>{finished.length} finished</Explained>
            </summary>
            <div className="agents-grid" role="table" aria-label="Finished agents">
              <div className="agents-grid-head" role="row">
                <span role="columnheader">Agent</span>
                <span role="columnheader">Role</span>
                <span role="columnheader">Task</span>
                <span role="columnheader">Finished</span>
              </div>
              {finished.map((a) => (
                <div key={a.agent_id ?? "main"} className="agents-grid-row" role="row">
                  <span role="cell" className="agent-name">
                    {agentName(a)}
                  </span>
                  <span role="cell">
                    <Explained text={EXPLAIN.agents.role(roleFromWords(a))}>{a.role ?? "no role"}</Explained>
                  </span>
                  <span role="cell" className="agent-task">
                    {a.task === null ? (
                      <span className="muted">—</span>
                    ) : (
                      <button type="button" className="link" onClick={() => onTask(a.task as string)}>
                        {a.task_title ?? a.task}
                      </button>
                    )}
                  </span>
                  <span role="cell" className="muted">
                    {`${shortSpan(now - (a.ended_ms ?? now))} ago`}
                  </span>
                </div>
              ))}
            </div>
          </details>
        )}
        {card.agents.some((a) => a.live) && (
          <p className="muted agents-legend">
            <Explained text={EXPLAIN.agents.toolCall}>← in a tool call</Explained>
          </p>
        )}
      </section>
      <section aria-label="Rules">
        <h3>
          <Explained text={EXPLAIN.agents.rules}>Rules</Explained>
        </h3>
        {blocks.length === 0 && unreadable.length === 0 && <p className="muted">It has claimed no task, so no strategy applies.</p>}
        {blocks.map((b) => (
          <details key={b.strategy.name} className="rules-block" open={blocks.length === 1}>
            <summary>{rulesLine(b)}</summary>
            <p className="muted">{b.strategy.describe}</p>
            <ol className="phase-path" aria-label="Phase path">
              {b.strategy.phases.map((p) => (
                <li key={p}>{PHASE_WORDS[p] ?? p.replaceAll("_", " ")}</li>
              ))}
            </ol>
            <ul className="toggle-words">
              {b.strategy.toggles.map((t) => (
                <li key={t.name}>
                  {t.label}: {whoWords(t.roles)}
                </li>
              ))}
              <li>
                <Explained text={EXPLAIN.agents.reviewGate}>before it lands</Explained>: {reviewGateWords(b.strategy)}
              </li>
            </ul>
          </details>
        ))}
        {unreadable.map((h) => (
          <p key={h.uid} className="rules-unreadable">
            <button type="button" className="link" onClick={() => onTask(h.uid)}>
              {h.title}
            </button>
            <span className="muted">: {h.unreadable === null ? "no strategy recorded" : `its strategy cannot be read: ${h.unreadable}`}</span>
          </p>
        ))}
      </section>
      <section aria-label="Must ask you">
        <h3>
          <Explained text={EXPLAIN.agents.mustAsk}>Must ask you</Explained>
        </h3>
        <p className="must-ask">{mustAskLine(mustAsk(card))}</p>
      </section>
    </div>
  );
}
