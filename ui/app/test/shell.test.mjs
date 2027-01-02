//! The tab shell without a window: its navigation rules, and what it renders.
//
// The renderer modules are bundled with esbuild (JSX included) and rendered to a string with
// react-dom/server, so the tabs and their panes are checked with neither Electron nor a DOM.
// Clicking through them in the real app is `smoke.test.mjs`'s job.

import assert from "node:assert/strict";
import { createRequire } from "node:module";
import * as path from "node:path";
import test from "node:test";

import * as esbuild from "esbuild";

import { bundleDir } from "./bundle-dir.mjs";

const here = import.meta.dirname;
// Every module-level load goes before the first test(): bundle-dir.mjs says why.
const { dir: work, guard } = bundleDir("jkb-app-shell-");

// CommonJS, loaded with `require`: React's server build is CommonJS and requires Node builtins,
// which an ESM bundle cannot do.
const require = createRequire(import.meta.url);

const load = guard(async (entry, contents) => {
  const outfile = path.join(work, `${path.basename(entry)}.cjs`);
  await esbuild.build({
    ...(contents === undefined
      ? { entryPoints: [entry] }
      : { stdin: { contents, resolveDir: path.dirname(entry), loader: "tsx" } }),
    bundle: true,
    format: "cjs",
    platform: "node",
    jsx: "automatic",
    outfile,
    logLevel: "silent",
  });
  return require(outfile);
});

const src = path.join(here, "..", "src", "renderer", "src");
const { TABS, DEFAULT_TAB, SETUP_SECTIONS, DEFAULT_SETUP_SECTION, isTabId, isSetupSection, tabForKey, sectionForKey } = await load(path.join(src, "tabs.ts"));
// The Setup dots' rule (the shell design, "A dot when the container needs you").
const { containerNeed } = await load(path.join(src, "setup", "containerNeeds.ts"));

test("the tabs in order of use, opening on Sessions; Workflows and Container are Setup's sections", () => {
  // Sessions · Tasks · Design · Code · Shells · Setup (the shell design, "Five tabs, in order of use, and
  // Setup"); the work queue right after Sessions (the work queue design); Code is its own tab after
  // Design (the Code tab design).
  assert.deepEqual(
    TABS.map((t) => t.label),
    ["Sessions", "Tasks", "Design", "Code", "Shells", "Setup"],
  );
  assert.equal(DEFAULT_TAB, "sessions", "the app opens on Sessions");
  assert.deepEqual(SETUP_SECTIONS.map((s) => [s.id, s.label]), [["workflows", "Workflows"], ["container", "Container"]]);
  assert.equal(DEFAULT_SETUP_SECTION, "workflows");
  for (const gone of ["executions", "workflows", "container", "settings", null]) assert.equal(isTabId(gone), false, `${gone} is not a tab`);
  assert.equal(isTabId("setup"), true);
  assert.equal(isSetupSection("container"), true);
  assert.equal(isSetupSection("setup"), false);
});

test("arrows wrap, Home/End jump, and other keys are not tab keys", () => {
  assert.equal(tabForKey("sessions", "ArrowRight"), "tasks");
  assert.equal(tabForKey("tasks", "ArrowRight"), "design");
  assert.equal(tabForKey("design", "ArrowRight"), "code");
  assert.equal(tabForKey("code", "ArrowRight"), "shells");
  assert.equal(tabForKey("shells", "ArrowRight"), "setup");
  assert.equal(tabForKey("setup", "ArrowRight"), "sessions", "wraps forward");
  assert.equal(tabForKey("sessions", "ArrowLeft"), "setup", "wraps back");
  assert.equal(tabForKey("shells", "Home"), "sessions");
  assert.equal(tabForKey("design", "End"), "setup");
  assert.equal(tabForKey("design", "a"), undefined);
  assert.equal(tabForKey("design", "2"), undefined, "a digit alone is typing, not navigation");
  // Setup's own row moves between its two sections the same way.
  assert.equal(sectionForKey("workflows", "ArrowRight"), "container");
  assert.equal(sectionForKey("container", "ArrowRight"), "workflows", "wraps");
  assert.equal(sectionForKey("workflows", "ArrowLeft"), "container");
  assert.equal(sectionForKey("container", "Home"), "workflows");
  assert.equal(sectionForKey("workflows", "End"), "container");
  assert.equal(sectionForKey("workflows", "a"), undefined);
});

test("Cmd/Ctrl+1…n picks a tab by position, Sessions first, and nothing past the last", () => {
  assert.equal(tabForKey("design", "1", { mod: true }), "sessions");
  assert.equal(tabForKey("sessions", "2", { mod: true }), "tasks");
  assert.equal(tabForKey("sessions", "3", { mod: true }), "design");
  assert.equal(tabForKey("sessions", "4", { mod: true }), "code");
  assert.equal(tabForKey("sessions", "6", { mod: true }), "setup");
  assert.equal(tabForKey("sessions", String(TABS.length + 1), { mod: true }), undefined);
  assert.equal(tabForKey("design", "0", { mod: true }), undefined);
  assert.equal(tabForKey("design", "ArrowRight", { mod: true }), undefined);
});

const running = { docker: "reachable", container: { state: "running" } };
const verify = (over) => ({ id: 1, action: "verify", label: "Verify", startedAt: 0, endedAt: 1, exitCode: 0, signal: null, error: null, stopped: false, ...over });

test("the container needs you when it does not run, or its last Verify failed; not knowing is not a need", () => {
  assert.equal(containerNeed(running, []), undefined, "running, nothing verified: nothing");
  assert.equal(containerNeed(undefined, []), undefined, "no status read: no dot");
  assert.equal(containerNeed({ docker: "unreachable", container: null }, []), "docker");
  assert.equal(containerNeed({ docker: "reachable", container: null }, []), "missing");
  assert.equal(containerNeed({ docker: "reachable", container: { state: "exited" } }, []), "stopped");
  assert.equal(containerNeed({ docker: "reachable", container: { state: "paused" } }, []), "stopped");
  assert.equal(containerNeed(running, [verify({ exitCode: 1 })]), "verify");
  assert.equal(containerNeed(running, [verify({ exitCode: null, signal: 9 })]), "verify", "ended by a signal");
  assert.equal(containerNeed(undefined, [verify({ exitCode: 1 })]), "verify", "a failed Verify shows without a status");
  assert.equal(containerNeed({ docker: "reachable", container: { state: "exited" } }, [verify({ exitCode: 1 })]), "stopped", "not running comes first");
  // Newest first: the last Verify that ended is the one that counts.
  assert.equal(containerNeed(running, [verify({ id: 2 }), verify({ id: 1, exitCode: 1 })]), undefined, "a later Verify passed");
  assert.equal(containerNeed(running, [verify({ id: 2, endedAt: null, exitCode: null }), verify({ id: 1, exitCode: 1 })]), "verify", "one still running leaves the last answer");
  assert.equal(containerNeed(running, [verify({ stopped: true, exitCode: null, signal: 15 })]), undefined, "one you stopped checked nothing");
  assert.equal(containerNeed(running, [verify({ error: "no kit", exitCode: null })]), undefined, "one that did not start checked nothing");
  assert.equal(containerNeed(running, [{ ...verify({ exitCode: 1 }), action: "stop", label: "Stop" }]), undefined, "only a Verify or a Build counts");
});

test("a container being built is in progress, not broken; a Build that failed is a need of its own", async () => {
  const { inProgress, failedRun } = await load(path.join(src, "setup", "containerNeeds.ts"));
  const build = (over) => verify({ action: "build", label: "Build", ...over });
  const building = build({ endedAt: null, exitCode: null });
  const none = { docker: "reachable", container: null };
  const exited = { docker: "reachable", container: { state: "exited" } };
  assert.equal(containerNeed(none, [building]), "building", "being built beats missing");
  assert.equal(containerNeed(exited, [building]), "building", "being rebuilt beats stopped");
  assert.equal(containerNeed(running, [building, verify({ exitCode: 1 })]), "building");
  assert.equal(containerNeed({ docker: "unreachable", container: null }, [building]), "docker", "no Docker, no build");
  assert.equal(inProgress("building"), true);
  for (const need of ["docker", "build", "missing", "stopped", "verify", undefined]) assert.equal(inProgress(need), false, `${need} is drawn as a fault`);
  // A run that failed is red; the rest wait on the operator (yellow) or are under way (cyan).
  for (const need of ["build", "verify"]) assert.equal(failedRun(need), true, `a failed ${need} is a failure`);
  for (const need of ["docker", "building", "missing", "stopped", undefined]) assert.equal(failedRun(need), false, `${need} is not a failed run`);
  assert.equal(containerNeed(none, [build({ exitCode: 1 })]), "build", "a failed Build is said, not only the container it left missing");
  assert.equal(containerNeed(none, [build({ id: 2 }), build({ id: 1, exitCode: 1 })]), "missing", "a later Build passed");
  assert.equal(containerNeed(none, [build({ stopped: true, exitCode: null, signal: 15 })]), "missing", "a Build you stopped failed nothing");
  assert.equal(containerNeed(running, [build({ exitCode: 1 }), verify({ id: 3 })]), "build", "a failed Build comes before a passing Verify");
});

