//! The link morph, drawn (the Code Factory design, "Link jumps morph the shared element"): when a
//! link opens a place that shows the same task, design, span or session, a flat cyan box carrying
//! the link's text flies from the link to where that text lands, then flashes once in place.
//!
//! The box is a GHOST: a fixed overlay with `pointer-events: none`, appended to `document.body`,
//! never inside React's tree, drawn over the live page. Nothing waits for it and nothing under it is
//! frozen: any `pointerdown`, `keydown` or `wheel` ends it at once. No call site calls this module.
//! The flash at the landing is an overlay too (`.morph-block`), drawn at the landing's box and
//! following it each frame: never the landing's own attributes, which the page that owns it may
//! redraw at any moment. CodeMirror does exactly that to a span's mark: its next update strips every
//! attribute its decoration does not declare.
//! It hears clicks in the capture phase, so a surface only declares `data-morph` (a source) or
//! `data-morph-land` (a landing); every decision is `plan.ts`'s.
//!
//! The View Transitions API was measured and rejected: while one animates a click lands on `<html>`,
//! and while its update is pending rendering is frozen, which is exactly when a jump that reads first
//! (a run request's Jump reads `task.show`) needs to answer the click.

import { durationMs, flightFrames, ECHO_DELAY_MS, FLIGHT_EASING, ghostRect, isVisible, parseKeys, pickLanding, resolveMotion, type Landing, type Motion, type Rect } from "./plan";

/** What a click must be inside for its source to fly: a control that goes somewhere. Text is not one. */
const CONTROL = 'button, a[href], [role="tab"], [role="link"], [role="button"]';

/** The token fallbacks, should tokens.css not reach the page. */
const FALLBACK = { flight: 220, land: 80, wait: 400 } as const;
/** How long Reduced's landing block shows: a change of colour in place, one flash. */
const REDUCED_BLOCK_MS = 120;
/** How far past its own end a run's watchdog restores the landing, should no frame or timer come. */
const WATCHDOG_SLACK_MS = 100;

export interface MorphOptions {
  /** A flight found its landing (the `jump` sound). Not called when nothing lands. */
  readonly onLanding?: () => void;
}

export interface MorphHandle {
  /** End whatever is drawn now: ghosts removed, the landing restored. */
  finish(): void;
  /** Stop hearing clicks and input. */
  dispose(): void;
}

/** One morph from click to settled. */
interface Run {
  readonly nodes: HTMLElement[];
  readonly anims: Animation[];
  readonly timers: number[];
  /** The landing hidden while the box flies to it (`data-morph-landing`), if one is. */
  hidden: Element | undefined;
}

/**
 * Whether the page may mark `el` unseen while the box flies: not when an editor owns it. CodeMirror
 * redraws its content's attributes on any update, so a span's mark keeps showing under the box.
 */
const mayHide = (el: Element): boolean => el.closest(".cm-editor") === null;

/** `el`'s box on the viewport. */
function rectOf(el: Element): Rect {
  const r = el.getBoundingClientRect();
  return { left: r.left, top: r.top, width: r.width, height: r.height };
}

/** The boxes of `el`'s ancestors whose overflow clips it, innermost first. */
function clipsOf(el: Element): Rect[] {
  const out: Rect[] = [];
  const view = el.ownerDocument.defaultView;
  if (view === null) return out;
  for (let p = el.parentElement; p !== null && p !== el.ownerDocument.documentElement; p = p.parentElement) {
    const s = view.getComputedStyle(p);
    if (s.overflowX !== "visible" || s.overflowY !== "visible") out.push(rectOf(p));
  }
  return out;
}

/** Every landing on the page for `keys`, measured now. */
function landings(doc: Document, keys: readonly string[]): Landing<Element>[] {
  const out: Landing<Element>[] = [];
  for (const key of keys) {
    for (const el of doc.querySelectorAll(`[data-morph-land="${CSS.escape(key)}"]`)) {
      out.push({ key, ref: el, rect: rectOf(el), clips: clipsOf(el) });
    }
  }
  return out;
}

/** The element whose font a box's text is drawn in: down through a lone child holding all its text. */
function textHolder(el: Element): Element {
  let at = el;
  for (;;) {
    const kids = [...at.children].filter((c) => !(c as HTMLElement).hidden);
    const loose = [...at.childNodes].some((n) => n.nodeType === Node.TEXT_NODE && (n.textContent ?? "").trim() !== "");
    if (kids.length !== 1 || loose) return at;
    at = kids[0] as Element;
  }
}

