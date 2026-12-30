//! Layout facts, measured in the page, for the smokes' geometry assertions (the "landing gate runs the
//! Electron smoke tests" design): each helper returns what it saw, boxes included, so the assertion's
//! message carries them. Text alone missed a grey panel over the History lanes (2026-12-18); these
//! catch a covering panel, a clipped label, a wrapped title and a pane that does not fill its frame on
//! every platform, where a pixel comparison would be red for fonts nobody chose.

import { intersects } from "./lifecycle-boxes.mjs";

/** A DOMRect as `{x, y, w, h}`, top-left. */
const plain = (r) => ({ x: r.x, y: r.y, w: r.width, h: r.height });

/**
 * In the page: whether nothing covers `el` (see {@link uncovered}). Self-contained, since Playwright
 * sends it to the page as source; layout.test.mjs calls it against a stand-in DOM.
 */
export function uncoveredIn(el) {
  el.scrollIntoView({ block: "center", inline: "center" });
  const r = el.getBoundingClientRect();
  const w = r.width;
  const h = r.height;
  // Each corner's radii, horizontal and vertical, as the browser draws them: a percentage is of the
  // box's side, and radii summing past a side are all scaled down by one factor (CSS Backgrounds 3,
  // "Overlapping Curves"), so a pill's 999px is half its height.
  const style = getComputedStyle(el);
  const radii = (v) => {
    const [a, b = a] = String(v || "0").trim().split(/\s+/);
    const px = (s, d) => (s.endsWith("%") ? (Number.parseFloat(s) / 100) * d : Number.parseFloat(s) || 0);
    return { x: px(a, w), y: px(b, h) };
  };
  const tl = radii(style.borderTopLeftRadius);
  const tr = radii(style.borderTopRightRadius);
  const br = radii(style.borderBottomRightRadius);
  const bl = radii(style.borderBottomLeftRadius);
  const fit = (side, sum) => (sum > 0 ? side / sum : Number.POSITIVE_INFINITY);
  const f = Math.min(1, fit(w, tl.x + tr.x), fit(w, bl.x + br.x), fit(h, tl.y + bl.y), fit(h, tr.y + br.y));
  // 2 px in from the corner, or 2 px inside the corner's curve where it is rounded: the point at 45°
  // on the curve is (1 - 1/√2) of the radius in from each side. A point outside the curve is outside
  // the element, and hit-testing gives what is behind it, which is no cover.
  const along = (radius, side) => Math.min(side / 2, Math.max(2, radius * f * (1 - Math.SQRT1_2) + 2));
  const inset = (c) => ({ x: along(c.x, w), y: along(c.y, h) });
  const [a, b, c, d] = [inset(tl), inset(tr), inset(bl), inset(br)];
  const points = [
    [r.left + w / 2, r.top + h / 2],
    [r.left + a.x, r.top + a.y],
    [r.right - b.x, r.top + b.y],
    [r.left + c.x, r.bottom - c.y],
    [r.right - d.x, r.bottom - d.y],
  ];
  const by = [];
  for (const [x, y] of points) {
    const off = x < 0 || y < 0 || x >= window.innerWidth || y >= window.innerHeight;
    const hit = off ? null : document.elementFromPoint(x, y);
    if (hit === null || !(hit === el || el.contains(hit))) {
      by.push(off ? "outside the viewport" : hit === null ? "nothing" : `${hit.tagName.toLowerCase()}.${hit.className}`);
    }
  }
  return { ok: by.length === 0, box: { x: r.x, y: r.y, w, h }, by };
}

/**
 * Whether nothing covers `locator`'s element: at its centre and at a point inside each corner (2 px
 * in, or 2 px inside the corner's curve when it is rounded), `document.elementFromPoint` is the
 * element or inside it. A point outside the viewport counts as covered. The element is scrolled into
 * view first.
 *
 * An ancestor's hit still counts as a cover: inside the element's own shape, an ancestor is hit only
 * through a ::before/::after drawn over it. Sampling a pill's corners 2 px in, outside its curve,
 * read the strip behind it as covering it (CI, 2026-12-20), so the points follow the curve instead.
 */
export async function uncovered(locator) {
  return locator.evaluate(uncoveredIn);
}

