import { EditorView } from "@codemirror/view";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import {
  decodeDesignPrompt,
  decodeDesigns,
  designOps,
  designTree,
  hasUnreviewed,
  repoOf,
  reviewItems,
  treeOrder,
  unreviewedPassages,
  type Design,
  type RepoNode,
  type ReviewItem,
} from "@jkb/core";

import { wholeWords } from "../ask/ask";
import { AskDialog, type Ask } from "../ask/AskDialog";
import { createAndOpen, createDesign, type CreateTarget } from "../design/create";
import { DesignSidebar, type UnplannedPick } from "../design/DesignSidebar";
import { DocumentEditor } from "../design/DocumentEditor";
import { MARKED_STATES } from "../design/editor";
import { discussSpec, exclusive } from "../design/discuss";
import { registerDesigner, repoDir } from "../design/launch";
import { jumpTo } from "../design/jump";
import { INITIAL_LISTING, listingFailed, listingLoaded, listingLoading, type Listing } from "../design/listing";
import { PlansView } from "../design/PlansView";
import { PromptsPane } from "../design/PromptsPane";
import { changeAndReload, listRetired, nestedCount, restoreDesign, retireConfirm, retiredByRepo, retireDesign } from "../design/retire";
import { SessionRegistry, type RegistryNotice } from "../design/registry";
import { inFlight } from "../design/approve";
import { ReviewBar } from "../design/ReviewBar";
import { ReviewChanges } from "../design/ReviewChanges";
import { approveAll, approveChange, confirmSelfApproved, requestChanges, requestChangesAll, undoChange, type ReviewAction } from "../design/reviewActions";
import { TasksView } from "../design/TasksView";
import { UnplannedView } from "../design/UnplannedView";
import { useUnplanned } from "../design/useUnplanned";
import { ThreadMargin } from "../design/ThreadMargin";
import { useSidebarWidth } from "../design/useSidebarWidth";
import { measureLength } from "../design/measure";
import { MeasurePicker } from "../design/MeasurePicker";
import { useMeasure } from "../design/useMeasure";
import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { useThreads } from "../design/useThreads";
import { usePlans } from "../design/usePlans";
import { notListedNotice, revealedTask } from "../design/reveal";
import type { DesignSession, SessionBridge, SyncStatus } from "../design/session";
import { useNavigation } from "../navigation";
import { useTerminals } from "../terminal/TerminalProvider";

/**
 * The last design, and the view last shown for each design: per-window conveniences (D53.1), the
 * only state the tab keeps itself.
 */
const LAST_DESIGN_KEY = "jkb.app.design.uid";
const VIEWS_KEY = "jkb.app.design.views";

/** The open design's four views, after a pull request's tabs. */
const VIEWS = ["design", "plans", "tasks", "prompts"] as const;
type View = (typeof VIEWS)[number];

/** Where a jump from a session lands in the open design; `seq` is the request's, so each is served once. */
interface Reveal {
  readonly design: string;
  readonly seq: number;
  readonly span?: string;
  readonly task?: string;
}
const VIEW_LABEL: Record<View, string> = { design: "Design", plans: "Milestones", tasks: "Tasks", prompts: "Prompts" };

function rememberedView(uid: string): View {
  try {
    const all: unknown = JSON.parse(window.localStorage.getItem(VIEWS_KEY) ?? "{}");
    const v = typeof all === "object" && all !== null ? (all as Record<string, unknown>)[uid] : undefined;
    return VIEWS.find((x) => x === v) ?? "design";
  } catch {
    return "design";
  }
}

function rememberView(uid: string, view: View): void {
  try {
    const all: unknown = JSON.parse(window.localStorage.getItem(VIEWS_KEY) ?? "{}");
    const next: Record<string, unknown> = typeof all === "object" && all !== null ? { ...(all as Record<string, unknown>) } : {};
    next[uid] = view;
    window.localStorage.setItem(VIEWS_KEY, JSON.stringify(next));
  } catch {
    // Storage unavailable: each design opens on its Design view next time.
  }
}

function remembered(key: string): string | undefined {
  try {
    return window.localStorage.getItem(key) ?? undefined;
  } catch {
    return undefined;
  }
}

function remember(key: string, value: string | undefined): void {
  try {
    if (value === undefined) window.localStorage.removeItem(key);
    else window.localStorage.setItem(key, value);
  } catch {
    // Storage unavailable: the tab opens on the first repo next time.
  }
}

const STATUS_LABEL: Record<SyncStatus["kind"], string> = {
  connecting: "Loading…",
  live: "Saved",
  saving: "Saving…",
  retrying: "Reconnecting…",
  failed: "Stopped",
};

