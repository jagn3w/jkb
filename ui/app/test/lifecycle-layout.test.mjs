//! The Lifecycle pane's layout without a window: `spineGeometry` (the spine layout every current jkb
//! gets) and `machineGeometry` (the layered fallback for a jkb that names no spine) over both machines
//! of every preset strategy, as `workflow.graph` answers them (fixtures/workflow-graphs.json, which
//! `graph_fixture_matches_presets` in crates/jkb-api holds to the tables), over the edge cases, and
//! `fitScale`, which keeps the whole picture in its pane.
//
// Bundled with esbuild, as in workflows.test.mjs. The same properties are checked against the real
// renderer's text metrics by lifecycle-smoke.test.mjs.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import { createRequire } from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import test, { after } from "node:test";

import * as esbuild from "esbuild";

import { intersects, overlaps } from "./lifecycle-boxes.mjs";

const here = import.meta.dirname;
const work = fs.mkdtempSync(path.join(os.tmpdir(), "jkb-app-lifecycle-"));
after(() => fs.rmSync(work, { recursive: true, force: true }));
const require = createRequire(import.meta.url);

const dir = path.join(here, "..", "src", "renderer", "src", "workflows");
const outfile = path.join(work, "geometry.cjs");
await esbuild.build({
  stdin: { contents: 'export * from "./machineGeometry.ts"; export { machineDrawing, isSpineRow } from "@jkb/core";', resolveDir: dir, loader: "ts" },
  bundle: true,
  format: "cjs",
  platform: "node",
  outfile,
  logLevel: "silent",
});
const { machineGeometry, machineDrawing, estimate, spineGeometry, fitScale, MIN_SCALE, wrap, isSpineRow } = require(outfile);
const paneOut = path.join(work, "pane.cjs");
await esbuild.build({ entryPoints: [path.join(dir, "LifecyclePane.tsx")], bundle: true, format: "cjs", platform: "node", jsx: "automatic", outfile: paneOut, logLevel: "silent" });
const { pathThrough, pathAlong, spineText, changedStep } = require(paneOut);

const presets = JSON.parse(fs.readFileSync(path.join(here, "fixtures", "workflow-graphs.json"), "utf8"));
const machines = Object.entries(presets).flatMap(([name, g]) => [
  [`${name} workflow`, g.workflow],
  [`${name} lifecycle`, g.lifecycle],
]);

test("the fixture holds both machines of every preset", () => {
  assert.deepEqual(Object.keys(presets).sort(), ["autonomous", "coordinated", "design-reviewed"]);
  for (const [, m] of machines) assert.ok(m.states.length > 0 && m.transitions.length > 0);
});

// The fallback is what a jkb that names no spine gets: its machines without one.
const lay = (m, ...rest) => machineGeometry(machineDrawing({ ...m, spine: [] }), ...rest);

