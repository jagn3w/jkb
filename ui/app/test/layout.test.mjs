//! layout.mjs's `uncovered`, without a window: its in-page half (`uncoveredIn`) run against a stand-in
//! DOM whose `elementFromPoint` hit-tests rounded corners as Chromium does, a point outside an
//! element's curve hitting what is behind it. The pill is the History strip's first task pill as CI
//! measured it (2026-12-20): 454 x 22 px, `border-radius: 999px`, in `div.journal-held`.

import assert from "node:assert/strict";
import test, { afterEach } from "node:test";

import { uncoveredIn } from "./layout.mjs";

/** The borders' radius, all four corners alike, as `getComputedStyle` gives it. */
function styled(radius) {
  return { borderTopLeftRadius: radius, borderTopRightRadius: radius, borderBottomRightRadius: radius, borderBottomLeftRadius: radius };
}

/** A stand-in element: a box, a radius, and a parent. */
function element(tagName, className, box, radius = "0px", parent = null) {
  const el = {
    tagName: tagName.toUpperCase(),
    className,
    box,
    style: styled(radius),
    parent,
    scrollIntoView() {},
    getBoundingClientRect() {
      return { x: box.x, y: box.y, left: box.x, top: box.y, width: box.w, height: box.h, right: box.x + box.w, bottom: box.y + box.h };
    },
    contains(other) {
      for (let e = other; e !== null; e = e.parent) if (e === el) return true;
      return false;
    },
  };
  return el;
}

/** Whether (x, y) is inside `el`'s shape: its box, less what its rounded corners cut away. */
function inside(el, x, y) {
  const { x: left, y: top, w, h } = el.box;
  if (x < left || y < top || x > left + w || y > top + h) return false;
  const r = Number.parseFloat(el.style.borderTopLeftRadius);
  const rad = el.style.borderTopLeftRadius.endsWith("%") ? { x: (r / 100) * w, y: (r / 100) * h } : { x: r, y: r };
  const f = Math.min(1, rad.x > 0 ? w / (2 * rad.x) : 1, rad.y > 0 ? h / (2 * rad.y) : 1);
  const rx = rad.x * f;
  const ry = rad.y * f;
  if (rx === 0 || ry === 0) return true;
  const cx = x < left + rx ? left + rx : x > left + w - rx ? left + w - rx : x;
  const cy = y < top + ry ? top + ry : y > top + h - ry ? top + h - ry : y;
  return ((x - cx) / rx) ** 2 + ((y - cy) / ry) ** 2 <= 1;
}

/** Install a page whose elements are `painted`, topmost first. */
function page(painted) {
  globalThis.window = { innerWidth: 1440, innerHeight: 900 };
  globalThis.document = { elementFromPoint: (x, y) => painted.find((el) => inside(el, x, y)) ?? null };
  globalThis.getComputedStyle = (el) => el.style;
}

afterEach(() => {
  delete globalThis.window;
  delete globalThis.document;
  delete globalThis.getComputedStyle;
});

const STRIP = { x: 40, y: 176, w: 1200, h: 38 };
const PILL = { x: 52.859375, y: 184, w: 454.21875, h: 22 };

test("a pill in its strip is uncovered: its corners are sampled inside their curve, not 2 px in", () => {
  const strip = element("div", "journal-held", STRIP);
  const pill = element("button", "journal-chip", PILL, "999px", strip);
  page([pill, strip]);
  // The stand-in measures what CI did: 2 px in from the corner is outside the pill's curve.
  assert.equal(document.elementFromPoint(PILL.x + 2, PILL.y + 2), strip, "2 px in from a pill's corner is the strip behind it");
  const seen = uncoveredIn(pill);
  assert.deepEqual(seen.by, []);
  assert.equal(seen.ok, true);
});

test("a panel over a pill's corner is still reported", () => {
  const strip = element("div", "journal-held", STRIP);
  const pill = element("button", "journal-chip", PILL, "999px", strip);
  const panel = element("div", "panel", { x: PILL.x, y: PILL.y, w: 12, h: 12 });
  page([panel, pill, strip]);
  const seen = uncoveredIn(pill);
  assert.equal(seen.ok, false);
  assert.deepEqual(seen.by, ["div.panel"]);
});

test("the element's own ancestor drawn over it (a ::before or ::after) is a cover", () => {
  const strip = element("div", "journal-held", STRIP);
  const pill = element("button", "journal-chip", PILL, "999px", strip);
  page([strip, pill]);
  const seen = uncoveredIn(pill);
  assert.equal(seen.ok, false);
  assert.equal(seen.by.length, 5, "every point, the centre included");
  assert.ok(seen.by.every((b) => b === "div.journal-held"));
});

test("a square box is still sampled 2 px from its corners: a 3 px overlay on one corner is reported", () => {
  const label = element("button", "lanes-label", { x: 10, y: 10, w: 200, h: 20 });
  const speck = element("div", "speck", { x: 207, y: 27, w: 3, h: 3 });
  page([speck, label]);
  const seen = uncoveredIn(label);
  assert.equal(seen.ok, false);
  assert.deepEqual(seen.by, ["div.speck"]);
});

test("a circle (50%) is sampled inside its curve", () => {
  const dot = element("span", "dot", { x: 100, y: 100, w: 20, h: 20 }, "50%");
  const behind = element("div", "row", { x: 0, y: 90, w: 400, h: 40 });
  dot.parent = behind;
  page([dot, behind]);
  assert.equal(uncoveredIn(dot).ok, true);
});

test("a point outside the viewport is a cover", () => {
  const pill = element("button", "journal-chip", { x: 1400, y: 184, w: 100, h: 22 }, "999px");
  page([pill]);
  const seen = uncoveredIn(pill);
  assert.equal(seen.ok, false);
  assert.ok(seen.by.includes("outside the viewport"));
});