/** A box's words: `data-morph-text`, else what it shows (hidden explanations left out), on one line. */
function wordsOf(el: Element): string {
  const said = el.getAttribute("data-morph-text") ?? (el as HTMLElement).innerText ?? el.textContent ?? "";
  return said.replace(/\s+/g, " ").trim();
}

/** The text a box carries, as a span in the box's own font. */
function textSpan(doc: Document, el: Element): { span: HTMLSpanElement; words: string; size: number } {
  const span = doc.createElement("span");
  const words = wordsOf(el);
  span.textContent = words;
  const view = doc.defaultView;
  const cs = view?.getComputedStyle(textHolder(el));
  if (cs !== undefined) {
    span.style.fontFamily = cs.fontFamily;
    span.style.fontSize = cs.fontSize;
    span.style.fontWeight = cs.fontWeight;
    span.style.letterSpacing = cs.letterSpacing;
    span.style.textTransform = cs.textTransform;
  }
  return { span, words, size: parseFloat(cs?.fontSize ?? "") || 13 };
}

/** The three `--morph-*` tokens, read now (a test may slow the flight). */
function timings(doc: Document): { flight: number; land: number; wait: number } {
  const s = doc.defaultView?.getComputedStyle(doc.documentElement);
  return {
    flight: durationMs(s?.getPropertyValue("--morph-flight"), FALLBACK.flight),
    land: durationMs(s?.getPropertyValue("--morph-land"), FALLBACK.land),
    wait: durationMs(s?.getPropertyValue("--morph-wait"), FALLBACK.wait),
  };
}

/** What motion the page is set to: `<html data-motion>`, else the OS's reduce-motion setting. */
function motionOf(doc: Document): Motion {
  const set = doc.documentElement.dataset.motion;
  if (set === "on" || set === "reduced" || set === "off") return set;
  return resolveMotion("system", doc.defaultView?.matchMedia("(prefers-reduced-motion: reduce)").matches ?? false);
}

const place = (el: HTMLElement, r: Rect): void => {
  el.style.left = `${r.left}px`;
  el.style.top = `${r.top}px`;
  el.style.width = `${r.width}px`;
  el.style.height = `${r.height}px`;
};

