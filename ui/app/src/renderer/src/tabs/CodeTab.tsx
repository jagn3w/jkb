import { useCallback, useEffect, useMemo, useRef, useState } from "react";

import type { CodeChange, WorktreesAnswer } from "@jkb/core";

import { AskDialog, type Ask } from "../ask/AskDialog";
import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { CheckoutPicker } from "../code/CheckoutPicker";
import { useCheckoutSessions } from "../code/CheckoutSessions";
import { OnboardDialog } from "../code/OnboardDialog";
import { CodeTree, type ListingState } from "../code/CodeTree";
import { CodeViewer, type ViewerContent } from "../code/CodeViewer";
import type { CodeSelection } from "../code/editor";
import {
  DIFF_LAYOUT_KEY,
  NO_CHANGES,
  NO_CHECKOUTS,
  PIN_RECHECK_MS,
  allChoices,
  ancestors,
  baseName,
  changeFor,
  checkoutGroups,
  indexChanges,
  opensAs,
  parseDiffLayout,
  pinBanner,
  repoChoices,
  repoOf,
  statusLetter,
  type CheckoutGroups,
  type CheckoutSession,
  type DiffLayout,
  type PinState,
  type TreeEntry,
} from "../code/model";
import { useNavigation } from "../navigation";
import { useTerminals } from "../terminal/TerminalProvider";
import type { CodeChangesAnswer } from "../../../shared/bridge";
import { containerPathOf, hostPathOf, type TerminalRoots } from "../../../shared/terminal";

/** Where the last repository and checkout picked are kept, so the tab reopens on them. */
const REPO_KEY = "jkb.app.code.repo";
const CHECKOUT_KEY = "jkb.app.code.checkout";
/** Where whether a repository's agent copies were left unfolded in the checkout picker is kept. */
const agentsOpenKey = (repo: string): string => `jkb.app.code.agentsOpen.${repo}`;

function stored(key: string): string | undefined {
  try {
    return window.localStorage.getItem(key) ?? undefined;
  } catch {
    return undefined;
  }
}

function store(key: string, value: string): void {
  try {
    window.localStorage.setItem(key, value);
  } catch {
    // Not kept: the tab still works, and opens on the first repository next time.
  }
}

/** The repositories, or why they could not be listed. */
type Repos = { readonly kind: "loading" } | { readonly kind: "listed"; readonly names: readonly string[] } | { readonly kind: "failed"; readonly error: string };

/** A repository's checkouts, or why they could not be listed. */
type Checkouts =
  | { readonly kind: "loading" }
  | { readonly kind: "listed"; readonly answer: Exclude<WorktreesAnswer, { readonly state: "error" }>; readonly repoDir: string }
  | { readonly kind: "failed"; readonly error: string };

/**
 * A repository's checkouts as the picker groups them, each detached one named by the task a session
 * in it works on (`sessions`, published by the Sessions tab). A folder that is not a repository is
 * still read: it is its own only checkout.
 */
function groupsOf(
  answer: Exclude<WorktreesAnswer, { readonly state: "error" }>,
  repoDir: string,
  roots: TerminalRoots,
  sessions: readonly CheckoutSession[],
): CheckoutGroups {
  return answer.state === "no_repo"
    ? { ...NO_CHECKOUTS, own: { path: repoDir, name: baseName(repoDir), detail: "not a repository", landed: null, main: true } }
    : checkoutGroups(answer, roots, sessions);
}

/**
 * The changed files of the checkout open, or why there are none to show; `epoch` is the reading the
 * answer belongs to, so a path asked for by a review is looked up in that reading's changes only.
 */
type Changes =
  | { readonly kind: "loading" }
  | { readonly kind: "answered"; readonly answer: CodeChangesAnswer; readonly epoch: number }
  | { readonly kind: "failed"; readonly error: string; readonly epoch: number };

/**
 * A review's change open in the tab (the Code tab design, "Reached from a review"): the request's
 * directory, read against the base its review used, until a repository or checkout is picked.
 */
interface ReviewOpen {
  readonly id: string;
  readonly session: string;
  /** The directory, in the host's spelling. */
  readonly dir: string;
  readonly base: string;
}

/** The file chosen in the tree, and whether it shows as its diff or the whole file. */
interface Chosen {
  readonly path: string;
  readonly change: CodeChange | undefined;
  readonly view: "diff" | "file";
}

