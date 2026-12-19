//! The Lifecycle pane in the built app, in Electron: for both machines of every preset strategy, no
//! two states overlap, no label covers a state or another label — measured on the rendered SVG with
//! the real fonts, where lifecycle-layout.test.mjs checks the layout's own boxes against an estimate
//! of them — and, in a 1280×800 window with the side panel open, every state is inside the visible
//! picture, its endings marked (the clipping the operator found: `landed` and `cancelled` cut off the
//! right edge). The agents pane has no inner scroll. The strategy picker shows the version drawn.
//! Then the picture as buttons: a step, a move or a bundle clicked (or picked from the keyboard) shows
//! it in plain words in the side panel, and there is no transitions table.
//
// The app talks to a stand-in `jkb serve` on loopback (the daemon-client.test.mjs pattern) that
// answers `hello`, `workflow.agents`, `workflow.strategies`, and `workflow.graph` from
// fixtures/workflow-graphs.json, which `graph_fixture_matches_presets` in crates/jkb-api holds to
// the tables, and `workflow.roles` from fixtures/workflow-roles.json (`roles_fixture_matches_presets`);
// anything else is refused. The skip, and where a skip is a failure, are
// electron-harness.mjs's.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as http from "node:http";
import * as os from "node:os";
import * as path from "node:path";
import test, { after, before } from "node:test";

import { _electron as electron } from "playwright-core";

import { appDir, binary, mainEntry, quit, smokeSkip } from "./electron-harness.mjs";
import { overlaps } from "./lifecycle-boxes.mjs";

const skip = smokeSkip();

// The state-machine picture itself. The pane holds other SVGs too (the key's line swatches), so a
// bare `.lifecycle-pane svg` names several elements, which a Playwright locator refuses (strict
// mode) and `querySelector` silently resolves to the first.
const PICTURE = '#setup-workflows .lifecycle-pane svg[role="group"]';

const fixture = JSON.parse(fs.readFileSync(path.join(import.meta.dirname, "fixtures", "workflow-graphs.json"), "utf8"));
/**
 * The operator's own strategy, agent-designs-agent-lands, in two versions: v1 (the coordinator lands)
 * and v2 (the coordinator also approves designs), drawn as `workflow.graph` would draw them — the
 * coordinated preset's machines with the strategy's name. `X` stands in for a strategy whose newer
 * version is defined while the tab is open.
 */
const ADAL = "agent-designs-agent-lands";
const named = (g, strategy) => ({ ...structuredClone(g), strategy });
const presets = { ...fixture, [`${ADAL}@2`]: named(fixture.coordinated, `${ADAL}@2`) };
const rolesByPreset = JSON.parse(fs.readFileSync(path.join(import.meta.dirname, "fixtures", "workflow-roles.json"), "utf8"));
const DEFAULT = "design-reviewed";
const TOKEN = "lifecycle-smoke-token";
/** The one agent template the stand-in serves: what a phase's panel links to. */
const IMPLEMENTER = {
  name: "swarm-implementer",
  version: 1,
  source: "packaged",
  workflow: "task-swarm",
  role: "implementer",
  role_ops: ["read"],
  fragment: false,
  describe: "Builds one piece of work.",
  template: "Build {{what}}.",
  placeholders: ["what"],
  permissions: { isolation: "worktree", model: null, writes: "code" },
  hands_off_to: [],
  based_on: null,
  defined_at: null,
  packaged_version: 1,
  overrides_packaged: false,
  behind_packaged: false,
  packaged_base: 1,
  matches_packaged: false,
};
/** Each strategy whose machines the stand-in answered, in order. */
const graphsServed = [];
/** Each strategy whose roles the stand-in answered, in order. */
const rolesServed = [];

/** Every agent of the agent set the agents pane draws: enough of them that an inner scroll box would hide some. */
const AGENTS = [IMPLEMENTER, ...["reviewer", "systemic_reviewer", "designer", "coordinator"].map((role) => ({ ...IMPLEMENTER, name: `swarm-${role}`, role }))];
/** How often the stand-in has listed the strategies, and whether `X`'s second version is defined yet. */
let listings = 0;
let xVersion = 1;

