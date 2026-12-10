import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import {
  decodeSessionSummaries,
  joinSessions,
  sessionSummaryOp,
  type ExecView,
  type GitPlace,
  type SessionCard,
  type SessionHint,
  type SessionRow,
} from "@jkb/core";

import { RequestsPanel, OutputView, ReviewRun } from "../executions/RequestsPane";
import { useRequests } from "../executions/RequestsProvider";
import { afterDecline, afterRun, reviewKey, reviewTarget } from "../executions/review";
import { TimelinePane } from "../executions/TimelinePane";
import { useNavigation } from "../navigation";
import { AgentsRules } from "../sessions/AgentsRules";
import { MAX_PAGES, loadHolders, loadPrompts, promptName, type Holders, type Prompts } from "../sessions/data";
import { useJump } from "../sessions/jump";
import { useNeedsInput } from "../sessions/NeedsInputProvider";
import { owningTerminals } from "../sessions/resume";
import { containerPathOf } from "../../../shared/terminal";
import { checkAgain } from "../sessions/sweep";
import { TerminalArea } from "../sessions/TerminalArea";
import type { TerminalEntry } from "../terminal/state";
import { TerminalPane } from "../terminal/TerminalPane";
import { useTerminals } from "../terminal/TerminalProvider";
import {
  HOLDS_SHOWN,
  directoryGone,
  distinctNames,
  endedGroups,
  endedWhy,
  holdLine,
  inkOf,
  matchesSearch,
  nameOf,
  needOf,
  needWords,
  paneStep,
  roleSummary,
  shortSpan,
  stripOf,
  whatItDid,
} from "../sessions/workspace";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

type Loaded<T> = { readonly kind: "loading" } | { readonly kind: "loaded"; readonly value: T } | { readonly kind: "failed"; readonly message: string };

/** The session last picked, a per-window convenience (D53.1). */
const SELECTED_KEY = "jkb.app.sessions.selected";

/** What a session's directory says, read from git's files by main: its checkout, or why not. */
type PlaceRead = { readonly ok: true; readonly place: GitPlace } | { readonly ok: false; readonly gone: boolean };

/** What floats over the terminal: never resizing it. */
type Overlay =
  /** `held`: the request as the review last acted on it, shown once it has left the open list. */
  | { readonly kind: "review"; readonly id: string; readonly held?: ExecView }
  | { readonly kind: "output"; readonly id: string }
  | { readonly kind: "timeline" }
  | { readonly kind: "holds" };

const clock = (ms: number): string => new Date(ms).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });

/**
 * The Sessions tab: the session workspace (the Sessions tab design; the Executions tab folded in here
 * on 2026-12-09). A one-row **strip** of chips picks the session, live ones in start order, each
 * named by its work, with the red dot when it needs the operator; *More sessions* floats over the
 * terminal with every other session, ended ones of the last 7 days grouped by day. The main area is
 * the session's terminal, in one of three states (`TerminalArea`), under one fixed header line naming
 * it, its role, its branch and its last event, and its holds. Beside it a fixed side panel holds its
 * run requests (**Requests**) and who it is and what it may do (**Agents & rules**). Overlays — a
 * request's review, a run's output, the timeline — float over the terminal and never resize it.
 * Nothing takes keyboard focus on its own: a new request or a state change only moves a dot.
 *
 * The registry is re-read on Refresh and whenever a notification moves, as before; the requests are
 * live by `exec/requests` (`RequestsProvider`).
 */
