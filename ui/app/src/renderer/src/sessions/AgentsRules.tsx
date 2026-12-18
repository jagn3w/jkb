import { useEffect, useState } from "react";

import {
  decisionsFor,
  decodeRoles,
  decodeSessionStrategy,
  decodeStrategies,
  describeStrategy,
  holderWords,
  planOps,
  roleWord,
  sessionStrategyOp,
  strategyLabel,
  strategyName,
  whoOr,
  workflowOps,
  type Decision,
  type DecisionToggle,
  type RolesView,
  type SessionCard,
  type Strategies,
  type Strategy,
} from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { agentName, credentialWords, rulesLine, rulesOf, selfApprovalWords, strategyConfirmWords, type RulesBlock } from "./work";
import {
  finishedAgents,
  mainAgent,
  reviewGateWords,
  roleFromWords,
  runningAgents,
  sessionIdentity,
  sessionToggles,
  shortSpan,
  otherRulesWords,
  strategyDiffers,
} from "./workspace";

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

/** The section ids a link elsewhere (the header's count, section 1's Change) scrolls to. */
export const SECTION_OTHER_RULES = "agents-rules-other";
export const SECTION_CHOOSE = "agents-rules-choose";

/** Scroll a section of the page into view, if it is drawn. */
function scrollToSection(id: string): void {
  document.getElementById(id)?.scrollIntoView({ block: "start", behavior: "smooth" });
}

/** A section: its heading, one line on what it answers, and its content, in a block of its own. */
function Section({
  id,
  title,
  answers,
  children,
}: {
  readonly id?: string;
  readonly title: string;
  readonly answers: string;
  readonly children: React.ReactNode;
}): React.JSX.Element {
  return (
    <section className="rules-section" aria-label={title} {...(id === undefined ? {} : { id })}>
      <h3>{title}</h3>
      <p className="muted rules-answers">{answers}</p>
      {children}
    </section>
  );
}

/** The decisions a toggle-listing hands out, as a small grid: approves designs, lands, edits designs. */
function DecisionGrid({ decisions }: { readonly decisions: readonly Decision[] }): React.JSX.Element {
  const shown = decisions.filter((d) => !d.always);
  return (
    <dl className="decision-grid">
      {shown.map((d) => (
        <div key={d.key} data-decision={d.key}>
          <dt>
            <Explained text={EXPLAIN.agents.decision[d.key]}>{d.words}</Explained>
          </dt>
          <dd>{d.unknown ? "not said by this jkb" : holderWords(d)}</dd>
        </div>
      ))}
    </dl>
  );
}

/** One decision as a line in section 2's groups: its words, and where it is limited to some steps. */
function decisionLine(d: Decision): string {
  return d.key === "edit_design" && d.may && d.phases.length > 0 ? `${d.words}, while ${d.phases.join(" or ")}` : d.words;
}

/**
 * **Choose the strategy for this session's work** (the Sessions tab design): each strategy once, with
 * its label, one line of description (derived from its decisions when it recorded none) and its
 * decisions as a small grid. The app default carries a tag: choosing it records "follow the app
 * default" (`null`); a session pinned to the default's name by hand says so. Choosing asks jkb what it
 * would change (`session.strategy` with `preview`), confirms how many tasks change and from what,
 * then records it; jkb pins it to the session's unlanded tasks and to the work it files or claims
 * later. Re-choosing the same strategy is allowed: it moves tasks on an older version onto the
 * newest. What is pinned, and to which tasks, is jkb's decision, never this view's.
 */