/** What the stand-in answers each op, as `jkb_api::Response` serializes it; `undefined`: refused. */
function answer(req) {
  switch (req.op) {
    case "workflow.agents":
      return { result: "workflow_agents", agents: AGENTS, roles: Object.keys(presets[DEFAULT].role_ops) };
    case "workflow.strategies":
      listings += 1;
      return {
        result: "strategies",
        default: DEFAULT,
        strategies: [
          ...Object.entries(presets).map(([name, g]) => ({ name, preset: !name.includes("@"), describe: g.describe, defined_at: null })),
          { name: `X@${xVersion}`, preset: false, describe: "X.", defined_at: null },
        ],
      };
    case "workflow.graph": {
      const asked = req.strategy ?? DEFAULT;
      // `X` by its name is its newest version, which may be newer than the listing the app holds.
      const g = asked === "X" || asked.startsWith("X@") ? named(fixture.autonomous, asked === "X" ? "X@2" : asked) : presets[asked];
      if (g !== undefined) graphsServed.push(asked);
      return g === undefined ? undefined : { result: "workflow_graph", graph: g };
    }
    case "workflow.roles": {
      const v = rolesByPreset[req.strategy ?? DEFAULT];
      if (v !== undefined) rolesServed.push(req.strategy ?? DEFAULT);
      return v === undefined ? undefined : { result: "workflow_roles", roles: v };
    }
    default:
      return undefined;
  }
}

let server;
let app;
let page;
let home;

before(async () => {
  if (skip !== undefined) return;
  assert.ok(fs.existsSync(mainEntry), `${mainEntry} is missing: run pnpm run build first`);
  server = http.createServer((req, res) => {
    let body = "";
    req.on("data", (c) => (body += c));
    req.on("end", () => {
      const reply = (status, value) => {
        res.writeHead(status, { "content-type": "application/json" });
        res.end(JSON.stringify(value));
      };
      if (req.headers.authorization !== `Bearer ${TOKEN}`) return reply(401, { code: "unauthorized", message: "bad token" });
      if (req.method === "GET" && req.url === "/v1/hello") {
        return reply(200, { protocol: 1, schema_version: 1, supported_schema: 1, ops: ["workflow.agents", "workflow.strategies", "workflow.graph", "workflow.roles"] });
      }
      let parsed;
      try {
        parsed = JSON.parse(body);
      } catch {
        parsed = {};
      }
      const out = req.method === "POST" && req.url?.startsWith("/v1/op") ? answer(parsed) : undefined;
      return out === undefined ? reply(400, { code: "invalid", message: `the stand-in does not serve ${parsed.op}` }) : reply(200, out);
    });
  });
  await new Promise((r) => server.listen(0, "127.0.0.1", r));
  const port = server.address().port;
  home = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-lifecycle-smoke-"));
  const tokenDir = path.join(home, ".jkb", "daemon", String(port));
  fs.mkdirSync(tokenDir, { recursive: true });
  fs.writeFileSync(path.join(tokenDir, "token"), TOKEN, { mode: 0o600 });

  // Each setup step is bounded and named, and a stalled one prints what the app said: a setup that
  // hangs otherwise surfaces only as the whole file's 120 s timeout, which names no step.
  const said = [];
  const step = async (name, run) => {
    let timer;
    const limit = new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error(`setup step "${name}" did not finish in 25 s; the app said:\n${said.join("\n") || "(nothing)"}\nthe stand-in served: graphs ${JSON.stringify(graphsServed)}, roles ${JSON.stringify(rolesServed)}`)), 25_000);
    });
    try {
      return await Promise.race([run(), limit]);
    } finally {
      clearTimeout(timer);
    }
  };
  app = await step("launch Electron", () =>
    electron.launch({
      executablePath: binary,
      args: [appDir],
      // JKB_APP_FROM_CHECKOUT: this is the checkout's build, which refuses to start without it (D53.3).
      env: { ...process.env, HOME: home, JKB_REMOTE: `127.0.0.1:${port}`, JKB_REMOTE_TOKEN_FILE: "", ELECTRON_RENDERER_URL: "", JKB_APP_FROM_CHECKOUT: "1" },
    }),
  );
  app.process().stdout?.on("data", (d) => said.push(`main stdout: ${String(d).trimEnd()}`));
  app.process().stderr?.on("data", (d) => said.push(`main stderr: ${String(d).trimEnd()}`));
  page = await step("first window", () => app.firstWindow());
  page.on("console", (m) => said.push(`renderer ${m.type()}: ${m.text()}`));
  page.on("pageerror", (e) => said.push(`renderer error: ${e.message}`));
  await step("tab list", () => page.waitForSelector('[role="tablist"]'));
  await step("Setup tab", () => page.getByRole("tab", { name: "Setup", exact: true }).click());
  await step("Workflows section", () => page.locator("#setup-tab-workflows").click());
  await step("lifecycle picture", () => page.locator(PICTURE).waitFor());
  await step("fonts", () => page.evaluate(() => document.fonts.ready));
});

after(async () => {
  if (app !== undefined) await quit(app);
  if (server !== undefined) await new Promise((r) => server.close(r));
  if (home !== undefined) fs.rmSync(home, { recursive: true, force: true });
});

