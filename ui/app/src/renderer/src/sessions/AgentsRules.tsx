import { useEffect, useState } from "react";

import {
  approvalsOp,
  decodeApprovals,
  decodeRevisited,
  decisionsFor,
  decodeRoles,
  decodeSessionGate,
  decodeSessionStrategy,
  decodeStrategies,
  describeStrategy,
  holderWords,
  planOps,
  revisitedWords,
  revisitOp,
  roleWord,
  sessionGateOp,
  sessionStrategyOp,
  strategyLabel,
  strategyName,
  whoOr,
  workflowOps,
  type Approval,
  type Decision,
  type DecisionToggle,
  type RolesView,
  type SessionCard,
  type SessionGate,
  type Strategies,
  type Strategy,
} from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { markSeen, unseen, useSeen, type Seen } from "./approvalsSeen";
import { ApprovedWithoutYou, SECTION_APPROVED } from "./ApprovedWithoutYou";
import { agentName, credentialWords, grantWords, initialScope, rulesLine, rulesOf, selfApprovalWords, strategyConfirmWords, type RulesBlock } from "./work";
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
export const SECTION_GATE = "agents-rules-gate";

/** What the confirmation asks before a session's landings stop running the whole check locally. */
export function gateConfirmWords(session: string): string {
  return (
    `Let session ${session.slice(0, 8)} land on the quick check alone?\n\n` +
    "Each landing will run only the quick check of what it changed. The full set runs on CI when the " +
    "staging branch is pushed, so a failure is found later. While CI is failing on a staging branch, " +
    "jkb pauses this session's quick landings onto it."
  );
}

/**
 * **How this session's landings are checked** (the session's landing gate): `local`, the whole check
 * before every landing (the default), or `ci`, the quick check of the change with the full set left to
 * CI. The choice is the operator's and is jkb's to enforce; switching to `ci` asks first, since it
 * weakens the local check.
 */