/** The window's one registry of design sessions (`registry.ts`): one session per design, reused. */
let registry: SessionRegistry | undefined;
function registryOf(): SessionRegistry {
  registry ??= new SessionRegistry(bridgeOf());
  return registry;
}

/**
 * The open design's session, re-rendered on every change of status or spans. The pane attaches to
 * the registry's session and detaches when it stops showing it; the session itself outlives the pane
 * until what it holds is sent.
 */
function useSession(design: Design | undefined): DesignSession | undefined {
  const [session, setSession] = useState<DesignSession | undefined>(undefined);
  const [, bump] = useState(0);
  const title = design?.title ?? "";
  useEffect(() => {
    if (design === undefined) {
      setSession(undefined);
      return undefined;
    }
    const reg = registryOf();
    const s = reg.attach({ uid: design.uid, topic: design.topic, title });
    setSession(s);
    const off = s.onChange(() => bump((n) => n + 1));
    return () => {
      off();
      reg.detach(s);
    };
    // The title only names the design in notices: a rename does not reopen it.
  }, [design?.uid, design?.topic]);
  return session;
}

function bridgeOf(): SessionBridge {
  return {
    op: (request) => window.jkb.op(request),
    subscribe: (topic) => window.jkb.design.subscribe(topic),
    unsubscribe: (topic) => window.jkb.design.unsubscribe(topic),
    onEvent: (listener) => window.jkb.design.onEvent(listener),
  };
}

/**
 * One open design (operator feedback, 2026-10-11): its title, and four tabs after a pull request's
 * — **Design** (the Document pane, and *See next* over what is unreviewed), **Plans** (the execution
 * plans), **Tasks** (every task under them, with the Tasks pane) and **Prompts** — each naming its
 * count. Every view stays mounted while another is shown, so the editor keeps its place and the
 * counts stay live.
 */