/** The rendered boxes (`getBBox`, in the SVG's own units) of what the pane drew, once it drew `states`. */
async function drawn(which, states) {
  const pane = page.locator("#setup-workflows .lifecycle-pane");
  await pane.getByRole("radio", { name: which === "workflow" ? "Steps" : "Task status" }).click();
  // The picture by its name, so the boxes read are the machine just waited for. The selector is
  // built here: a function `page` runs is serialized into the renderer and sees none of this module.
  const picture = `${PICTURE}[aria-label="The ${which} state machine"]`;
  await page.waitForFunction(
    ({ picture, states }) => {
      const svg = document.querySelector(picture);
      const names = [...(svg?.querySelectorAll(".machine-state") ?? [])].map((g) => g.getAttribute("data-state"));
      return names.length === states.length && names.every((n, i) => n === states[i]);
    },
    { picture, states },
  );
  return page.evaluate((picture) => {
    const svg = document.querySelector(picture);
    const box = (el, id) => {
      const b = el.getBBox();
      return { id, x: b.x, y: b.y, w: b.width, h: b.height };
    };
    return {
      nodes: [...svg.querySelectorAll(".machine-state")].map((g) => box(g.querySelector("rect"), g.getAttribute("data-state"))),
      labels: [...svg.querySelectorAll(".graph-edge-label")].map((t, i) => box(t, `${i}:${t.textContent}`)),
    };
  }, picture);
}

/**
 * Pick `strategy`, and wait for its machines to be drawn: the pane is replaced while they load, so
 * a check made before the stand-in answered could read the previous strategy's picture.
 */
async function show(strategy) {
  const picker = page.locator("#setup-workflows").getByRole("combobox", { name: "Strategy" });
  await picker.and(page.locator(":enabled")).waitFor();
  if ((await picker.inputValue()) === strategy && graphsServed.length > 0) return;
  const asked = graphsServed.length;
  await picker.selectOption(strategy);
  const deadline = Date.now() + 15_000;
  while (!graphsServed.slice(asked).includes(strategy)) {
    assert.ok(Date.now() < deadline, `the app never asked for ${strategy}'s machines: ${JSON.stringify(graphsServed)}`);
    await new Promise((r) => setTimeout(r, 50));
  }
  await page.locator(PICTURE).waitFor();
}

for (const [strategy, graph] of Object.entries(presets)) {
  for (const which of ["workflow", "lifecycle"]) {
    test(`${strategy} ${which}: no states or labels overlap as rendered`, { skip }, async () => {
      await show(strategy);
      const b = await drawn(which, graph[which].states.map((s) => s.name));
      assert.ok(b.labels.length > 0, "moves are labelled");
      assert.ok(b.labels.every((l) => l.w > 0 && l.h > 0), `every label has text: ${JSON.stringify(b.labels)}`);
      assert.deepEqual(overlaps(b.nodes, b.nodes), [], "no two node boxes intersect");
      assert.deepEqual(overlaps(b.labels, b.nodes), [], "no label box intersects a node box");
      assert.deepEqual(overlaps(b.labels, b.labels), [], "no label box intersects another label");
    });
  }
}

// ---- the picture as buttons, and the side panel ------------------------------------------------

const lifecycle = () => page.locator("#setup-workflows .lifecycle-pane");
const side = () => page.locator("#setup-workflows .workflows-side");
const wf = presets[DEFAULT].workflow;
const row = (from, event) => wf.transitions.find((t) => t.from === from && t.event === event);

/**
 * Click `target` where a person would: on a point it takes the click itself. Playwright clicks the
 * centre of an element's box, which for a sparse part of the picture is not on it: a bundle's box
 * spans lines converging from several steps with empty background between them, and a label wrapped
 * onto two lines can have a gap, or another move's hit stroke, at its centre. This tries the centre
 * of the target's box and of each part inside it, then a grid over its box, and clicks the first
 * point whose topmost element is the target or inside it.
 */
async function clickPart(target) {
  await target.scrollIntoViewIfNeeded();
  const at = await target.evaluate((el) => {
    const boxes = [el, ...el.querySelectorAll("*")].map((n) => n.getBoundingClientRect()).filter((r) => r.width > 0 && r.height > 0);
    const points = boxes.map((r) => ({ x: r.left + r.width / 2, y: r.top + r.height / 2 }));
    const r = el.getBoundingClientRect();
    for (let i = 1; i < 10; i++) for (let j = 1; j < 10; j++) points.push({ x: r.left + (r.width * i) / 10, y: r.top + (r.height * j) / 10 });
    return (
      points.find((p) => {
        const hit = document.elementFromPoint(p.x, p.y);
        return hit !== null && el.contains(hit);
      }) ?? null
    );
  });
  assert.ok(at !== null, `no point of ${target} takes a click`);
  await page.mouse.click(at.x, at.y);
}