function GateChooser({ session }: { readonly session: string }): React.JSX.Element {
  const [gate, setGate] = useState<SessionGate | undefined>(undefined);
  const [error, setError] = useState<string | undefined>(undefined);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    let live = true;
    setGate(undefined);
    void op(sessionGateOp(session)).then((r) => {
      const d = decodeSessionGate(r);
      if (!live) return;
      if (d.ok) setGate(d.value);
      else setError(d.error.message);
    });
    return () => {
      live = false;
    };
  }, [session]);
  const choose = async (next: SessionGate): Promise<void> => {
    if (next === gate) return;
    if (next === "ci" && !window.confirm(gateConfirmWords(session))) return;
    setBusy(true);
    setError(undefined);
    try {
      const d = decodeSessionGate(await op(sessionGateOp(session, next)));
      if (d.ok) setGate(d.value);
      else setError(d.error.message);
    } finally {
      setBusy(false);
    }
  };
  const option = (value: SessionGate, label: React.JSX.Element): React.JSX.Element => (
    <li data-gate={value} data-checked={gate === value ? "true" : undefined}>
      <label>
        <input type="radio" name={`gate-${session}`} checked={gate === value} onChange={() => void choose(value)} />
        {label}
      </label>
    </li>
  );
  return (
    <fieldset className="session-gate" disabled={busy || gate === undefined} aria-label="How this session's landings are checked">
      {gate === undefined && error === undefined && <p className="muted">Reading how this session's landings are checked…</p>}
      <ul className="session-strategy-list session-gate-list">
        {option("local", <Explained text={EXPLAIN.agents.landingLocal}>The whole check, before every landing</Explained>)}
        {option("ci", <Explained text={EXPLAIN.agents.landingCi}>The quick check now, the full set on CI</Explained>)}
      </ul>
      {error !== undefined && <p className="error">{error}</p>}
    </fieldset>
  );
}
export { SECTION_APPROVED };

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
 * **Choose the strategy for this session's work** (the Sessions tab design): first the repositories
 * it applies in (the repos jkb knows; the session's own preselected, never all of them), then each
 * strategy once, with its label, one line of description (derived from its decisions when it
 * recorded none) and its decisions as a small grid. The app default carries a tag: choosing it clears
 * the session's strategy (`null`), and needs no repository. Choosing any other needs at least one
 * repository; it asks jkb what it would widen (`session.strategy` with `preview`), confirms what the
 * coordinator may then do and where, then records it. Nothing is written to any task: jkb reads the
 * session's strategy at each approval and landing, and decides there where it applies.
 */
function StrategyChooser({
  card,
  listing,
  error,
  choose,
  busy,
  known,
  scope,
  setScope,
}: {
  readonly card: SessionCard;
  readonly listing: Strategies | undefined;
  readonly error: string | undefined;
  readonly choose: (next: string | null) => Promise<void>;
  readonly busy: boolean;
  /** The repositories jkb knows; `undefined` while they are read. */
  readonly known: readonly string[] | undefined;
  readonly scope: readonly string[];
  readonly setScope: (next: readonly string[]) => void;
}): React.JSX.Element {
  const session = card.summary.session;
  const chosen = card.strategy;
  const defaultName = listing === undefined ? undefined : strategyName(listing.default);
  const defaultEntry = listing?.strategies.find((s) => strategyName(s.name) === defaultName);
  const toggle = (repo: string, on: boolean): void => setScope(on ? [...scope.filter((r) => r !== repo), repo] : scope.filter((r) => r !== repo));
  return (
    <fieldset className="session-strategy" disabled={busy || listing === undefined} aria-label="Strategy for this session's work">
      <div className="session-strategy-scope" aria-label="Repositories it applies in">
        <p>
          <Explained text={EXPLAIN.agents.strategyScope}>Applies in</Explained>
        </p>
        {known === undefined ? (
          <p className="muted">Reading the repositories jkb knows…</p>
        ) : known.length === 0 ? (
          <p className="muted">jkb knows no repository yet.</p>
        ) : (
          <ul className="session-strategy-repos">
            {known.map((repo) => (
              <li key={repo} data-repo={repo}>
                <label>
                  <input type="checkbox" checked={scope.includes(repo)} onChange={(e) => toggle(repo, e.currentTarget.checked)} /> {repo}
                </label>
              </li>
            ))}
          </ul>
        )}
      </div>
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

/**
 * A Tasks-on-other-rules block: its label, count and origin; opened, what differs, and its tasks, each
 * with whether this session's strategy applies to it or why not (jkb's per-task answer).
 */
function OtherRules({
  block,
  session,
  mine,
  role,
  newest,
  onTask,
}: {
  readonly block: RulesBlock;
  readonly session: string;
  readonly mine: readonly Decision[];
  readonly role: string | null;
  /** The listing's identity for this block's strategy name: its newest version. */
  readonly newest: string | undefined;
  readonly onTask: (uid: string) => void;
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
        {block.tasks.map((h) => {
          const grant = grantWords(h);
          return (
            <li key={h.uid} data-grant={h.grant === null ? undefined : h.grant.applies ? "applies" : (h.grant.why ?? "no")}>
              <button type="button" className="link task-link" onClick={() => onTask(h.uid)}>
                {h.title}
              </button>
              {grant !== undefined && (
                <span className="muted">
                  {" "}
                  · <Explained text={EXPLAIN.agents.grantApplies}>{grant}</Explained>
                </span>
              )}
            </li>
          );
        })}
      </ul>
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
 *    then **Approved without you**, the designs it approved because its strategy let it
 *    (`workflow.approvals`), with Revisit. Opening the page marks them seen (`approvalsSeen`), and
 *    the ones new at opening keep their mark until it closes;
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
  const [approvals, setApprovals] = useState<readonly Approval[] | undefined>(undefined);
  const [approvalsError, setApprovalsError] = useState<string | undefined>(undefined);
  const [revisitNotice, setRevisitNotice] = useState<string | undefined>(undefined);
  // What was seen when the page opened: the rows new then keep their mark until it closes.
  const seenNow = useSeen();
  const [seenAtOpen] = useState<Seen>(seenNow);
  const shownSession = card?.summary.session;
  // The repositories jkb knows (what a strategy's scope may name), and the operator's pick of them
  // while choosing; `undefined` until the operator changes it, so the initial scope is the session's.
  const [known, setKnown] = useState<readonly string[] | undefined>(undefined);
  const [chosenScope, setChosenScope] = useState<readonly string[] | undefined>(undefined);
  useEffect(() => {
    if (shownSession === undefined) return;
    let live = true;
    setChosenScope(undefined);
    // A preview of the app default writes nothing and widens nothing: it answers with the repositories.
    void op(sessionStrategyOp(shownSession, null, [], true)).then((r) => {
      const d = decodeSessionStrategy(r);
      if (live) setKnown(d.ok ? d.value.known : []);
    });
    return () => {
      live = false;
    };
  }, [shownSession]);
  const readApprovals = async (s: string): Promise<void> => {
    const d = decodeApprovals(await op(approvalsOp(s)));
    if (!d.ok) {
      setApprovalsError(d.error.message);
      return;
    }
    setApprovalsError(undefined);
    setApprovals(d.value);
    const newest = d.value[0];
    if (newest !== undefined) markSeen(s, newest.row);
  };
  // Read once per session shown: a Revisit reads it again itself.
  useEffect(() => {
    if (shownSession !== undefined) void readApprovals(shownSession);
  }, [shownSession]);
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
  const scope = chosenScope ?? initialScope(card, known ?? []);
  // A strategy other than the app default names at least one repository; the app default names none.
  const choose = async (next: string | null): Promise<void> => {
    if (listing === undefined) return;
    const repos = next === null ? [] : scope;
    if (next !== null && repos.length === 0) {
      setError("Choose at least one repository this strategy applies in.");
      return;
    }
    setBusy(true);
    setError(undefined);
    try {
      const preview = decodeSessionStrategy(await op(sessionStrategyOp(session, next, repos, true)));
      if (!preview.ok) {
        setError(preview.error.message);
        return;
      }
      if (!window.confirm(strategyConfirmWords(next, strategyName(listing.default), preview.value.widens, repos))) return;
      const done = decodeSessionStrategy(await op(sessionStrategyOp(session, next, repos, false)));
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
  const revisit = async (a: Approval, note: string): Promise<void> => {
    setBusy(true);
    setRevisitNotice(undefined);
    try {
      const done = decodeRevisited(await op(revisitOp(a.task.uid, a.row, note)));
      setRevisitNotice(done.ok ? revisitedWords(done.value) : done.error.message);
      await readApprovals(session);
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
            ) : card.grant?.inert === null ? (
              <Explained text={EXPLAIN.agents.sessionStrategy}>{`chosen for this session, in ${card.grant.repos.join(", ")}`}</Explained>
            ) : typeof card.grant?.inert === "string" ? (
              <Explained text={EXPLAIN.agents.strategyNeedsScope}>chosen for this session, but it needs a scope</Explained>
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
                  <Explained text={EXPLAIN.agents.decisionText(d.key, listing?.operator_kinds)}>{d.words}</Explained>
                  {d.always && <span className="muted"> · always</span>}
                </li>
              ))}
            </ul>
          </div>
        </div>
        <ApprovedWithoutYou
          approvals={approvals}
          error={approvalsError}
          fresh={(a) => unseen(seenAtOpen, session, a)}
          now={now}
          onTask={onTask}
          onRevisit={(a, note) => void revisit(a, note)}
          busy={busy}
          notice={revisitNotice}
        />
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
              newest={listing?.strategies.find((s) => strategyName(s.name) === strategyName(b.strategy.name))?.name}
              onTask={onTask}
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
        <StrategyChooser card={card} listing={listing} error={error} choose={choose} busy={busy} known={known} scope={scope} setScope={setChosenScope} />
      </Section>
      <Section id={SECTION_GATE} title="How this session's landings are checked" answers="Whether each landing runs the whole check here first, or the quick check with the full set left to CI.">
        <GateChooser session={session} />
      </Section>
    </div>
  );
}