/**
 * The Code tab (the Code tab design): one directory under the repos folder, a repository's checkout
 * or one of the checkouts made beside it, picked from a list. The left pane is its file tree, each
 * changed file carrying its status, with a filter to only those; the right pane shows the chosen file
 * or its diff against the base, read-only.
 *
 * The window never reads the disk: main reads the files (`window.jkb.code.list`/`read`), refusing a
 * path that leads out of the directory, and the host jkb reads git (`worktrees`/`changes`/`file`).
 *
 * A review opens its change here (`navigation.openCode`): the request's directory against the base
 * the review used, the changed files shown, and one path's diff when it names one. A banner says
 * whether the directory still matches the request's pin, checked again while the tab is on screen,
 * and *Back to exec-N* returns to the review. Run stays in the review: nothing here enables it.
 */
export function CodeTab(): React.JSX.Element {
  const { roots } = useTerminals();
  const nav = useNavigation();
  const [repos, setRepos] = useState<Repos>({ kind: "loading" });
  const [repo, setRepo] = useState<string | undefined>(() => stored(REPO_KEY));
  const [checkouts, setCheckouts] = useState<Checkouts>({ kind: "loading" });
  /** The checkout picked; a review's directory is shown in its place while one is open. */
  const [picked, setPicked] = useState<string | undefined>(undefined);
  const [review, setReview] = useState<ReviewOpen | undefined>(undefined);
  const dir = review?.dir ?? picked;
  const reviewBase = review?.base;
  const [listings, setListings] = useState<ReadonlyMap<string, ListingState>>(new Map());
  const [open, setOpen] = useState<ReadonlySet<string>>(new Set());
  const [changes, setChanges] = useState<Changes>({ kind: "loading" });
  const [changedOnly, setChangedOnly] = useState(false);
  const [chosen, setChosen] = useState<Chosen | undefined>(undefined);
  const [content, setContent] = useState<ViewerContent>({ kind: "loading" });
  const [layout, setLayout] = useState<DiffLayout>(() => parseDiffLayout(stored(DIFF_LAYOUT_KEY) ?? null));
  /** Bumped by Refresh: every read of the open checkout is made again. */
  const [generation, setGeneration] = useState(0);
  /** *Onboard* open on the picked repository. */
  const [onboarding, setOnboarding] = useState(false);
  const closeOnboard = useCallback(() => setOnboarding(false), []);

  const reposDir = roots?.hostRepos;

  // The repositories under the repos folder, once main has said where it is.
  useEffect(() => {
    if (reposDir === undefined) return undefined;
    let live = true;
    setRepos({ kind: "loading" });
    window.jkb.code.list(reposDir, "").then(
      (r) => {
        if (!live) return;
        if (!r.ok) return setRepos({ kind: "failed", error: r.error });
        const names = repoChoices(r.value);
        setRepos({ kind: "listed", names });
        setRepo((was) => (was !== undefined && names.includes(was) ? was : names[0]));
      },
      (e: unknown) => live && setRepos({ kind: "failed", error: String(e) }),
    );
    return () => {
      live = false;
    };
  }, [reposDir, generation]);

  // The picked repository's checkouts; the one last open, else the repository's own.
  useEffect(() => {
    if (reposDir === undefined || roots === undefined || repo === undefined) return undefined;
    let live = true;
    const repoDir = `${reposDir.replace(/\/+$/, "")}/${repo}`;
    setCheckouts({ kind: "loading" });
    window.jkb.code.worktrees(repoDir).then(
      (r) => {
        if (!live) return;
        if (!r.ok) return setCheckouts({ kind: "failed", error: r.error });
        const answer: WorktreesAnswer = r.value;
        if (answer.state === "error") return setCheckouts({ kind: "failed", error: answer.message });
        setCheckouts({ kind: "listed", answer, repoDir });
        // Which checkouts there are does not depend on how sessions name them.
        const choices = allChoices(groupsOf(answer, repoDir, roots, []));
        // The checkout open stays open (a Refresh); else the one last picked, else the first.
        const remembered = stored(CHECKOUT_KEY);
        const has = (path: string | undefined): boolean => choices.some((c) => c.path === path);
        setPicked((was) => (has(was) ? was : has(remembered) ? remembered : choices[0]?.path));
      },
      (e: unknown) => live && setCheckouts({ kind: "failed", error: String(e) }),
    );
    return () => {
      live = false;
    };
  }, [reposDir, roots, repo, generation]);

  // The folders read for the checkout open, and which reading they belong to: an answer for another
  // checkout, or from before a Refresh, is dropped.
  const requested = useRef(new Set<string>());
  const epoch = useRef(0);
  const shownDir = useRef<string | undefined>(undefined);
  const openNow = useRef(open);
  openNow.current = open;
  /**
   * The path a review asked to open, found in the changes once they are read: `epoch` is unset until
   * the reading that will answer it starts, so the last reading's changes are never searched for it.
   */
  const want = useRef<{ readonly path: string; epoch?: number } | undefined>(undefined);

  // A review's change asked for (`navigation.openCode`): its directory, against its base, the changed
  // files shown. Read afresh, as a Refresh would: Code shows the directory as it is now.
  const seenRequest = useRef<number | undefined>(undefined);
  const codeRequest = nav.codeRequest;
  useEffect(() => {
    if (codeRequest === undefined || roots === undefined || seenRequest.current === codeRequest.seq) return;
    seenRequest.current = codeRequest.seq;
    const at = hostPathOf(codeRequest.dir, roots) ?? codeRequest.dir;
    want.current = codeRequest.path === undefined ? undefined : { path: codeRequest.path };
    setReview({ id: codeRequest.review.id, session: codeRequest.review.session, dir: at, base: codeRequest.base });
    setChangedOnly(true);
    // The repository picker names the review's repository; nothing is remembered for next time.
    const name = repoOf(at, roots.hostRepos);
    if (name !== undefined) setRepo(name);
    setGeneration((g) => g + 1);
  }, [codeRequest, roots]);

  const ensure = useCallback((at: string, path: string) => {
    if (requested.current.has(path)) return;
    requested.current.add(path);
    const mine = epoch.current;
    const answer = (state: ListingState): void => {
      if (epoch.current === mine) setListings((m) => new Map(m).set(path, state));
    };
    answer({ kind: "loading" });
    window.jkb.code.list(at, path).then(
      (r) => answer(r.ok ? { kind: "listed", listing: r.value } : { kind: "failed", error: r.error }),
      (e: unknown) => answer({ kind: "failed", error: String(e) }),
    );
  }, []);

  // A checkout opened afresh: its top folder and its changed files are read, and the tree folds shut.
  // A Refresh of the same checkout reads them again, and every folder it has open.
  useEffect(() => {
    if (dir === undefined) return undefined;
    epoch.current += 1;
    requested.current = new Set();
    setListings(new Map());
    const fresh = shownDir.current !== dir;
    shownDir.current = dir;
    if (fresh) {
      setOpen(new Set());
      setChosen(undefined);
    }
    ensure(dir, "");
    if (!fresh) for (const path of openNow.current) ensure(dir, path);
    let live = true;
    const mine = epoch.current;
    if (want.current !== undefined) want.current.epoch = mine;
    setChanges({ kind: "loading" });
    // A review's directory is read against the base its review used; any other against its fork point.
    window.jkb.code.changes(dir, reviewBase).then(
      (r) => live && setChanges(r.ok ? { kind: "answered", answer: r.value, epoch: mine } : { kind: "failed", error: r.error, epoch: mine }),
      (e: unknown) => live && setChanges({ kind: "failed", error: String(e), epoch: mine }),
    );
    return () => {
      live = false;
    };
  }, [dir, reviewBase, generation, ensure]);

  // A folder opened is read the first time. Only a change of the open set runs this: a checkout
  // opened afresh shuts every folder first, so the last checkout's are never read in this one.
  useEffect(() => {
    const at = shownDir.current;
    if (at === undefined) return;
    for (const path of open) ensure(at, path);
  }, [open, ensure]);

  const listed = changes.kind === "answered" && changes.answer.state === "listed" ? changes.answer : undefined;
  const base = listed?.base;
  const index = useMemo(() => (listed === undefined ? NO_CHANGES : indexChanges(listed.files, listed.masks)), [listed]);

  // The path a review asked for, once this reading's changes are in: its diff (through the rename when
  // it is a rename's old side), or the file when there is nothing to compare it with.
  useEffect(() => {
    const w = want.current;
    if (w === undefined || w.epoch === undefined || changes.kind === "loading" || changes.epoch !== w.epoch) return;
    want.current = undefined;
    const change = changeFor(index, w.path);
    const path = change?.path ?? w.path;
    setChosen({ path, change, view: opensAs(change, base) });
    setOpen((o) => new Set([...o, ...ancestors(path)]));
  }, [changes, index, base]);

  // The chosen file's content: its diff against the base, or the file as it is now.
  useEffect(() => {
    if (dir === undefined || chosen === undefined) return undefined;
    let live = true;
    setContent({ kind: "loading" });
    const failed = (error: string): void => {
      if (live) setContent({ kind: "failed", error });
    };
    if (chosen.view === "diff" && chosen.change !== undefined && base !== undefined) {
      window.jkb.code.file(dir, chosen.path, chosen.change.oldPath, base).then((r) => {
        if (!live) return;
        if (!r.ok) return failed(r.error);
        const a = r.value;
        if (a.state === "error") return failed(a.message);
        if (a.state === "no_repo") return failed(`${dir} is not in a repository, so there is no base to compare against.`);
        setContent({ kind: "diff", old: a.old ?? { kind: "absent" }, now: a.new });
      }, (e: unknown) => failed(String(e)));
    } else {
      window.jkb.code.read(dir, chosen.path).then(
        (r) => (r.ok ? live && setContent({ kind: "file", side: r.value }) : failed(r.error)),
        (e: unknown) => failed(String(e)),
      );
    }
    return () => {
      live = false;
    };
  }, [dir, chosen, base, generation]);

  // Picking a repository or a checkout leaves a review's change for what was picked.
  const pickRepo = useCallback((name: string) => {
    store(REPO_KEY, name);
    want.current = undefined;
    setReview(undefined);
    setRepo(name);
  }, []);

  const pickCheckout = useCallback((path: string) => {
    store(CHECKOUT_KEY, path);
    want.current = undefined;
    setReview(undefined);
    setPicked(path);
  }, []);

  // The agent copies' fold, as the operator last left it for this repository: folded at first.
  const sessions = useCheckoutSessions();
  const groups = useMemo(
    () => (checkouts.kind === "listed" && roots !== undefined ? groupsOf(checkouts.answer, checkouts.repoDir, roots, sessions) : NO_CHECKOUTS),
    [checkouts, roots, sessions],
  );
  const [agentsOpenBy, setAgentsOpenBy] = useState<ReadonlyMap<string, boolean>>(new Map());
  const agentsOpen = repo === undefined ? false : (agentsOpenBy.get(repo) ?? stored(agentsOpenKey(repo)) === "open");
  const pickAgentsOpen = useCallback(
    (open: boolean) => {
      if (repo === undefined) return;
      store(agentsOpenKey(repo), open ? "open" : "folded");
      setAgentsOpenBy((m) => new Map(m).set(repo, open));
    },
    [repo],
  );

  // The banner over a review's directory: its pin checked now, and again while the tab is on screen.
  const [pin, setPin] = useState<PinState>({ kind: "checking" });
  const reviewId = review?.id;
  const onScreen = nav.active === "code";
  useEffect(() => {
    if (reviewId === undefined || !onScreen) return undefined;
    let live = true;
    // Shown again, or another request's: nothing of the last check is shown as this one's.
    setPin({ kind: "checking" });
    const check = (): void => {
      window.jkb.exec.pin(reviewId).then(
        (r) => live && setPin(r.ok ? { kind: "checked", check: r.value } : { kind: "failed", error: r.error }),
        (e: unknown) => live && setPin({ kind: "failed", error: String(e) }),
      );
    };
    check();
    const timer = window.setInterval(check, PIN_RECHECK_MS);
    return () => {
      live = false;
      window.clearInterval(timer);
    };
  }, [reviewId, onScreen, generation]);

  const toggle = useCallback((path: string) => {
    setOpen((s) => {
      const next = new Set(s);
      if (next.has(path)) next.delete(path);
      else next.add(path);
      return next;
    });
  }, []);

  const pick = useCallback(
    (entry: TreeEntry) => setChosen({ path: entry.path, change: entry.change, view: opensAs(entry.change, base) }),
    [base],
  );

  const pickLayout = useCallback((next: DiffLayout) => {
    store(DIFF_LAYOUT_KEY, next);
    setLayout(next);
  }, []);

  const refresh = useCallback(() => setGeneration((g) => g + 1), []);

  // A refreshed change list may have changed the chosen file's change: keep the choice, with its new one.
  const current = chosen === undefined ? undefined : { ...chosen, change: index.files.get(chosen.path) ?? chosen.change };
  const canDiff = current?.change !== undefined && base !== undefined;
  const gone = current?.change !== undefined && statusLetter(current.change.status) === "D";

  /**
   * *Ask a session…* on a selection: the file (where it was at the base, for a rename's base side), its
   * lines and the commit — the checkout's HEAD for the file as it is now, the base for the diff's base
   * side — named as a session in the container sees the checkout. A new session starts in it.
   */
  const [asking, setAsking] = useState<Ask | undefined>(undefined);
  const askAbout = (selection: CodeSelection): void => {
    if (dir === undefined || current === undefined) return;
    const inContainer = roots === undefined ? undefined : containerPathOf(dir, roots);
    const atBase = selection.side === "base";
    setAsking({
      ref: {
        kind: "code",
        dir: inContainer ?? dir,
        path: atBase ? (current.change?.oldPath ?? current.path) : current.path,
        fromLine: selection.fromLine,
        toLine: selection.toLine,
        side: selection.side,
        commit: atBase ? base : listed?.pin.head,
      },
      selection: selection.text,
      newCwd: inContainer,
      newWhere: dir,
      repo,
    });
  };
  const closeAsk = useCallback(() => setAsking(undefined), []);

  return (
    <div className="code-tab">
      {asking !== undefined && <AskDialog ask={asking} onClose={closeAsk} />}
      {onboarding && repo !== undefined && reposDir !== undefined && <OnboardDialog repo={repo} hostRepos={reposDir} onClose={closeOnboard} />}
      <header className="design-bar code-bar">
        <h1>Code</h1>
        <Explained text={EXPLAIN.code.readOnly} className="muted">
          read-only
        </Explained>
        <label className="picker">
          <Explained text={EXPLAIN.code.repo}>Repository</Explained>
          <select
            aria-label="Repository"
            value={repo ?? ""}
            disabled={repos.kind !== "listed" || repos.names.length === 0}
            onChange={(e) => pickRepo(e.target.value)}
          >
            {repos.kind === "listed" && repos.names.map((n) => <option key={n} value={n}>{n}</option>)}
          </select>
        </label>
        <button
          type="button"
          className="bar-button"
          disabled={repo === undefined || reposDir === undefined}
          onClick={() => setOnboarding(true)}
          aria-description={EXPLAIN.onboard.action}
        >
          Onboard…
        </button>
        {/* Not a label: a press inside the picker's list would be passed on to its button. */}
        <div className="picker">
          <Explained text={EXPLAIN.code.checkout}>Checkout</Explained>
          <CheckoutPicker
            groups={groups}
            value={dir}
            extra={review === undefined ? undefined : { path: review.dir, name: `${review.id}'s directory`, detail: baseName(review.dir) }}
            disabled={checkouts.kind !== "listed" || (allChoices(groups).length === 0 && review === undefined)}
            agentsOpen={agentsOpen}
            onAgentsOpen={pickAgentsOpen}
            onPick={pickCheckout}
          />
        </div>
        <button type="button" className="bar-button" disabled={dir === undefined} onClick={refresh} aria-description={EXPLAIN.code.refresh}>
          Refresh
        </button>
        <span className="spacer" />
        <ChangesNote changes={changes} review={review?.id} />
      </header>
      {review !== undefined && (
        <PinBannerBar
          id={review.id}
          pin={pin}
          onBack={() => nav.openSession(review.session, { request: { kind: "review", id: review.id } })}
        />
      )}
      {repos.kind === "failed" && <p className="code-note code-error">The repositories could not be listed: {repos.error}</p>}
      {repos.kind === "listed" && repos.names.length === 0 && <p className="code-note muted">There are no repositories in {reposDir}.</p>}
      {checkouts.kind === "failed" && <p className="code-note code-error">Its checkouts could not be listed: {checkouts.error}</p>}
      <div className="code-split">
        <nav className="code-files" aria-label="Files">
          <header className="pane-bar">
            <label className="code-filter">
              <input type="checkbox" checked={changedOnly && listed !== undefined} disabled={listed === undefined} onChange={(e) => setChangedOnly(e.target.checked)} />
              <Explained text={EXPLAIN.code.changedOnly}>Changed only</Explained>
              {listed !== undefined && <span className="muted"> ({listed.files.length}{listed.filesTruncated ? "+" : ""})</span>}
            </label>
            {listed?.filesTruncated === true && (
              <Explained text={EXPLAIN.code.truncated} className="muted">
                not all listed
              </Explained>
            )}
          </header>
          {dir === undefined ? (
            <p className="code-tree-note muted">{reposDir === undefined ? "Waiting for the app to say where the repos folder is…" : "Pick a repository."}</p>
          ) : (
            <CodeTree
              listings={listings}
              open={open}
              changes={index}
              changedOnly={changedOnly && listed !== undefined}
              selected={current?.path}
              onToggle={toggle}
              onPick={pick}
            />
          )}
        </nav>
        <section className="code-view" aria-label="File">
          {current === undefined ? (
            <p className="code-viewer-note muted">Pick a file to read it{listed !== undefined ? ", or a changed one to see its diff" : ""}.</p>
          ) : (
            <>
              <header className="pane-bar">
                <h2 className="code-path">{current.path}</h2>
                {current.change !== undefined && (
                  <Explained text={EXPLAIN.code.status(current.change.status, current.change.oldPath)} className="code-status" data={{ "data-status": statusLetter(current.change.status) }}>
                    {statusLetter(current.change.status)}
                  </Explained>
                )}
                <span className="spacer" />
                {canDiff && (
                  <div className="segmented" role="radiogroup" aria-label="Show">
                    <button
                      type="button"
                      role="radio"
                      aria-checked={current.view === "diff"}
                      className="bar-button"
                      data-active={current.view === "diff" ? "true" : undefined}
                      aria-description={EXPLAIN.code.viewDiff}
                      onClick={() => setChosen({ ...current, view: "diff" })}
                    >
                      Diff
                    </button>
                    <button
                      type="button"
                      role="radio"
                      aria-checked={current.view === "file"}
                      className="bar-button"
                      data-active={current.view === "file" ? "true" : undefined}
                      disabled={gone}
                      aria-description={EXPLAIN.code.viewFile}
                      onClick={() => setChosen({ ...current, view: "file" })}
                    >
                      File
                    </button>
                  </div>
                )}
                {canDiff && current.view === "diff" && (
                  <div className="segmented" role="radiogroup" aria-label="Diff layout">
                    {(["split", "unified"] as const).map((l) => (
                      <button
                        key={l}
                        type="button"
                        role="radio"
                        aria-checked={layout === l}
                        className="bar-button"
                        data-active={layout === l ? "true" : undefined}
                        aria-description={EXPLAIN.code.layout(l === "unified")}
                        onClick={() => pickLayout(l)}
                      >
                        {l === "split" ? "Side by side" : "Unified"}
                      </button>
                    ))}
                  </div>
                )}
              </header>
              <CodeViewer path={current.path} content={content} layout={layout} onAsk={askAbout} />
            </>
          )}
        </section>
      </div>
    </div>
  );
}