/** Whether `locator`'s box lies within `frame`'s and the viewport's, within half a pixel. */
export async function unclipped(locator, frame) {
  const [a, f] = await Promise.all([locator.boundingBox(), frame.boundingBox()]);
  const view = await locator.page().evaluate(() => ({ w: window.innerWidth, h: window.innerHeight }));
  const e = 0.5;
  const within = (b, o) => b.x >= o.x - e && b.y >= o.y - e && b.x + b.width <= o.x + o.width + e && b.y + b.height <= o.y + o.height + e;
  const ok = a !== null && f !== null && within(a, f) && within(a, { x: 0, y: 0, width: view.w, height: view.h });
  return { ok, box: a, frame: f, view };
}

/** Whether `locator`'s text is one line: every client rect of a Range over it shares one top, within 1 px. */
export async function oneLine(locator) {
  return locator.evaluate((el) => {
    const range = document.createRange();
    range.selectNodeContents(el);
    const tops = [...range.getClientRects()].filter((r) => r.width > 0 && r.height > 0).map((r) => r.top);
    const first = tops[0];
    const lines = first === undefined ? 0 : new Set(tops.map((t) => Math.round((t - first) / 2))).size;
    return { ok: tops.every((t) => Math.abs(t - first) <= 1), lines, tops };
  });
}

/** Whether `child`'s box equals `frame`'s on every side, within `tol` px. */
export async function fills(child, frame, tol = 1) {
  const [c, f] = await Promise.all([child.boundingBox(), frame.boundingBox()]);
  const ok =
    c !== null &&
    f !== null &&
    Math.abs(c.x - f.x) <= tol &&
    Math.abs(c.y - f.y) <= tol &&
    Math.abs(c.x + c.width - (f.x + f.width)) <= tol &&
    Math.abs(c.y + c.height - (f.y + f.height)) <= tol;
  return { ok, child: c, frame: f };
}

/**
 * Whether `child` spans `frame`'s content box from side to side: its margin box's left and right edges
 * are the frame's inner edges (inside its border, padding and scroll bar), within `tol` px. A margin
 * kept for a drop shadow counts as spanned.
 */
export async function spans(child, frame, tol = 1) {
  const [c, f] = await Promise.all([
    child.evaluate((el) => {
      const r = el.getBoundingClientRect();
      const s = getComputedStyle(el);
      return { left: r.left - Number.parseFloat(s.marginLeft), right: r.right + Number.parseFloat(s.marginRight) };
    }),
    frame.evaluate((el) => {
      const r = el.getBoundingClientRect();
      const s = getComputedStyle(el);
      const left = r.left + el.clientLeft + Number.parseFloat(s.paddingLeft);
      return { left, right: r.left + el.clientLeft + el.clientWidth - Number.parseFloat(s.paddingRight) };
    }),
  ]);
  const ok = Math.abs(c.left - f.left) <= tol && Math.abs(c.right - f.right) <= tol;
  return { ok, child: c, frame: f };
}

/** The boxes of every element `locator` matches, with an `id` each (its index). */
async function boxes(locator) {
  const all = await locator.evaluateAll((els) => els.map((el, i) => ({ id: i, ...((r) => ({ x: r.x, y: r.y, w: r.width, h: r.height }))(el.getBoundingClientRect()) })));
  return all.filter((b) => b.w > 0 && b.h > 0);
}

/** The pairs of `locator`'s elements whose boxes intersect (touching edges do not). */
export async function noOverlap(locator) {
  const bs = await boxes(locator);
  const pairs = [];
  for (let i = 0; i < bs.length; i += 1) {
    for (let j = i + 1; j < bs.length; j += 1) {
      if (intersects(bs[i], bs[j])) pairs.push([bs[i], bs[j]]);
    }
  }
  return { ok: pairs.length === 0, pairs, count: bs.length };
}

/**
 * Whether `locator`'s elements sit on one row: each one's vertical centre lies within the first's
 * top and bottom, so controls of different heights centred on one line pass and a wrapped row fails.
 */
export async function oneRow(locator) {
  const bs = await boxes(locator);
  const first = bs[0];
  const ok = first !== undefined && bs.every((b) => b.y + b.h / 2 >= first.y - 1 && b.y + b.h / 2 <= first.y + first.h + 1);
  return { ok, boxes: bs };
}

export { plain };
