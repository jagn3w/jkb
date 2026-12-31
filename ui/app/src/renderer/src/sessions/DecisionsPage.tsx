import { useEffect, useState } from "react";

import {
  approvalsOp,
  decodeApprovals,
  decodeRevisited,
  decodeWaiting,
  decisionsFor,
  holderWords,
  revisitedWords,
  revisitOp,
  waitingOp,
  roleWord,
  strategyLabel,
  strategyName,
  whoOr,
  type Approval,
  type Decision,
  type DecisionToggle,
  type SessionCard,
  type Strategies,
  type WaitingDesign,
} from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { markSeen, splitApprovals, unseen, useSeen, type Seen } from "./approvalsSeen";
import { ApprovedWithoutYou, SECTION_APPROVED } from "./ApprovedWithoutYou";
import { useStrategies } from "./pageData";
import { WaitingForYou } from "./WaitingForYou";
import { grantWords, rulesLine, rulesOf, selfApprovalWords, type RulesBlock } from "./work";
import { mainAgent, otherRulesWords, reviewGateWords, sessionIdentity, sessionToggles, strategyDiffers } from "./workspace";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

/** The section ids a link elsewhere (the header's counts) scrolls to. */
export const SECTION_OTHER_RULES = "agents-rules-other";
export { SECTION_APPROVED };

/** Scroll a section of the page into view, if it is drawn. */
function scrollToSection(id: string): void {
  document.getElementById(id)?.scrollIntoView({ block: "start", behavior: "smooth" });
}