for (const [name, m] of machines) {
  test(`${name}: no two node boxes intersect`, () => {
    const g = lay(m);
    assert.equal(g.nodes.length, m.states.length);
    assert.deepEqual(overlaps(g.nodes, g.nodes), []);
  });

  test(`${name}: no label box intersects a node box or another label`, () => {
    const g = lay(m);
    assert.ok(g.edges.length > 0);
    const labels = g.edges.map((e) => ({ id: e.key, ...e.label }));
    assert.ok(labels.every((l) => l.w > 0 && l.h > 0));
    assert.deepEqual(overlaps(labels, g.nodes), []);
    assert.deepEqual(overlaps(labels, labels), []);
  });

  test(`${name}: no bundle intersects a node or a label`, () => {
    const g = lay(m);
    const markers = g.markers.map((x) => ({ id: `marker ${x.to}`, ...x }));
    assert.equal(markers.length, machineDrawing({ ...m, spine: [] }).bundles.length);
    const labels = g.edges.map((e) => ({ id: e.key, ...e.label }));
    assert.deepEqual(overlaps(markers, g.nodes), []);
    assert.deepEqual(overlaps(markers, labels), []);
    assert.deepEqual(overlaps(markers, markers), []);
  });

  test(`${name}: settled states rank after every live one`, () => {
    const g = lay(m);
    const settled = new Set(m.states.filter((s) => s.settled).map((s) => s.name));
    assert.ok(settled.size > 0);
    const live = g.nodes.filter((n) => !settled.has(n.id));
    for (const s of g.nodes.filter((n) => settled.has(n.id))) {
      for (const l of live) assert.ok(s.x > l.x + l.w, `${s.id} (x ${s.x}) is right of ${l.id} (right edge ${l.x + l.w})`);
    }
  });

  test(`${name}: the same table lays out identically twice`, () => {
    assert.deepEqual(lay(m), lay(structuredClone(m)));
  });

  test(`${name}: every edge runs from its source's box to its target's, inside the picture`, () => {
    const g = lay(m);
    const box = new Map(g.nodes.map((n) => [n.id, n]));
    for (const e of g.edges) {
      assert.ok(e.points.length >= 2, e.key);
      assert.ok(onBorder(box.get(e.row.from), e.points[0]), `${e.key} starts on ${e.row.from}: ${JSON.stringify(e.points[0])}`);
      assert.ok(onBorder(box.get(e.row.to), e.points.at(-1)), `${e.key} ends on ${e.row.to}: ${JSON.stringify(e.points.at(-1))}`);
      for (const p of e.points) assert.ok(p.x >= 0 && p.y >= 0 && p.x <= g.width && p.y <= g.height, `${e.key} stays in the picture`);
    }
    // dagre gives an edge's points rank by rank: a forward edge's run rightwards, a back edge's,
    // turned round, leftwards.
    for (const e of g.edges) {
      for (let i = 0; i + 1 < e.points.length; i++) {
        const [a, b] = [e.points[i], e.points[i + 1]];
        assert.ok(e.back ? b.x <= a.x + 0.01 : b.x >= a.x - 0.01, `${e.key} (${e.back ? "back" : "forward"}) runs one way: ${JSON.stringify(e.points)}`);
      }
    }
    for (const b of [...g.nodes, ...g.markers, ...g.edges.map((e) => e.label)]) {
      assert.ok(b.x >= 0 && b.y >= 0 && b.x + b.w <= g.width && b.y + b.h <= g.height, `${JSON.stringify(b)} is inside ${g.width}×${g.height}`);
    }
  });

  test(`${name}: no edge crosses a bundle, but the edges of the state it sits on`, () => {
    const g = lay(m);
    const crossings = g.markers.flatMap((mk) =>
      g.edges
        .filter((e) => e.row.from !== mk.to && e.row.to !== mk.to)
        .filter((e) => e.points.some((p, i) => i > 0 && crosses(e.points[i - 1], p, mk)))
        .map((e) => [e.key, mk.to]),
    );
    assert.deepEqual(crossings, []);
  });
}

/** Whether the segment `a`–`b` passes through the inside of box `r` (Liang–Barsky). */
function crosses(a, b, r) {
  let t0 = 0;
  let t1 = 1;
  const dx = b.x - a.x;
  const dy = b.y - a.y;
  for (const [p, q] of [
    [-dx, a.x - r.x],
    [dx, r.x + r.w - a.x],
    [-dy, a.y - r.y],
    [dy, r.y + r.h - a.y],
  ]) {
    if (p === 0) {
      if (q <= 0) return false;
    } else {
      const t = q / p;
      if (p < 0) t0 = Math.max(t0, t);
      else t1 = Math.min(t1, t);
    }
  }
  return t1 - t0 > 1e-6;
}

/**
 * Every line of the picture that passes through a label it does not belong to: a move's polyline, a
 * bus line, a bus's ticks and connector. A label's own line runs beside it and never through it.
 */
function labelCrossings(g) {
  const lines = [
    ...g.edges.map((e) => ({ id: `label ${e.key}`, points: e.points })),
    ...g.buses.flatMap((b, i) => [
      { id: `bus label ${i} ${b.to}`, points: [{ x: b.x1, y: b.y }, { x: b.x2, y: b.y }] },
      ...b.ticks.map((t) => ({ id: `bus label ${i} ${b.to}`, points: t.points })),
      { id: `bus label ${i} ${b.to}`, points: b.connector },
    ]),
  ];
  const { labels } = spineBoxes(g);
  const out = [];
  for (const l of labels) {
    for (const line of lines) {
      if (line.id === l.id) continue;
      if (line.points.some((p, i) => i > 0 && crosses(line.points[i - 1], p, l))) out.push(`${line.id} crosses ${l.id}`);
    }
  }
  return [...new Set(out)];
}