/** The default strategy's steps, drawn. */
async function phases() {
  await show(DEFAULT);
  await drawn("workflow", wf.states.map((s) => s.name));
}

/** Resize the window's content to `width`×`height`, as an operator's 1280px window would be; answers the size it had. */
async function windowSize(width, height) {
  const was = await app.evaluate(({ BrowserWindow }) => BrowserWindow.getAllWindows()[0]?.getContentSize());
  await app.evaluate(({ BrowserWindow }, [w, h]) => BrowserWindow.getAllWindows()[0]?.setContentSize(w, h), [width, height]);
  await page.waitForFunction(([w]) => window.innerWidth === w, [width]);
  return was;
}

// The regression the operator found (2026-12-18): `landed` and `cancelled` sat right of the visible
// picture, its scrollbar below the fold. The picture is fitted to its pane, so every state is in view.
for (const strategy of [...Object.keys(fixture), `${ADAL}@2`]) {
  for (const which of ["workflow", "lifecycle"]) {
    test(`${strategy} ${which}: in a 1280×800 window with the side panel open, every step is inside the visible picture, its endings marked`, { skip }, async () => {
      const was = await windowSize(1280, 800);
      try {
        await show(strategy);
        const states = presets[strategy][which].states.map((s) => s.name);
        await drawn(which, states);
        // Open the side panel on a step, as the operator had it.
        const first = lifecycle().locator(".machine-state").first();
        await first.scrollIntoViewIfNeeded();
        await first.click();
        await side().locator(".machine-panel").waitFor();
        const out = await page.evaluate(() => {
          const pane = document.querySelector("#setup-workflows .machine-graph");
          const r = pane.getBoundingClientRect();
          const visible = { left: r.left + pane.clientLeft, top: r.top + pane.clientTop, right: r.left + pane.clientLeft + pane.clientWidth, bottom: r.top + pane.clientTop + pane.clientHeight };
          return [...pane.querySelectorAll("[data-state]")].map((g) => {
            const b = g.querySelector("rect").getBoundingClientRect();
            const inside = b.left >= visible.left - 0.5 && b.right <= visible.right + 0.5 && b.top >= visible.top - 0.5 && b.bottom <= visible.bottom + 0.5;
            return { id: g.getAttribute("data-state"), inside, ending: g.getAttribute("data-ending") };
          });
        });
        assert.deepEqual(out.filter((s) => !s.inside).map((s) => s.id), [], "every step lies inside the picture's visible box");
        const table = presets[strategy][which];
        const success = table.spine.at(-1);
        assert.equal(out.find((s) => s.id === success)?.ending, "success", `${success} carries the ending mark`);
        for (const s of table.states.filter((x) => x.settled && x.name !== success)) assert.equal(out.find((o) => o.id === s.name)?.ending, "side", `${s.name} carries the ending mark`);
        await page.keyboard.press("Escape");
      } finally {
        if (Array.isArray(was)) await windowSize(was[0], was[1]);
      }
    });
  }
}

test("the agents pane is drawn at its natural height: no inner scroll, every agent visible", { skip }, async () => {
  await phases();
  const pane = page.locator("#setup-workflows .agents-pane");
  await pane.getByRole("radio", { name: "Agents", exact: true }).click();
  await pane.locator(".graph-node").first().waitFor();
  const body = await pane.locator(".pane-body").evaluate((el) => ({ scroll: el.scrollHeight, client: el.clientHeight }));
  assert.equal(body.scroll, body.client, "the pane body does not scroll inside itself");
  const graph = await pane.locator(".agent-graph").evaluate((el) => ({ scroll: el.scrollHeight, client: el.clientHeight }));
  assert.equal(graph.scroll, graph.client, "nor does the agent graph");
  // Every agent node is within the pane's own box (the main column scrolls as a whole).
  const clipped = await pane.evaluate((p) => {
    const box = p.getBoundingClientRect();
    return [...p.querySelectorAll(".graph-node")].filter((n) => {
      const b = n.getBoundingClientRect();
      return b.top < box.top - 0.5 || b.bottom > box.bottom + 0.5;
    }).length;
  });
  assert.equal(clipped, 0);
  // The Lifecycle pane comes first: it is what the page is for.
  const order = await page.evaluate(() => [...document.querySelectorAll("#setup-workflows .workflows-main > section")].map((s) => s.getAttribute("aria-label")));
  assert.equal(order[0], "Lifecycle");
});