/**
 * The banner over a review's directory (the Code tab design, "Reached from a review"): whether it
 * still matches the request's pin, and *Back to exec-N*, which opens the request's review. It has no
 * Run: Run is the review's alone, gated by its own re-check.
 */
function PinBannerBar({ id, pin, onBack }: { readonly id: string; readonly pin: PinState; readonly onBack: () => void }): React.JSX.Element {
  const banner = pinBanner(id, pin);
  return (
    <p className="code-pin-banner" data-tone={banner.tone} role="status">
      <Explained text={EXPLAIN.code.pinBanner(id)}>{banner.text}</Explained>
      <span className="spacer" />
      <button type="button" className="link" data-leaves onClick={onBack} aria-description={EXPLAIN.code.backToReview(id)}>
        Back to {id}
      </button>
    </p>
  );
}

/** What the changes are against, or why none are shown, at the bar's end. */
function ChangesNote({ changes, review }: { readonly changes: Changes; readonly review: string | undefined }): React.JSX.Element | null {
  if (changes.kind === "loading") return null;
  if (changes.kind === "failed") {
    return (
      <Explained text={EXPLAIN.code.changesFailed(changes.error)} className="code-error">
        changes not read
      </Explained>
    );
  }
  const a = changes.answer;
  switch (a.state) {
    case "listed":
      return (
        <>
          {a.masks.length > 0 && (
            <Explained text={EXPLAIN.code.masks(a.masks.length)} className="muted">
              {a.masks.length} placeholder{a.masks.length === 1 ? "" : "s"} not counted
            </Explained>
          )}
          <Explained text={EXPLAIN.code.base(a.base, a.tip !== undefined, review)} className="muted">
            against {a.base.slice(0, 10)}
          </Explained>
        </>
      );
    case "unverified":
      return (
        <Explained text={EXPLAIN.code.unverified(a.message)} className="code-error">
          no base
        </Explained>
      );
    case "refused":
      return (
        <Explained text={EXPLAIN.code.changesFailed(a.message === "" ? a.reason : a.message)} className="code-error">
          changes not read
        </Explained>
      );
    case "error":
      return (
        <Explained text={EXPLAIN.code.changesFailed(a.message)} className="code-error">
          changes not read
        </Explained>
      );
    case "no_repo":
      return null;
  }
}