/** Whether `p` lies on `b`'s border. */
function onBorder(b, p) {
  const e = 0.01;
  const inX = p.x >= b.x - e && p.x <= b.x + b.w + e;
  const inY = p.y >= b.y - e && p.y <= b.y + b.h + e;
  const onX = Math.abs(p.x - b.x) < e || Math.abs(p.x - b.x - b.w) < e;
  const onY = Math.abs(p.y - b.y) < e || Math.abs(p.y - b.y - b.h) < e;
  return inX && inY && (onX || onY);
}

test("back edges are the ones running to a state no later than their source, drawn source to target", () => {
  const g = lay(presets["design-reviewed"].workflow);
  const back = g.edges.filter((e) => e.back).map((e) => e.key);
  for (const k of ["design_review|reject_design", "review|review_failed", "landable|rework"]) {
    assert.ok(back.includes(k), `${k} is a back edge: ${back}`);
  }
  for (const k of ["design|submit_design", "implement|submit_work", "review|review_passed"]) assert.ok(!back.includes(k), `${k} runs forward`);
  const x = new Map(g.nodes.map((n) => [n.id, n.x]));
  const rework = g.edges.find((e) => e.key === "landable|rework");
  assert.ok(x.get("landable") > x.get("implement"), "landable is drawn after implement, which rework runs back to");
  assert.ok(rework.points[0].x > rework.points.at(-1).x, "rework's points run from landable back to implement");
  // Reopen from both endings is one bundle on implement now, not two arrows.
  assert.ok(g.markers.some((m) => m.to === "implement"), "reopen is bundled");
});

const st = (name, over = {}) => ({ name, initial: false, settled: false, awaits_input: false, next_role: "implementer", next_step: "s", ...over });
const tr = (from, event, to, over = {}) => ({ from, event, to, reconciled: false, guarded: false, planned: false, roles: ["operator"], fired_by: "operator", ...over });
const obs = (from, event, to) => tr(from, event, to, { reconciled: true, guarded: true, roles: [], fired_by: "observed" });

test("an empty machine lays out as an empty picture", () => {
  const g = lay({ states: [], transitions: [] });
  assert.deepEqual({ nodes: g.nodes, edges: g.edges, markers: g.markers }, { nodes: [], edges: [], markers: [] });
  assert.ok(g.width > 0 && g.height > 0);
});

test("with no initial state, the first state is the root", () => {
  const g = lay({ states: [st("b"), st("a"), st("c")], transitions: [tr("a", "go", "c"), tr("b", "go", "a")] });
  const x = new Map(g.nodes.map((n) => [n.id, n.x]));
  assert.ok(x.get("b") < x.get("a") && x.get("a") < x.get("c"), JSON.stringify([...x]));
  assert.ok(g.edges.every((e) => !e.back));
  // Rooted at the first state, `a -> b` would run forward instead; here it is the first that leads.
  const h = lay({ states: [st("a"), st("b")], transitions: [tr("b", "go", "a")] });
  assert.equal(h.edges[0].back, true, "rooted at a, the edge into it from b is a back edge");
});

test("a state the initial one cannot reach goes after the rest of the live states, and before the settled", () => {
  const m = {
    states: [st("start", { initial: true }), st("next"), st("orphan"), st("done", { settled: true, next_role: null })],
    transitions: [tr("start", "go", "next"), tr("next", "finish", "done"), tr("orphan", "finish", "done"), tr("orphan", "rejoin", "next")],
  };
  const g = lay(m);
  const x = new Map(g.nodes.map((n) => [n.id, n.x]));
  assert.ok(x.get("orphan") > x.get("next"), JSON.stringify([...x]));
  assert.ok(x.get("done") > x.get("orphan"), JSON.stringify([...x]));
  assert.equal(g.edges.find((e) => e.key === "orphan|rejoin").back, true);
});