test("the strategy picker shows the version drawn: a newer one defined meanwhile is listed again, never mixed", { skip }, async () => {
  const picker = page.locator("#setup-workflows").getByRole("combobox", { name: "Strategy" });
  await picker.and(page.locator(":enabled")).waitFor();
  // X@1 is listed; picking it draws exactly v1.
  await picker.selectOption("X@1");
  await page.waitForFunction(() => document.querySelector("#setup-workflows .lifecycle-pane .pane-bar")?.textContent?.includes("X · v1"));
  assert.ok(graphsServed.includes("X@1"), `asked by its version: ${JSON.stringify(graphsServed)}`);
  assert.match(await picker.locator("option:checked").innerText(), /^X · v1/);
  // A second version is defined; the graph the app is given names X@2, which its listing lacks.
  xVersion = 2;
  const before = listings;
  await picker.selectOption(`${ADAL}@2`);
  await page.waitForFunction((a) => document.querySelector("#setup-workflows .lifecycle-pane .pane-bar")?.textContent?.includes(`${a} · v2`), ADAL);
  await picker.evaluate((el) => {
    // As if the operator asked for X by name: the answer is v2.
    const o = document.createElement("option");
    o.value = "X";
    o.textContent = "X";
    el.appendChild(o);
  });
  await picker.selectOption("X");
  await page.waitForFunction(() => document.querySelector("#setup-workflows .lifecycle-pane .pane-bar")?.textContent?.includes("X · v2"));
  const deadline = Date.now() + 15_000;
  while (listings === before) {
    assert.ok(Date.now() < deadline, "the listing was read again");
    await new Promise((r) => setTimeout(r, 50));
  }
  await page.waitForFunction(() => document.querySelector("#setup-workflows [aria-label=Strategy] option:checked")?.textContent?.startsWith("X · v2"));
  const caption = await lifecycle().locator(".pane-bar").innerText();
  assert.match(caption, /X · v2/);
  assert.doesNotMatch(await picker.locator("option:checked").innerText(), /v1/, "the picker never shows another version than the caption");
  await show(DEFAULT);
});

// The legend's second half: jkb's own lines on what the drawn strategy changes from the default.
test("the legend says the default is the default, and lists what another strategy changes", { skip }, async () => {
  const legend = page.locator("#setup-workflows").getByRole("region", { name: "Legend", exact: true });
  await show(DEFAULT);
  assert.equal(presets[DEFAULT].default, DEFAULT, "the fixture names the default");
  await legend.locator('[data-changes="default"]').waitFor();
  assert.equal(await legend.locator('[data-changes="default"]').innerText(), `${DEFAULT} is the default strategy.`);
  await show("autonomous");
  const changes = legend.locator('[data-changes="changes"]');
  await changes.waitFor();
  assert.equal(await changes.locator("p").innerText(), `What autonomous changes from the default (${DEFAULT}):`);
  const lines = presets.autonomous.changes_from_default;
  assert.ok(lines.length > 0, "the fixture's autonomous changes something");
  assert.deepEqual(await changes.locator("li").allInnerTexts(), lines);
});

test("there is no transitions table under the graph; a key says what each line means", { skip }, async () => {
  await phases();
  assert.equal(await lifecycle().locator("table").count(), 0, "no table in the Lifecycle pane");
  assert.equal(await page.locator("#setup-workflows .machine-table").count(), 0);
  // Every step, move and bundle is a button instead.
  const buttons = page.locator(PICTURE).locator("[role=button]");
  const parts = (await page.locator(PICTURE).locator(".machine-bus").count()) + (await page.locator(PICTURE).locator(".machine-edge:not(.machine-bus)").count());
  assert.equal(await buttons.count(), wf.states.length + parts);
  assert.deepEqual(
    await lifecycle().locator(".machine-key li").evaluateAll((li) => li.map((l) => l.getAttribute("data-key"))),
    ["spine", "loop", "side", "jkb", "changed"],
  );
  // The start mark and both endings.
  assert.equal(await lifecycle().locator(".machine-start").getAttribute("data-start"), "design");
  assert.equal(await lifecycle().locator('.machine-state[data-state="landed"]').getAttribute("data-ending"), "success");
  assert.equal(await lifecycle().locator('.machine-state[data-state="cancelled"]').getAttribute("data-ending"), "side");
  // Side moves off: only the start, the main path and the endings.
  const toggle = lifecycle().getByRole("checkbox");
  await toggle.uncheck();
  assert.equal(await page.locator(PICTURE).locator(".machine-bus").count(), 0);
  assert.equal(await page.locator(PICTURE).locator('.machine-edge:not([data-kind="spine"])').count(), 0);
  await toggle.check();
});