function DesignView({
  design,
  session,
  repo,
  nextDesign,
  onNextDesign,
  revealFirst,
  onRevealed,
  onDiscuss,
  onAsk,
  onNotice,
  nested,
  onRetire,
  repoTree,
  onMoved,
  reveal,
}: {
  readonly design: Design;
  readonly session: DesignSession | undefined;
  readonly repo: string | undefined;
  readonly nextDesign: Design | undefined;
  readonly onNextDesign: () => void;
  /** Move to the first unreviewed passage once it is known (arrived here by *Next*). */
  readonly revealFirst: boolean;
  readonly onRevealed: () => void;
  readonly onDiscuss: (from: number, to: number, shown: string) => void;
  readonly onAsk: (from: number, to: number, shown: string) => void;
  readonly onNotice: (message: string) => void;
  /** How many designs are nested under it: what a retire takes with it. */
  readonly nested: number;
  /** Retire it; the daemon's refusal, as it is, or `undefined` once retired. */
  readonly onRetire: () => Promise<string | undefined>;
  /** Its repo's designs, for the Tasks pane's Move to step. */
  readonly repoTree: RepoNode | undefined;
  /** After a task was moved: the sidebar's unplanned counts are read again. */
  readonly onMoved: () => void;
  /** Where a jump from a session lands: a passage, or a task in the Tasks view. */
  readonly reveal?: Reveal;
}): React.JSX.Element {
  // Arriving by *Next* is a review walk: it lands on the Design view whatever was last shown here,
  // or the passage it reveals would be off screen and `n` dead.
  const [view, setViewState] = useState<View>(() => (revealFirst ? "design" : rememberedView(design.uid)));
  const setView = (v: View): void => {
    setViewState(v);
    rememberView(design.uid, v);
  };
  const [task, setTask] = useState<string | undefined>(undefined);
  // The reading measure: one choice for every design, kept as the sidebar's width is.
  const { measure, setMeasure } = useMeasure();
  // *Retire…*: the confirm, and the refusal it shows verbatim when the daemon refuses.
  const [retiring, setRetiring] = useState(false);
  const [retireBusy, setRetireBusy] = useState(false);
  const [refusal, setRefusal] = useState<string | undefined>(undefined);
  const confirmRetire = async (): Promise<void> => {
    setRetireBusy(true);
    try {
      const refused = await onRetire();
      setRefusal(refused);
      if (refused === undefined) setRetiring(false);
    } finally {
      setRetireBusy(false);
    }
  };
  const [prompts, setPrompts] = useState<number | undefined>(undefined);
  const plans = usePlans(design.uid, repo, onNotice);
  const threads = useThreads(design, session, repo, onNotice);
  // Bumped when the editor's lines may have moved, so the thread margin is placed again; one bump
  // per frame at most.
  const [layout, setLayout] = useState(0);
  const pending = useRef(false);
  const onGeometry = useCallback(() => {
    if (pending.current) return;
    pending.current = true;
    requestAnimationFrame(() => {
      pending.current = false;
      setLayout((n) => n + 1);
    });
  }, []);

  const editor = useRef<EditorView | undefined>(undefined);
  const [editorReady, setEditorReady] = useState(false);
  const onView = useCallback((v: EditorView | undefined) => {
    editor.current = v;
    setEditorReady(v !== undefined);
  }, []);
  const getView = useCallback(() => editor.current, []);

  // Offsets only from an answer whose text is what the editor shows (`DesignSession.onScreen`):
  // after a local edit, until the next read, there are no passages rather than wrong ones.
  const current = session?.onScreen();
  const passages = useMemo(() => (current === undefined ? undefined : unreviewedPassages(current.text, current.spans)), [current]);
  const [head, setHead] = useState(0);

  // *Review changes*: the changes of the answer on screen, each approved, asked about or undone
  // against that answer's version — the words the reviewer saw, never the latest.
  const [reviewing, setReviewing] = useState(false);
  const changes = useMemo(() => (current === undefined ? undefined : reviewItems(current.text, current.spans, current.unapproved)), [current]);
  const [reviewBusy, setReviewBusy] = useState(false);
  const [reviewFlight] = useState(() => inFlight(setReviewBusy));
  /** Run one review action against the answer on screen; whether it was done. */
  const review = async (act: (args: ReviewAction) => Promise<boolean>): Promise<boolean> => {
    if (current === undefined || reviewFlight.busy) return false;
    const args: ReviewAction = { design: design.uid, base: current.version, op: (r) => window.jkb.op(r), onNotice, onBusy: reviewFlight.track() };
    try {
      return await act(args);
    } finally {
      // Whatever it did — or why not, a change edited since included — the list is read again.
      void session?.pull();
    }
  };
  const showChange = (item: ReviewItem): void => {
    const v = editor.current;
    if (v === undefined || item.to > v.state.doc.length) return;
    v.dispatch({ selection: { anchor: item.from, head: item.to }, effects: EditorView.scrollIntoView(item.from, { y: "center" }) });
    v.focus();
  };

  useEffect(() => {
    if (!revealFirst || passages === undefined || !editorReady) return;
    const v = editor.current;
    const first = passages[0];
    if (v !== undefined && first !== undefined && first.to <= v.state.doc.length) {
      v.dispatch({ selection: { anchor: first.from, head: first.to }, effects: EditorView.scrollIntoView(first.from, { y: "center" }) });
    }
    onRevealed();
  }, [revealFirst, passages, editorReady, onRevealed]);

  // A jump: the task in the Tasks view at once; the passage once the editor shows the text its
  // span's offsets are into. Each jump is served once. A task the design's plans do not list, read
  // again once in case it is newer than them, is said to be missing, never left as an empty pane.
  const revealed = useRef(0);
  const opened = useRef(0);
  const relisted = useRef(0);
  const planTasks = plans.tasks;
  const plansLoaded = plans.listing.kind === "loaded";
  const reloadPlans = plans.load;
  useEffect(() => {
    if (reveal === undefined || reveal.seq === revealed.current) return;
    if (reveal.task !== undefined) {
      if (opened.current !== reveal.seq) {
        opened.current = reveal.seq;
        setTask(reveal.task);
        setView("tasks");
      }
      const found = revealedTask(planTasks, reveal.task, plansLoaded);
      if (found.kind === "wait") return;
      if (found.kind === "missing" && relisted.current !== reveal.seq) {
        relisted.current = reveal.seq;
        void reloadPlans();
        return;
      }
      revealed.current = reveal.seq;
      if (found.kind === "missing") onNotice(notListedNotice(reveal.task, design.title));
      return;
    }
    if (reveal.span === undefined) return;
    const v = editor.current;
    const span = current?.spans.find((s) => s.uid === reveal.span);
    if (!editorReady || v === undefined || current === undefined) return;
    revealed.current = reveal.seq;
    setView("design");
    if (span === undefined || !span.anchored || span.end > v.state.doc.length) {
      onNotice(`${reveal.span} is not anchored in ${design.title} now.`);
      return;
    }
    v.dispatch({ selection: { anchor: span.start, head: span.end }, effects: EditorView.scrollIntoView(span.start, { y: "center" }) });
  }, [reveal, current, editorReady, design.title, onNotice, planTasks, plansLoaded, reloadPlans]);

  const counts: Record<View, number | undefined> = {
    design: passages?.length,
    plans: plans.listing.kind === "loaded" ? plans.live.length : undefined,
    tasks: plans.listing.kind === "loaded" ? plans.open : undefined,
    prompts,
  };
  return (
    <div className="design-view">
      <header className="design-head">
        <div className="design-title-row">
          <h2 data-morph-land={design.uid}>{design.title}</h2>
          <span className="spacer" />
          <ul className="state-legend" aria-label="Span states">
            {MARKED_STATES.map((s) => (
              <li key={s} data-state={s}>
                <Explained text={EXPLAIN.design.spanState[s]}>{s.toLowerCase()}</Explained>
              </li>
            ))}
          </ul>
          {session !== undefined && (
            <Explained
              text={EXPLAIN.design.sync(
                session.status.kind,
                session.status.kind === "retrying" || session.status.kind === "failed" ? session.status.message : session.feedProblem,
              )}
            >
              <span className="sync-status" data-state={session.status.kind}>
                {STATUS_LABEL[session.status.kind]}
                {session.feedProblem !== undefined && session.status.kind !== "failed" ? " · not live" : ""}
              </span>
            </Explained>
          )}
          <button
            type="button"
            className="bar-button"
            aria-expanded={retiring}
            onClick={() => {
              setRetiring((r) => !r);
              setRefusal(undefined);
            }}
            aria-description={EXPLAIN.design.retire}
          >
            Retire…
          </button>
        </div>
        {retiring && (
          <form
            className="design-retire"
            aria-label="Retire design"
            onSubmit={(e) => {
              e.preventDefault();
              if (!retireBusy) void confirmRetire();
            }}
            onKeyDown={(e) => {
              if (e.key === "Escape" && !retireBusy) {
                e.preventDefault();
                setRetiring(false);
                setRefusal(undefined);
              }
            }}
          >
            {retireConfirm(design, nested).map((line) => (
              <p key={line}>{line}</p>
            ))}
            {refusal !== undefined && (
              <p className="design-retire-refusal" role="alert">
                {refusal}
              </p>
            )}
            <div className="design-retire-actions">
              <button
                type="button"
                className="bar-button"
                disabled={retireBusy}
                onClick={() => {
                  setRetiring(false);
                  setRefusal(undefined);
                }}
              >
                Cancel
              </button>
              <button type="submit" className="bar-button" disabled={retireBusy} autoFocus>
                {retireBusy ? "Retiring…" : "Retire"}
              </button>
            </div>
          </form>
        )}
        <div className="view-tabs" role="tablist" aria-label="Design views">
          {VIEWS.map((v) => (
            <button
              key={v}
              type="button"
              role="tab"
              id={`view-${v}`}
              aria-selected={view === v}
              aria-controls={`view-pane-${v}`}
              className="view-tab"
              onClick={() => setView(v)}
            >
              {VIEW_LABEL[v]}
              {counts[v] !== undefined && (
                <Explained text={EXPLAIN.design.viewCount[v]} focusable={false}>
                  <span className="view-count" data-zero={counts[v] === 0}>
                    {counts[v]}
                  </span>
                </Explained>
              )}
            </button>
          ))}
        </div>
      </header>
      <div className="view-panes">
        <div role="tabpanel" id="view-pane-design" aria-labelledby="view-design" hidden={view !== "design"} className="view-pane document-view">
          <div className="document-top">
            <ReviewBar
              passages={passages}
              view={getView}
              head={head}
              shown={view === "design"}
              nextDesign={nextDesign?.title}
              onNextDesign={onNextDesign}
              changes={changes?.length}
              reviewing={reviewing}
              onReviewChanges={() => setReviewing((r) => !r)}
              trailing={
                <MeasurePicker measure={measure} onPick={setMeasure} />
              }
            />
            {reviewing && (
              <ReviewChanges
                items={changes}
                busy={reviewBusy}
                onShow={showChange}
                onApprove={(item) => void review((a) => approveChange({ ...a, item }))}
                onRequestChanges={(item, note) => review((a) => requestChanges({ ...a, item, note }))}
                onUndo={(item, note) => review((a) => undoChange({ ...a, item, note }))}
                onApproveAll={() => void review(approveAll)}
                onRequestChangesAll={(note) => review((a) => requestChangesAll({ ...a, note }))}
                marks={current?.self_approved}
                onConfirm={(m) => void review((a) => confirmSelfApproved({ ...a, handle: m.handle }))}
                onClose={() => setReviewing(false)}
              />
            )}
          </div>
          <div className="design-document">
            {session === undefined ? (
              <p className="design-empty muted">Opening…</p>
            ) : (
              <div
                className="document-with-margin"
                data-measure={measure}
                style={{ "--design-measure": measureLength(measure) } as React.CSSProperties}
              >
                <DocumentEditor
                  key={design.uid}
                  session={session}
                  onDiscuss={onDiscuss}
                  onAsk={onAsk}
                  onComment={threads.comment}
                  onApprove={threads.approve}
                  approveBlocked={threads.approveBlocked}
                  onView={onView}
                  onCursor={setHead}
                  onGeometry={onGeometry}
                />
                <ThreadMargin
                  threads={threads.threads}
                  fresh={threads.fresh}
                  view={getView}
                  layout={layout}
                  draft={threads.draft}
                  busy={threads.busy}
                  onStart={threads.start}
                  onCancelDraft={threads.cancelDraft}
                  onReply={threads.reply}
                  onResolve={threads.resolve}
                  onAskClaude={threads.askClaude}
                />
              </div>
            )}
          </div>
        </div>
        <div role="tabpanel" id="view-pane-plans" aria-labelledby="view-plans" hidden={view !== "plans"} className="view-pane">
          <PlansView
            design={design.uid}
            plans={plans}
            onOpenTask={(uid) => {
              setTask(uid);
              setView("tasks");
            }}
          />
        </div>
        <div role="tabpanel" id="view-pane-tasks" aria-labelledby="view-tasks" hidden={view !== "tasks"} className="view-pane">
          <TasksView
            plans={plans}
            selected={task}
            onSelect={setTask}
            onNotice={onNotice}
            repo={repo}
            designs={repoTree}
            onMoved={onMoved}
          />
        </div>
        <div role="tabpanel" id="view-pane-prompts" aria-labelledby="view-prompts" hidden={view !== "prompts"} className="view-pane">
          {repo !== undefined && <PromptsPane design={design} repo={repo} onNotice={onNotice} onCount={setPrompts} />}
        </div>
      </div>
    </div>
  );
}