/** Hear clicks on sources in `doc`, and draw their morphs. Called once, from main.tsx. */
export function installMorph(doc: Document, options: MorphOptions = {}): MorphHandle {
  const view = doc.defaultView;
  if (view === null) return { finish: () => undefined, dispose: () => undefined };
  let running: Run | undefined;

  const finish = (): void => {
    const r = running;
    if (r === undefined) return;
    running = undefined;
    for (const a of r.anims) a.cancel();
    for (const n of r.nodes) n.remove();
    for (const t of r.timers) view.clearTimeout(t);
    r.hidden?.removeAttribute("data-morph-landing");
  };

  /**
   * Flash the landing for `ms`, then settle: the end of every landing. The block is an overlay at
   * the landing's box, the landing's text in it, moved each frame to where the landing is now (or,
   * should the page have redrawn it, the first element carrying its key that shows).
   */
  const block = (r: Run, target: Element, key: string, ms: number): void => {
    const el = doc.createElement("div");
    el.className = "morph-block";
    el.setAttribute("aria-hidden", "true");
    el.dataset.key = key;
    el.append(textSpan(doc, target).span);
    let at = target;
    const follow = (): void => {
      if (running !== r) return;
      if (!at.isConnected) {
        const again = doc.querySelector(`[data-morph-land="${CSS.escape(key)}"]`);
        if (again !== null) at = again;
      }
      if (at.isConnected) place(el, ghostRect(rectOf(at)));
      view.requestAnimationFrame(follow);
    };
    place(el, ghostRect(rectOf(at)));
    doc.body.append(el);
    r.nodes.push(el);
    view.requestAnimationFrame(follow);
    r.timers.push(
      view.setTimeout(() => {
        if (running === r) finish();
      }, ms),
    );
  };

  const start = (source: Element, keys: readonly string[]): void => {
    finish();
    const motion = motionOf(doc);
    if (motion === "off") return;
    // Nothing is drawn for a window no one is looking at.
    if (doc.visibilityState !== "visible" || !doc.hasFocus()) return;
    const t = timings(doc);
    const box = source.querySelector("[data-morph-box]") ?? source;
    const a = rectOf(box);
    const from = textSpan(doc, box);
    const viewport = (): Rect => ({ left: 0, top: 0, width: view.innerWidth, height: view.innerHeight });
    const before = landings(doc, keys).filter((l) => isVisible(l.rect, l.clips, viewport()));
    const run: Run = { nodes: [], anims: [], timers: [], hidden: undefined };
    running = run;

    // The lift: the box on the link at once, so a jump that reads first still answers the click.
    let ghost: HTMLElement | undefined;
    let echo: HTMLElement | undefined;
    if (motion === "on") {
      ghost = doc.createElement("div");
      ghost.className = "morph-ghost";
      ghost.setAttribute("aria-hidden", "true");
      echo = doc.createElement("div");
      echo.className = "morph-ghost echo";
      echo.setAttribute("aria-hidden", "true");
      echo.style.opacity = "0";
      ghost.append(from.span);
      place(ghost, ghostRect(a));
      place(echo, ghostRect(a));
      doc.body.append(echo, ghost);
      run.nodes.push(ghost, echo);
    }
    // Every path ends by here, even with no frame or timer to come: a landing is never left unseen.
    run.timers.push(
      view.setTimeout(() => {
        if (running === run) finish();
      }, t.wait + t.flight + t.land + WATCHDOG_SLACK_MS),
    );

    const t0 = view.performance.now();
    const look = (): void => {
      if (running !== run) return;
      const elapsed = view.performance.now() - t0;
      const found = pickLanding(keys, before, landings(doc, keys), viewport(), elapsed >= t.wait / 2);
      if (found === undefined) {
        if (elapsed < t.wait) {
          view.requestAnimationFrame(look);
          return;
        }
        // No shared element: the jump stands as it is, and the lift fades.
        if (ghost === undefined) finish();
        else {
          const out = ghost.animate([{ opacity: 1 }, { opacity: 0 }], { duration: t.land, fill: "forwards" });
          run.anims.push(out);
          out.finished.then(
            () => {
              if (running === run) finish();
            },
            () => undefined,
          );
        }
        return;
      }
      options.onLanding?.();
      const target = found.ref;
      if (motion === "reduced" || ghost === undefined || echo === undefined) {
        block(run, target, found.key, REDUCED_BLOCK_MS);
        return;
      }
      const b = found.rect;
      const to = textSpan(doc, target);
      const same = to.words === from.words;
      ghost.append(to.span);
      if (mayHide(target)) {
        run.hidden = target;
        target.setAttribute("data-morph-landing", "");
      }
      const frames = flightFrames(a, b, same, to.size / from.size);
      const timing: KeyframeAnimationOptions = { duration: t.flight, easing: FLIGHT_EASING, fill: "forwards" };
      const fly = ghost.animate(frames.ghost as Keyframe[], timing);
      run.anims.push(
        fly,
        echo.animate(frames.echo as Keyframe[], { ...timing, delay: ECHO_DELAY_MS }),
        from.span.animate(frames.from as Keyframe[], timing),
        to.span.animate(frames.to as Keyframe[], timing),
      );
      fly.finished.then(
        () => {
          if (running !== run) return;
          for (const a of run.anims) a.cancel();
          run.anims.length = 0;
          for (const n of run.nodes) n.remove();
          run.nodes.length = 0;
          run.hidden?.removeAttribute("data-morph-landing");
          run.hidden = undefined;
          block(run, target, found.key, t.land);
        },
        () => undefined,
      );
    };
    view.requestAnimationFrame(look);
  };

  const onClick = (e: MouseEvent): void => {
    const hit = e.target;
    if (!(hit instanceof Element)) return;
    const control = hit.closest(CONTROL);
    if (control === null) return;
    const source = control.closest("[data-morph]");
    if (source === null) return;
    const keys = parseKeys(source.getAttribute("data-morph"));
    if (keys.length === 0) return;
    start(source, keys);
  };
  // Input of any kind ends a morph at once: nothing waits on it.
  const onInput = (): void => finish();

  doc.addEventListener("click", onClick, { capture: true });
  for (const ev of ["pointerdown", "keydown", "wheel"] as const) doc.addEventListener(ev, onInput, { capture: true, passive: true });
  return {
    finish,
    dispose: () => {
      finish();
      doc.removeEventListener("click", onClick, { capture: true });
      for (const ev of ["pointerdown", "keydown", "wheel"] as const) doc.removeEventListener(ev, onInput, { capture: true });
    },
  };
}