test("clicking a step says, in words, who acts there, what they do, and where it goes; jkb's terms are folded", { skip }, async () => {
  await phases();
  const implement = wf.states.find((s) => s.name === "implement");
  await lifecycle().getByRole("button", { name: "step implementing", exact: true }).click();
  const panel = side().locator(".machine-panel");
  await panel.waitFor();
  assert.equal(await panel.getAttribute("aria-label"), "implementing");
  assert.equal(await lifecycle().locator('.machine-state[data-state="implement"]').getAttribute("data-selected"), "true");
  const text = await panel.innerText();
  assert.match(text, /who acts here\s+you, coordinator or implementer/);
  assert.match(text, /what they do\s+Builds the change/);
  assert.ok(text.includes("You can always move a task to any step by hand."), text);
  const next = panel.getByRole("region", { name: "Where it goes next", exact: true });
  assert.match(await next.innerText(), /On the main path[\s\S]*work submitted to in review/);
  assert.match(await next.innerText(), /Out[\s\S]*cancelled/);
  // jkb's own terms are in the fold, closed by default: the command, the op classes, the raw rows.
  const fold = panel.locator(".machine-fold");
  assert.equal(await fold.getAttribute("open"), null);
  await fold.locator("summary").click();
  const folded = await fold.innerText();
  assert.ok(folded.includes(implement.next_step), folded);
  assert.ok(folded.includes(presets[DEFAULT].role_ops.implementer.join(", ")), folded);
  assert.ok(folded.includes("implement --override--> (stated)"), folded);
  await fold.locator("summary").click();
  assert.ok(await panel.getByRole("button", { name: IMPLEMENTER.name, exact: true }).isVisible());
});

test("clicking a move's label says who makes it and what must hold first", { skip }, async () => {
  await phases();
  const approve = row("design_review", "approve_design");
  const label = "design approved: awaiting design approval to implementing";
  await clickPart(lifecycle().locator(`.machine-edge[aria-label="${label}"] .graph-edge-label`));
  const panel = side().locator(".machine-panel");
  await panel.waitFor();
  assert.equal(await panel.getAttribute("aria-label"), label);
  const facts = await panel.locator(".machine-facts").first().innerText();
  assert.match(facts, /who makes it\s+you/);
  await panel.locator(".machine-fold summary").click();
  assert.ok((await panel.locator(".machine-fold").innerText()).includes(approve.command));
  await panel.locator(".machine-fold summary").click();
  // A guarded observation says, in jkb's words, what must hold; jkb makes it on its own.
  const repeated = row("review", "review_repeated");
  const rlabel = "same problems again: in review to in systemic review";
  await clickPart(lifecycle().locator(`.machine-edge[aria-label="${rlabel}"] .graph-edge-label`));
  await page.waitForFunction((l) => document.querySelector("#setup-workflows .machine-panel")?.getAttribute("aria-label") === l, rlabel);
  const guarded = await side().locator(".machine-facts").first().innerText();
  assert.ok(guarded.includes(repeated.guard), guarded);
  assert.match(guarded, /jkb, on its own/);
});

test("clicking beside a move's thin line selects it", { skip }, async () => {
  await phases();
  const label = "work submitted: implementing to in review";
  // A point a few units off the line, where the wide hit stroke and nothing else is under it.
  const at = await page.evaluate(() => {
    const hit = document.querySelector('#setup-workflows .machine-edge-hit[data-edge="implement|submit_work"]');
    // elementFromPoint sees only what is on screen; the column above the picture scrolls.
    hit.scrollIntoView({ block: "center", inline: "center" });
    const ctm = hit.getScreenCTM();
    const len = hit.getTotalLength();
    for (let f = 0.1; f <= 0.9; f += 0.05) {
      const p = hit.getPointAtLength(len * f);
      const q = hit.getPointAtLength(len * f + 1);
      const n = Math.hypot(q.x - p.x, q.y - p.y) || 1;
      const off = { x: p.x - ((q.y - p.y) / n) * 4, y: p.y + ((q.x - p.x) / n) * 4 };
      const x = ctm.a * off.x + ctm.c * off.y + ctm.e;
      const y = ctm.b * off.x + ctm.d * off.y + ctm.f;
      if (document.elementFromPoint(x, y) === hit) return { x, y };
    }
    return null;
  });
  assert.ok(at !== null, "some point beside the line hits the move's wide stroke");
  await page.mouse.click(at.x, at.y);
  await page.waitForFunction((label) => document.querySelector("#setup-workflows .machine-panel")?.getAttribute("aria-label") === label, label);
});