test("two edges between the same pair are both drawn, keyed by source and event, their labels apart", () => {
  const m = { states: [st("a", { initial: true }), st("b")], transitions: [tr("a", "one", "b"), tr("a", "two", "b"), tr("b", "back", "a")] };
  const g = lay(m);
  assert.deepEqual(g.edges.map((e) => e.key), ["a|one", "a|two", "b|back"]);
  const labels = g.edges.map((e) => ({ id: e.key, ...e.label }));
  assert.deepEqual(overlaps(labels, labels), []);
  assert.deepEqual(overlaps(labels, g.nodes), []);
});

test("a state only bundled rows reach ranks after their sources, its bundle above it", () => {
  // `landed`'s only drawn edge is its outgoing `reopen`; the invisible marker rows place it.
  const m = {
    states: [st("design", { initial: true }), st("implement"), st("review"), st("landed", { settled: true, next_role: null })],
    transitions: [
      tr("design", "submit", "implement"),
      tr("implement", "submit", "review"),
      ...["design", "implement", "review"].map((p) => obs(p, "observed_landed", "landed")),
      tr("landed", "reopen", "implement"),
    ],
  };
  const d = machineDrawing(m);
  assert.equal(d.bundles.length, 1);
  const g = machineGeometry(d);
  const box = new Map(g.nodes.map((n) => [n.id, n]));
  assert.ok(box.get("landed").x > box.get("review").x + box.get("review").w);
  const [marker] = g.markers;
  assert.equal(marker.to, "landed");
  assert.ok(marker.y + marker.h <= box.get("landed").y, "the marker sits above its state, not on it");
  assert.ok(marker.x >= box.get("landed").x && marker.x + marker.w <= box.get("landed").x + box.get("landed").w);
});

test("a label is as wide as its text measures, the count the pane prints included", () => {
  const m = presets["design-reviewed"].workflow;
  const plain = lay(m).edges.find((e) => e.key === "implement|submit_work");
  const counted = lay(m, estimate, (r) => (r.event === "submit_work" ? `${r.event} ×12` : r.event)).edges.find((e) => e.key === "implement|submit_work");
  assert.ok(counted.label.w >= plain.label.w + 4 * 6.1 - 1, `${counted.label.w} fits " ×12" beyond ${plain.label.w}`);
  const wide = lay(m, (t, f) => estimate(t, f) * 2);
  const labels = wide.edges.map((e) => ({ id: e.key, ...e.label }));
  assert.deepEqual(overlaps(labels, labels), [], "a wider measure still leaves no overlap");
  assert.deepEqual(overlaps(labels, wide.nodes), []);
  assert.ok(wide.nodes.some((n) => n.w > 150), "a node widens to fit its name");
});

test("intersects counts touching as apart", () => {
  assert.equal(intersects({ x: 0, y: 0, w: 10, h: 10 }, { x: 10, y: 0, w: 10, h: 10 }), false);
  assert.equal(intersects({ x: 0, y: 0, w: 10, h: 10 }, { x: 9, y: 9, w: 10, h: 10 }), true);
});

test("an edge's path passes through every point the layout gave, in order", () => {
  assert.equal(pathThrough([]), "");
  assert.equal(pathThrough([{ x: 1, y: 2 }]), "M1,2");
  const pts = [
    { x: 0, y: 0 },
    { x: 10, y: 5 },
    { x: 20, y: -5 },
    { x: 30, y: 0 },
  ];
  const d = pathThrough(pts);
  assert.match(d, /^M0,0 C/);
  const ends = [...d.matchAll(/C[^C]* (-?[\d.]+),(-?[\d.]+)/g)].map((m) => ({ x: Number(m[1]), y: Number(m[2]) }));
  assert.deepEqual(ends, pts.slice(1));
  // Straight points stay straight: the control points lie on the line.
  assert.equal(pathThrough([{ x: 0, y: 0 }, { x: 6, y: 0 }, { x: 12, y: 0 }]), "M0,0 C1,0 4,0 6,0 C8,0 11,0 12,0");
});

// ---- the spine layout ------------------------------------------------------------------------------

const text = (which) => spineText(which, (r) => r.event.replaceAll("_", " "));
const spineLay = (m, which, sideMoves = true, measure) => spineGeometry(machineDrawing(m), measure, text(which), sideMoves);
const spines = Object.entries(presets).flatMap(([name, g]) => [
  [`${name} workflow`, g.workflow, "workflow"],
  [`${name} lifecycle`, g.lifecycle, "lifecycle"],
]);