test("Setup draws its two sections in a row, Workflows shown, with the Container section's dot when the container needs you", async () => {
  const { render } = await load(
    path.join(src, "setup-entry.tsx"),
    `import { renderToString } from "react-dom/server";
     import { ContainerNeedsContext } from "./setup/containerNeeds";
     import { SetupTab } from "./tabs/SetupTab";
     import { TerminalProvider } from "./terminal/TerminalProvider";
     export const render = (need) =>
       renderToString(
         <TerminalProvider onShow={() => {}}>
           <ContainerNeedsContext.Provider value={{ need, report: () => {} }}><SetupTab /></ContainerNeedsContext.Provider>
         </TerminalProvider>,
       );`,
  );
  globalThis.window = { jkb: {}, innerHeight: 800, localStorage: { getItem: () => null, setItem: () => {} } };
  try {
    const calm = render(undefined);
    assert.match(calm, /<div class="setup-sections" role="tablist" aria-label="Setup sections">/);
    assert.match(calm, /id="setup-tab-workflows"[^>]*aria-selected="true"[^>]*>Workflows</, "Workflows first, and shown");
    assert.match(calm, /id="setup-tab-container"[^>]*aria-selected="false"[^>]*>Container</);
    assert.match(calm, /id="setup-workflows"(?![^>]*hidden)[^>]*>/, "the Workflows section is shown");
    assert.match(calm, /id="setup-container"[^>]*hidden/, "the Container section is mounted, hidden");
    assert.match(calm, /data-action="verify"/, "the Container section is what the Container tab was");
    assert.doesNotMatch(calm, /needs-dot/, "no dot when nothing needs you");
    const stopped = render("stopped");
    assert.match(stopped, /id="setup-tab-container"[^>]*aria-describedby="setup-container-needs"[^>]*>Container<span class="explained explained-mark"[^>]*><span id="setup-container-needs" class="needs-dot"/);
    assert.match(stopped, /The container needs you: it is not running/, "the dot explains itself");
    assert.doesNotMatch(stopped, /id="setup-tab-workflows"[^>]*aria-describedby/);
    // A wait on the operator is the waiting-for-you yellow; a failed run is red, as every failure is.
    for (const need of ["docker", "missing", "stopped", "building"]) {
      assert.doesNotMatch(render(need), /<span id="setup-container-needs"[^>]*data-tone/, `${need} is not a failure`);
    }
    for (const need of ["build", "verify"]) {
      assert.match(render(need), /<span id="setup-container-needs" class="needs-dot" data-tone="failed"/, `a failed ${need} is red`);
    }
  } finally {
    delete globalThis.window;
  }
});

test("the Setup tab carries a dot when the container needs you, and Sessions keeps its own", async () => {
  const { render, hasDot, tabDots } = await load(
    path.join(src, "tabdot-entry.tsx"),
    `import { renderToString } from "react-dom/server";
     import { TabDot, hasDot, tabDots } from "./App";
     export { hasDot, tabDots };
     export const render = (tab, dots) => renderToString(<TabDot tab={tab} dots={dots} />);`,
  );
  const none = { dotted: new Set(), need: undefined };
  const verifyFailed = { dotted: new Set(), need: "verify" };
  const twoSessions = { dotted: new Set(["a", "b"]), need: undefined };
  assert.equal(render("setup", none), "", "nothing needs you: no dot");
  assert.equal(hasDot("setup", none), false);
  assert.equal(hasDot("setup", verifyFailed), true);
  assert.match(render("setup", verifyFailed), /<span id="tab-setup-needs" class="needs-dot" data-tone="failed" aria-hidden="true" aria-label="The container needs you">/, "a failed Verify is red");
  assert.match(render("setup", { dotted: new Set(), need: "build" }), /<span id="tab-setup-needs" class="needs-dot" data-tone="failed"/, "a failed Build is red");
  for (const need of ["docker", "missing", "stopped", "building"]) {
    assert.doesNotMatch(render("setup", { dotted: new Set(), need }), /data-tone/, `${need} waits on the operator, or is under way: not red`);
  }
  assert.match(render("setup", verifyFailed), /The container needs you: the last Verify failed\./, "explained on hover");
  assert.equal(render("sessions", verifyFailed), "", "the container's need is Setup's dot, not Sessions'");
  assert.equal(render("setup", twoSessions), "", "and a session's is Sessions', not Setup's");
  assert.match(render("sessions", twoSessions), /aria-label="2 sessions need you"/);
  assert.doesNotMatch(render("sessions", twoSessions), /data-tone/, "sessions waiting on the operator: yellow");
  assert.match(render("sessions", { ...twoSessions, failedOnly: true }), /class="needs-dot" data-tone="failed"/, "only failures not yet opened: red");
  assert.equal(hasDot("design", { dotted: new Set(["a"]), need: "stopped" }), false);
  // What the shell reads into those marks: a session dotted only by a failed run not yet opened
  // marks the tab red; one that waits on the operator (a notification, a run request) keeps it yellow.
  const unseenOnly = tabDots([], new Map(), new Set(["s1"]), undefined);
  assert.deepEqual([...unseenOnly.dotted], ["s1"]);
  assert.equal(unseenOnly.failedOnly, true);
  assert.match(render("sessions", unseenOnly), /aria-label="1 session needs you"/);
  assert.match(render("sessions", unseenOnly), /class="needs-dot" data-tone="failed"/, "the only dotted session is an unseen failure: red");
  const awaiting = tabDots([{ session: "s2", state: "awaiting_user" }], new Map(), new Set(["s1"]), undefined);
  assert.equal(awaiting.failedOnly, false, "one session waits on you: not only failures");
  assert.doesNotMatch(render("sessions", awaiting), /data-tone/);
  assert.equal(tabDots([], new Map([["s3", 1]]), new Set(), undefined).failedOnly, false, "a waiting run request is a wait");
  assert.equal(tabDots([], new Map(), new Set(), "verify").failedOnly, false, "nothing dotted: no Sessions mark at all");
});