test("clicking the bundle into landed lists the steps it leaves from", { skip }, async () => {
  await phases();
  const into = wf.transitions.filter((t) => t.event === "observed_landed" && t.to === "landed" && !(t.from === "landable"));
  assert.ok(into.length >= 2, "the fixture bundles observed_landed");
  // On its label, as a person would: the centre of the bundle's box is background between its lines.
  await clickPart(lifecycle().locator('.machine-bus[data-bus="landed"] .machine-bus-label'));
  const panel = side().locator(".machine-panel");
  await panel.waitFor();
  const rows = panel.getByRole("region", { name: "landed", exact: true }).locator(".machine-move");
  assert.equal(await rows.count(), into.length);
  assert.ok((await panel.innerText()).includes(into[0].guard), "the observation's guard, in jkb's words");
  // A source is a link to its step.
  await rows.first().getByRole("button").click();
  await page.waitForFunction(() => document.querySelector("#setup-workflows .machine-panel")?.getAttribute("aria-label") === "designing");
});

test("Escape returns to the agent panel", { skip }, async () => {
  await phases();
  // The keyboard path: focus a step, pick it with Enter, then Escape.
  const review = lifecycle().getByRole("button", { name: "step in review", exact: true });
  await review.focus();
  await page.keyboard.press("Enter");
  await side().locator('.machine-panel[aria-label="in review"]').waitFor();
  await page.keyboard.press("Escape");
  await side().locator(".machine-panel").waitFor({ state: "detached" });
  assert.equal(await lifecycle().locator('.machine-state[data-selected="true"]').count(), 0);
  // Space picks too; switching machines clears a machine selection.
  await review.focus();
  await page.keyboard.press("Space");
  await side().locator('.machine-panel[aria-label="in review"]').waitFor();
  await lifecycle().getByRole("radio", { name: "Task status", exact: true }).click();
  await side().locator(".machine-panel").waitFor({ state: "detached" });
});

test("following a link in the panel keeps the keyboard: focus goes to its heading, then back to the picture", { skip }, async () => {
  await phases();
  await lifecycle().getByRole("button", { name: "step implementing", exact: true }).click();
  const panel = side().locator(".machine-panel");
  await panel.waitFor();
  // A move in the step's lists is a link to its arrow; the body it sat in is replaced.
  await panel.getByRole("region", { name: "Where it goes next", exact: true }).getByRole("button", { name: "work submitted to in review", exact: true }).click();
  await page.waitForFunction(() => document.querySelector("#setup-workflows .machine-panel")?.getAttribute("aria-label") === "work submitted: implementing to in review");
  assert.equal(await page.evaluate(() => document.activeElement?.closest(".machine-panel") !== null && document.activeElement?.tagName === "H2"), true, "focus is on the panel's heading");
  // Escape from there closes the panel and focus returns to the part that was selected.
  await page.keyboard.press("Escape");
  await panel.waitFor({ state: "detached" });
  assert.equal(await page.evaluate(() => document.activeElement?.getAttribute("data-part")), "edge:implement|submit_work");
  // The same through the panel's close button, from a move's "to" link.
  await page.keyboard.press("Enter");
  await panel.waitFor();
  await panel.getByRole("button", { name: "in review", exact: true }).click();
  await page.waitForFunction(() => document.querySelector("#setup-workflows .machine-panel")?.getAttribute("aria-label") === "in review");
  await panel.getByRole("button", { name: "Close", exact: true }).click();
  await panel.waitFor({ state: "detached" });
  assert.equal(await page.evaluate(() => document.activeElement?.getAttribute("data-part")), "state:review");
});

test("a step's agent template opens in the agent panel", { skip }, async () => {
  await phases();
  await lifecycle().getByRole("button", { name: "step implementing", exact: true }).click();
  await side().locator(".machine-panel").getByRole("button", { name: IMPLEMENTER.name, exact: true }).click();
  await side().locator(`.agent-panel[aria-label="Agent ${IMPLEMENTER.name}"]`).waitFor();
  assert.equal(await side().locator(".machine-panel").count(), 0);
  // The selected agent's role still marks the steps where it acts.
  assert.equal(await lifecycle().locator('.machine-state[data-state="implement"]').getAttribute("data-acts"), "true");
  // An unsaved edit to the template survives a look at a step and back.
  const template = side().locator(".agent-template");
  await template.fill("Build {{what}}, unsaved.");
  await lifecycle().getByRole("button", { name: "step in review", exact: true }).click();
  await side().locator('.machine-panel[aria-label="in review"]').waitFor();
  assert.equal(await side().locator(".agent-panel").isVisible(), false, "the agent's panel is hidden, not shown beside it");
  await page.keyboard.press("Escape");
  await side().locator(".machine-panel").waitFor({ state: "detached" });
  assert.equal(await template.inputValue(), "Build {{what}}, unsaved.");
});