/** Every box the spine picture draws: nodes, labels (moves' and buses'), bus lines, the start mark. */
function spineBoxes(g) {
  const nodes = g.nodes.map((n) => ({ ...n, id: `node ${n.id}` }));
  const labels = [...g.edges.map((e) => ({ ...e.label, id: `label ${e.key}` })), ...g.buses.map((b, i) => ({ ...b.label, id: `bus label ${i} ${b.to}` }))];
  const buses = g.buses.map((b, i) => ({ id: `bus ${i} ${b.to}`, x: b.x1, y: b.y, w: b.x2 - b.x1, h: 0 }));
  const start = g.start === undefined ? [] : [{ id: "start", x: g.start.cx - g.start.r, y: g.start.cy - g.start.r, w: 2 * g.start.r, h: 2 * g.start.r }];
  return { nodes, labels, buses, start };
}

/** Whether two axis-aligned segments cross or overlap, their shared end points apart. */
function segmentsMeet(a, b) {
  const e = 0.01;
  const av = Math.abs(a[0].x - a[1].x) < e;
  const bv = Math.abs(b[0].x - b[1].x) < e;
  const span = (p, q, k) => [Math.min(p[k], q[k]), Math.max(p[k], q[k])];
  if (av && !bv) return segmentsMeet(b, a);
  if (!av && bv) {
    const [x0, x1] = span(a[0], a[1], "x");
    const [y0, y1] = span(b[0], b[1], "y");
    const x = b[0].x;
    const y = a[0].y;
    return x > x0 + e && x < x1 - e && y > y0 + e && y < y1 - e;
  }
  if (av && bv) {
    if (Math.abs(a[0].x - b[0].x) > e) return false;
    const [p0, p1] = span(a[0], a[1], "y");
    const [q0, q1] = span(b[0], b[1], "y");
    return Math.min(p1, q1) - Math.max(p0, q0) > e;
  }
  if (Math.abs(a[0].y - b[0].y) > e) return false;
  const [p0, p1] = span(a[0], a[1], "x");
  const [q0, q1] = span(b[0], b[1], "x");
  return Math.min(p1, q1) - Math.max(p0, q0) > e;
}