test("the shell renders every tab and pane, with only the active pane shown", async () => {
  const { render } = await load(
    path.join(src, "render-entry.tsx"),
    `import { renderToString } from "react-dom/server";
     import { App } from "./App";
     export const render = () => renderToString(<App />);`,
  );
  // The bridge is only called from effects, which a server render does not run; stub it anyway
  // so a regression that called it during render fails here, not with "jkb is undefined".
  globalThis.window = {
    jkb: {
      hello: () => assert.fail("hello during render"),
      op: () => assert.fail("op during render"),
      info: () => assert.fail("info during render"),
      terminal: {
        open: () => assert.fail("terminal.open during render"),
        onEvent: () => assert.fail("terminal.onEvent during render"),
      },
      container: {
        status: () => assert.fail("container.status during render"),
        run: () => assert.fail("container.run during render"),
        runs: () => assert.fail("container.runs during render"),
        onEvent: () => assert.fail("container.onEvent during render"),
      },
      notify: {
        subscribe: () => assert.fail("notify.subscribe during render"),
        onEvent: () => assert.fail("notify.onEvent during render"),
      },
      code: {
        list: () => assert.fail("code.list during render"),
        read: () => assert.fail("code.read during render"),
        worktrees: () => assert.fail("code.worktrees during render"),
        changes: () => assert.fail("code.changes during render"),
        file: () => assert.fail("code.file during render"),
        branches: () => assert.fail("code.branches during render"),
      },
      sessions: {
        place: () => assert.fail("sessions.place during render"),
        sweep: () => assert.fail("sessions.sweep during render"),
        onSwept: () => assert.fail("sessions.onSwept during render"),
      },
    },
    innerHeight: 800,
    // What a window once stored as its last tab does not decide where the next one opens.
    localStorage: { getItem: () => "setup", setItem: () => {} },
  };
  try {
    const html = render();
    for (const id of ["sessions", "tasks", "design", "code", "shells", "setup"]) {
      assert.match(html, new RegExp(`role="tab"[^>]*id="tab-${id}"`), `tab ${id}`);
      assert.match(html, new RegExp(`id="pane-${id}"`), `pane ${id}`);
    }
    for (const gone of ["workflows", "container"]) assert.doesNotMatch(html, new RegExp(`id="tab-${gone}"`), `no ${gone} tab: it is a section of Setup`);
    assert.deepEqual([...html.matchAll(/role="tab" id="tab-(\w+)"/g)].map((m) => m[1]), ["sessions", "tasks", "design", "code", "shells", "setup"], "in order of use");
    assert.match(html, /id="tab-sessions"[^>]*aria-selected="true"/, "the window opens on Sessions");
    // The app's one hover card: once, at the root after the shell, outside every pane and scroller.
    assert.equal((html.match(/class="explain-card"/g) ?? []).length, 1, "one card for the whole app");
    assert.match(html, /<div class="explain-card" aria-hidden="true" hidden=""><\/div>$/, "the root's last child, outside every pane");
    assert.match(html, /id="pane-sessions"(?![^>]*hidden)[^>]*>/, "its pane is shown");
    assert.match(html, /id="pane-design"[^>]*hidden/, "the others are hidden");
    assert.match(html, /id="pane-setup"[^>]*hidden[^>]*>[\s\S]*id="setup-workflows"[\s\S]*id="setup-container"/, "Setup holds both sections");
    assert.doesNotMatch(html, /id="tab-setup"[^>]*aria-describedby/, "no Setup dot before the container's status is read");
    assert.match(html, /data-state="checking"/, "the daemon's status starts unknown");
    // *Back*, beside it in the top bar: nothing to go back to when the window opens.
    assert.match(html, /<button type="button" class="back-button" disabled="" title="Nothing to go back to" aria-label="Back">← Back<\/button><button type="button" class="daemon-status"/);
    // No bottom drawer: shells have their own tab, empty, with nothing to start a shell in until
    // main has said where terminals run.
    assert.doesNotMatch(html, /drawer-toggle|terminal-drawer/, "no drawer under the tabs");
    assert.match(html, /id="pane-shells"[^>]*hidden[^>]*>[\s\S]*<section class="shells-tab terminal-pane" aria-label="Shells">/, "the Shells tab's pane");
    assert.match(html, /No shells open\./);
    assert.match(html, /aria-label="New terminal"[^>]*disabled/, "no new terminal before the roots are known");
    assert.doesNotMatch(html, /terminal-popover/, "no popover");
    // The Sessions pane, where every session the app launches runs, is in the Sessions tab, empty.
    assert.match(html, /id="pane-sessions"[\s\S]*<section class="terminal-pane session-terminal" aria-label="Session terminal">/, "the session terminal pane");
    // It has no bar of its own: the session header names the session ("The pane has no bar").
    assert.doesNotMatch(html, /No session terminal/);
    assert.match(html, /Play, Discuss, Resume and New prompt open their Claude session here\./);
    // It is mounted on the stage under the header's and the sub-tab row's fixed slots, with no
    // session yet; what shows instead (Loading sessions…) covers it, and nothing unmounts it. Beside
    // it the needs-you rail, which keeps its width when nothing needs the operator.
    assert.match(
      html,
      /<div class="session-header-slot"><\/div><div class="session-subtabs-slot"><\/div><div class="session-body"><div class="session-stage"><section class="terminal-pane session-terminal"[\s\S]*?<div class="sessions-list stage-cover">/,
      "the pane is on the stage, covered by the empty state",
    );
    assert.match(html, /<aside class="needs-rail" aria-label="Needs you"><p class="muted rail-empty">No pending requests<\/p><\/aside>/);
    assert.doesNotMatch(html, /aria-label="Session terminals"/, "the chip strip selects; the pane has no tab row of its own");
    // The Design tab (D53.4): the design tree on the left, empty until the designs are listed —
    // which the bridge is asked for from an effect, never during render.
    assert.match(html, /<nav[^>]*class="design-sidebar"[^>]*aria-label="Designs"/, "the design tree");
    assert.match(html, /<button(?=[^>]*aria-label="Refresh designs")(?=[^>]*disabled)/, "its refresh waits for the listing");
    assert.doesNotMatch(html, /aria-label="Repo"/, "no repo dropdown");
    assert.match(html, /Loading designs…/);
    // The Code tab (the Code tab design): its pickers wait for the repositories, which are listed
    // from an effect once main has said where the repos folder is, never during render.
    assert.match(html, /id="pane-code"[^>]*hidden[^>]*>[\s\S]*<div class="code-tab">/, "the Code tab's pane");
    assert.match(html, /<select aria-label="Repository"[^>]*disabled/, "the repository picker waits for the listing");
    assert.match(html, /<button type="button" class="checkout-button" aria-label="Checkout"[^>]*disabled/, "and so does the checkout picker");
    assert.match(html, /Waiting for the app to say where the repos folder is…/);
    // The Workflows tab (D53.7): its pickers wait for the agents and strategies, asked for from
    // effects, never during render.
    assert.match(html, /<select(?=[^>]*aria-label="Agent set")(?=[^>]*disabled)/, "the agent-set picker waits for the agents");
    assert.doesNotMatch(html, /aria-label="Workflow"/, "no control is labelled Workflow: that names a task's progress");
    assert.doesNotMatch(html, /<span>Workflow<\/span>/, "nor is the picker's visible label");
    assert.match(html, /<select(?=[^>]*aria-label="Strategy")(?=[^>]*disabled)/, "the strategy picker waits for the strategies");
    assert.match(html, /Loading agents…/);
    // The Container tab (D53.8): a button per kit run.sh flag, and the status asked for from an
    // effect, never during render.
    for (const action of ["build", "verify", "install-extensions", "stop", "remove"]) {
      assert.match(html, new RegExp(`<button[^>]*data-action="${action}"`), `the ${action} button`);
    }
    assert.match(html, /Asking the kit(?:&#x27;|')s run\.sh…/);
    // The Sessions tab (D53.9): the registry and the needs-input feed are asked for from effects,
    // never during render, and there is no dot before a record says there is one.
    assert.match(html, /Loading sessions…/);
    assert.doesNotMatch(html, /needs-dot/, "no dot before the records are read");
    assert.doesNotMatch(html, /id="tab-sessions"[^>]*aria-describedby/);
    assert.doesNotMatch(html, /id="tab-executions"/, "no Executions tab: it folded into Sessions");
    // A session's history is its History sub-tab now, not an overlay: nothing of it is mounted
    // before a session is picked, and there is no overview of every session nor uid boxes.
    assert.doesNotMatch(html, /aria-label="Timeline"/, "no history overlay");
    assert.doesNotMatch(html, /aria-label="Scope"/, "no overview of every session, and no uid boxes: a history opens from its session");
  } finally {
    delete globalThis.window;
  }
});

// The timeline (the Sessions tab's Timeline overlay), rendered from a fixture of the answers `timeline.*` gives (the
// decoders' half is ui/core's timeline.test.mjs; the joins are crates/jkb-core/src/timeline.rs's).
test("the timeline renders a session's swimlanes, a task's path and a plan's chart from a fixture", async () => {
  const { render } = await load(
    path.join(src, "timeline-entry.tsx"),
    `import { renderToString } from "react-dom/server";
     import { takenByRow } from "@jkb/core";
     import { PlanChart, SessionHistory, TaskTimelineView, olderNotice } from "./executions/TimelinePane";
     import { MachinePanel } from "./workflows/MachinePanel";
     const panel = (f, selection) =>
       renderToString(<MachinePanel graph={f.task.graph} selection={selection} taken={takenByRow(f.task.timeline.visited)} onSelect={() => {}} />);
     const history = (f, view) =>
       renderToString(
         <SessionHistory timeline={f.session} naming={{ name: "Write the parser", card: undefined }} nowMs={f.now} offsetMin={0} view={view}
           onView={() => {}} onRefresh={() => {}} onJump={() => {}} onMore={() => {}} />,
       );
     export const render = (f) => ({
       older: renderToString(
         <SessionHistory timeline={f.session} naming={{ name: "Write the parser", card: undefined }} nowMs={f.now} offsetMin={0} view="journal"
           onView={() => {}} onRefresh={() => {}} onJump={() => {}} onMore={() => {}}
           notice={olderNotice({ cut: "none" })} moreFailed="the daemon went away" />,
       ),
       journal: history(f, "journal"),
       tasks: history(f, "tasks"),
       lanes: history(f, "lanes"),
       task: renderToString(<TaskTimelineView view={f.task} />),
       review: panel(f, { kind: "state", machine: "workflow", name: "review" }),
       edge: panel(f, { kind: "edge", machine: "workflow", from: "implement", event: "submit_work" }),
       marker: panel(f, { kind: "bundle", machine: "workflow", to: "landed" }),
       plan: renderToString(<PlanChart plan={f.plan} nowMs={f.now} offsetMin={0} />),
     });`,
  );
  const H = 3_600_000;
  const T = 1_800_000_000_000;
  const ev = (over) => ({ at_ms: T, source: "workflow", id: 1, task: "task:a", event: "submit_work", from: "implement", to: "review", actor: "swarm-implementer@agent-x", role: "implementer", reason: null, detail: null, refused: false, argv: null, outcome: null, exit: null, duration_ms: null, design: null, subject: null, quote: null, ...over });
  const summary = { session: "s-1", state: "live", cwd: "/w", started_at_ms: T - H, ended_at_ms: null, claims: 1, last_event_ms: T, stalled: true, stalled_for_ms: 31 * 60_000 };
  const state = (name, initial = false) => ({ name, initial, settled: false, awaits_input: false, next_role: null, next_step: null });
  const edge = (from, event, to) => ({ from, event, to, reconciled: false, guarded: false, planned: false, roles: [], fired_by: "implementer", guard: null, command: null });
  const graph = {
    strategy: "default:design-reviewed",
    graph: "reviewed-design",
    describe: "d",
    task: "task:a",
    phase: "review",
    status: "needs_review",
    workflow: {
      states: [state("implement", true), state("review"), state("landed")],
      transitions: [
        edge("implement", "submit_work", "review"),
        // A second row between the same two states: never taken, so never inked.
        edge("implement", "submit_systemic", "review"),
        edge("review", "request_changes", "implement"),
        edge("review", "override", null),
        // One observation from two phases: drawn as one bundle on `landed`, not two arrows.
        { ...edge("implement", "observed_landed", "landed"), reconciled: true },
        { ...edge("review", "observed_landed", "landed"), reconciled: true },
      ],
    },
    lifecycle: { states: [state("open", true)], transitions: [] },
    role_ops: {},
  };
  const f = {
    now: T + H,
    overview: {
      now_ms: T + H,
      sessions: [summary],
      unattributed: [{ uid: "task:b", title: "B", status: "in_progress", owner: "build-host:42", claimed_at_ms: null }],
    },
    session: {
      summary,
      tasks: [{ uid: "task:a", title: "Task A", status: "needs_review", holds_claim: true, claimed_at_ms: T - H, bound_agents: ["agent-x"] }],
      events: [
        ev({ source: "session", task: null, event: "start", at_ms: T - H, from: null, to: null, actor: "s-1", role: null }),
        ev({}),
        ev({ source: "exec", id: 9, task: null, event: "finished", argv: ["./scripts/check.sh"], outcome: "exited", exit: 1, duration_ms: 125_000, at_ms: T + 1 }),
        ev({ source: "landing_v9", id: 10, at_ms: T + 2 }),
      ].reverse(),
      next: null,
    },
    task: {
      timeline: {
        uid: "task:a",
        title: "Task A",
        status: "needs_review",
        strategy: null,
        claim: null,
        landing: { state: "none", branch: null, onto: null, pr: null, at_ms: null },
        visited: [
          { from: "implement", event: "submit_work", to: "review", count: 2, last_at_ms: T },
          { from: "review", event: "override", to: "design", count: 1, last_at_ms: T },
          { from: "review", event: "override", to: "implement", count: 2, last_at_ms: T },
          { from: "design", event: "approve_design", to: "implement", count: 1, last_at_ms: T },
          { from: "review", event: "observed_landed", to: "landed", count: 1, last_at_ms: T },
        ],
        visited_status: [],
        events: [ev({})],
        next: null,
      },
      graph,
    },
    plan: {
      uid: "plan:p",
      title: "The plan",
      tasks: 2,
      points: [
        { at_ms: T - 2 * H, open: 2, in_progress: 0, done: 0, cancelled: 0 },
        { at_ms: T - H, open: 1, in_progress: 1, done: 0, cancelled: 0 },
        { at_ms: T, open: 0, in_progress: 1, done: 1, cancelled: 0 },
      ],
    },
  };
  // React marks where adjacent text nodes meet; the words are what is asserted.
  const html = Object.fromEntries(Object.entries(render(f)).map(([k, v]) => [k, v.replaceAll("<!-- -->", "")]));
  // A session's history: named by its work, never its id; stalled as an explained alert.
  assert.match(html.journal, /<h2>Write the parser<\/h2>/);
  assert.doesNotMatch(html.journal, /s-1/, "no session id on screen");
  assert.match(html.journal, /class="explained"[^>]*><span class="journal-alert">stalled 31m<\/span>/);
  assert.match(html.journal, /aria-label="Its tasks"[\s\S]*Task A — needs review — since/);
  // Newest first, each row a sentence: a failed run is an alert with its Output link (in this tab, no ↗:
  // a link that leaves the tab carries `data-leaves`, and looks.css draws its ↗).
  const rows = [...html.journal.matchAll(/<li class="journal-row"[^>]*>([\s\S]*?)<\/li>/g)].map((m) => m[0]);
  assert.equal(rows.length, 4);
  assert.match(rows[0], /Landing v9: submit work/, "a source this app does not know is kept, by its names");
  assert.match(rows[1], /data-alert="true"[\s\S]*Ran <\/span><code>\.\/scripts\/check\.sh<\/code><span> — exit 1 in 2m[\s\S]*class="link journal-link">Output<\/button>/);
  assert.match(rows[2], /Work submitted for review by implementer<\/span><span> — <\/span><em>Task A<\/em>[\s\S]*class="link journal-link" data-leaves="true">Task<\/button>/);
  assert.match(rows[3], /data-muted="true"[\s\S]*Session started/);
  // The chips and the view toggle; no hover anywhere but on explained text.
  for (const chip of ["Moves", "Reviews", "Runs", "Prompts", "Problems"]) assert.match(html.journal, new RegExp(`aria-pressed="true">${chip}</button>`));
  assert.match(html.journal, /role="radio" aria-checked="true"[^>]*>Journal</);
  for (const view of ["journal", "tasks", "lanes"]) assert.doesNotMatch(html[view], / title="/, `${view}: no title hovers`);
  // By task: a block for the held task, and one for the session's own rows.
  assert.equal((html.tasks.match(/class="journal-block"/g) ?? []).length, 2);
  // Lanes: a lane per block, a mark per row, a legend, hour ticks and a day band.
  assert.equal((html.lanes.match(/class="lanes-track"/g) ?? []).length, 2);
  // Marks closer than their own width are drawn as one counted mark (`mergeMarks`), so the rows are
  // counted through the marks' counts.
  const marks = [...html.lanes.matchAll(/class="explained explained-mark lane-mark" style="left:[^"]+" data-kind="[^"]+"(?: data-alert="true")?(?: data-problem="(?:open|resolved)")?(?: data-count="(\d+)")? tabindex="0" aria-describedby="[^"]+">/g)];
  assert.ok(marks.length > 0, "a mark is explained by its event's sentence, so it has the explanation look");
  assert.equal(marks.reduce((n, m) => n + Number(m[1] ?? 1), 0), 4, "every row is a mark, or counted in a merged one");
  assert.doesNotMatch(html.lanes, /class="lane-mark lane-mark-legend explained-mark"/, "the legend's marks open nothing");
  assert.match(html.lanes, /aria-label="Legend"/);
  assert.match(html.lanes, /class="lanes-tick"/);
  assert.match(html.lanes, /class="lanes-day"/);
  // Served by an older jkb serve: the history still shows, with one line saying what it lacks; and a
  // failed *Load older events* says why rather than doing nothing.
  assert.match(html.older, /class="muted journal-notice" role="status">This jkb serve is older than the app: runs and prompts need a newer jkb serve\.<\/p>/);
  assert.equal((html.older.match(/<li class="journal-row"/g) ?? []).length, 4);
  assert.match(html.older, /class="journal-failed" role="status">Cannot read older events: the daemon went away<\/p>/);
  assert.doesNotMatch(html.journal, /journal-notice|journal-failed/, "a current daemon says nothing");
  // A task: its path inked and counted over its strategy's machine, and the override it took listed.
  assert.match(html.task, /class="machine-edge"[^>]*data-visited="true"/);
  assert.match(html.task, /work submitted ×2/, "a move in words, with how often it was taken");
  assert.match(html.task, /class="machine-state" data-state="review"[^>]*data-visited="true"/);
  // No transitions table under the picture, and nothing picked until a click.
  assert.doesNotMatch(html.task, /machine-table|<table[^>]*>\s*<thead>\s*<tr>\s*<th>from/);
  assert.doesNotMatch(html.task, /class="machine-panel"/);
  // Keyed by (from, event): the untaken row between the same states is not inked.
  assert.match(html.task, /<g class="machine-edge"(?![^>]*data-visited)[^>]*role="button"[^>]*aria-label="cause found: implementing to in review"/);
  assert.match(html.task, /<g class="machine-edge" data-visited="true"[^>]*aria-label="work submitted: implementing to in review"/);
  // How often each row was taken is in the panels now: a state's leaves count its edges, and an
  // override — one row whatever its destination — is summed, under the rows the picture omits.
  // The state's panel speaks plainly first: the move by hand said once, with how often it was taken;
  // jkb's own rows are in the fold.
  assert.match(html.review, /<h2[^>]*>in review<\/h2><code class="machine-id muted">review<\/code>/);
  assert.match(html.review, /data-override="true">You can always move a task to any step by hand\. Moved by hand ×3\./);
  assert.match(html.review, /aria-label="Where it goes next"[\s\S]*changes asked for to implementing/);
  assert.match(html.review, /<details class="machine-fold"[\s\S]*review --override--&gt; \(stated\)[\s\S]*taken ×3/);
  assert.match(html.review, /the operator names the destination/);
  // Each fact's label explains itself.
  assert.match(html.edge, /<dt><span class="explained" tabindex="0" aria-describedby="[^"]+">taken<span id="[^"]+" class="explain-text" hidden="">How many times this task has made this move\.<\/span><\/span><\/dt><dd>×2<\/dd>/);
  assert.match(html.edge, /<dt><span class="explained" tabindex="0" aria-describedby="[^"]+">who makes it<span id="[^"]+" class="explain-text" hidden="">[^<]*<\/span><\/span><\/dt><dd>implementer<\/dd>/);
  assert.match(html.edge, /<dt><span class="explained" tabindex="0" aria-describedby="[^"]+">fired by<span id="[^"]+" class="explain-text" hidden="">[^<]*<\/span><\/span><\/dt><dd>implementer<\/dd>/, "jkb's own word, in the fold");
  // A folded step is counted against its source on the bundle's panel.
  assert.match(html.marker, /from <button type="button" class="link">in review<\/button><span class="muted"> · taken ×1<\/span>/);
  assert.match(html.marker, /from <button type="button" class="link">implementing<\/button><span class="muted"><\/span>/, "an untaken source has no count");
  // A move this graph has no row for is listed, not dropped.
  assert.match(html.task, /design approved: designing to implementing ×1/);
  // A step folded into a bundle is inked on the bundle, not lost from the picture.
  assert.match(html.task, /class="machine-marker machine-bundle" data-bus="landed" data-visited="true"/);
  // No native hover on the picture: a step's, a move's or a marker's facts are in its panel.
  assert.doesNotMatch(html.task, /<title>/);
  // A plan: hourly bins, stacked, through now.
  assert.match(html.plan, /aria-label="Plan progress by hour"/);
  assert.equal((html.plan.match(/<g transform="translate/g) ?? []).length, 4, "four hours, the last running to now");
  assert.match(html.plan, /data-band="done"/);
});

// The Workflows tab's sentences: one per picker under the bar, and the graph's in the Lifecycle bar.
test("each picker's selection and the drawn graph are described in one sentence, and an older daemon's absence hides the line", async () => {
  const { sentences, lifecycle } = await load(
    path.join(src, "describe-entry.tsx"),
    `import { renderToString } from "react-dom/server";
     import { PickerSentences } from "./workflows/PickerSentences";
     import { LifecyclePane } from "./workflows/LifecyclePane";
     export const sentences = (p) => renderToString(<PickerSentences {...p} />);
     export const lifecycle = (graph) =>
       renderToString(<LifecyclePane graph={graph} role={undefined} which="workflow" onWhich={() => {}} selected={undefined} onSelect={() => {}} />);`,
  );
  const strip = (h) => h.replaceAll("<!-- -->", "");
  const strategy = { name: "mine@2", preset: false, describe: "The coordinator lands.", graph: "A written design goes straight to implementation." };
  const both = strip(sentences({ agentSet: "task-swarm", agentSetLine: "A swarm of builders.", strategy }));
  assert.match(both, /<p class="muted" data-describes="agent-set"><span class="workflows-describe-label">task-swarm<\/span> A swarm of builders\.<\/p>/);
  assert.match(
    both,
    /<p class="muted" data-describes="strategy"><span class="explained" tabindex="0" aria-describedby="[^"]+"><span class="workflows-describe-label">mine · v2<\/span><span id="[^"]+" class="explain-text" hidden="">How its tasks move: A written design goes straight to implementation\.<\/span><\/span> The coordinator lands\.<\/p>/,
  );
  // An older daemon: no agent-set sentence and no graph sentence, so no such line and no explanation.
  const older = strip(sentences({ agentSet: "task-swarm", agentSetLine: undefined, strategy: { ...strategy, graph: undefined } }));
  assert.doesNotMatch(older, /data-describes="agent-set"/);
  assert.match(older, /data-describes="strategy"><span class="workflows-describe-label">/);
  assert.equal(sentences({ agentSet: "task-swarm", agentSetLine: undefined, strategy: undefined }), "");

  const state = (name, initial = false) => ({ name, initial, settled: false, awaits_input: false, next_role: null, next_step: null });
  const graph = {
    strategy: "autonomous",
    graph: "direct",
    describe: "A written design goes straight to implementation.",
    path: "design → implement",
    task: null,
    phase: null,
    status: null,
    workflow: { states: [state("design", true), state("implement")], transitions: [] },
    lifecycle: { states: [state("open", true)], transitions: [] },
    role_ops: {},
  };
  const bar = strip(lifecycle(graph));
  assert.match(
    bar,
    /<span class="muted lifecycle-note" data-describes="graph"><span class="explained" tabindex="0" aria-describedby="[^"]+">A written design goes straight to implementation\.<span id="[^"]+" class="explain-text" hidden="">The steps a task goes through, in order: design → implement\.<\/span><\/span><\/span>/,
  );
  assert.match(bar, /<span class="muted lifecycle-note">autonomous<\/span>/);
  assert.match(strip(lifecycle({ ...graph, path: null })), /<span class="muted lifecycle-note" data-describes="graph">A written design/, "no path, no explanation");
});

// Which answer may land (the Timeline pane's `asks.ts`), without a window.
test("asks are numbered per scope, a stale page is dropped, and showing the tab re-reads unless a link shows it", async () => {
  const { ask, latest, newAsks, onLinked, onShown, pageApplies } = await load(path.join(src, "executions", "asks.ts"));
  // A session in flight, then a task asked for: the session's answer still lands.
  const asks = newAsks();
  const session = ask(asks, "session");
  const task = ask(asks, "task");
  assert.equal(latest(asks, "session", session), true, "another scope's ask does not strand it");
  assert.equal(latest(asks, "task", task), true);
  assert.equal(latest(asks, "task", ask(asks, "task") - 1), false, "a newer ask in the same scope does");

  // A page asked for session A lands on A at the end it was asked from, and nowhere else.
  assert.equal(pageApplies({ id: "a", next: "c1" }, "a", "c1"), true);
  assert.equal(pageApplies({ id: "b", next: "c9" }, "a", "c1"), false, "the operator opened B meanwhile");
  assert.equal(pageApplies({ id: "a", next: "c2" }, "a", "c1"), false, "A was re-read meanwhile");
  assert.equal(pageApplies(undefined, "a", "c1"), false);

  // Hidden at start; shown: re-read. Hidden and shown again: re-read again.
  let st = { wasShown: false, linked: false };
  let r = onShown(st, false);
  assert.equal(r.reRead, false);
  r = onShown(r.next, true);
  assert.equal(r.reRead, true, "first shown");
  r = onShown(r.next, true);
  assert.equal(r.reRead, false, "still shown: no re-read");
  r = onShown(r.next, false);
  r = onShown(r.next, true);
  assert.equal(r.reRead, true, "shown again");
  // A link that shows the tab names what to read: no second read.
  st = onLinked(onShown(r.next, false).next);
  r = onShown(st, true);
  assert.equal(r.reRead, false);
  // A link followed while the tab is already shown leaves the next showing's re-read alone.
  st = onLinked(r.next);
  r = onShown(onShown(st, false).next, true);
  assert.equal(r.reRead, true);
});

// The Sessions workspace's pieces, rendered from fixtures of what `session.summary` and `exec.*`
// answer (the decoders are ui/core's; the rules are sessions-workspace.test.mjs's).
test("the workspace renders a chip, the one-line header, the sub-tabs, Work, Decisions, Agents, Settings, the rail, and a review whose Run the keyboard cannot press", async () => {
  const { render } = await load(
    path.join(src, "workspace-entry.tsx"),
    `import { renderToString } from "react-dom/server";
     import { Chip, MoreSessions, SessionHeader, SubTabRow } from "./tabs/SessionsTab";
     import { AgentsPage } from "./sessions/AgentsPage";
     import { DecisionsPage } from "./sessions/DecisionsPage";
     import { SettingsPage } from "./sessions/SettingsPage";
     import { WorkPage } from "./sessions/WorkPage";
     import { railOf } from "./sessions/work";
     import { NeedsRail, ReviewRun } from "./executions/RequestsPane";
     export const render = (f) => ({
       chip: renderToString(<Chip row={f.row} name="Write the parser" selected ink={{ kind: "stalled", text: "stalled 40m" }} dot onPick={() => {}} onDrop={undefined} />),
       failedChip: renderToString(<Chip row={f.row} name="Write the parser" selected={false} ink={{ kind: "idle" }} dot failed onPick={() => {}} onDrop={undefined} />),
       ended: renderToString(<Chip row={{ ...f.row, live: false }} name="Old" selected={false} ink={{ kind: "ended" }} dot={false} onPick={() => {}} onDrop={() => {}} />),
       header: renderToString(<SessionHeader row={f.row} card={f.card} name="Write the parser" need={{ kind: "input" }} count={2} onRole={() => {}} />),
       unread: renderToString(<SessionHeader row={f.row} card={{ ...f.card, branch: null }} name="Write the parser" need={undefined} count={0} onRole={() => {}} />),
       named: renderToString(<SessionHeader row={f.row} card={{ ...f.card, name: { rung: "operator", name: "Parser work" } }} name="Parser work" need={undefined} count={0} onRole={() => {}} onRename={async () => undefined} />),
       subtabs: renderToString(<SubTabRow sub="work" subs={["terminal", "work", "history", "decisions", "agents", "settings", "request:exec-312"]} tabs={[{ kind: "review", id: "exec-312", seen: false }]} badges={{ terminal: { kind: "count", n: 2, alert: true }, history: { kind: "dot" } }} onPick={() => {}} onClose={() => {}} />),
       work: renderToString(<WorkPage card={f.card} selected={undefined} onSelect={() => {}} onDesign={() => {}} onTimeline={() => {}} />),
       decisions: renderToString(<DecisionsPage card={f.card} onTask={() => {}} onDesign={() => {}} onChanged={async () => {}} onSettings={() => {}} />),
       agents: renderToString(<AgentsPage card={f.card} onTask={() => {}} />),
       settings: renderToString(<SettingsPage card={f.card} name="Write the parser" onChanged={async () => {}} />),
       rail: renderToString(<NeedsRail session={f.row.session} rail={railOf({ session: f.row.session, open: [], ended: [], unseen: () => false, card: f.card })} onReview={() => {}} onOutput={() => {}} onTask={() => {}} onSession={() => {}} />),
       railRequests: renderToString(<NeedsRail session={f.row.session} rail={railOf({ session: f.row.session, open: [], ended: [], unseen: () => false, card: f.card })} picked="requests" onReview={() => {}} onOutput={() => {}} onTask={() => {}} onDesign={() => {}} onSession={() => {}} />),
       empty: renderToString(<NeedsRail session={f.row.session} rail={{ requests: [], tasks: [], designs: [], failures: [], count: 0, landings: [], running: [], recent: [], more: 0 }} onReview={() => {}} onOutput={() => {}} onTask={() => {}} onSession={() => {}} />),
       landing: renderToString(<NeedsRail session={f.row.session} rail={railOf({ session: f.row.session, open: [f.landing], ended: [], unseen: () => false, card: undefined })} onReview={() => {}} onOutput={() => {}} onTask={() => {}} onSession={() => {}} />),
       more: renderToString(<MoreSessions live={[]} stale={[{ ...f.row, session: "quiet", seenAt: Date.UTC(2026, 8, 28, 12) }]} groups={[{ label: "Today", rows: [{ ...f.row, session: "e", live: false, endedAt: 1, endReason: "gone", cwd: "/gone" }] }]} older={[]} cards={new Map()} places={new Map([["/gone", { ok: false, gone: true }]])} name={() => "Ended one"} truncated={false} onFurther={() => {}} onPick={() => {}} onClose={() => {}} />),
       review: renderToString(<ReviewRun request={f.request} onClose={() => {}} />),
     });`,
  );
  const S = "0f8fad5b-d9cb-469f-a165-70867728950e";
  const strategy = {
    name: "design-reviewed",
    pinned: true,
    describe: "The operator approves each design and lands each task.",
    graph: "design-gate",
    phases: ["design", "design_review", "implement", "review", "landable", "landed"],
    toggles: [
      { name: "approves_design", label: "approves designs", roles: ["operator"] },
      { name: "lands", label: "lands", roles: ["operator", "coordinator"] },
    ],
    repeated_rounds: 2,
    repeated_scope: "file",
    from: "session",
    from_session: S,
  };
  const hold = (uid, title, claimed, over = {}) => ({
    uid, title, status: "in_progress", phase: "implement", claimed, claimed_at_ms: 1, bound_agents: [], strategy, unreadable: null,
    branch: null, onto: null, lead: null, pr: null, waits_on: [], review_rounds: 0, ...over,
  });
  const f = {
    row: { session: S, live: true, holders: [], cwd: "/w", startedAt: 1, seenAt: 2, endedAt: null, endReason: null, notify: null, needsInput: false, prompt: null },
    card: {
      summary: { session: S, state: "live", cwd: "/w", started_at_ms: 1, ended_at_ms: null, claims: 2, last_event_ms: null, stalled: false, stalled_for_ms: null },
      name: { rung: "task", uid: "task:a", title: "Write the parser", more: 2 },
      branch: "task/parser",
      repo: "jkb",
      prompt: null,
      strategy: "design-reviewed",
      holds: [
        hold("task:b", "Bound only", false, { branch: "swarm-task/g", onto: "fleet/x", lead: "task:a" }),
        hold("task:a", "Write the parser", true, { branch: "swarm-task/g", onto: "fleet/x", lead: "task:a", pr: 83, waits_on: [{ uid: "task:d", title: "The lexer" }] }),
        hold("task:c", "Approve me", true, { phase: "design_review", branch: "task/c" }),
      ],
      agents: [
        { agent_id: null, agent_type: null, role: "coordinator", role_from: "credential", grant: null, task: null, task_title: null, live: false, last_event_ms: null },
        { agent_id: "ag1", agent_type: "implementer", role: "implementer", role_from: "agent_type", grant: null, task: "task:a", task_title: "Write the parser", live: true, last_event_ms: null },
      ],
    },
    request: {
      id: "exec-7", topic: "exec/7", state: "pending", target: "host", dir: "/w", dir_side: "container", argv: ["git", "push", "origin", "task/parser"],
      reason: "push for review", session: S, role: "coordinator", timeout_ms: 900000, created_at: 1, expires_at: Date.now() + 3_600_000,
    },
    landing: {
      id: "exec-77", topic: "exec/77", state: "pending", target: "container", dir: "/home/vscode/repos/jkb", dir_side: "container",
      argv: ["jkb-merge-queue@ab", "swarm-task/x", "staging", "/home/vscode/repos/jkb"], reason: "Land swarm-task/x on staging", session: S,
      role: "coordinator", timeout_ms: 2_700_000, created_at: Date.now() - 60_000, expires_at: Date.now() + 3_600_000, kind: "land",
      land: { repo: "jkb", branch: "swarm-task/x", onto: "staging", head: "ab".repeat(20) },
    },
  };
  globalThis.window = { jkb: {}, localStorage: { getItem: () => null, setItem: () => {} } };
  try {
    // React marks text-node boundaries with comments; the assertions read the text as shown.
    const out = Object.fromEntries(Object.entries(render(f)).map(([k, h]) => [k, h.replaceAll("<!-- -->", "")]));
    // Every explained element says its text to a screen reader: aria-describedby names a node that is there.
    for (const [k, h] of Object.entries(out)) {
      const explained = [...h.matchAll(/<span class="explained[^"]*"[^>]*>/g)].map((m) => m[0]);
      for (const tag of explained) {
        const id = /aria-describedby="([^"]+)"/.exec(tag)?.[1];
        assert.ok(id !== undefined, `${k}: ${tag} has no aria-describedby`);
        assert.ok(h.includes(`<span id="${id}" class="explain-text" hidden="">`), `${k}: ${tag} names no description`);
      }
      assert.doesNotMatch(h, /explain-card|role="tooltip"/, `${k}: no card of its own`);
      // Every description node is `hidden`: no box, and out of every accessible name.
      for (const m of h.matchAll(/<span id="[^"]+" class="explain-text"([^>]*)>/g)) assert.equal(m[1], ' hidden=""', `${k}: a description that is not hidden`);
    }
    // A chip's accessible name is its words, never its explanations: hidden nodes are left out of a
    // name, so the name is the text with them removed (what the accessibility tree computes).
    const nameOf = (html) =>
      html
        .replace(/<span id="[^"]+" class="explain-text" hidden="">[^<]*<\/span>/g, "")
        .replace(/<[^>]+>/g, "")
        .replace(/\s+/g, " ")
        .trim();
    const chipButton = /<button[^>]*class="chip-pick"[^>]*>([\s\S]*?)<\/button>/.exec(out.chip)[1];
    assert.equal(nameOf(chipButton), "Write the parserstalled 40m", "the chip says its name and state, not the explanations");
    assert.match(chipButton, /<span class="explained chip-name"(?: data-[\w-]+="[^"]*")* aria-describedby="[^"]+">Write the parser<span id/, "the name cuts itself: it is the explained element");
    assert.match(chipButton, /class="explained chip-name" data-morph-land="session:[^"]+"/, "and it is where a link to the session lands");
    const subtabs = nameOf(out.subtabs);
    assert.doesNotMatch(subtabs, /wait on you|you have not opened/, "a sub-tab's name leaves its badge's explanation out");
    assert.match(out.chip, /<span class="explained explained-mark" aria-describedby="[^"]+"><span class="needs-dot" aria-label="needs you"><\/span><span id="[^"]+" class="explain-text" hidden="">This session needs you/, "the dot, explained");
    assert.doesNotMatch(out.chip, /data-tone/, "a chip that waits on you: the yellow mark, not the red one");
    assert.match(out.failedChip, /<span class="needs-dot" data-tone="failed" aria-label="needs you">/, "a chip whose only mark is a failed run not yet opened: red");
    assert.match(out.chip, /data-ink="stalled"/);
    assert.match(out.chip, /<span class="explained" aria-describedby="[^"]+"><span class="chip-stalled">stalled 40m<\/span><span id="[^"]+" class="explain-text"/, "stalled, explained");
    // The link morph's landing key is the one place the uuid may be: an attribute, never shown.
    assert.doesNotMatch(out.chip.replace(/ data-morph-land="session:[0-9a-f-]+"/, ""), / title=|0f8fad5b/, "no native tooltip, and no uuid");
    assert.doesNotMatch(out.chip, /chip-drop/, "a live chip has no ×");
    assert.match(out.ended, /aria-label="Drop Old from the strip"/, "an ended chip's × drops the chip");
    // The header: one line — name · role summary · branch · "N need you" — then the ⋯ menu. No task
    // rows, no History button: those are sub-tabs now.
    // Its one running subagent is an implementer, so the count names the type.
    // The role and its running helpers (the count's hover lists each, the most recently active
    // first), then the session's own strategy, explained on its own.
    assert.match(out.header, /coordinator, <span class="explained" aria-describedby="[^"]+">1 implementer running<span id="[^"]+" class="explain-text" hidden="">Running now, most recently active first: implementer on Write the parser, in a tool call now\.[^<]*<\/span><\/span><\/button>/);
    assert.match(out.header, /<\/button>(?:<span class="sep">·<\/span><span class="explained muted"[^>]*>last activity [^<]+<span[^]*?<\/span><\/span>)?<span class="sep">·<\/span><span class="explained"[^>]*>design-reviewed<span/);
    assert.doesNotMatch(out.header, /NaN/);
    // Where its work lands, never the checkout's own branch: that is on Agents & rules.
    assert.match(out.header, /lands on <code class="session-lands-on">jkb · fleet\/x<\/code>/, "where the work lands");
    assert.doesNotMatch(out.header, /session-branch|task\/parser/, "the checkout's branch is not in the header");
    assert.match(out.header, /<span class="needs-text"><span class="explained" tabindex="0" aria-describedby="[^"]+">2 need you/);
    assert.match(out.header, /needs your input/);
    assert.match(out.header, /aria-label="Session menu">⋯<\/button>/);
    assert.doesNotMatch(out.header, /session-holds|History/);
    // The name says where it came from, on hover; the uuid is only in that card and under Copy id.
    // The h2 carries the session's key for the link morph (an attribute, never shown).
    assert.match(out.header, /<h2 data-morph-land="session:[0-9a-f-]+"><span class="explained session-name" tabindex="0" aria-describedby="[^"]+">Write the parser<span id="[^"]+" class="explain-text" hidden="">Write the parser\. Named after the task it claims, with 2 more/, "the full name, then where it came from");
    assert.doesNotMatch(out.header.replace(/ data-morph-land="session:[0-9a-f-]+"/, ""), new RegExp(S), "the uuid is under Copy id, not on the page");
    assert.match(out.named, /The name you gave this session/);
    assert.doesNotMatch(out.named, /Named after/);
    // Without a reading of the checkout, the header is the same: it never names a task's own branch.
    assert.match(out.unread, /lands on/);
    assert.doesNotMatch(out.unread, /task\/c|swarm-task\/g/);
    assert.doesNotMatch(out.unread, /need you/);
    // The sub-tab row, with a count or a dot.
    assert.match(out.subtabs, /role="tablist" aria-label="Session"/);
    assert.match(out.subtabs, /Terminal<span class="explained" aria-describedby="[^"]+"><span class="subtab-count" data-alert="true">2<\/span><span id="[^"]+" class="explain-text" hidden="">2 things wait on you/, "a count explains itself");
    assert.match(out.subtabs, /aria-selected="true"[^>]*>Work</);
    assert.match(out.subtabs, /History<span class="explained explained-mark" aria-describedby="[^"]+"><span class="needs-dot" data-tone="failed"/, "a failed run not yet opened: red");
    // Decisions, Agents and Settings, each explained on its tab.
    for (const label of ["Decisions", "Agents", "Settings"]) {
      assert.match(out.subtabs, new RegExp(`<span class="explained" aria-describedby="[^"]+">${label}<span id="[^"]+" class="explain-text" hidden="">[^<]+</span></span></button>`), label);
    }
    assert.doesNotMatch(out.subtabs, /Agents &amp; rules/);
    // A request tab after Settings, named by its request, explained, with a framed × beside it.
    assert.match(
      out.subtabs,
      /Settings<span id="[^"]+" class="explain-text" hidden="">[^<]+<\/span><\/span><\/button><span class="subtab-request"><button type="button" role="tab" aria-selected="false" aria-controls="session-sub-request:exec-312" class="subtab"><span class="explained" aria-describedby="[^"]+">exec-312 · review<span id="[^"]+" class="explain-text" hidden="">A run request you opened/,
    );
    assert.match(out.subtabs, /<button type="button" class="bar-button subtab-close" aria-label="Close exec-312 · review" aria-description="Closes this tab\.[^"]*">×<\/button><\/span><\/div>$/);
    // Work: the staging branch with its state and PR (no repository answer in a render: not known,
    // never open or merged), the group's branch with its implementer, the task rows.
    assert.match(out.work, /Staging branch<span id="[^"]+" class="explain-text" hidden="">[^<]*<\/span><\/span> <code>fleet\/x<\/code><\/h3>/);
    assert.match(out.work, /state not known<span id="[^"]+" class="explain-text" hidden="">[^<]*<\/span><\/span> · <span class="explained" tabindex="0" aria-describedby="[^"]+">PR #83<span id="[^"]+" class="explain-text"/);
    assert.match(out.work, /<code>swarm-task\/g<\/code><span class="muted"> · <span class="explained" tabindex="0" aria-describedby="[^"]+">implementer working ←<span id="[^"]+" class="explain-text"/, "the group's state explains itself");
    // What it waits on is a link to that task, at the head of the row's time line.
    assert.match(out.work, /●[\s\S]*Write the parser[\s\S]*implementing[\s\S]*implementer ←[\s\S]*waiting on<span[^]*?<button type="button" class="link task-link"[^>]*>The lexer<\/button>/);
    assert.match(out.work, /○[\s\S]*Bound only/);
    assert.match(out.work, /No branch to land on yet[\s\S]*Approve me[\s\S]*awaiting your design approval[\s\S]*waiting on you<span id="[^"]+" class="explain-text" hidden="">[^<]*<\/span><\/span>: approve its design/);
    assert.match(out.work, /class="phase-bar"(?:(?!<\/span><\/span>)[\s\S])*data-done="true"/, "the bar marks the steps done");
    // Decisions, Agents and Settings: each page's sections, each a block with its heading and the question it answers.
    const sections = (html) => [...html.matchAll(/<section class="rules-section" aria-label="([^"]+)"/g)].map((m) => m[1]);
    assert.deepEqual(sections(out.decisions), ["Designs waiting for you", "Decisions"], "every task runs the session's own strategy: no Tasks on other rules");
    assert.match(out.decisions, /Every design, in any session, that only you can approve\.[\s\S]*Reading the designs waiting for you…/, "the designs waiting for you, read when the page opens");
    assert.deepEqual(sections(out.agents), ["Acts as", "Agents"]);
    assert.deepEqual(sections(out.settings), ["Strategy for this session&#x27;s work", "Applies in", "How landings are checked", "Work autonomously"]);
    assert.match(out.decisions, /Under <strong>design-reviewed<\/strong>[\s\S]*?data-open-settings="true"[^>]*>Change in Settings<\/button>/, "which strategy these come from, and where to change it");
    assert.doesNotMatch(out.decisions, /agents-grid|type="radio"|type="checkbox"/, "no agents and nothing editable on Decisions");
    assert.doesNotMatch(out.agents, /type="radio"|type="checkbox"|session-strategy|Strategy for/, "no strategy, no grant, nothing editable on Agents");
    assert.doesNotMatch(out.settings, /agents-grid|data-group="may"/, "no agent rows and no decisions on Settings");
    assert.doesNotMatch(out.settings, /Save…|Apply</, "nothing drafted yet: no Save, no review");
    assert.match(out.agents, /Acts as <strong>coordinator<\/strong><span class="muted"> · container credential<\/span> <span class="explained" tabindex="0" aria-describedby="[^"]+">ⓘ<span id="[^"]+" class="explain-text" hidden="">the container credential, checked on each call\./, "the credential on the line, its provenance behind the ⓘ");
    // Decisions read the session's own strategy, which lets the coordinator land: never a contradiction.
    const may = /data-group="may"[\s\S]*?<\/div>/.exec(out.decisions)[0];
    const waits = /data-group="waits"[\s\S]*?<\/div>/.exec(out.decisions)[0];
    assert.match(may, /data-decision="land"/);
    assert.doesNotMatch(may, /data-decision="approve_design"/);
    for (const d of ["approve_design", "run_outside", "grant_reviewer"]) assert.match(waits, new RegExp(`data-decision="${d}"`));
    assert.doesNotMatch(waits, /data-decision="land"/, "it may land, so landing does not wait for you");
    assert.match(out.decisions, /The coordinator may, without asking you/);
    assert.doesNotMatch(out.decisions, /must-ask|Must ask you/);
    assert.doesNotMatch(out.decisions, /class="you"/, "red is only for waiting on you");
    assert.match(out.agents, /class="agents-grid" role="table"/);
    assert.match(out.agents, /implementer<span class="agent-live"> ←<\/span>/);
    assert.match(out.agents, /Started<span/);
    assert.match(out.agents, /Last active<span/);
    // The rail: a design waiting on you and no request, so it opens on Read & decide, the design drawn
    // as the Decisions page draws it; with nothing, it says so.
    assert.match(out.rail, /role="radiogroup" aria-label="What the rail shows"/);
    assert.match(out.rail, /role="radio" aria-checked="false"[^>]*data-position="requests"[^>]*>Run requests <span class="explained"[^>]*><span class="rail-switch-count">0<\/span>/);
    assert.match(out.rail, /role="radio" aria-checked="true"[^>]*data-active="true" data-position="decide"[^>]*>Read &amp; decide <span class="explained"[^>]*><span class="rail-switch-count" data-alert="true">1<\/span>/, "each position carries its count, alert-coloured when not zero");
    assert.match(out.rail, /data-waiting-task="[^"]+"><p class="approved-head"><button type="button" class="link task-link"[^>]*>Approve me<\/button>/);
    assert.match(out.rail, /from this session[\s\S]*only you can approve it[\s\S]*>Read &amp; decide<\/button>/);
    assert.doesNotMatch(out.rail, /Write the parser/, "nothing else");
    assert.doesNotMatch(out.railRequests, /Approve me/, "Run requests holds no design");
    assert.match(out.railRequests, /Reading run requests…/);
    assert.match(out.empty, /Reading run requests…/, "before the requests are read, it says so rather than that nothing waits");
    assert.doesNotMatch(out.empty, /No pending requests/);
    // A pending landing: its own row under Running and recent, waiting for the land runner, with Stop
    // and never Run, Review & run, or a tree warning.
    assert.match(out.landing, /Land <code>swarm-task\/x<\/code> on <code>staging<\/code>/);
    assert.match(out.landing, /exec-77/);
    assert.match(out.landing, /waiting for the land runner<span id="[^"]+" class="explain-text" hidden="">A landing on a staging branch\./);
    assert.match(out.landing, />Stop…<\/button>/);
    assert.doesNotMatch(out.landing, /Review &amp; run|>Run<|request-card|changed since/);
    // More sessions: a session whose directory is gone is greyed and says it cannot be resumed.
    assert.match(out.more, /data-gone="true"/);
    assert.match(out.more, /directory gone: cannot be resumed/);
    assert.match(out.more, /Not seen since/, "a week-unseen live session is listed apart, not as ended");
    assert.match(out.more, /not seen since /);
    // The review: the summary from the grammar, the full argv, and Run disabled until the preview
    // loads, out of the tab order.
    assert.match(out.review, /Push task\/parser → origin/);
    assert.match(out.review, /<button type="button" class="primary" tabindex="-1" disabled=""[^>]*>Run<\/button>/);
    assert.match(out.review, /Pinning the tree and reading its diff…/);
  } finally {
    delete globalThis.window;
  }
});


// Decisions, Agents and Settings on the operator's 2026-12-18 card: the session chose agent-designs-agent-lands, whose
// newest version (v2) lets the coordinator approve designs and land; its tasks run v2, v1 pinned by
// hand, v1 from an earlier choice of the session, and design-reviewed as the app default.
test("Decisions and Settings on the 2026-12-18 card: decisions from the session's own strategy, other rules apart, each strategy listed once", async () => {
  const { render } = await load(
    path.join(src, "rules-entry.tsx"),
    `import { renderToString } from "react-dom/server";
     import { AgentsPage } from "./sessions/AgentsPage";
     import { DecisionsPage } from "./sessions/DecisionsPage";
     import { SettingsPage } from "./sessions/SettingsPage";
     import { SessionHeader } from "./tabs/SessionsTab";
     export const render = (f) => ({
       decisions: renderToString(<DecisionsPage card={f.card} onTask={() => {}} onDesign={() => {}} onChanged={async () => {}} onSettings={() => {}} strategies={f.listing} />),
       agents: renderToString(<AgentsPage card={f.card} onTask={() => {}} />),
       settings: renderToString(<SettingsPage card={f.card} name="Sessions feedback" onChanged={async () => {}} strategies={f.listing} />),
       pinnedDefault: renderToString(<SettingsPage card={{ ...f.card, strategy: "design-reviewed" }} name="Sessions feedback" onChanged={async () => {}} strategies={f.listing} />),
       followsDefault: renderToString(<SettingsPage card={{ ...f.card, strategy: null }} name="Sessions feedback" onChanged={async () => {}} strategies={f.listing} />),
       header: renderToString(<SessionHeader row={f.row} card={f.card} name="Sessions feedback" need={undefined} count={0} onRole={() => {}} defaultStrategy="design-reviewed" listed={f.listing.strategies} />),
       linked: renderToString(<SessionHeader row={f.row} card={f.card} name="Sessions feedback" need={undefined} count={0} onRole={() => {}} onSettings={() => {}} defaultStrategy="design-reviewed" listed={f.listing.strategies} />),
     });`,
  );
  const S = "5b0a2f3e-0000-4000-8000-000000000001";
  const toggles = (approves, lands, edits = ["operator"], phases = []) => [
    { name: "approves_design", label: "approves designs", roles: approves, phases: [] },
    { name: "lands", label: "lands", roles: lands, phases: [] },
    { name: "edits_design", label: "edits designs", roles: edits, phases },
  ];
  const v2 = toggles(["operator", "coordinator"], ["operator", "coordinator"], ["operator", "coordinator"], ["design_review", "implement"]);
  const v1 = toggles(["operator"], ["operator", "coordinator"]);
  const reviewed = toggles(["operator"], ["operator"]);
  const strategy = (name, t, from, from_session = null) => ({
    name, pinned: true, describe: "Its own rules.", graph: "design-gate", phases: ["design", "design_review", "implement", "review", "landable", "landed"],
    toggles: t, repeated_rounds: 2, repeated_scope: "file", self_approval: "refuse", from, from_session,
  });
  const hold = (uid, s, over = {}) => ({
    uid, title: `Task ${uid}`, status: "in_progress", phase: "implement", claimed: true, claimed_at_ms: 1, bound_agents: [], strategy: s, unreadable: null,
    branch: null, onto: null, lead: null, pr: null, waits_on: [], review_rounds: 0, group_agents: [], earlier: false, grant: null, ...over,
  });
  const NOW = Date.now();
  const applies = { applies: true, why: null, describe: null, toggles: v2 };
  const outOfScope = { applies: false, why: "out_of_scope", describe: "it is in other, outside the scope", toggles: [] };
  const listing = {
    default: "design-reviewed",
    strategies: [
      { name: "design-reviewed", preset: true, describe: "The operator approves each design and lands each task.", toggles: reviewed },
      { name: "coordinated", preset: true, describe: "The coordinator may approve designs; the operator lands each task.", toggles: toggles(["operator", "coordinator"], ["operator"]) },
      { name: "agent-designs-agent-lands@2", preset: false, describe: "Agents design and land.", toggles: v2 },
      { name: "factory@1", preset: false, describe: "No description recorded (graph: A written design waits for approval before implementation starts.)", toggles: v1 },
    ],
  };
  const f = {
    listing,
    row: { session: S, live: true, holders: [], cwd: "/w", startedAt: 1, seenAt: 2, endedAt: null, endReason: null, notify: null, needsInput: false, prompt: null },
    card: {
      summary: { session: S, state: "live", cwd: "/w", started_at_ms: 1, ended_at_ms: null, claims: 4, last_event_ms: null, stalled: false, stalled_for_ms: null },
      name: { rung: "operator", name: "Sessions feedback" },
      branch: null,
      repo: "jkb",
      prompt: null,
      strategy: "agent-designs-agent-lands",
      grant: { strategy: "agent-designs-agent-lands", source: "agent-designs-agent-lands@2", repos: ["jkb"], set_at: "2026-12-18T00:00:00Z", inert: null },
      process_started_ms: 1,
      holds: [
        hold("v2", strategy("agent-designs-agent-lands@2", v2, "session", S)),
        hold("v1-pinned", strategy("agent-designs-agent-lands@1", v1, "operator")),
        hold("v1-session", strategy("agent-designs-agent-lands@1", v1, "session", S), { grant: applies }),
        hold("default", strategy("design-reviewed", reviewed, "default"), { grant: outOfScope }),
        hold("done", strategy("design-reviewed", reviewed, "default"), { phase: "landed", status: "done" }),
      ],
      agents: [
        { agent_id: null, agent_type: null, role: "coordinator", role_from: "credential", grant: null, task: null, task_title: null, live: false, last_event_ms: NOW - 60_000, started_ms: null, last_active_ms: NOW - 60_000, ended_ms: null },
        // A reviewer reads and reports and never writes: started, at work, no step of its own.
        { agent_id: "rv", agent_type: "jkb-reviewer", role: "reviewer", role_from: "agent_type", grant: null, task: null, task_title: null, live: false, last_event_ms: null, started_ms: NOW - 120_000, last_active_ms: NOW - 120_000, ended_ms: null },
      ],
    },
  };
  globalThis.window = { jkb: {}, localStorage: { getItem: () => null, setItem: () => {} } };
  try {
    const out = Object.fromEntries(Object.entries(render(f)).map(([k, h]) => [k, h.replaceAll("<!-- -->", "")]));
    const sectionOf = (html, name) => new RegExp(`<section class="rules-section" aria-label="${name}"[^>]*>([\\s\\S]*?)</section>`).exec(html)?.[1] ?? "";
    const section = (name) => sectionOf(out.decisions, name);
    // Decisions: approve designs and land the coordinator may; run requests and reviewers wait for you.
    const decisions = section("Decisions");
    const may = /data-group="may"[\s\S]*?<\/div>/.exec(decisions)[0];
    const waits = /data-group="waits"[\s\S]*?<\/div>/.exec(decisions)[0];
    for (const d of ["approve_design", "land", "edit_design"]) assert.match(may, new RegExp(`data-decision="${d}"`), d);
    assert.match(may, /edit designs, while awaiting design approval or implementing/);
    for (const d of ["run_outside", "grant_reviewer"]) assert.match(waits, new RegExp(`data-decision="${d}"`), d);
    for (const d of ["approve_design", "land"]) assert.doesNotMatch(waits, new RegExp(`data-decision="${d}"`), `${d} never waits for you under v2`);
    assert.match(decisions, /3 open tasks follow other rules/);
    // Tasks on other rules: v1 pinned by you, v1 from this session, design-reviewed as app default; v2 nowhere.
    const other = section("Tasks on other rules");
    const blocks = [...other.matchAll(/<details class="rules-block" data-strategy="([^"]+)">([\s\S]*?)<\/details>/g)].map((m) => ({ name: m[1], body: m[2] }));
    assert.deepEqual(
      blocks.map((b) => /<summary>([^<]*)<\/summary>/.exec(b.body)[1]),
      [
        "agent-designs-agent-lands · v1, an older version · 1 task · pinned by you",
        "agent-designs-agent-lands · v1, an older version · 1 task · this session",
        "design-reviewed · 1 task · app default",
      ],
      "by label, never the raw name@1, and saying the version is older than the newest",
    );
    assert.doesNotMatch(other.replace(/<[^>]+>/g, ""), /@\d/, "no raw identity is printed");
    assert.doesNotMatch(other, /<summary>[^<]*· v2/, "the session's own version is not other rules");
    assert.doesNotMatch(other, /Task done/, "a finished task is not listed");
    const [pinned, earlier, dflt] = blocks;
    assert.match(pinned.body, /only you may approve designs/, "what differs, in decisions");
    assert.doesNotMatch(other, /Move these onto/, "a session's strategy pins nothing, so nothing is moved");
    // Each task says whether the session's strategy applies to it, or why not.
    assert.match(earlier.body, /data-grant="applies"[\s\S]*?this session&#x27;s strategy applies/);
    assert.match(dflt.body, /data-grant="out_of_scope"[\s\S]*?outside this session&#x27;s strategy&#x27;s repositories/);
    assert.doesNotMatch(pinned.body, /data-grant=/, "no answer from jkb, no line");
    assert.match(dflt.body, /only you may approve designs[\s\S]*only you may land/);
    // Agents: a running reviewer that wrote nothing shows when it started and was last at work.
    const agents = sectionOf(out.agents, "Agents");
    assert.match(agents, /jkb-reviewer|reviewer/);
    assert.match(agents, /2m ago[\s\S]*2m ago/, "started and last active");
    assert.doesNotMatch(agents, /none yet/);
    assert.match(agents, /not on a task/);
    // Choose: each strategy once; the default with its tag; factory's description derived.
    const choose = sectionOf(out.settings, "Strategy for this session&#x27;s work");
    assert.equal((choose.match(/data-strategy="design-reviewed"/g) ?? []).length, 1, "the default is listed once");
    assert.match(choose, /data-strategy="design-reviewed"[\s\S]*?app default<span/);
    assert.match(choose, /data-strategy="agent-designs-agent-lands@2" data-checked="true"/, "the session's choice is checked");
    assert.match(sectionOf(out.settings, "Applies in"), /Reading the repositories jkb knows/, "the scope, from jkb's list");
    assert.match(out.decisions, /^<div class="agents-rules decisions-page"><p class="session-follows">Under <strong>agent-designs-agent-lands · v2<\/strong><span class="muted">, <span class="explained"[^>]*>in jkb</, "the strategy is shown with its scope");
    assert.match(choose, /Like design-reviewed, except the coordinator may land\./);
    assert.doesNotMatch(choose, /No description recorded/);
    assert.doesNotMatch(choose, /data-follow-default/, "a session on another strategy has nothing to switch back from");
    // Pinned to the default by name: the checked radio cannot fire, so following the default is an action of its own.
    assert.match(out.pinnedDefault, /data-strategy="design-reviewed" data-checked="true"[\s\S]*?pinned by name[\s\S]*?<button type="button" class="bar-button" data-follow-default="true">Follow the app default<\/button>/);
    assert.doesNotMatch(out.followsDefault, /data-follow-default/, "already following the default: no action");
    assert.doesNotMatch(out.followsDefault, /pinned by name/);
    // The header: the session's strategy by its label, then how many open tasks follow other rules.
    assert.match(out.header, />agent-designs-agent-lands · v2<span/);
    assert.match(out.linked, /<button type="button" class="link" data-own-strategy="true" aria-description="[^"]+">agent-designs-agent-lands · v2<\/button>/, "with Settings to open, the label is its link");
    assert.match(out.header, /data-other-rules="3"[^>]*>3 open tasks follow other rules<\/button>/);
    assert.doesNotMatch(out.header, /tasks differ/);
  } finally {
    delete globalThis.window;
  }
});