test("an agent's panel opens its role in the Roles view, which lists every role and marks where one acts", { skip }, async () => {
  await phases();
  const pane = page.locator("#setup-workflows .agents-pane");
  const views = pane.getByRole("radiogroup", { name: "Agents or roles", exact: true });
  // The agent first, from the phase it acts in; its panel names its role as a link, not a list.
  await lifecycle().getByRole("button", { name: "step implementing", exact: true }).click();
  await side().locator(".machine-panel").getByRole("button", { name: IMPLEMENTER.name, exact: true }).click();
  const agentPanel = side().locator(`.agent-panel[aria-label="Agent ${IMPLEMENTER.name}"]`);
  await agentPanel.waitFor();
  assert.equal(await agentPanel.getByText("In jkb, a implementer may", { exact: false }).count(), 0);
  await agentPanel.locator(".agent-role-link").getByRole("button", { name: "implementer", exact: true }).click();

  // The Roles view, its role open beside it.
  assert.equal(await views.getByRole("radio", { name: "Roles", exact: true }).getAttribute("aria-checked"), "true");
  const rolePanel = side().locator('.role-panel[aria-label="Role implementer"]');
  await rolePanel.waitFor();
  assert.equal(await agentPanel.isVisible(), false, "the agent's panel is hidden, not shown beside it");
  const table = pane.locator(".roles-table");
  // The panel can open before the role list has loaded; read the rows only once the last is there.
  await table.locator("tbody tr").nth(rolesByPreset[DEFAULT].roles.length - 1).waitFor();
  assert.deepEqual(
    await table.locator("tbody tr").evaluateAll((rows) => rows.map((r) => r.getAttribute("data-role"))),
    rolesByPreset[DEFAULT].roles.map((r) => r.name),
  );
  assert.equal(await table.locator('tr[data-role="implementer"]').getAttribute("data-selected"), "true");
  assert.ok(rolesServed.includes(DEFAULT));

  // A role no agent acts as is done by hand: no template the stand-in serves names the operator.
  assert.equal(await table.locator('tr[data-role="operator"] .role-no-agent').innerText(), "no agent: done by hand");
  // A role an agent acts as lists it instead (the stand-in's swarm-designer), and the Lifecycle pane
  // marks its phase.
  const designer = table.locator('tr[data-role="designer"]');
  assert.equal(await designer.getByRole("button", { name: "swarm-designer", exact: true }).count(), 1);
  assert.equal(await designer.locator(".role-no-agent").count(), 0);
  await designer.getByRole("button", { name: "designer", exact: true }).click();
  await side().locator('.role-panel[aria-label="Role designer"]').waitFor();
  assert.equal(await lifecycle().locator('.machine-state[data-state="design"]').getAttribute("data-acts"), "true");
  assert.equal(await lifecycle().locator('.machine-state[data-state="implement"]').getAttribute("data-acts"), null);

  // Another strategy re-reads the roles: under coordinated the coordinator approves designs.
  const asked = rolesServed.length;
  await show("coordinated");
  const deadline = Date.now() + 15_000;
  while (!rolesServed.slice(asked).includes("coordinated")) {
    assert.ok(Date.now() < deadline, `the app never asked for coordinated's roles: ${JSON.stringify(rolesServed)}`);
    await new Promise((r) => setTimeout(r, 50));
  }
  const coordinator = pane.locator('.roles-table tr[data-role="coordinator"]');
  await coordinator.locator('.role-toggle[data-on="true"]', { hasText: "approves_design" }).first().waitFor();
  assert.equal(await coordinator.locator('.role-toggle[data-on="false"]', { hasText: "lands (off in this strategy)" }).count(), 1);

  // Escape closes the role, and the agent's panel comes back.
  await side().locator(".role-panel h2").focus();
  await page.keyboard.press("Escape");
  await side().locator(".role-panel").waitFor({ state: "detached" });
  await agentPanel.waitFor();
  // Switching back to Agents with a role open gives the side panel back to the agent too.
  await table.locator('tr[data-role="designer"]').getByRole("button", { name: "designer", exact: true }).click();
  await side().locator('.role-panel[aria-label="Role designer"]').waitFor();
  await views.getByRole("radio", { name: "Agents", exact: true }).click();
  await side().locator(".role-panel").waitFor({ state: "detached" });
  await agentPanel.waitFor();
  await show(DEFAULT);
});
