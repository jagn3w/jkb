import { useEffect, useState } from "react";

import {
  AUTONOMY_IDLE_MAX,
  AUTONOMY_IDLE_MIN,
  decisionsFor,
  decodeSessionGate,
  decodeSessionStrategy,
  describeStrategy,
  sessionGateOp,
  sessionStrategyOp,
  strategyLabel,
  strategyName,
  type SessionCard,
  type SessionGate,
  type Strategies,
  type Strategy,
  type StrategyWiden,
} from "@jkb/core";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { autonomyDisabled, clampIdle } from "./autonomy";
import { DecisionGrid, Section } from "./DecisionsPage";
import { useStrategies } from "./pageData";
import {
  applyChanges,
  changesOf,
  reviewOf,
  previewOf,
  saveRefusal,
  savedSettings,
  shownSettings,
  withoutApplied,
  type AutonomySetting,
  type SettingChange,
  type SettingKind,
  type SettingsDraft,
} from "./settings";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

/**
 * **Strategy for this session's work**, as a controlled input: each strategy once, with its label,
 * one line of description (derived from its decisions when it recorded none) and its decisions as a
 * small grid. The app default carries a tag, and picking it drafts `null` (follow the default). It
 * calls no op: picking one only changes the draft.
 */
function StrategyChooser({
  session,
  listing,
  error,
  value,
  onChange,
  disabled,
}: {
  readonly session: string;
  readonly listing: Strategies | undefined;
  readonly error: string | undefined;
  /** The strategy the form shows: `null` follows the app default. */
  readonly value: string | null;
  readonly onChange: (next: string | null) => void;
  readonly disabled: boolean;
}): React.JSX.Element {
  const defaultName = listing === undefined ? undefined : strategyName(listing.default);
  const defaultEntry = listing?.strategies.find((s) => strategyName(s.name) === defaultName);
  return (
    <fieldset className="session-strategy" disabled={disabled || listing === undefined} aria-label="Strategy for this session's work">
      {listing === undefined && error === undefined && <p className="muted">Reading the strategies…</p>}
      {listing !== undefined && (
        <ul className="session-strategy-list">
          {listing.strategies.map((s: Strategy) => {
            const name = strategyName(s.name);
            const isDefault = name === defaultName;
            const checked = isDefault ? value === null || value === name : value === name;
            return (
              <li key={s.name} data-strategy={s.name} data-checked={checked ? "true" : undefined}>
                <label>
                  <input type="radio" name={`strategy-${session}`} checked={checked} onChange={() => onChange(isDefault ? null : name)} />
                  <strong>{strategyLabel(s.name)}</strong>
                  {isDefault && (
                    <span className="strategy-tag">
                      <Explained text={EXPLAIN.agents.appDefault}>app default</Explained>
                    </span>
                  )}
                  {isDefault && value === name && (
                    <span className="muted">
                      {" "}
                      · <Explained text={EXPLAIN.agents.pinnedDefault}>pinned by name</Explained>
                    </span>
                  )}
                </label>
                {isDefault && value === name && (
                  // The radio is already checked, so it cannot fire: following the default is its own action.
                  <p className="strategy-follow">
                    <button type="button" className="bar-button" data-follow-default="true" onClick={() => onChange(null)}>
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
 * **Applies in**, as a controlled input: the repositories jkb knows, the shown ones checked. The app
 * default names none, so while it is shown the boxes are off.
 */
function ScopeChooser({
  known,
  value,
  onChange,
  disabled,
  followsDefault,
}: {
  /** The repositories jkb knows; `undefined` while they are read. */
  readonly known: readonly string[] | undefined;
  readonly value: readonly string[];
  readonly onChange: (next: readonly string[]) => void;
  readonly disabled: boolean;
  readonly followsDefault: boolean;
}): React.JSX.Element {
  const toggle = (repo: string, on: boolean): void => onChange(on ? [...value.filter((r) => r !== repo), repo] : value.filter((r) => r !== repo));
  return (
    <fieldset className="session-strategy-scope" disabled={disabled || followsDefault} aria-label="Repositories it applies in">
      {known === undefined ? (
        <p className="muted">Reading the repositories jkb knows…</p>
      ) : known.length === 0 ? (
        <p className="muted">jkb knows no repository yet.</p>
      ) : (
        <ul className="session-strategy-repos">
          {known.map((repo) => (
            <li key={repo} data-repo={repo}>
              <label>
                <input type="checkbox" checked={!followsDefault && value.includes(repo)} onChange={(e) => toggle(repo, e.currentTarget.checked)} /> {repo}
              </label>
            </li>
          ))}
        </ul>
      )}
      {followsDefault ? (
        <p className="muted">{EXPLAIN.settings.scopeOfDefault}</p>
      ) : (
        <p className="muted session-strategy-scope-note">
          <Explained text={EXPLAIN.agents.strategyScope}>Choose at least one</Explained>
        </p>
      )}
    </fieldset>
  );
}

/**
 * **How this session's landings are checked**, as a controlled input: `local`, the whole check before
 * every landing (the default), or `ci`, the quick check of the change with the full set left to CI.
 */
function GateChooser({
  session,
  value,
  onChange,
  disabled,
}: {
  readonly session: string;
  readonly value: SessionGate;
  readonly onChange: (next: SessionGate) => void;
  readonly disabled: boolean;
}): React.JSX.Element {
  const option = (gate: SessionGate, label: React.JSX.Element): React.JSX.Element => (
    <li data-gate={gate} data-checked={value === gate ? "true" : undefined}>
      <label>
        <input type="radio" name={`gate-${session}`} checked={value === gate} onChange={() => onChange(gate)} />
        {label}
      </label>
    </li>
  );
  return (
    <fieldset className="session-gate" disabled={disabled} aria-label="How this session's landings are checked">
      <ul className="session-strategy-list session-gate-list">
        {option("local", <Explained text={EXPLAIN.agents.landingLocal}>The whole check, before every landing</Explained>)}
        {option("ci", <Explained text={EXPLAIN.agents.landingCi}>The quick check now, the full set on CI</Explained>)}
      </ul>
    </fieldset>
  );
}

/** **Work autonomously**, as a controlled input: on or off, and the idle minutes before a reminder. */
function AutonomyChooser({
  value,
  onChange,
  blocked,
  disabled,
}: {
  readonly value: AutonomySetting;
  readonly onChange: (next: AutonomySetting) => void;
  /** Why it cannot be switched now (`autonomyDisabled`), or `undefined`. */
  readonly blocked: string | undefined;
  readonly disabled: boolean;
}): React.JSX.Element {
  return (
    <fieldset className="session-autonomy-setting" disabled={disabled || blocked !== undefined} aria-label="Work autonomously">
      <label>
        <input type="checkbox" checked={value.on} onChange={(e) => onChange({ ...value, on: e.currentTarget.checked })} />{" "}
        <Explained text={EXPLAIN.sessions.autonomy}>Remind this session to keep working when it sits idle with ready work</Explained>
      </label>
      <label className="session-autonomy-idle">
        after{" "}
        <input
          type="number"
          min={AUTONOMY_IDLE_MIN}
          max={AUTONOMY_IDLE_MAX}
          value={value.idleMin}
          disabled={!value.on}
          aria-label="Idle minutes before a reminder"
          onChange={(e) => onChange({ ...value, idleMin: clampIdle(Number(e.currentTarget.value)) })}
        />{" "}
        <Explained text={EXPLAIN.sessions.autonomyIdle}>idle minutes</Explained>
      </label>
      {blocked !== undefined && <p className="muted">{blocked}</p>}
    </fieldset>
  );
}

/** A refusal beside the field it refused. */
function Refused({ text }: { readonly text: string | undefined }): React.JSX.Element | null {
  return text === undefined ? null : (
    <p className="error settings-refused" role="alert">
      {text}
    </p>
  );
}

/** The review Save… shows before anything is written: what changes, then Apply or Back. */
interface Review {
  readonly changes: readonly SettingChange[];
  readonly widens: readonly StrategyWiden[];
}

/**
 * *Settings*, the full page (the Sessions tab design, "Settings change only on an explicit Save"): the
 * session's strategy, the repositories it applies in, how its landings are checked and whether it
 * works autonomously, as one form with a draft (`settings.ts`). Editing a control only changes the
 * draft; the page then shows **Save…** and **Cancel**. Save… checks `saveRefusal`, asks jkb what a
 * strategy or scope change widens (`session.strategy` with `preview`, which writes nothing), and
 * shows the review in the page, naming the session, each change, the repositories and the tasks that
 * would stop waiting on you, with **Apply** and **Back**. Only Apply writes (`applyChanges`), in a
 * fixed order, stopping at the first refusal, which is shown beside its field; what did not apply
 * stays drafted. Cancel restores every control to what jkb holds. The draft is this page's alone, so
 * leaving the page or the session discards it.
 */
export function SettingsPage({
  card,
  name,
  onChanged,
  onDirty,
  strategies,
}: {
  readonly card: SessionCard | undefined;
  /** The session's name, as the strip and header show it: the review names it. */
  readonly name: string;
  /** Read the session's card again, after an Apply. */
  readonly onChanged: () => Promise<void>;
  /** Whether the draft has changes, for the sub-tab's dot; `false` once the page closes. */
  readonly onDirty?: (dirty: boolean) => void;
  /** The strategies listing the host has read: shown until this page's own read of it answers. */
  readonly strategies?: Strategies;
}): React.JSX.Element {
  const { listing, error: listingError, reread } = useStrategies(strategies);
  const session = card?.summary.session;
  const [known, setKnown] = useState<readonly string[] | undefined>(undefined);
  const [gate, setGate] = useState<SessionGate | undefined>(undefined);
  const [gateError, setGateError] = useState<string | undefined>(undefined);
  const [gateAsked, setGateAsked] = useState(0);
  const [draft, setDraft] = useState<SettingsDraft>({});
  const [review, setReview] = useState<Review | undefined>(undefined);
  const [refused, setRefused] = useState<Partial<Record<SettingKind | "save", string>>>({});
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    if (session === undefined) return;
    let live = true;
    // A preview of the app default writes nothing and widens nothing: it answers with the repositories.
    void op(sessionStrategyOp(session, null, [], true)).then((r) => {
      const d = decodeSessionStrategy(r);
      if (live) setKnown(d.ok ? d.value.known : []);
    });
    return () => {
      live = false;
    };
  }, [session]);
  useEffect(() => {
    if (session === undefined) return;
    let live = true;
    void op(sessionGateOp(session)).then((r) => {
      const d = decodeSessionGate(r);
      if (!live) return;
      if (d.ok) {
        setGate(d.value);
        setGateError(undefined);
      } else setGateError(d.error.message);
    });
    return () => {
      live = false;
    };
  }, [session, gateAsked]);
  const saved = card === undefined ? undefined : savedSettings(card, gate ?? "local", known ?? []);
  const changes = saved === undefined ? [] : changesOf(saved, draft);
  const dirty = changes.length > 0;
  useEffect(() => onDirty?.(dirty), [dirty, onDirty]);
  useEffect(() => () => onDirty?.(false), [onDirty]);
  if (card === undefined || saved === undefined || session === undefined) return <p className="muted plan-hint">Reading who this session is…</p>;
  const shown = shownSettings(saved, draft);
  const defaultName = listing === undefined ? "the app default" : strategyName(listing.default);
  const locked = busy || review !== undefined;
  // Every control's change lands here, and only here: nothing is written until Apply.
  const touch = (patch: SettingsDraft): void => setDraft((d) => ({ ...d, ...patch }));
  const save = async (): Promise<void> => {
    const no = saveRefusal(shown);
    if (no !== undefined) {
      setRefused({ save: no });
      return;
    }
    if (changes.length === 0) return;
    setBusy(true);
    setRefused({});
    try {
      const ask = previewOf(session, changes);
      let widens: readonly StrategyWiden[] = [];
      if (ask !== undefined) {
        const preview = decodeSessionStrategy(await op(ask));
        if (!preview.ok) {
          setRefused({ [changes.some((c) => c.kind === "strategy") ? "strategy" : "repos"]: preview.error.message });
          return;
        }
        widens = preview.value.widens;
      }
      setReview({ changes, widens });
    } finally {
      setBusy(false);
    }
  };
  const apply = async (): Promise<void> => {
    if (review === undefined) return;
    setBusy(true);
    try {
      const done = await applyChanges(session, review.changes, card.repo ?? null, op);
      // What jkb holds now is read before the applied fields leave the draft, so no control flickers back.
      if (done.applied.some((k) => k === "strategy" || k === "repos")) reread();
      if (done.applied.includes("gate")) setGateAsked((n) => n + 1);
      await onChanged();
      setDraft((d) => withoutApplied(d, done.applied));
      setRefused(done.refused === undefined ? {} : { [done.refused.kind]: done.refused.message });
      setReview(undefined);
    } finally {
      setBusy(false);
    }
  };
  const cancel = (): void => {
    setDraft({});
    setRefused({});
  };
  const watch = card.autonomy ?? null;
  return (
    <div className="agents-rules settings-page">
      <Section title="Strategy for this session's work" answers="Which rules this session's tasks follow from now on. Each lists who may approve designs, land and edit designs.">
        <StrategyChooser session={session} listing={listing} error={listingError} value={shown.strategy} onChange={(strategy) => touch({ strategy })} disabled={locked} />
        <Refused text={refused.strategy} />
      </Section>
      <Section title="Applies in" answers="The repositories this session's strategy applies in: its coordinator decides more only for their tasks.">
        <ScopeChooser known={known} value={shown.repos} onChange={(repos) => touch({ repos })} disabled={locked} followsDefault={shown.strategy === null} />
        <Refused text={refused.repos} />
      </Section>
      <Section title="How landings are checked" answers="Whether each landing runs the whole check here first, or the quick check with the full set left to CI.">
        {gate === undefined && gateError === undefined && <p className="muted">Reading how this session&apos;s landings are checked…</p>}
        {gateError !== undefined && <p className="error">{gateError}</p>}
        <GateChooser session={session} value={shown.gate} onChange={(g) => touch({ gate: g })} disabled={locked || gate === undefined} />
        <Refused text={refused.gate} />
      </Section>
      <Section title="Work autonomously" answers="Whether jkb reminds this session to keep working when it sits idle with ready tasks.">
        <AutonomyChooser value={shown.autonomy} onChange={(autonomy) => touch({ autonomy })} blocked={autonomyDisabled(watch, true)} disabled={locked} />
        <Refused text={refused.autonomy} />
      </Section>
      {review !== undefined ? (
        <section className="settings-review" aria-label="Review the changes">
          <h3>Review the changes</h3>
          {(() => {
            const parts = reviewOf(name, review.changes, review.widens, defaultName);
            return (
              <>
                <p className="settings-review-head">{parts.head}</p>
                <ul className="settings-review-list">
                  {parts.lines.map((l) => (
                    <li key={l.kind} data-change={l.kind}>
                      <strong>{l.change}</strong>
                      {l.detail !== "" && <span> {l.detail}</span>}
                      {l.tasks.length > 0 && (
                        <ul className="settings-review-tasks" aria-label="Tasks that would stop waiting on you">
                          {l.tasks.map((t) => (
                            <li key={t}>{t}</li>
                          ))}
                        </ul>
                      )}
                    </li>
                  ))}
                </ul>
              </>
            );
          })()}
          <div className="settings-actions">
            <button type="button" className="primary" data-apply="true" disabled={busy} aria-description={EXPLAIN.settings.apply} onClick={() => void apply()}>
              Apply
            </button>
            <button type="button" className="bar-button" disabled={busy} aria-description={EXPLAIN.settings.back} onClick={() => setReview(undefined)}>
              Back
            </button>
          </div>
        </section>
      ) : (
        dirty && (
          <div className="settings-actions settings-footer">
            <Explained text={EXPLAIN.settings.unsaved} className="settings-unsaved">
              {changes.length === 1 ? "1 unsaved change" : `${changes.length} unsaved changes`}
            </Explained>
            <button type="button" className="primary" data-save="true" disabled={busy || !dirty} aria-description={EXPLAIN.settings.save} onClick={() => void save()}>
              Save…
            </button>
            <button type="button" className="bar-button" disabled={busy} aria-description={EXPLAIN.settings.cancel} onClick={cancel}>
              Cancel
            </button>
            <Refused text={refused.save} />
          </div>
        )
      )}
    </div>
  );
}