function StrategyChooser({
  card,
  listing,
  error,
  choose,
  busy,
}: {
  readonly card: SessionCard;
  readonly listing: Strategies | undefined;
  readonly error: string | undefined;
  readonly choose: (next: string | null) => Promise<void>;
  readonly busy: boolean;
}): React.JSX.Element {
  const session = card.summary.session;
  const chosen = card.strategy;
  const defaultName = listing === undefined ? undefined : strategyName(listing.default);
  const defaultEntry = listing?.strategies.find((s) => strategyName(s.name) === defaultName);
  return (
    <fieldset className="session-strategy" disabled={busy || listing === undefined} aria-label="Strategy for this session's work">
      {listing === undefined && error === undefined && <p className="muted">Reading the strategies…</p>}
      {listing !== undefined && (
        <ul className="session-strategy-list">
          {listing.strategies.map((s: Strategy) => {
            const name = strategyName(s.name);
            const isDefault = name === defaultName;
            const checked = isDefault ? chosen === null || chosen === name : chosen === name;
            return (
              <li key={s.name} data-strategy={s.name} data-checked={checked ? "true" : undefined}>
                <label>
                  <input type="radio" name={`strategy-${session}`} checked={checked} onChange={() => void choose(isDefault ? null : name)} />
                  <strong>{strategyLabel(s.name)}</strong>
                  {isDefault && (
                    <span className="strategy-tag">
                      <Explained text={EXPLAIN.agents.appDefault}>app default</Explained>
                    </span>
                  )}
                  {isDefault && chosen === name && (
                    <span className="muted">
                      {" "}
                      · <Explained text={EXPLAIN.agents.pinnedDefault}>pinned by name</Explained>
                    </span>
                  )}
                </label>
                {isDefault && chosen === name && (
                  // The radio is already checked, so it cannot fire: following the default is its own action.
                  <p className="strategy-follow">
                    <button type="button" className="bar-button" data-follow-default="true" onClick={() => void choose(null)}>
                      Follow the app default
                    </button>{" "}
                    <Explained text={EXPLAIN.agents.followDefault} mark>
                      ⓘ
                    </Explained>
                  </p>
                )}
                <p className="muted strategy-describe">{describeStrategy(s, defaultEntry)}</p>
                <DecisionGrid decisions={decisionsFor(s.toggles, null)} />
              </li>
            );
          })}
        </ul>
      )}
      {error !== undefined && <p className="error">{error}</p>}
    </fieldset>
  );
}

/** A Tasks-on-other-rules block: its label, count and origin; opened, what differs, its tasks, and the update. */
function OtherRules({
  block,
  session,
  mine,
  role,
  sessionLabel,
  newest,
  onTask,
  onUpdate,
  busy,
}: {
  readonly block: RulesBlock;
  readonly session: string;
  readonly mine: readonly Decision[];
  readonly role: string | null;
  readonly sessionLabel: string;
  /** The listing's identity for this block's strategy name: its newest version. */
  readonly newest: string | undefined;
  readonly onTask: (uid: string) => void;
  readonly onUpdate: (() => void) | undefined;
  readonly busy: boolean;
}): React.JSX.Element {
  const s = block.strategy;
  const theirs = decisionsFor(s.toggles as readonly DecisionToggle[], role);
  const differs = theirs.filter((d) => {
    const m = mine.find((x) => x.key === d.key);
    return m !== undefined && (m.may !== d.may || m.phases.join() !== d.phases.join());
  });
  return (
    <details className="rules-block" data-strategy={s.name}>
      <summary>{rulesLine(block, session, newest)}</summary>
      <p className="muted">{s.describe}</p>
      {differs.length === 0 ? (
        <p data-differs="none">{EXPLAIN.agents.sameDecisions}</p>
      ) : (
        <ul className="rules-differs" aria-label="What differs">
          {differs.map((d) => (
            <li key={d.key} data-decision={d.key}>
              {d.may ? `the ${role === null ? "main agent" : roleWord(role)} may ${decisionLine(d)}` : `only ${whoOr(d.holders)} may ${d.words}`}
            </li>
          ))}
        </ul>
      )}
      <ul className="toggle-words">
        <li>a design change approved by its own author: {selfApprovalWords(s.self_approval)}</li>
        <li>
          <Explained text={EXPLAIN.agents.reviewGate}>before it lands</Explained>: {reviewGateWords(s)}
        </li>
      </ul>
      <ul className="rules-tasks" aria-label="Its tasks">
        {block.tasks.map((h) => (
          <li key={h.uid}>
            <button type="button" className="link task-link" onClick={() => onTask(h.uid)}>
              {h.title}
            </button>
          </li>
        ))}
      </ul>
      {onUpdate !== undefined && (
        <p>
          <button type="button" className="bar-button" disabled={busy} onClick={onUpdate}>
            Move these onto {sessionLabel}
          </button>{" "}
          <Explained text={EXPLAIN.agents.moveOnto} mark>
            ⓘ
          </Explained>
        </p>
      )}
      {s.from === "operator" && <p className="muted">{EXPLAIN.agents.pinnedByYou}</p>}
    </details>
  );
}

