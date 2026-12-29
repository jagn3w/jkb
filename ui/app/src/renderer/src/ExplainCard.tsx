//! The app's one hover card (the shell design, "Every derived word explains itself" and "A link and
//! an explanation look different"). Rendered once, at the app's root and on the viewport
//! (`position: fixed`), so no scrolling or clipping container can cut it off and two cards never
//! overlap. It listens on the document, so every explained element — React's `Explained`, and the
//! editor's own `explainedDom` — is served the same way:
//! - the pointer resting on an explained element for `EXPLAIN_DELAY_MS` opens its text;
//! - the keyboard's focus (`:focus-visible`, never a click's) on an explained element opens its text,
//!   and on a control holding explained parts opens one card with all of their texts;
//! - pressing the pointer, Escape, a scroll, the pointer leaving the window, or the window losing the
//!   focus closes it. A click does what the control does.
//! The card itself is `aria-hidden`: a screen reader reads each element's `aria-describedby` instead.

import { useEffect, useLayoutEffect, useRef, useState } from "react";

import { EXPLAIN_DELAY_MS, explainedAt, focusText, leftWindow, placeCard, textOf } from "./hoverCard";

interface Shown {
  readonly text: string;
  readonly anchor: Element;
  /** What opened it: the pointer's card closes when the pointer leaves, the focus's when it moves on. */
  readonly by: "pointer" | "focus";
  /** Where the pointer rested, for a multi-line anchor's line (`placeCard`); none on focus. */
  readonly pointer?: { readonly x: number; readonly y: number };
}

export function ExplainCard(): React.JSX.Element {
  const [shown, setShown] = useState<Shown | undefined>(undefined);
  const [at, setAt] = useState<{ readonly left: number; readonly top: number } | undefined>(undefined);
  const card = useRef<HTMLDivElement>(null);

  useEffect(() => {
    let timer: ReturnType<typeof setTimeout> | undefined;
    let over: Element | undefined;
    let pointer: { x: number; y: number } | undefined;
    const cancel = (): void => {
      if (timer !== undefined) clearTimeout(timer);
      timer = undefined;
    };
    const close = (): void => {
      cancel();
      over = undefined;
      setShown(undefined);
    };
    const onMove = (e: PointerEvent): void => {
      pointer = { x: e.clientX, y: e.clientY };
    };
    const onOver = (e: PointerEvent): void => {
      pointer = { x: e.clientX, y: e.clientY };
      const el = explainedAt(e.target instanceof Element ? e.target : null);
      if (el === over) return;
      over = el;
      cancel();
      setShown((s) => (s?.by === "pointer" ? undefined : s));
      if (el === undefined) return;
      timer = setTimeout(() => {
        timer = undefined;
        const text = textOf(el);
        if (text !== "") setShown({ text, anchor: el, by: "pointer", ...(pointer === undefined ? {} : { pointer }) });
      }, EXPLAIN_DELAY_MS);
    };
    const onFocusIn = (e: FocusEvent): void => {
      const t = e.target;
      if (!(t instanceof Element) || !t.matches(":focus-visible")) return;
      const text = focusText(t);
      cancel();
      setShown(text === undefined ? undefined : { text, anchor: t, by: "focus" });
    };
    const onFocusOut = (): void => setShown((s) => (s?.by === "focus" ? undefined : s));
    const onOut = (e: PointerEvent): void => {
      if (leftWindow(e)) close();
    };
    const onKey = (e: KeyboardEvent): void => {
      if (e.key === "Escape") close();
    };
    document.addEventListener("pointerover", onOver);
    document.addEventListener("pointermove", onMove, { passive: true });
    document.addEventListener("pointerout", onOut);
    document.addEventListener("pointerdown", close, true);
    document.addEventListener("scroll", close, true);
    document.addEventListener("focusin", onFocusIn);
    document.addEventListener("focusout", onFocusOut);
    document.addEventListener("keydown", onKey);
    window.addEventListener("blur", close);
    return () => {
      cancel();
      document.removeEventListener("pointerover", onOver);
      document.removeEventListener("pointermove", onMove);
      document.removeEventListener("pointerout", onOut);
      document.removeEventListener("pointerdown", close, true);
      document.removeEventListener("scroll", close, true);
      document.removeEventListener("focusin", onFocusIn);
      document.removeEventListener("focusout", onFocusOut);
      document.removeEventListener("keydown", onKey);
      window.removeEventListener("blur", close);
    };
  }, []);

  // Placed once it is drawn, from its own size: under what it explains, flipped and kept in the window.
  useLayoutEffect(() => {
    if (shown === undefined || card.current === null) {
      setAt(undefined);
      return;
    }
    const size = card.current.getBoundingClientRect();
    // The anchor's line boxes: a wrapped inline element is stood by the line under the pointer.
    const lines = Array.from(shown.anchor.getClientRects());
    setAt(
      placeCard(shown.anchor.getBoundingClientRect(), size, { width: window.innerWidth, height: window.innerHeight }, {
        lines,
        ...(shown.pointer === undefined ? {} : { pointer: shown.pointer }),
      }),
    );
  }, [shown]);

  return (
    <div
      ref={card}
      className="explain-card"
      aria-hidden="true"
      hidden={shown === undefined}
      data-placed={at !== undefined || undefined}
      style={at === undefined ? undefined : { left: at.left, top: at.top }}
    >
      {shown?.text}
    </div>
  );
}