for (const [name, m, which] of spines) {
  test(`${name}: the spine runs in one row, left to right in jkb's order, its success ending last`, () => {
    const g = spineLay(m, which);
    assert.ok(m.spine.length >= 2, "the fixture names a spine");
    const box = new Map(g.nodes.map((n) => [n.id, n]));
    const row = m.spine.map((id) => box.get(id));
    assert.ok(row.every((n) => n !== undefined && n.lane === "spine"));
    for (const n of row) assert.equal(n.y, row[0].y, `${n.id} is on the spine's row`);
    for (let i = 1; i < row.length; i++) assert.ok(row[i].x >= row[i - 1].x + row[i - 1].w, `${row[i].id} is right of ${row[i - 1].id}`);
    const success = box.get(m.spine.at(-1));
    assert.equal(success.ending, "success");
    for (const n of g.nodes) if (n !== success) assert.ok(n.x + n.w <= success.x + success.w + 0.01, `${n.id} is not right of the success ending`);
  });

  test(`${name}: every other ending sits in the success ending's column, below the spine`, () => {
    const g = spineLay(m, which);
    const box = new Map(g.nodes.map((n) => [n.id, n]));
    const success = box.get(m.spine.at(-1));
    const sides = m.states.filter((s) => s.settled && !m.spine.includes(s.name)).map((s) => box.get(s.name));
    assert.ok(sides.length > 0, "the fixture has a side ending");
    for (const n of sides) {
      assert.equal(n.ending, "side");
      assert.equal(n.lane, "lower");
      assert.ok(n.y >= success.y + success.h, `${n.id} is below the spine`);
      assert.ok(n.x < success.x + success.w && n.x + n.w > success.x, `${n.id} is in the success ending's column`);
    }
  });

  test(`${name}: the start mark is left of the first spine state, with its arrow into it`, () => {
    const g = spineLay(m, which);
    const first = g.nodes.find((n) => n.id === m.spine[0]);
    assert.equal(g.start.to, m.spine[0]);
    assert.ok(g.start.cx + g.start.r <= first.x, "left of the first state");
    assert.ok(Math.abs(g.start.points.at(-1).x - first.x) < 0.01, "its arrow ends on the first state");
    assert.ok(m.states.find((s) => s.name === m.spine[0]).initial, "the first spine state is where a task starts");
  });

  test(`${name}: no node, label, bus or start mark meets another`, () => {
    const g = spineLay(m, which);
    const { nodes, labels, buses, start } = spineBoxes(g);
    assert.ok(labels.every((l) => l.w > 0 && l.h > 0));
    assert.deepEqual(overlaps(nodes, nodes), []);
    assert.deepEqual(overlaps(labels, nodes), []);
    assert.deepEqual(overlaps(labels, labels), []);
    assert.deepEqual(overlaps(buses, nodes), []);
    assert.deepEqual(overlaps(buses, labels), []);
    assert.deepEqual(overlaps(start, [...nodes, ...labels, ...buses]), []);
  });

  test(`${name}: no two loops cross, nested ones drawn under the ones around them`, () => {
    const g = spineLay(m, which);
    const loops = g.edges.filter((e) => e.kind === "loop");
    const segs = (e) => e.points.slice(1).map((p, i) => [e.points[i], p]);
    const crossings = [];
    for (let i = 0; i < loops.length; i++) {
      for (let j = i + 1; j < loops.length; j++) {
        for (const a of segs(loops[i])) for (const b of segs(loops[j])) if (segmentsMeet(a, b)) crossings.push([loops[i].key, loops[j].key]);
      }
    }
    assert.deepEqual(crossings, []);
    const top = new Map(g.nodes.map((n) => [n.id, n.y]));
    for (const e of loops) assert.ok(e.points[1].y < top.get(e.row.from) && e.points[2].y < top.get(e.row.to), `${e.key} arcs above the spine`);
  });

  test(`${name}: every bundle's ticks are its rows' sources, and a spine step is never bundled`, () => {
    const g = spineLay(m, which);
    const d = machineDrawing(m);
    const bundles = g.buses.filter((b) => b.kind === "bundle");
    assert.equal(bundles.length, d.bundles.length);
    for (const b of bundles) {
      assert.deepEqual(b.ticks.map((t) => t.from).sort(), [...new Set(b.rows.map((r) => r.from))].sort(), `${b.to}'s ticks`);
      for (const r of b.rows) assert.equal(isSpineRow(m.spine, r), false, `${r.from} ${r.event} is a spine step`);
    }
    for (const r of m.transitions) {
      if (isSpineRow(m.spine, r)) assert.ok(g.edges.some((e) => e.kind === "spine" && e.row === r), `${r.from} ${r.event} is drawn on the spine`);
    }
  });

  test(`${name}: everything drawn is inside the picture, and it lays out the same twice`, () => {
    const g = spineLay(m, which);
    const { nodes, labels, buses, start } = spineBoxes(g);
    for (const b of [...nodes, ...labels, ...buses, ...start]) assert.ok(b.x >= 0 && b.y >= 0 && b.x + b.w <= g.width + 0.01 && b.y + b.h <= g.height + 0.01, `${b.id} is inside ${g.width}×${g.height}`);
    for (const e of g.edges) for (const p of e.points) assert.ok(p.x >= 0 && p.y >= 0 && p.x <= g.width && p.y <= g.height, `${e.key} stays in the picture`);
    assert.deepEqual(spineLay(m, which), spineLay(structuredClone(m), which));
  });

  test(`${name}: without side moves, only the start, the spine and the endings`, () => {
    const g = spineLay(m, which, false);
    assert.ok(g.edges.every((e) => e.kind === "spine"));
    assert.deepEqual(g.buses, []);
    assert.ok(g.nodes.every((n) => n.lane !== "upper"));
    const ends = m.states.filter((s) => s.settled || m.spine.includes(s.name)).map((s) => s.name);
    assert.deepEqual(g.nodes.map((n) => n.id).sort(), [...new Set(ends)].sort());
    assert.ok(g.start !== undefined);
  });

  test(`${name}: no line crosses a label but its own, at either measure`, () => {
    // Operator screenshot 2026-12-20 (point 8): the bottom bundles' labels ran into the lines.
    for (const measure of [undefined, (t, f) => estimate(t, f) * 1.4]) {
      assert.deepEqual(labelCrossings(spineLay(m, which, true, measure)), []);
    }
  });

  test(`${name}: a wider measure still leaves nothing meeting`, () => {
    const g = spineLay(m, which, true, (t, f) => estimate(t, f) * 1.4);
    const { nodes, labels, buses } = spineBoxes(g);
    assert.deepEqual(overlaps(nodes, nodes), []);
    assert.deepEqual(overlaps(labels, nodes), []);
    assert.deepEqual(overlaps(labels, labels), []);
    assert.deepEqual(overlaps(buses, labels), []);
  });
}