/**
 * The Design tab (D53.4–6): the designs as a tree on the left, and the one open on the right in its
 * four views. The Document pane is the design's CRDT text in CodeMirror, synced with jkb as it is
 * typed, coloured by span state; selecting text offers *Discuss*, which opens Claude beside it.
 */
export function DesignTab(): React.JSX.Element {
  const terminals = useTerminals();
  const [listing, setListing] = useState<Listing>(INITIAL_LISTING);
  const [uid, setUid] = useState<string | undefined>(() => remembered(LAST_DESIGN_KEY));
  // The selection as of the latest render, for an async step to see whether it changed meanwhile.
  const uidNow = useRef(uid);
  uidNow.current = uid;
  const [notice, setNotice] = useState<string | undefined>(undefined);
  // The retired designs, for the sidebar's Retired folds: their own listing, read beside the live one.
  const [retired, setRetired] = useState<readonly Design[]>([]);
  /** The design *Next* moved to, whose first unreviewed passage is shown once it is read. */
  const [revealIn, setRevealIn] = useState<string | undefined>(undefined);

  /** The listing, with review counts — or without, from a daemon that predates them. */
  const load = useCallback(async (): Promise<readonly Design[] | undefined> => {
    setListing(listingLoading);
    // A failed read of the retired ones keeps the folds as they were: the live listing is the tab's.
    void listRetired((r) => window.jkb.op(r))
      .then((answer) => {
        if (answer.ok) setRetired(answer.value);
      })
      .catch(() => undefined);
    try {
      let answer = decodeDesigns(await window.jkb.op(designOps.list(undefined, true)));
      // A daemon older than the counts refuses the field it does not know: list without them, so
      // the tab still works and the sidebar simply draws no bars.
      if (!answer.ok && answer.error.code === "bad_request") answer = decodeDesigns(await window.jkb.op(designOps.list()));
      setListing((prev) => (answer.ok ? listingLoaded(answer.value) : listingFailed(prev, answer.error.message)));
      return answer.ok ? answer.value : undefined;
    } catch (e) {
      setListing((prev) => listingFailed(prev, e instanceof Error ? e.message : String(e)));
      return undefined;
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  // The sidebar's counts follow approvals and stagings (`span`) and edits (`update`, which can add or
  // demote text) on any open design: re-read a few seconds after the last such message, not once per
  // keystroke. A design no window has open is caught by the re-read *Next* makes before it moves.
  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    const off = window.jkb.design.onEvent((event) => {
      if (event.kind !== "span" && event.kind !== "update") return;
      if (timer !== undefined) clearTimeout(timer);
      timer = setTimeout(() => void load(), 3000);
    });
    return () => {
      off();
      if (timer !== undefined) clearTimeout(timer);
    };
  }, [load]);

  // An unplanned task chosen in the sidebar is shown in place of a design until a design is picked.
  const [unplannedPick, setUnplannedPick] = useState<UnplannedPick | undefined>(undefined);
  const unplanned = useUnplanned();
  const pickDesign = useCallback((next: string): void => {
    setUnplannedPick(undefined);
    setUid(next);
    remember(LAST_DESIGN_KEY, next);
  }, []);

  // A design another tab asked for (*Jump to context*, D53.9): opened once the listing has it. A
  // design newer than the listing is read again once, then said to be missing.
  const { designRequest, here } = useNavigation();
  const [handled, setHandled] = useState<{ readonly seq: number; readonly reloaded: boolean }>({ seq: 0, reloaded: false });
  // A jump from another place: where it lands. The way back is the top bar's *Back*.
  const [reveal, setReveal] = useState<Reveal | undefined>(undefined);
  useEffect(() => {
    if (designRequest === undefined || designRequest.seq === handled.seq) return;
    const jump = jumpTo(listing, designRequest.uid, handled.reloaded);
    switch (jump.kind) {
      case "wait":
        return;
      case "open":
        pickDesign(jump.uid);
        setReveal(
          designRequest.span === undefined && designRequest.task === undefined
            ? undefined
            : {
                design: jump.uid,
                seq: designRequest.seq,
                ...(designRequest.span === undefined ? {} : { span: designRequest.span }),
                ...(designRequest.task === undefined ? {} : { task: designRequest.task }),
              },
        );
        break;
      case "reload":
        setHandled({ seq: handled.seq, reloaded: true });
        void load();
        return;
      case "refused":
        setNotice(jump.notice);
        break;
    }
    setHandled({ seq: designRequest.seq, reloaded: false });
  }, [designRequest, handled, listing, load, pickDesign]);

  const tree = useMemo(() => (listing.designs === undefined ? undefined : designTree(listing.designs)), [listing.designs]);
  const order = useMemo(() => (tree === undefined ? [] : treeOrder(tree)), [tree]);
  const listed = order.find((d) => d.uid === uid) ?? order[0];
  // With an unplanned task open there is no design on screen, and its session detaches as on any
  // sidebar switch.
  const design = unplannedPick === undefined ? listed : undefined;
  const at = design === undefined ? -1 : order.indexOf(design);
  // Where the tab is, for the top bar's *Back*: the design open, and the passage or task a jump
  // revealed in it. A design no longer listed (retired since) is a place that is gone.
  const shownReveal = design !== undefined && reveal?.design === design.uid ? reveal : undefined;
  const designs = listing.designs;
  useEffect(() => {
    const exists = (p: { readonly design?: string }): boolean => p.design === undefined || designs === undefined || designs.some((d) => d.uid === p.design);
    here(
      design === undefined
        ? { tab: "design" }
        : {
            tab: "design",
            design: design.uid,
            label: design.title,
            ...(shownReveal?.span === undefined ? {} : { span: shownReveal.span }),
            ...(shownReveal?.task === undefined ? {} : { task: shownReveal.task }),
          },
      exists,
    );
  }, [here, design?.uid, design?.title, shownReveal?.span, shownReveal?.task, designs]);
  // *Next* past the last passage skips designs with nothing left to review.
  const nextDesign = at >= 0 ? order.slice(at + 1).find(hasUnreviewed) : undefined;
  const repo = repoOf(design?.namespace);
  const opened = useSession(design);
  // Until the effect has swapped sessions, the one open is the previous design's: never show it
  // under this one's name.
  const session = opened !== undefined && opened.uid === design?.uid ? opened : undefined;

  // What the registry says about designs the pane has left — still saving, not saved, a *Discuss*
  // not started — whichever way the pane left them (the sidebar, *Jump to context*, the tab closing).
  // Its own list, each kept until dismissed: never the one `notice` slot every *Discuss* clears.
  const [designNotices, setDesignNotices] = useState<readonly RegistryNotice[]>(() => registryOf().notices);
  useEffect(() => {
    const reg = registryOf();
    setDesignNotices(reg.notices);
    return reg.onNotices(() => setDesignNotices(reg.notices));
  }, []);

  const discuss = async (from: number, to: number, shown: string): Promise<void> => {
    if (session === undefined || design === undefined || repo === undefined) return;
    setNotice(undefined);
    const roots = terminals.roots;
    if (roots === undefined) {
      setNotice("The terminal is not ready yet.");
      return;
    }
    // The selection is offsets into the text on screen; it is sent with the version whose text is
    // exactly that, once every edit has been saved.
    const settled = await session.settledVersion();
    if (!settled.ok) {
      const why = settled.why;
      switch (why.kind) {
        case "closed":
          // The pane left the design while its edits were still being saved: said once, in the
          // design's own notices, so it is there whichever design is shown now.
          registryOf().notify(
            design.uid,
            "closed",
            `A Discuss of ${design.title} was not started: the design was left before its edits were saved. Select the text again.`,
          );
          return;
        case "failed":
          setNotice(`${why.message} — reopen the design to discuss it.`);
          return;
        case "unread":
          setNotice(`Cannot read the design: ${why.message}`);
          return;
        case "moved":
          break;
      }
    }
    if (!settled.ok || settled.doc.text !== shown) {
      setNotice("The text changed while the selection was being sent — select it again.");
      return;
    }
    const answer = decodeDesignPrompt(await window.jkb.op(designOps.discuss(design.uid, settled.doc.version, from, to)));
    if (!answer.ok) {
      setNotice(answer.error.message);
      return;
    }
    const uuid = crypto.randomUUID();
    const refused = await registerDesigner(window.jkb.op, uuid, design.uid);
    if (refused !== undefined) {
      setNotice(refused);
      return;
    }
    terminals.open(discussSpec(answer.value, repo, roots, uuid), "pane");
  };
  // One *Discuss* at a time, across re-renders: the latest closure runs, the guard is the one made
  // on mount.
  const latestDiscuss = useRef(discuss);
  latestDiscuss.current = discuss;
  const onDiscuss = useMemo(() => exclusive((from: number, to: number, shown: string) => latestDiscuss.current(from, to, shown)), []);
  const onRevealed = useCallback(() => setRevealIn(undefined), []);

  /**
   * *Ask a session…* on a selection (the Code tab design, "Ask a session about a selection"): the
   * design, the version whose text is exactly what was selected in (once every edit is saved, as
   * *Discuss* waits), and the passage. A new session starts in the design's repository.
   */
  const [asking, setAsking] = useState<Ask | undefined>(undefined);
  const ask = async (from: number, to: number, shown: string): Promise<void> => {
    if (session === undefined || design === undefined || repo === undefined) return;
    setNotice(undefined);
    const roots = terminals.roots;
    if (roots === undefined) {
      setNotice("The terminal is not ready yet.");
      return;
    }
    // The selection is offsets into the text on screen; the version named is the one whose text is
    // exactly that, once every edit has been saved.
    const settled = await session.settledVersion();
    if (!settled.ok) {
      const why = settled.why;
      // A design left meanwhile says nothing: the operator has moved on, and nothing was asked.
      if (why.kind === "closed") return;
      if (why.kind === "failed" || why.kind === "unread") {
        setNotice(`Cannot ask about the design: ${why.message}`);
        return;
      }
    }
    if (!settled.ok || settled.doc.text !== shown) {
      setNotice("The text changed while the selection was being read — select it again.");
      return;
    }
    const cwd = repoDir(roots, repo);
    // A drag that starts or ends inside a word quotes the whole word: the dialog, the quote and the
    // message all hold what the session receives.
    const whole = wholeWords(shown, from, to);
    setAsking({
      ref: { kind: "design", uid: design.uid, title: design.title, version: settled.doc.version },
      selection: shown.slice(whole.from, whole.to),
      newCwd: cwd,
      newWhere: `the repository ${repo} (${cwd})`,
      repo,
    });
  };
  const latestAsk = useRef(ask);
  latestAsk.current = ask;
  const onAsk = useMemo(() => exclusive((from: number, to: number, shown: string) => latestAsk.current(from, to, shown)), []);
  const closeAsk = useCallback(() => setAsking(undefined), []);

  // *New design*: one `design.create` (the parent in the same write), then the listing read again
  // and the new design opened. A refusal is the tab's notice, and the sidebar keeps its form.
  const onCreate = useCallback(
    async (title: string, target: Pick<CreateTarget, "repo" | "under">): Promise<boolean> => {
      setNotice(undefined);
      const made = await createAndOpen({
        create: () => createDesign((r) => window.jkb.op(r), title, target),
        reload: load,
        current: () => uidNow.current,
        open: pickDesign,
      });
      if (!made.ok) setNotice(`Cannot create the design: ${made.error.message}`);
      return made.ok;
    },
    [load, pickDesign],
  );

  const retiredTree = useMemo(() => retiredByRepo(retired), [retired]);

  // *Retire…* and *Restore*: one op each, then both listings read again. A refusal is shown as the
  // daemon said it — a retire names the open tasks that hold it — in the confirm, or the tab's notice.
  const onRetire = useCallback(
    async (uid: string): Promise<string | undefined> => {
      const done = await changeAndReload({ change: () => retireDesign((r) => window.jkb.op(r), uid), reload: load });
      return done.ok ? undefined : done.error.message;
    },
    [load],
  );
  const sidebar = useSidebarWidth();
  const onRestore = useCallback(
    async (uid: string): Promise<void> => {
      setNotice(undefined);
      const done = await changeAndReload({ change: () => restoreDesign((r) => window.jkb.op(r), uid), reload: load });
      if (!done.ok) setNotice(`Cannot restore the design: ${done.error.message}`);
    },
    [load],
  );

  return (
    <div className="design-tab" style={{ gridTemplateColumns: `${sidebar.width}px minmax(0, 1fr)` }}>
      {asking !== undefined && <AskDialog ask={asking} onClose={closeAsk} />}
      <div
        className="sidebar-resize"
        role="separator"
        aria-orientation="vertical"
        aria-label="Resize the design list"
        aria-valuenow={sidebar.width}
        aria-description={EXPLAIN.design.resize}
        style={{ left: sidebar.width }}
        {...sidebar.handle}
      />
      <DesignSidebar
        tree={tree}
        active={design?.uid}
        loading={listing.loading}
        error={listing.error}
        onPick={pickDesign}
        onRefresh={() => {
          void load();
          void unplanned.load();
        }}
        openRepo={repo}
        onCreate={onCreate}
        retired={retiredTree}
        onRestore={onRestore}
        unplanned={unplanned.list}
        unplannedError={unplanned.error}
        unplannedPick={unplannedPick}
        onPickUnplanned={setUnplannedPick}
      />
      <div className="design-main">
        {notice !== undefined && (
          <p className="design-notice" role="status">
            {notice}
            <button type="button" className="bar-button" onClick={() => setNotice(undefined)} aria-label="Dismiss">
              ×
            </button>
          </p>
        )}
        {designNotices.map((n) => (
          <p key={n.id} className="design-notice" role={n.kind === "lost" ? "alert" : "status"} data-kind={n.kind}>
            {n.message}
            <button type="button" className="bar-button" onClick={() => registryOf().dismiss(n.id)} aria-label="Dismiss">
              ×
            </button>
          </p>
        ))}
        {session?.status.kind === "failed" && (
          <p className="design-notice" role="alert" data-kind="failed">
            {session.status.message} — nothing more is saved until the design is reopened.
          </p>
        )}
        {listing.error !== undefined && listing.designs !== undefined && (
          <p className="design-notice" role="status">
            Cannot refresh the designs: {listing.error}
          </p>
        )}
        <div className="design-body">
          {listing.designs === undefined && listing.error !== undefined ? (
            <p className="design-empty">Cannot list designs: {listing.error}</p>
          ) : listing.designs === undefined ? (
            <p className="design-empty muted">Loading designs…</p>
          ) : unplannedPick !== undefined ? (
            <UnplannedView
              list={unplanned.list}
              repo={unplannedPick.repo}
              selected={unplannedPick.uid}
              designs={
                unplannedPick.repo === null
                  ? (tree ?? [])
                  : (tree ?? []).filter((r) => r.repo === unplannedPick.repo)
              }
              onSelect={(uid) => setUnplannedPick({ repo: unplannedPick.repo, uid })}
              onMoved={() => void unplanned.load()}
              onNotice={setNotice}
            />
          ) : design === undefined ? (
            <div className="design-empty">
              <p>No designs yet.</p>
              <p className="muted">
                Create one with <strong>+</strong> in the sidebar, or <code>jkb design create &lt;title&gt; --repo &lt;repo&gt;</code>{" "}
                then Refresh.
              </p>
            </div>
          ) : (
            <DesignView
              key={design.uid}
              design={design}
              session={session}
              repo={repo}
              nextDesign={nextDesign}
              onNextDesign={() => {
                // Counts can be stale (an edit to a design no window has open is announced nowhere
                // this window hears), so they are read again before choosing where to go.
                void (async () => {
                  const from = design.uid;
                  const fresh = await load();
                  // The operator picked another design while the listing was read: theirs stands.
                  if (uidNow.current !== from) return;
                  const all = fresh === undefined ? order : treeOrder(designTree(fresh));
                  const here = all.findIndex((d) => d.uid === from);
                  const next = here >= 0 ? all.slice(here + 1).find(hasUnreviewed) : undefined;
                  if (next === undefined) return;
                  setRevealIn(next.uid);
                  pickDesign(next.uid);
                })();
              }}
              revealFirst={revealIn === design.uid}
              onRevealed={onRevealed}
              onDiscuss={(f, t, shown) => void onDiscuss(f, t, shown)}
              onAsk={(f, t, shown) => void onAsk(f, t, shown)}
              onNotice={setNotice}
              nested={tree === undefined ? 0 : nestedCount(tree, design.uid)}
              onRetire={() => onRetire(design.uid)}
              repoTree={tree?.find((r) => r.repo === repo)}
              onMoved={() => void unplanned.load()}
              {...(reveal?.design === design.uid ? { reveal } : {})}
            />
          )}
        </div>
      </div>
    </div>
  );
}