/** A section: its heading, one line on what it answers, and its content, in a block of its own. */
export function Section({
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
export function DecisionGrid({ decisions }: { readonly decisions: readonly Decision[] }): React.JSX.Element {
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

/** One decision as a line in the groups: its words, and where it is limited to some steps. */
export function decisionLine(d: Decision): string {
  return d.key === "edit_design" && d.may && d.phases.length > 0 ? `${d.words}, while ${d.phases.join(" or ")}` : d.words;
}

/** The label of the strategy the session's own decisions come from: its identity, else the app default. */
export function ownStrategyLabel(card: SessionCard, listing: Strategies | undefined): string {
  const defaultName = listing === undefined ? undefined : strategyName(listing.default);
  const identity = sessionIdentity(card, defaultName, listing?.strategies);
  return identity === undefined ? "the app default" : strategyLabel(identity);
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
              <button type="button" className="link task-link" onClick={() => onTask(h.uid)} data-morph={h.uid}>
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
 * *Decisions*, the full page (the Sessions tab design, "Decisions, Agents and Settings"): one line
 * naming the strategy these come from, with *Change in Settings*; then
 * 0. **Designs waiting for you**: every design, in any session or none, whose next actor is you
 *    (`workflow.waiting`), newest submission first, each title opening the design. Read when the page
 *    opens and after a Revisit;
 * 1. **Decisions**: the operator-reserved decisions split into what the main agent may do without
 *    asking and what waits for the operator, computed by `decisionsFor` from the session's OWN
 *    strategy (never mixed with other tasks' rules), and a line to *Tasks on other rules* when some
 *    differ; then **Approved without you**, the designs it approved because its strategy let it
 *    (`workflow.approvals`), with Revisit: the ones that need you (new at opening, or sent back to
 *    you) open, the rest folded under "Decided (N)" (`splitApprovals`). Opening the page marks them
 *    seen (`approvalsSeen`), and the ones new at opening keep their mark until it closes;
 * 2. **Tasks on other rules**: each other strategy and version its open tasks run, with what differs.
 * Nothing here is editable but Revisit: the session's settings are the Settings page's.
 */
export function DecisionsPage({
  card,
  onTask,
  onDesign,
  onChanged,
  onSettings,
  strategies,
}: {
  readonly card: SessionCard | undefined;
  readonly onTask: (uid: string) => void;
  /** Open a task's design in its own tab, as the rail does. */
  readonly onDesign: (uid: string, title: string) => void;
  /** Read the session's card again, after a Revisit. */
  readonly onChanged: () => Promise<void>;
  /** Open the Settings sub-tab, where the strategy is changed. */
  readonly onSettings: () => void;
  /** The strategies listing the host has read: shown until this page's own read of it answers. */
  readonly strategies?: Strategies;
}): React.JSX.Element {
  const { listing } = useStrategies(strategies);
  const [busy, setBusy] = useState(false);
  const [approvals, setApprovals] = useState<readonly Approval[] | undefined>(undefined);
  const [approvalsError, setApprovalsError] = useState<string | undefined>(undefined);
  const [revisitNotice, setRevisitNotice] = useState<string | undefined>(undefined);
  // What was seen when the page opened: the rows new then keep their mark until it closes.
  const seenNow = useSeen();
  const [seenAtOpen] = useState<Seen>(seenNow);
  const [waiting, setWaiting] = useState<readonly WaitingDesign[] | undefined>(undefined);
  const [waitingError, setWaitingError] = useState<string | undefined>(undefined);
  const shownSession = card?.summary.session;
  const readWaiting = async (): Promise<void> => {
    const d = decodeWaiting(await op(waitingOp()));
    if (!d.ok) {
      setWaitingError(d.error.message);
      return;
    }
    setWaitingError(undefined);
    setWaiting(d.value);
  };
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
  // Read once when the page opens: a Revisit reads it again itself.
  useEffect(() => {
    void readWaiting();
  }, []);
  if (card === undefined) return <p className="muted plan-hint">Reading who this session is…</p>;
  const session = card.summary.session;
  const revisit = async (a: Approval, note: string): Promise<void> => {
    setBusy(true);
    setRevisitNotice(undefined);
    try {
      const done = decodeRevisited(await op(revisitOp(a.task.uid, a.row, note)));
      setRevisitNotice(done.ok ? revisitedWords(done.value) : done.error.message);
      await readApprovals(session);
      await readWaiting();
      await onChanged();
    } finally {
      setBusy(false);
    }
  };
  const now = Date.now();
  // New to you as the page opened: the "new" mark, and one half of what needs you.
  const fresh = (a: Approval): boolean => unseen(seenAtOpen, session, a);
  const main = mainAgent(card.agents);
  const role = main?.role ?? null;
  const defaultName = listing === undefined ? undefined : strategyName(listing.default);
  const ownLabel = ownStrategyLabel(card, listing);
  const decisions = decisionsFor(sessionToggles(card, defaultName, listing?.strategies), role);
  const may = decisions.filter((d) => d.may);
  const waits = decisions.filter((d) => !d.may);
  const other = strategyDiffers(card, defaultName, listing?.strategies);
  const finishedHold = (h: (typeof card.holds)[number]): boolean => h.phase === "landed" || h.phase === "cancelled" || h.status === "done" || h.status === "cancelled";
  const { blocks, unreadable } = rulesOf(other.filter((h) => !finishedHold(h)));
  const actor = role === null ? "This session's main agent" : `The ${roleWord(role)}`;
  return (
    <div className="agents-rules decisions-page">
      <p className="session-follows">
        Under <strong>{ownLabel}</strong>
        <span className="muted">
          {", "}
          {card.strategy === null ? (
            <Explained text={EXPLAIN.agents.followsDefault}>the app default</Explained>
          ) : card.grant?.inert === null ? (
            <Explained text={EXPLAIN.agents.sessionStrategy}>{`in ${card.grant.repos.join(", ")}`}</Explained>
          ) : typeof card.grant?.inert === "string" ? (
            <Explained text={EXPLAIN.agents.strategyNeedsScope}>chosen for this session, but it needs a scope</Explained>
          ) : (
            <Explained text={EXPLAIN.agents.sessionStrategy}>chosen for this session</Explained>
          )}
        </span>{" "}
        <button type="button" className="link" data-open-settings="true" aria-description={EXPLAIN.sessions.openSettings} onClick={onSettings}>
          Change in Settings
        </button>
      </p>
      <Section title="Designs waiting for you" answers="Every design, in any session, that only you can approve.">
        <WaitingForYou designs={waiting} error={waitingError} session={session} now={now} kinds={listing?.operator_kinds} onDesign={onDesign} onTask={onTask} />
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
          split={approvals === undefined ? undefined : splitApprovals(approvals, fresh)}
          error={approvalsError}
          fresh={fresh}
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
              <button type="button" className="link task-link" onClick={() => onTask(h.uid)} data-morph={h.uid}>
                {h.title}
              </button>
              <span className="muted">: {h.unreadable === null ? "no strategy recorded" : `its strategy cannot be read: ${h.unreadable}`}</span>
            </p>
          ))}
        </Section>
      )}
    </div>
  );
}