export function SessionsTab(): React.JSX.Element {
  const needs = useNeedsInput();
  const requests = useRequests();
  const nav = useNavigation();
  const terminals = useTerminals();
  const shown = nav.active === "sessions";
  /** A pane terminal no registry row names (*Contribute*), picked from its own chip. */
  const [termPick, setTermPick] = useState<number | undefined>(undefined);
  const [pages, setPages] = useState(MAX_PAGES);
  const [listing, setListing] = useState<Loaded<Holders>>({ kind: "loading" });
  const [prompts, setPrompts] = useState<Loaded<Prompts>>({ kind: "loading" });
  const [places, setPlaces] = useState<ReadonlyMap<string, PlaceRead>>(new Map());
  const [cards, setCards] = useState<ReadonlyMap<string, SessionCard>>(new Map());
  const [selected, setSelected] = useState<string | undefined>(undefined);
  const [pinned, setPinned] = useState<readonly string[]>([]);
  const [side, setSide] = useState<"requests" | "agents">("requests");
  const [overlay, setOverlay] = useState<Overlay | undefined>(undefined);
  const [more, setMore] = useState(false);
  const generation = useRef(0);
  const promptGeneration = useRef(0);
  const summaryGeneration = useRef(0);

  useEffect(() => {
    try {
      const s = window.localStorage.getItem(SELECTED_KEY);
      if (s !== null) setSelected(s);
    } catch {
      // Storage unavailable: the first live session is picked.
    }
  }, []);
  // The pane's terminals, as the strip offers them.
  const paneTerminals = useMemo(() => terminals.state.entries.filter((e) => e.placement === "pane"), [terminals.state.entries]);
  const paneRef = useRef(paneTerminals);
  paneRef.current = paneTerminals;
  const selectTerminal = terminals.select;
  /**
   * The person picks a session: it is shown, and the pane terminal running it (if the app runs it)
   * comes forward in the pane and takes the focus. Nothing else moves the focus.
   */
  const pick = useCallback(
    (session: string) => {
      setSelected(session);
      setTermPick(undefined);
      const owner = paneRef.current.find((e) => e.spec.sessionUuid === session && (e.status.kind === "starting" || e.status.kind === "running"));
      if (owner !== undefined) selectTerminal(owner.key);
      setOverlay((o) => (o?.kind === "timeline" ? o : undefined));
      try {
        window.localStorage.setItem(SELECTED_KEY, session);
      } catch {
        // Storage unavailable: kept for this window only.
      }
    },
    [selectTerminal],
  );

  const load = useCallback(async () => {
    const mine = ++generation.current;
    setListing((l) => (l.kind === "loaded" ? l : { kind: "loading" }));
    const answer = await loadHolders(op, true, pages);
    if (mine === generation.current) {
      setListing(answer.ok ? { kind: "loaded", value: answer.value } : { kind: "failed", message: answer.error.message });
    }
    return answer;
  }, [pages]);
  // The container's sweep main ran at app start (once the container was up): re-read once it is
  // done, so a session it proved ended shows Ended with *Resume here* without anyone asking.
  useEffect(() => {
    let live = true;
    void window.jkb.sessions.sweep("start").then((a) => {
      if (live && (a.ok || (a.ended?.length ?? 0) > 0)) void load();
    });
    return () => {
      live = false;
    };
  }, [load]);
  /** *Check again*, from *Live elsewhere*: the sweep, then a re-read; what to say if it is still live. */
  const checkSession = useCallback(
    async (session: string): Promise<string | undefined> =>
      (
        await checkAgain(
          () => window.jkb.sessions.sweep("again"),
          load,
          (a) => !a.ok || a.value.holders.some((h) => h.session === session && h.endedAt === null),
        )
      ).notice,
    [load],
  );
  const loadDesignPrompts = useCallback(async () => {
    const mine = ++promptGeneration.current;
    const answer = await loadPrompts(op);
    if (mine !== promptGeneration.current) return;
    setPrompts(answer.ok ? { kind: "loaded", value: answer.value } : { kind: "failed", message: answer.error.message });
  }, []);
  // Read again when a notification moves: a session that just asked for something, or was answered,
  // has news in the registry too.
  useEffect(() => {
    void load();
    void loadDesignPrompts();
  }, [needs.records, load, loadDesignPrompts]);

  const rows = useMemo(
    () =>
      joinSessions(listing.kind === "loaded" ? listing.value.holders : [], needs.records, {
        prompts: prompts.kind === "loaded" ? prompts.value.prompts : [],
        ended: true,
      }),
    [listing, needs.records, prompts],
  );
  const now = Date.now();
  // A live session not seen for 7 days leaves the strip for *More sessions*' "Not seen since" (`isStale`),
  // judged as of the render that read the listing, like the ended groups below.
  const { strip, more: liveMore, stale } = useMemo(() => stripOf(rows, pinned, selected, Date.now()), [rows, pinned, selected]);
  // A session the app just launched may not be in the registry yet: its terminal stands for it.
  const launched = selected === undefined ? undefined : paneTerminals.find((e) => e.spec.sessionUuid === selected);
  const row =
    termPick !== undefined
      ? undefined
      : (rows.find((r) => r.session === selected) ?? (launched === undefined ? undefined : launchedRow(launched)) ?? strip[0]);
  // A pane terminal the strip has no session chip for: a Contribute, or a launch not yet listed.
  const terminalChips = paneTerminals.filter(
    (e) => e.spec.sessionUuid === undefined || (!strip.some((r) => r.session === e.spec.sessionUuid) && e.spec.sessionUuid !== row?.session),
  );

  // The pane and the selection, as ONE decision (`paneStep`): a launch elsewhere (Play, Discuss,
  // Contribute) selects its terminal in the pane, and the strip follows; only when the pane did not
  // move and the selected session is Here in another terminal (a re-attach relaunched it with
  // `focus: false`) is its terminal brought forward, taking no focus. Two effects each deciding one
  // half selected each other back and forth forever when one batch relaunched one session and opened
  // another.
  const paneSeen = useRef<number | undefined>(undefined);
  const ownerKey = row === undefined ? undefined : owningTerminals(terminals.state.entries).get(row.session)?.key;
  useEffect(() => {
    const key = terminals.state.pane;
    const step = paneStep(paneSeen.current, key, ownerKey);
    if (step.kind === "bring") selectTerminal(step.key, { focus: false });
    if (step.kind !== "follow") return;
    paneSeen.current = key;
    const entry = paneRef.current.find((e) => e.key === key);
    if (entry === undefined) return;
    if (entry.spec.sessionUuid === undefined) {
      setTermPick(entry.key);
      return;
    }
    setTermPick(undefined);
    setSelected(entry.spec.sessionUuid);
  }, [terminals.state.pane, ownerKey, selectTerminal]);
  // Grouped as of when the listing was read: a re-render does not regroup it.
  const ended = useMemo(() => endedGroups(rows, Date.now()), [rows]);

  // The sessions named: the strip's, and the ended ones *More sessions* lists for the last 7 days.
  const named = useMemo(() => {
    const out: SessionRow[] = [...strip, ...liveMore, ...stale, ...ended.groups.flatMap((g) => g.rows)];
    if (row !== undefined && !out.includes(row)) out.push(row);
    return out;
  }, [strip, liveMore, stale, ended, row]);

  // Each named session's checkout, read once per directory: its branch and repo for `session.summary`.
  useEffect(() => {
    const dirs = [...new Set(named.map((r) => r.cwd).filter((c) => c !== "" && !places.has(c)))];
    if (dirs.length === 0) return;
    let live = true;
    void Promise.all(dirs.map(async (cwd) => [cwd, await window.jkb.sessions.place(cwd)] as const)).then((read) => {
      if (!live) return;
      setPlaces((was) => {
        const next = new Map(was);
        for (const [cwd, p] of read) next.set(cwd, p.ok ? { ok: true, place: p.value } : { ok: false, gone: directoryGone(cwd, p.error) });
        return next;
      });
    });
    return () => {
      live = false;
    };
  }, [named, places]);

  // Their names, holds and agents, in one read.
  const summarize = useCallback(async () => {
    const mine = ++summaryGeneration.current;
    const hints: SessionHint[] = named.map((r) => {
      const p = places.get(r.cwd);
      return p?.ok === true
        ? { session: r.session, repo: p.place.repo, ...(p.place.branch === null ? {} : { branch: p.place.branch }) }
        : { session: r.session };
    });
    if (hints.length === 0) return;
    const answer = decodeSessionSummaries(await op(sessionSummaryOp(hints)));
    if (mine !== summaryGeneration.current || !answer.ok) return;
    setCards(new Map(answer.value.map((c) => [c.summary.session, c])));
  }, [named, places]);
  useEffect(() => {
    void summarize();
  }, [summarize, requests.version]);

  const titles = prompts.kind === "loaded" ? prompts.value.titles : new Map<string, string>();
  const names = useMemo(
    () =>
      distinctNames(
        named.map((r) => ({
          session: r.session,
          name: nameOf(r, cards.get(r.session), clock, r.prompt === null ? undefined : promptName(r.prompt, titles)),
          branch: cards.get(r.session)?.branch ?? null,
        })),
      ),
    [named, cards, titles],
  );
  const nameFor = (r: SessionRow): string => names.get(r.session) ?? nameOf(r, cards.get(r.session), clock);

  // Where the tab is, for the top bar's *Back*: the session shown, and the Timeline overlay when it
  // is open. A session the tab can no longer show (gone from the registry, no terminal running it)
  // is a place that is gone.
  const shownSession = row?.session;
  const shownName = row === undefined ? undefined : nameFor(row);
  const timelineOpen = overlay?.kind === "timeline" ? nav.timelineRequest : undefined;
  const { here } = nav;
  // Until the registry has been read, nothing is known to be gone.
  const listed = listing.kind === "loaded";
  useEffect(() => {
    const exists = (p: { readonly session?: string }): boolean =>
      p.session === undefined ||
      !listed ||
      rows.some((r) => r.session === p.session) ||
      paneRef.current.some((e) => e.spec.sessionUuid === p.session);
    here(
      {
        tab: "sessions",
        ...(shownSession === undefined ? {} : { session: shownSession }),
        ...(timelineOpen === undefined ? {} : { timeline: { scope: timelineOpen.scope, id: timelineOpen.id } }),
        ...(timelineOpen !== undefined ? { label: "the Timeline" } : shownName === undefined ? {} : { label: shownName }),
      },
      exists,
    );
  }, [here, shownSession, shownName, timelineOpen, rows, listed]);

  // *Back*, and a session another tab asked for.
  const sessionAsked = useRef(0);
  useEffect(() => {
    const req = nav.sessionRequest;
    if (req === undefined || req.seq === sessionAsked.current) return;
    sessionAsked.current = req.seq;
    pick(req.session);
    setPinned((p) => (p.includes(req.session) ? p : [...p, req.session]));
  }, [nav.sessionRequest, pick]);
  // A timeline link opens the Timeline overlay.
  const timelineAsked = useRef(0);
  useEffect(() => {
    const req = nav.timelineRequest;
    if (req === undefined || req.seq === timelineAsked.current) return;
    timelineAsked.current = req.seq;
    setOverlay({ kind: "timeline" });
  }, [nav.timelineRequest]);

  useEffect(() => {
    if (overlay === undefined) return;
    const onKey = (e: KeyboardEvent): void => {
      if (e.key === "Escape" && shown) setOverlay(undefined);
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [overlay, shown]);

  const refresh = (): void => {
    needs.refresh();
    requests.reload();
    setPlaces(new Map());
    void load();
    void loadDesignPrompts();
  };

  const pendingOf = (session: string): number => requests.pendingSessions.get(session) ?? 0;
  const card = row === undefined ? undefined : cards.get(row.session);
  const sessionRequests: readonly ExecView[] = row === undefined ? [] : (requests.open ?? []).filter((v) => v.session === row.session);
  const { openTask } = useJump(row?.session);
  // The session's checkout, as main read it from git's files: where *Shell here* opens.
  const place = row === undefined ? undefined : places.get(row.cwd);
  const shellRoot = place?.ok === true ? place.place.root : undefined;
  const shellAt = (root: string): void => {
    const roots = terminals.roots;
    if (roots === undefined) return;
    // `root` is the host's spelling (main read git there); the shell runs in the container.
    terminals.open({ target: "container", cwd: containerPathOf(root, roots) ?? roots.containerRepos, argv: [], title: "shell" }, "drawer");
  };
  const reviewed = overlay?.kind === "review" ? reviewTarget(requests.open, overlay) : undefined;

  return (
    <div className="sessions-tab">
      <header className="design-bar session-strip">
        <h1 className="sr-only">Sessions</h1>
        <div className="session-chips" role="tablist" aria-label="Sessions">
          {strip.map((r) => (
            <Chip
              key={r.session}
              row={r}
              name={nameFor(r)}
              selected={r.session === row?.session}
              ink={inkOf(r, cards.get(r.session), now)}
              dot={needOf(r.notify, pendingOf(r.session)) !== undefined || requests.unseenSessions.has(r.session)}
              onPick={() => pick(r.session)}
              onDrop={r.live ? undefined : () => setPinned((p) => p.filter((s) => s !== r.session))}
            />
          ))}
          {terminalChips.map((e) => (
            <span key={`t${e.key}`} className="session-chip" data-ink="working" data-selected={termPick === e.key || undefined}>
              <button
                type="button"
                role="tab"
                aria-selected={termPick === e.key}
                className="chip-pick"
                title={e.spec.title}
                onClick={() => {
                  if (e.spec.sessionUuid !== undefined) pick(e.spec.sessionUuid);
                  else {
                    setTermPick(e.key);
                    terminals.select(e.key);
                  }
                }}
              >
                <span className="chip-name">{e.spec.title}</span>
              </button>
            </span>
          ))}
        </div>
        <div className="more-sessions-anchor">
          <button type="button" className="bar-button" aria-expanded={more} aria-haspopup="dialog" onClick={() => setMore(!more)}>
            More sessions{liveMore.length > 0 ? ` (${liveMore.length} live)` : ""} ▾
          </button>
          {more && (
            <MoreSessions
              live={liveMore}
              stale={stale}
              groups={ended.groups}
              older={ended.older}
              cards={cards}
              places={places}
              name={nameFor}
              truncated={listing.kind === "loaded" && listing.value.truncated}
              onFurther={() => setPages((n) => n + MAX_PAGES)}
              onPick={(r) => {
                // An ended session, or a live one not seen for 7 days, takes a chip only once picked.
                if (!r.live || stale.includes(r)) setPinned((p) => (p.includes(r.session) ? p : [...p, r.session]));
                pick(r.session);
                setMore(false);
              }}
              onClose={() => setMore(false)}
            />
          )}
        </div>
        <span className="spacer" />
        <button type="button" className="bar-button" onClick={refresh}>
          Refresh
        </button>
      </header>
      {(needs.problem !== undefined || prompts.kind === "failed") && (
        <div className="sessions-notices">
          {needs.problem !== undefined && (
            <p className="design-notice" role="status">
              {needs.problem}
            </p>
          )}
          {prompts.kind === "failed" && (
            <p className="design-notice" role="status">
              Cannot list the designs' prompts: {prompts.message}
            </p>
          )}
        </div>
      )}
      <div className="sessions-work">
        <section className="session-main" aria-label="Session">
          {/* The header's slot is there whether or not a session is: the stage's height never changes. */}
          <div className="session-header-slot">
            {row !== undefined && (
              <SessionHeader
                row={row}
                card={card}
                name={nameFor(row)}
                need={needOf(row.notify, pendingOf(row.session))}
                onRole={() => setSide("agents")}
                onTimeline={() => nav.openTimeline("session", row.session)}
                onHolds={() => setOverlay({ kind: "holds" })}
                {...(shellRoot === undefined ? {} : { onShell: () => shellAt(shellRoot) })}
                onTask={(uid) => void openTask(uid)}
              />
            )}
          </div>
          <div className="session-stage">
            {/* Always mounted while the tab is: each session's screen is put in it once and never moved.
                Everything else in this area covers it, and nothing here unmounts it. */}
            <TerminalPane />
            {row === undefined && termPick === undefined && (
              <div className="sessions-list stage-cover">
                {listing.kind === "failed" ? (
                  <p className="muted plan-hint">Cannot list sessions: {listing.message}</p>
                ) : listing.kind === "loading" ? (
                  <p className="muted plan-hint">Loading sessions…</p>
                ) : (
                  <p className="muted plan-hint">No live sessions. More sessions lists the ended ones.</p>
                )}
              </div>
            )}
            {row !== undefined && (
              <TerminalArea
                key={row.session}
                row={row}
                card={card}
                prompt={row.prompt}
                requests={sessionRequests}
                shown={shown}
                name={nameFor(row)}
                onTask={(uid) => void openTask(uid)}
                onCheckAgain={() => checkSession(row.session)}
              />
            )}
            {overlay !== undefined && overlay.kind !== "timeline" && (
              <div className="session-overlay" role="dialog" aria-label={overlay.kind === "review" ? "Review & run" : overlay.kind === "output" ? "Output" : "Tasks"}>
                {overlay.kind === "review" &&
                  (reviewed === undefined ? (
                    <div className="overlay-body">
                      <p className="muted">That request is no longer waiting.</p>
                      <button type="button" className="bar-button" onClick={() => setOverlay(undefined)}>
                        Close
                      </button>
                    </div>
                  ) : (
                    // Keyed by the request: another request's review starts from nothing.
                    <ReviewRun
                      key={reviewKey(overlay)}
                      request={reviewed}
                      onClose={() => setOverlay(undefined)}
                      onStarted={(id) => setOverlay(afterRun(id))}
                      onDeclined={(v) => setOverlay(afterDecline(v))}
                    />
                  ))}
                {overlay.kind === "output" && <OutputView key={reviewKey(overlay)} id={overlay.id} onClose={() => setOverlay(undefined)} />}
                {overlay.kind === "holds" && card !== undefined && (
                  <HoldsList card={card} onTask={(uid) => void openTask(uid)} onClose={() => setOverlay(undefined)} />
                )}
              </div>
            )}
            <div className="session-overlay" role="dialog" aria-label="Timeline" hidden={overlay?.kind !== "timeline"}>
              <div className="overlay-head">
                <strong>History</strong>
                <span className="spacer" />
                <button type="button" className="bar-button" onClick={() => setOverlay(undefined)} aria-label="Close the history">
                  ×
                </button>
              </div>
              <div className="overlay-body">
                <TimelinePane
                  shown={shown && overlay?.kind === "timeline"}
                  naming={(s) => ({ name: names.get(s), card: cards.get(s) })}
                  onRun={(id) => setOverlay({ kind: "output", id })}
                />
              </div>
            </div>
          </div>
        </section>
        <aside className="session-side" aria-label="Session panel">
          <div className="segmented session-side-switch" role="radiogroup" aria-label="Panel">
            {(
              [
                ["requests", "Requests"],
                ["agents", "Agents & rules"],
              ] as const
            ).map(([id, label]) => (
              <button
                key={id}
                type="button"
                role="radio"
                aria-checked={side === id}
                className="bar-button"
                data-active={side === id ? "true" : undefined}
                onClick={() => setSide(id)}
              >
                {label}
                {id === "requests" && row !== undefined && pendingOf(row.session) > 0 && <span className="needs-dot" aria-label="waiting" />}
              </button>
            ))}
          </div>
          {row === undefined ? (
            <p className="muted plan-hint">Pick a session.</p>
          ) : side === "requests" ? (
            <RequestsPanel
              session={row.session}
              onReview={(id) => setOverlay({ kind: "review", id })}
              onOutput={(id) => setOverlay({ kind: "output", id })}
              onSession={(s) => {
                pick(s);
                setPinned((p) => (p.includes(s) ? p : [...p, s]));
              }}
            />
          ) : (
            <div className="session-side-body">
              <AgentsRules card={card} onTask={(uid) => void openTask(uid)} />
            </div>
          )}
        </aside>
      </div>
    </div>
  );
}

/**
 * A session the app launched that the registry does not list yet, from the terminal running it: live,
 * where its terminal started, and nothing else known.
 */
function launchedRow(e: TerminalEntry): SessionRow | undefined {
  const session = e.spec.sessionUuid;
  if (session === undefined) return undefined;
  return { session, live: true, holders: [], cwd: e.spec.cwd, startedAt: null, seenAt: null, endedAt: null, endReason: null, notify: null, needsInput: false, prompt: null };
}

/** One chip: the session's name and, when it needs the operator, the red dot; its state as ink weight. */
export function Chip({
  row,
  name,
  selected,
  ink,
  dot,
  onPick,
  onDrop,
}: {
  readonly row: SessionRow;
  readonly name: string;
  readonly selected: boolean;
  readonly ink: ReturnType<typeof inkOf>;
  readonly dot: boolean;
  readonly onPick: () => void;
  /** An ended chip's ×: drops the chip, and does nothing to its session. */
  readonly onDrop: (() => void) | undefined;
}): React.JSX.Element {
  return (
    <span className="session-chip" data-ink={ink.kind} data-selected={selected || undefined}>
      <button type="button" role="tab" aria-selected={selected} className="chip-pick" onClick={onPick} title={`${name}\n${row.session}`}>
        {dot && <span className="needs-dot" aria-label="needs you" />}
        <span className="chip-name">{name}</span>
        {ink.kind === "stalled" && <span className="chip-stalled">{ink.text}</span>}
      </button>
      {onDrop !== undefined && (
        <button type="button" className="chip-drop" aria-label={`Drop ${name} from the strip`} title="Drop the chip; the session is left as it is" onClick={onDrop}>
          ×
        </button>
      )}
    </span>
  );
}

/**
 * The one fixed header line: name · role summary · branch · last event, then the holds, each "title
 * — phase" (bound-only ones dimmed) with "+N" for the rest. Its height never changes, so it can never
 * change the terminal's rows from one session to the next.
 */
export function SessionHeader({
  row,
  card,
  name,
  need,
  onRole,
  onTimeline,
  onHolds,
  onShell,
  onTask,
}: {
  readonly row: SessionRow;
  readonly card: SessionCard | undefined;
  readonly name: string;
  readonly need: ReturnType<typeof needOf>;
  readonly onRole: () => void;
  readonly onTimeline: () => void;
  readonly onHolds: () => void;
  /** *Shell here*: a login shell in the drawer, in the session's checkout; absent until it is read. */
  readonly onShell?: () => void;
  readonly onTask: (uid: string) => void;
}): React.JSX.Element {
  const [copied, setCopied] = useState(false);
  useEffect(() => setCopied(false), [row.session]);
  const holds = card === undefined ? [] : [...card.holds].sort((a, b) => Number(b.claimed) - Number(a.claimed));
  const shownHolds = holds.slice(0, HOLDS_SHOWN);
  const last = card?.summary.last_event_ms ?? null;
  return (
    <header className="session-header">
      <div className="session-header-line">
        <h2 title={row.session}>{name}</h2>
        <span className="sep">·</span>
        <button type="button" className="link" onClick={onRole} title="Agents & rules">
          {card === undefined ? "…" : roleSummary(card)}
        </button>
        {card?.branch !== null && card?.branch !== undefined && (
          <>
            <span className="sep">·</span>
            <code className="session-branch">{card.branch}</code>
          </>
        )}
        <span className="sep">·</span>
        <span className="muted">{last === null ? "no event yet" : `last event ${shortSpan(Date.now() - last)} ago`}</span>
        {need !== undefined && <span className="needs-text">{needWords(need)}</span>}
        <span className="spacer" />
        {onShell !== undefined && (
          <button type="button" className="bar-button" onClick={onShell} title="A shell in the container, in this session's checkout (the drawer)">
            Shell here
          </button>
        )}
        <button type="button" className="bar-button" onClick={onTimeline} title="What this session did, newest first: its moves, reviews, runs and prompts">
          History
        </button>
        <button
          type="button"
          className="bar-button"
          title={row.session}
          onClick={() =>
            void navigator.clipboard.writeText(row.session).then(
              () => setCopied(true),
              () => undefined,
            )
          }
        >
          {copied ? "Copied" : "Copy id"}
        </button>
      </div>
      <div className="session-holds" aria-label="Tasks">
        <span className="muted">Tasks</span>
        {holds.length === 0 && <span className="muted">nothing</span>}
        {shownHolds.map((h) => (
          <button key={h.uid} type="button" className="link hold" data-claimed={h.claimed ? "true" : "false"} title={h.uid} onClick={() => onTask(h.uid)}>
            {holdLine(h)}
          </button>
        ))}
        {holds.length > HOLDS_SHOWN && (
          <button type="button" className="link" onClick={onHolds}>
            {`+${holds.length - HOLDS_SHOWN}`}
          </button>
        )}
      </div>
    </header>
  );
}

function HoldsList({ card, onTask, onClose }: { readonly card: SessionCard; readonly onTask: (uid: string) => void; readonly onClose: () => void }): React.JSX.Element {
  return (
    <>
      <div className="overlay-head">
        <strong>Tasks</strong>
        <span className="spacer" />
        <button type="button" className="bar-button" onClick={onClose} aria-label="Close">
          ×
        </button>
      </div>
      <ul className="overlay-body area-holds">
        {card.holds.map((h) => (
          <li key={h.uid} data-claimed={h.claimed ? "true" : "false"}>
            <button type="button" className="link" onClick={() => onTask(h.uid)} title={h.uid}>
              {holdLine(h)}
            </button>
          </li>
        ))}
      </ul>
    </>
  );
}

/**
 * *More sessions*: floats over the terminal and never resizes it. A search box over task title,
 * design, branch and what the session did; the live sessions past the strip; the live ones not seen
 * for 7 days, under *Not seen since* with the date each was last seen (not ended: nothing proves it);
 * the sessions that ended in the last 7 days, by day; and *Older than 7 days*, which reads further
 * back. A session whose directory is gone is greyed: it cannot be resumed.
 */
export function MoreSessions({
  live,
  stale,
  groups,
  older,
  cards,
  places,
  name,
  truncated,
  onFurther,
  onPick,
  onClose,
}: {
  readonly live: readonly SessionRow[];
  readonly stale: readonly SessionRow[];
  readonly groups: readonly { readonly label: string; readonly rows: readonly SessionRow[] }[];
  readonly older: readonly SessionRow[];
  readonly cards: ReadonlyMap<string, SessionCard>;
  readonly places: ReadonlyMap<string, PlaceRead>;
  readonly name: (r: SessionRow) => string;
  readonly truncated: boolean;
  readonly onFurther: () => void;
  readonly onPick: (r: SessionRow) => void;
  readonly onClose: () => void;
}): React.JSX.Element {
  const [query, setQuery] = useState("");
  const [showOlder, setShowOlder] = useState(false);
  const fields = (r: SessionRow): (string | null | undefined)[] => {
    const c = cards.get(r.session);
    return [
      name(r),
      c?.branch,
      c?.prompt,
      r.prompt?.title,
      r.prompt?.design,
      c?.name.rung === "prompt" ? c.name.design_title : undefined,
      ...(c?.holds.map((h) => h.title) ?? []),
      whatItDid(c?.holds ?? []),
    ];
  };
  const hit = (r: SessionRow): boolean => matchesSearch(query, fields(r));
  const Row = ({ r }: { readonly r: SessionRow }): React.JSX.Element => {
    const c = cards.get(r.session);
    const place = places.get(r.cwd);
    const gone = place !== undefined && !place.ok && place.gone;
    const did = whatItDid(c?.holds ?? []);
    return (
      <li data-gone={gone || undefined}>
        <button type="button" className="more-row" onClick={() => onPick(r)} title={r.session}>
          <span className="more-name">{name(r)}</span>
          <span className="muted">
            {r.live
              ? stale.includes(r) && r.seenAt !== null
                ? `not seen since ${new Date(r.seenAt).toLocaleDateString()}`
                : "live"
              : `${r.endedAt === null ? "" : clock(r.endedAt)} ${endedWhy(r.endReason)}`}
            {c?.branch !== null && c?.branch !== undefined && ` · ${c.branch}`}
            {gone && " · directory gone: cannot be resumed"}
          </span>
          {did !== undefined && <span className="more-did">{did}</span>}
        </button>
      </li>
    );
  };
  return (
    <div className="more-sessions" role="dialog" aria-label="More sessions" onKeyDown={(e) => e.key === "Escape" && onClose()}>
      <input
        className="more-search"
        type="search"
        placeholder="Search task, design, branch, what it did"
        aria-label="Search sessions"
        value={query}
        onChange={(e) => setQuery(e.target.value)}
      />
      <div className="more-body">
        {live.filter(hit).length > 0 && (
          <>
            <h3>Live</h3>
            <ul>
              {live.filter(hit).map((r) => (
                <Row key={r.session} r={r} />
              ))}
            </ul>
          </>
        )}
        {stale.filter(hit).length > 0 && (
          <>
            <h3 title="The registry still holds these live, but they have not been seen for 7 days: nothing proves them ended">Not seen since…</h3>
            <ul aria-label="Not seen for 7 days">
              {stale.filter(hit).map((r) => (
                <Row key={r.session} r={r} />
              ))}
            </ul>
          </>
        )}
        {groups.map((g) => {
          const rows = g.rows.filter(hit);
          return rows.length === 0 ? null : (
            <div key={g.label}>
              <h3>{g.label}</h3>
              <ul>
                {rows.map((r) => (
                  <Row key={r.session} r={r} />
                ))}
              </ul>
            </div>
          );
        })}
        <button type="button" className="bar-button" aria-expanded={showOlder} onClick={() => setShowOlder(!showOlder)}>
          Older than 7 days
        </button>
        {showOlder && (
          <>
            <ul>
              {older.filter(hit).map((r) => (
                <Row key={r.session} r={r} />
              ))}
            </ul>
            {truncated && (
              <button type="button" className="bar-button" onClick={onFurther}>
                Read further back
              </button>
            )}
          </>
        )}
      </div>
    </div>
  );
}
