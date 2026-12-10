import { useEffect, useState } from "react";

import { decodeRoles, workflowOps, type RolesView, type SessionCard } from "@jkb/core";

import { mainAgent, mustAsk, reviewGateWords, roleFromWords, toggleWho } from "./workspace";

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

function Ago({ ms, now }: { readonly ms: number | null; readonly now: number }): React.JSX.Element {
  if (ms === null) return <span className="muted">no event yet</span>;
  const m = Math.max(0, Math.round((now - ms) / 60_000));
  return <time title={new Date(ms).toISOString()}>{m < 1 ? "just now" : m < 120 ? `${m}m ago` : `${Math.round(m / 60)}h ago`}</time>;
}

/**
 * *Agents & rules*: who the session is and what it may do, from the facts that enforce it — the role
 * its credential acts as, each agent's role and where it came from, each held task's pinned strategy
 * with its phase path and toggles (the operator read as **you**), and what it must ask the operator.
 * Nothing here is guessed: `session.summary` carries the facts, and the role table is jkb's.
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
  const role = main?.role ?? null;
  const grants = role === null ? undefined : roles?.roles.find((r) => r.name === role)?.may_grant;
  return (
    <div className="agents-rules">
      <section aria-label="Acts as">
        <h3>Acts as</h3>
        {main === undefined ? (
          <p className="muted">No ticket or binding names this session's main agent yet.</p>
        ) : (
          <p>
            <strong>{main.role ?? "no role"}</strong>
            {main.assumed && <span className="muted"> (assumed)</span>}, through {roleFromWords(main)}.
            {grants !== undefined && (
              <span className="muted">
                {" "}
                {grants.length === 0
                  ? "It may grant no role."
                  : `It may start ${grants.join(" and ")} agents inside its own scope${grants.includes("reviewer") ? "" : ", never a reviewer"}.`}
              </span>
            )}
          </p>
        )}
      </section>
      <section aria-label="Agents">
        <h3>Agents</h3>
        <ul className="agents-list">
          {card.agents.map((a) => (
            <li key={a.agent_id ?? "main"}>
              <span className="agent-name">{a.agent_id === null ? "main agent" : (a.agent_type ?? "subagent")}</span>
              <span>{a.role ?? <span className="muted">no role</span>}</span>
              <span className="muted">{roleFromWords(a)}</span>
              {a.task !== null && (
                <button type="button" className="link" onClick={() => onTask(a.task as string)} title={a.task}>
                  {a.task_title ?? a.task}
                </button>
              )}
              {a.live && <span className="agent-live">in a tool call</span>}
              <Ago ms={a.last_event_ms} now={now} />
            </li>
          ))}
        </ul>
      </section>
      <section aria-label="Tasks and their strategy">
        <h3>Tasks and their strategy</h3>
        {card.holds.length === 0 && <p className="muted">It holds no task.</p>}
        {card.holds.map((h) => (
          <div key={h.uid} className="hold-rules" data-claimed={h.claimed ? "true" : "false"}>
            <p>
              <button type="button" className="link" onClick={() => onTask(h.uid)} title={h.uid}>
                {h.title}
              </button>
              {!h.claimed && <span className="muted"> (bound only)</span>}
            </p>
            {h.strategy === null ? (
              <p className="muted">{h.unreadable === null ? "No strategy recorded." : `Its strategy cannot be read: ${h.unreadable}`}</p>
            ) : (
              <>
                <p>
                  <strong>{h.strategy.name}</strong>
                  {h.strategy.pinned ? " (pinned at its first move)" : " (the default, not yet pinned)"}:{" "}
                  <span className="muted">{h.strategy.describe}</span>
                </p>
                <ol className="phase-path" aria-label="Phase path">
                  {h.strategy.phases.map((p) => (
                    <li key={p} aria-current={p === h.phase ? "step" : undefined}>
                      {p}
                    </li>
                  ))}
                </ol>
                <ul className="toggle-words">
                  {h.strategy.toggles.map((t) => (
                    <li key={t.name}>
                      {t.label}:{" "}
                      {toggleWho(t).map((w, i) => (
                        <span key={w.name}>
                          {i > 0 && ", "}
                          {w.you ? <strong className="you">you</strong> : w.name}
                        </span>
                      ))}
                    </li>
                  ))}
                  <li>review gate: {reviewGateWords(h.strategy)}</li>
                </ul>
              </>
            )}
          </div>
        ))}
      </section>
      <section aria-label="Must ask you to">
        <h3>Must ask you to</h3>
        <ul className="must-ask">
          {mustAsk(card).map((m) => (
            <li key={m}>{m}</li>
          ))}
        </ul>
      </section>
    </div>
  );
}