test("both machines of every preset fit the main column of a 1280px window at or above the least scale", () => {
  // The Workflows tab's side panel takes at most 420px of 1280; the main column has the rest, less a
  // scrollbar's width.
  for (const name of ["design-reviewed", "coordinated", "autonomous"]) {
    for (const which of ["workflow", "lifecycle"]) {
      const g = spineLay(presets[name][which], which);
      const fit = fitScale(g.width, 1280 - 420 - 16);
      assert.equal(fit.scrolls, false, `${name} ${which}: ${g.width} wide needs scale ${(844 / g.width).toFixed(2)}`);
      assert.ok(fit.scale >= MIN_SCALE);
    }
  }
});

test("a step is marked changed only where this strategy and the default both name who acts", () => {
  const steps = new Map(presets.autonomous.workflow.states.map((s) => [s.name, s]));
  // Unreachable under autonomous (its graph skips design review): no main-path move, no mark.
  assert.deepEqual(steps.get("design_review").actors, []);
  assert.equal(changedStep(steps.get("design_review")), false);
  // Landing is the coordinator's under autonomous, yours under the default: marked.
  assert.equal(changedStep(steps.get("landable")), true);
  assert.equal(changedStep(steps.get("implement")), false);
  assert.equal(changedStep({ actors: ["coordinator"], default_actors: [] }), false, "an unknown default marks nothing");
});

test("fitScale keeps the picture in its pane down to the least scale, never above 1:1, and says when it scrolls", () => {
  assert.deepEqual(fitScale(500, 800), { scale: 1, scrolls: false }, "never enlarged");
  for (const pane of [400, 560, 700, 999, 1000]) {
    const fit = fitScale(1000, pane);
    if (pane >= 1000 * MIN_SCALE) {
      assert.equal(fit.scrolls, false, `${pane}`);
      assert.ok(1000 * fit.scale <= pane + 1e-9, `${pane}: the scaled width fits`);
      assert.ok(fit.scale <= 1);
    } else {
      assert.deepEqual(fit, { scale: MIN_SCALE, scrolls: true }, `${pane}: below the least scale it scrolls`);
    }
  }
  assert.deepEqual(fitScale(1000, 0), { scale: 1, scrolls: false }, "an unmeasured pane draws at 1:1");
});

test("wrap breaks at spaces within the width, a long word alone on its line", () => {
  const m = (t) => t.length * 10;
  assert.deepEqual(wrap("design approved", 100, "label", m), ["design", "approved"]);
  assert.deepEqual(wrap("in review", 100, "label", m), ["in review"]);
  assert.deepEqual(wrap("extraordinarily long", 100, "label", m), ["extraordinarily", "long"]);
  assert.deepEqual(wrap("", 100, "label", m), []);
});

test("a polyline's corners are rounded, its ends where the layout put them", () => {
  assert.equal(pathAlong([]), "");
  const d = pathAlong([
    { x: 0, y: 20 },
    { x: 0, y: 0 },
    { x: 30, y: 0 },
    { x: 30, y: 20 },
  ]);
  assert.match(d, /^M0,20 /);
  assert.match(d, / L30,20$/);
  assert.match(d, /Q0,0 /, "the corner is rounded about its point");
});

test("a machine whose spine names fewer than two states is the fallback's", () => {
  const m = presets["design-reviewed"].workflow;
  const g = spineGeometry(machineDrawing({ ...m, spine: ["design"] }), undefined, text("workflow"));
  // The pane uses the fallback for it; asked anyway, the spine layout still draws without failing.
  assert.ok(g.nodes.length > 0);
});