/**
 * *Agents & rules*, the full page (the Sessions tab design, "Agents & rules shows each fact once"), in
 * five sections, each with its heading and the one question it answers:
 * 1. **This session**: the role it acts as and its credential, and the strategy its new work follows
 *    (the app default followed, or a choice), with a Change link to section 5;
 * 2. **Decisions**: the operator-reserved decisions split into what the main agent may do without
 *    asking and what waits for the operator, computed by `decisionsFor` from the session's OWN
 *    strategy (never mixed with other tasks' rules), and a line to section 3 when some tasks differ;
 * 3. **Tasks on other rules**: each other strategy and version its open tasks run, with what differs
 *    in decisions, and — unless the operator pinned them by hand — moving them onto the session's;
 * 4. **Agents**: running ones, then the finished fold, with when each started and was last at work;
 * 5. **Choose the strategy**: each strategy once (`StrategyChooser`).
 * Nothing here is guessed: `session.summary` carries the facts, the strategies are jkb's listing, and
 * the role table is jkb's.
 */
export function AgentsRules({
  card,
  onTask,
  onChanged,
  strategies,
}: {
  readonly card: SessionCard | undefined;
  readonly onTask: (uid: string) => void;
  /** Read the session's card again, after its strategy was chosen. */
  readonly onChanged: () => Promise<void>;
  /** The strategies listing the host has read: shown until this page's own read of it answers. */
  readonly strategies?: Strategies;
}): React.JSX.Element {
  const [roles, setRoles] = useState<RolesView | undefined>(undefined);
  const [read, setListing] = useState<Strategies | undefined>(undefined);
  // This page's own reading of the listing, the host's until it answers.
  const listing = read ?? strategies;
  const [error, setError] = useState<string | undefined>(undefined);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    let live = true;
    void readRoles().then((r) => {
      if (live) setRoles(r);
    });
    // Read on opening, so a version defined since the host read its listing is the one compared.
    void op(planOps.strategies()).then((r) => {
      const d = decodeStrategies(r);
      if (!live) return;
      if (d.ok) setListing(d.value);
      else setError(d.error.message);
    });
    return () => {
      live = false;
    };
  }, []);
  if (card === undefined) return <p className="muted plan-hint">Reading who this session is…</p>;
  const session = card.summary.session;
  // `from`: move only the tasks that run that strategy now (one *Tasks on other rules* group).
  const choose = async (next: string | null, from?: string): Promise<void> => {
    if (listing === undefined) return;
    setBusy(true);
    setError(undefined);
    try {
      const preview = decodeSessionStrategy(await op(sessionStrategyOp(session, next, true, from)));
      if (!preview.ok) {
        setError(preview.error.message);
        return;
      }
      if (!window.confirm(strategyConfirmWords(next, strategyName(listing.default), preview.value.changes, session))) return;
      const done = decodeSessionStrategy(await op(sessionStrategyOp(session, next, false, from)));
      if (!done.ok) {
        setError(done.error.message);
        return;
      }
      // A newer version may have been defined meanwhile: the listing is read again with the card.
      void op(planOps.strategies()).then((r) => {
        const d = decodeStrategies(r);
        if (d.ok) setListing(d.value);
      });
      await onChanged();
    } finally {
      setBusy(false);
    }
  };
  const now = Date.now();
  const main = mainAgent(card.agents);
  // The main agent and the subagents running now; the finished ones fold away below them (the
  // Sessions design, "A helper agent counts while it runs; finished ones fold away").
  const running = runningAgents(card.agents);
  const finished = finishedAgents(card.agents);
  const role = main?.role ?? null;
  const grants = role === null ? undefined : roles?.roles.find((r) => r.name === role)?.may_grant;
  const defaultName = listing === undefined ? undefined : strategyName(listing.default);
  const identity = sessionIdentity(card, defaultName, listing?.strategies);
  const ownLabel = identity === undefined ? "the app default" : strategyLabel(identity);
  const decisions = decisionsFor(sessionToggles(card, defaultName, listing?.strategies), role);
  const may = decisions.filter((d) => d.may);
  const waits = decisions.filter((d) => !d.may);
  const other = strategyDiffers(card, defaultName, listing?.strategies);
  const finishedHold = (h: (typeof card.holds)[number]): boolean => h.phase === "landed" || h.phase === "cancelled" || h.status === "done" || h.status === "cancelled";
  const { blocks, unreadable } = rulesOf(other.filter((h) => !finishedHold(h)));
  const actor = role === null ? "This session's main agent" : `The ${roleWord(role)}`;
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
          <button type="button" className="link task-link" onClick={() => onTask(a.task as string)}>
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
    <div className="agents-rules">
      <Section title="This session" answers="Who this session acts as, and the rules its new work follows.">
        {main === undefined ? (
          <p className="muted">No call this session made has named its main agent yet.</p>
        ) : (
          <p className="acts-as">
            Acts as <strong>{main.role === null ? "no role" : roleWord(main.role)}</strong>
            <span className="muted"> · {credentialWords(main)}</span>{" "}
            <Explained text={EXPLAIN.agents.actsAs(roleFromWords(main), grants)}>ⓘ</Explained>
          </p>
        )}
        <p className="session-follows">
          New work follows <strong>{ownLabel}</strong>
          <span className="muted">
            {" "}
            ·{" "}
            {card.strategy === null ? (
              <Explained text={EXPLAIN.agents.followsDefault}>the app default</Explained>
            ) : (
              <Explained text={EXPLAIN.agents.sessionStrategy}>chosen for this session</Explained>
            )}
          </span>{" "}
          <button type="button" className="link" onClick={() => scrollToSection(SECTION_CHOOSE)}>
            Change
          </button>
        </p>
      </Section>
      <Section title="Decisions" answers={`What ${actor.replace(/^The /, "the ").replace(/^This /, "this ")} may decide alone under ${ownLabel}, and what waits for you.`}>
        <div className="decision-groups">
          <div className="decision-group" data-group="may" aria-label="May without asking you">
            <h4>
              <Explained text={EXPLAIN.agents.mayAlone}>{`${actor} may, without asking you`}</Explained>
            </h4>
            {may.length === 0 ? (
              <p className="muted">nothing of these</p>
            ) : (
              <ul>
                {may.map((d) => (
                  <li key={d.key} data-decision={d.key}>
                    <Explained text={EXPLAIN.agents.decision[d.key]}>{decisionLine(d)}</Explained>
                  </li>
                ))}
              </ul>
            )}
          </div>
          <div className="decision-group" data-group="waits" aria-label="Waits for you">
            <h4>
              <Explained text={EXPLAIN.agents.waitsForYou}>Waits for you</Explained>
            </h4>
            <ul>
              {waits.map((d) => (
                <li key={d.key} data-decision={d.key}>
                  <Explained text={EXPLAIN.agents.decision[d.key]}>{d.words}</Explained>
                  {d.always && <span className="muted"> · always</span>}
                </li>
              ))}
            </ul>
          </div>
        </div>
        {other.length > 0 && (
          <p className="muted decisions-other">
            {otherRulesWords(other.length)}:{" "}
            <button type="button" className="link" onClick={() => scrollToSection(SECTION_OTHER_RULES)}>
              see Tasks on other rules
            </button>
          </p>
        )}
      </Section>
      {(blocks.length > 0 || unreadable.length > 0) && (
        <Section id={SECTION_OTHER_RULES} title="Tasks on other rules" answers={`Open tasks of this session that follow another strategy than ${ownLabel}, and how their decisions differ.`}>
          {blocks.map((b) => (
            <OtherRules
              key={`${b.strategy.name}:${b.strategy.from}:${b.strategy.from_session ?? ""}`}
              block={b}
              session={session}
              mine={decisions}
              role={role}
              sessionLabel={ownLabel}
              newest={listing?.strategies.find((s) => strategyName(s.name) === strategyName(b.strategy.name))?.name}
              onTask={onTask}
              busy={busy}
              onUpdate={b.strategy.from === "operator" || listing === undefined ? undefined : () => void choose(card.strategy, b.strategy.name.replace(/^default:/, ""))}
            />
          ))}
          {unreadable.map((h) => (
            <p key={h.uid} className="rules-unreadable">
              <button type="button" className="link task-link" onClick={() => onTask(h.uid)}>
                {h.title}
              </button>
              <span className="muted">: {h.unreadable === null ? "no strategy recorded" : `its strategy cannot be read: ${h.unreadable}`}</span>
            </p>
          ))}
        </Section>
      )}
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
      <Section id={SECTION_CHOOSE} title="Choose the strategy for this session's work" answers="Which rules this session's tasks follow from now on. Each lists who may approve designs, land and edit designs.">
        <StrategyChooser card={card} listing={listing} error={error} choose={choose} busy={busy} />
      </Section>
    </div>
  );
}
