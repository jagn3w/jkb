import { roleWord, type SessionCard } from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { Section } from "./DecisionsPage";
import { useRoles } from "./pageData";
import { agentName, credentialWords } from "./work";
import { finishedAgents, mainAgent, roleFromWords, runningAgents, shortSpan } from "./workspace";

/**
 * *Agents*, the full page (the Sessions tab design, "Decisions, Agents and Settings"): **Acts as**,
 * the role the session's main agent acts as and its credential (its provenance behind the ⓘ), then
 * the grid of the main agent and the subagents running now, then the finished ones folded under one
 * line, newest first ("A helper agent counts while it runs; finished ones fold away"). They stay
 * folded, not hidden: a reviewer's or implementer's row is how the operator finds which agent did a
 * task. Nothing here is editable, and no strategy is shown: those are Settings' and Decisions'.
 */
export function AgentsPage({ card, onTask }: { readonly card: SessionCard | undefined; readonly onTask: (uid: string) => void }): React.JSX.Element {
  const roles = useRoles();
  if (card === undefined) return <p className="muted plan-hint">Reading who this session is…</p>;
  const now = Date.now();
  const main = mainAgent(card.agents);
  const running = runningAgents(card.agents);
  const finished = finishedAgents(card.agents);
  const role = main?.role ?? null;
  const grants = role === null ? undefined : roles?.roles.find((r) => r.name === role)?.may_grant;
  const agentRow = (a: (typeof card.agents)[number], ended: boolean): React.JSX.Element => (
    <div key={a.agent_id ?? "main"} className="agents-grid-row" role="row">
      <span role="cell" className="agent-name">
        {agentName(a)}
        {a.live && <span className="agent-live"> ←</span>}
      </span>
      <span role="cell">
        <Explained text={EXPLAIN.agents.role(roleFromWords(a))}>{a.role === null ? "no role" : roleWord(a.role)}</Explained>
      </span>
      <span role="cell" className="agent-task">
        {a.task === null ? (
          <Explained text={EXPLAIN.agents.noTask} className="muted">
            {a.agent_id === null ? "the whole session" : "not on a task"}
          </Explained>
        ) : (
          <button type="button" className="link task-link" onClick={() => onTask(a.task as string)} data-morph={a.task as string}>
            {a.task_title ?? a.task}
          </button>
        )}
      </span>
      <span role="cell" className="muted">
        {a.started_ms === null ? "—" : `${shortSpan(now - a.started_ms)} ago`}
      </span>
      <span role="cell" className="muted">
        {ended ? (
          `${shortSpan(now - (a.ended_ms ?? now))} ago`
        ) : (
          <Explained text={EXPLAIN.agents.lastActive(a.last_event_ms === null ? undefined : `${shortSpan(now - a.last_event_ms)} ago`)}>
            {a.last_active_ms === null ? (a.agent_id === null ? "no step yet" : "just started") : `${shortSpan(now - a.last_active_ms)} ago`}
          </Explained>
        )}
      </span>
    </div>
  );
  return (
    <div className="agents-rules agents-list-page">
      <Section title="Acts as" answers="The role this session's main agent acts as, and the credential it acts through.">
        {main === undefined ? (
          <p className="muted">No call this session made has named its main agent yet.</p>
        ) : (
          <p className="acts-as">
            Acts as <strong>{main.role === null ? "no role" : roleWord(main.role)}</strong>
            <span className="muted"> · {credentialWords(main)}</span>{" "}
            <Explained text={EXPLAIN.agents.actsAs(roleFromWords(main), grants)}>ⓘ</Explained>
          </p>
        )}
      </Section>
      <Section title="Agents" answers="The agents working for this session now, and the ones that have finished.">
        <div className="agents-grid" role="table" aria-label="Agents">
          <div className="agents-grid-head" role="row">
            <span role="columnheader">Agent</span>
            <span role="columnheader">Role</span>
            <span role="columnheader">Task</span>
            <span role="columnheader">
              <Explained text={EXPLAIN.agents.started}>Started</Explained>
            </span>
            <span role="columnheader">
              <Explained text={EXPLAIN.agents.lastActiveColumn}>Last active</Explained>
            </span>
          </div>
          {[...(main === undefined ? [] : [main]), ...running].map((a) => agentRow(a, false))}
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
                <span role="columnheader">Started</span>
                <span role="columnheader">Finished</span>
              </div>
              {finished.map((a) => agentRow(a, true))}
            </div>
          </details>
        )}
        {card.agents.some((a) => a.live) && (
          <p className="muted agents-legend">
            <Explained text={EXPLAIN.agents.toolCall}>← in a tool call</Explained>
          </p>
        )}
      </Section>
    </div>
  );
}
