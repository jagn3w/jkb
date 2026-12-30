//! The Document pane's CodeMirror extensions (D53.4–5): Markdown shown as live preview, the span
//! states drawn over the text, and *Discuss* offered on a selection.
//
// The text is the design's one `Y.Text`, bound by `y-codemirror.next` (see `DocumentEditor.tsx`);
// everything here only decorates it. Decorations never change the text: hiding a heading's `#` is a
// replace decoration, not an edit, so what Claude reads with `jkb design cat` is what is typed.

import { markdown, markdownLanguage } from "@codemirror/lang-markdown";
import { ensureSyntaxTree, syntaxTree } from "@codemirror/language";
import {
  EditorState as State,
  RangeSetBuilder,
  StateEffect,
  StateField,
  type ChangeDesc,
  type EditorState,
  type Extension,
  type Range,
} from "@codemirror/state";
import {
  Decoration,
  EditorView,
  GutterMarker,
  ViewPlugin,
  WidgetType,
  gutter,
  showTooltip,
  type DecorationSet,
  type Tooltip,
  type ViewUpdate,
} from "@codemirror/view";

import { SPAN_STATES, type SpanState, type StateMap } from "@jkb/core";

import { EXPLAIN } from "../explain";
import { explainedDom } from "../explainedDom";
import { ASK_GLYPH } from "../ask/ask";
import { APPROVE_BUSY } from "./approve";
import { selectionTheme } from "../selectionTheme";

// ---- live preview -----------------------------------------------------------------------------

/** Markup hidden on lines the cursor is not on, so the line reads as rendered text. */
const MARKS_HIDDEN_AWAY = new Set(["HeaderMark", "EmphasisMark", "StrikethroughMark", "QuoteMark"]);

const INLINE_CLASS: Record<string, string> = {
  Emphasis: "cm-md-em",
  StrongEmphasis: "cm-md-strong",
  Strikethrough: "cm-md-strike",
  InlineCode: "cm-md-code",
  Link: "cm-md-link",
  URL: "cm-md-url",
  LinkMark: "cm-md-mark",
  ListMark: "cm-md-listmark",
};

const hide = Decoration.replace({});

/** The line numbers any selection range touches: there, markup stays visible to be edited. */
function activeLines(state: EditorState): Set<number> {
  const lines = new Set<number>();
  for (const r of state.selection.ranges) {
    const first = state.doc.lineAt(r.from).number;
    const last = state.doc.lineAt(r.to).number;
    for (let n = first; n <= last; n++) lines.add(n);
  }
  return lines;
}

function previewDecorations(view: EditorView, focused: boolean): DecorationSet {
  const { state } = view;
  return previewOf(state, syntaxTree(state), view.visibleRanges, focused ? activeLines(state) : new Set<number>());
}

/** The preview's decorations from `tree` over `ranges` of `state`, with markup left visible on the `active` lines. */
function previewOf(
  state: EditorState,
  tree: ReturnType<typeof syntaxTree>,
  ranges: readonly { readonly from: number; readonly to: number }[],
  active: Set<number>,
): DecorationSet {
  const out: Range<Decoration>[] = [];
  const lineClass = (from: number, to: number, cls: string): void => {
    for (let pos = from; pos <= to; ) {
      const line = state.doc.lineAt(pos);
      out.push(Decoration.line({ class: cls }).range(line.from));
      pos = line.to + 1;
    }
  };
  for (const { from, to } of ranges) {
    tree.iterate({
      from,
      to,
      enter: (node) => {
        const name = node.name;
        const heading = /^(?:ATX|Setext)Heading([1-6])$/.exec(name);
        if (heading !== null) {
          lineClass(node.from, node.to, `cm-md-h${heading[1]}`);
          return;
        }
        switch (name) {
          case "FencedCode":
          case "CodeBlock":
            lineClass(node.from, node.to, "cm-md-codeblock");
            return;
          case "Table":
            // A table's rows are held to the editor's width, never to the reading measure.
            lineClass(node.from, node.to, "cm-md-table");
            break;
          case "Blockquote":
            lineClass(node.from, node.to, "cm-md-quote");
            return;
          case "HorizontalRule":
            lineClass(node.from, node.to, "cm-md-hr");
            return;
          case "CodeMark":
            // A fence's backticks stay, muted; an inline code span's are hidden away from the cursor.
            if (node.node.parent?.name !== "InlineCode") {
              out.push(Decoration.mark({ class: "cm-md-mark" }).range(node.from, node.to));
              return;
            }
            break;
          default:
            break;
        }
        const cls = INLINE_CLASS[name];
        if (cls !== undefined && node.to > node.from) out.push(Decoration.mark({ class: cls }).range(node.from, node.to));
        if ((MARKS_HIDDEN_AWAY.has(name) || name === "CodeMark") && node.to > node.from) {
          const line = state.doc.lineAt(node.from);
          if (active.has(line.number)) return;
          // A heading's or quote's marker takes the space after it with it.
          const trailing = (name === "HeaderMark" || name === "QuoteMark") && state.doc.sliceString(node.to, node.to + 1) === " " ? 1 : 0;
          const end = Math.min(node.to + trailing, line.to);
          if (end > node.from) out.push(hide.range(node.from, end));
        }
      },
    });
  }
  return Decoration.set(out, true);
}

/**
 * The line classes the preview gives each line of `doc`, read as the editor reads Markdown, with the
 * whole text in view and no cursor: for a test, without a window. Index `n` is line `n + 1`.
 */
export function lineClassesOf(doc: string): string[][] {
  const state = State.create({ doc, extensions: [markdown({ base: markdownLanguage })] });
  // The whole tree, however long a loaded machine takes: the state's own is only what its first parse
  // reached in its short time slice.
  const tree = ensureSyntaxTree(state, state.doc.length, Number.POSITIVE_INFINITY) ?? syntaxTree(state);
  const out: string[][] = Array.from({ length: state.doc.lines }, () => []);
  for (const it = previewOf(state, tree, [{ from: 0, to: state.doc.length }], new Set()).iter(); it.value !== null; it.next()) {
    // A line decoration is the only one drawn at a point with a class: marks and hidden markup span text.
    const cls: unknown = it.value.spec.class;
    if (it.from === it.to && typeof cls === "string") out[state.doc.lineAt(it.from).number - 1]?.push(cls);
  }
  return out;
}

// ---- prose: a hard-wrapped paragraph reads as one --------------------------------------------

/**
 * The newlines a paragraph wraps at (a "soft" break): each one strictly inside a Markdown `Paragraph`,
 * not ending a line with a hard break (two spaces or a backslash). A blank line, a list item, a
 * heading, a quote's own lines, a table row and anything in a code block are never inside one
 * paragraph with the line before, so they break as before. Offsets of the `\n` characters, in order.
 *
 * A rendering rule, never an edit: the text, its CRDT positions, its spans and its export are what
 * they were (the Design tab prose decision: a reflow migration would demote every approved span).
 */
export function softBreaks(state: EditorState): number[] {
  const tree = ensureSyntaxTree(state, state.doc.length, 200) ?? syntaxTree(state);
  const out: number[] = [];
  const text = state.doc;
  tree.iterate({
    enter: (node) => {
      if (node.name !== "Paragraph") return;
      const hard = new Set<number>();
      node.node.cursor().iterate((c) => {
        if (c.name === "HardBreak") hard.add(c.to);
      });
      for (let line = text.lineAt(node.from); line.to < node.to; line = text.line(line.number + 1)) {
        // The newline at `line.to`; a hard break ends just after it, or at it.
        if (!hard.has(line.to + 1) && !hard.has(line.to) && text.sliceString(line.to - 1, line.to) !== "\\") out.push(line.to);
      }
      return false;
    },
  });
  return out;
}

/** The soft breaks of `doc` as the editor reads Markdown: for a test, without a window. */
export function softBreaksOf(doc: string): number[] {
  return softBreaks(State.create({ doc, extensions: [markdown({ base: markdownLanguage })] }));
}

/**
 * What the prose rule gives the editor for `doc`, read the way a view reads it: the atomic ranges a
 * cursor steps over in one move, and the text a selection of all of it copies. For a test.
 */
export function proseOf(doc: string): { readonly atomic: readonly (readonly [number, number])[]; readonly copied: string } {
  const state = State.create({ doc, extensions: [markdown({ base: markdownLanguage }), prose] });
  const atomic: [number, number][] = [];
  for (const get of state.facet(EditorView.atomicRanges)) {
    for (const it = get({ state } as EditorView).iter(); it.value !== null; it.next()) atomic.push([it.from, it.to]);
  }
  return { atomic, copied: state.sliceDoc(0, state.doc.length) };
}

/** A soft break drawn as the space a reader sees there. */
class SoftSpace extends WidgetType {
  override eq(): boolean {
    return true;
  }
  override toDOM(): HTMLElement {
    const el = document.createElement("span");
    el.className = "cm-soft-break";
    el.textContent = " ";
    return el;
  }
}
const SOFT_SPACE = Decoration.replace({ widget: new SoftSpace() });

function softDecorations(state: EditorState): DecorationSet {
  return Decoration.set(softBreaks(state).map((at) => SOFT_SPACE.range(at, at + 1)));
}

/** The soft breaks drawn as spaces: a state field, as a decoration replacing a line break must be. */
const softField = StateField.define<DecorationSet>({
  create: softDecorations,
  update: (was, tr) => (tr.docChanged || syntaxTree(tr.startState) !== syntaxTree(tr.state) ? softDecorations(tr.state) : was),
  provide: (f) => [EditorView.decorations.from(f), EditorView.atomicRanges.of((view) => view.state.field(f))],
});

/**
 * A hard-wrapped paragraph shown as one visual paragraph: each soft break drawn as a space, and one
 * cursor step (atomic), while the stored text keeps its newline — selection and copy return it.
 */
export const prose: Extension = softField;

/**
 * Prose in the UI's proportional font. CodeMirror's base theme sets `.cm-scroller` to the generic
 * `monospace` at line-height 1.4, on a child of `.cm-editor`, so a font set on `.cm-editor` never
 * reaches a line; and the base theme is mounted after the app's stylesheet, so a plain rule of equal
 * specificity can still lose. An editor theme always outranks the base theme, so the scroller's font
 * lives here; design.css keeps sizes and colours. Code spans and fenced blocks set `--font-mono` on
 * themselves (`.cm-md-code`, `.cm-md-codeblock`), so code stays monospace. Kept as data so a test can
 * read it.
 */
export const PROSE_THEME_SPEC = {
  ".cm-scroller": {
    fontFamily: "var(--font-ui)",
    lineHeight: "1.65",
  },
} as const;

/** The editor theme that sets the Document pane's prose font: part of `livePreview`. */
export const proseTheme: Extension = EditorView.theme(PROSE_THEME_SPEC);

/** Headings, emphasis, code, quotes and lists drawn in place (Notion-like), markup shown only where edited. */
export const livePreview: Extension = [
  markdown({ base: markdownLanguage }),
  EditorView.lineWrapping,
  proseTheme,
  prose,
  ViewPlugin.fromClass(
    class {
      decorations: DecorationSet;
      constructor(view: EditorView) {
        this.decorations = previewDecorations(view, view.hasFocus);
      }
      update(u: ViewUpdate): void {
        if (u.docChanged || u.viewportChanged || u.selectionSet || u.focusChanged || syntaxTree(u.startState) !== syntaxTree(u.state)) {
          this.decorations = previewDecorations(u.view, u.view.hasFocus);
        }
      }
    },
    { decorations: (v) => v.decorations },
  ),
];

// ---- span states ------------------------------------------------------------------------------

/** Replace the drawn span states with `design.cat`'s, already checked to describe this text. */
export const setStateMap = StateEffect.define<StateMap>();

/** How far along each state is: a line is marked with its least advanced. */
const RANK: Record<SpanState, number> = { PROPOSED: 0, APPROVED: 1, STAGED: 2, IMPLEMENTED: 3 };

/**
 * The states the document marks, in the text and in the margin, and so the ones the legend lists.
 * Finished (IMPLEMENTED) text is drawn as plain prose: only what is left to do is marked. Its runs
 * still carry their state, so a line mixing it with unfinished text shows the unfinished bar.
 */
export const MARKED_STATES: readonly SpanState[] = SPAN_STATES.filter((s) => s !== "IMPLEMENTED");

const isMarked = (state: SpanState): boolean => MARKED_STATES.includes(state);

const stateClass = (state: SpanState): string => `cm-state cm-state-${state.toLowerCase()}`;

/** Exported for the tests. */
export const MARKS: Record<SpanState, { inSpan: Decoration; free: Decoration }> = Object.fromEntries(
  SPAN_STATES.map((s) => [
    s,
    {
      inSpan: Decoration.mark({ class: isMarked(s) ? `${stateClass(s)} cm-state-span` : stateClass(s), attributes: { "data-state": s }, state: s }),
      free: Decoration.mark({ class: stateClass(s), attributes: { "data-state": s }, state: s }),
    },
  ]),
) as Record<SpanState, { inSpan: Decoration; free: Decoration }>;

/**
 * A span's run, carrying the span's uid as its `data-morph-land`: where a Jump to the passage lands
 * (the link morph). The same look as `MARKS[state].inSpan`.
 */
function spanMark(state: SpanState, span: string): Decoration {
  const spec = MARKS[state].inSpan.spec as { class: string; attributes: Record<string, string> };
  return Decoration.mark({ class: spec.class, attributes: { ...spec.attributes, "data-morph-land": span }, state });
}

class RemovedWords extends WidgetType {
  constructor(readonly text: string) {
    super();
  }
  override eq(other: RemovedWords): boolean {
    return other.text === this.text;
  }
  toDOM(): HTMLElement {
    const el = document.createElement("span");
    el.className = "cm-state-removed";
    el.textContent = this.text;
    return explainedDom(el, EXPLAIN.design.removed);
  }
  override ignoreEvent(): boolean {
    return true;
  }
}

interface Drawn {
  readonly marks: DecorationSet;
  readonly removed: DecorationSet;
}

function draw(map: StateMap, length: number): Drawn {
  const marks = new RangeSetBuilder<Decoration>();
  for (const run of map.runs) {
    const to = Math.min(run.to, length);
    if (to <= run.from) continue;
    const kind = MARKS[run.state];
    marks.add(run.from, to, run.span === undefined ? kind.free : spanMark(run.state, run.span));
  }
  const removed = new RangeSetBuilder<Decoration>();
  for (const r of map.removed) {
    if (r.at > length) continue;
    removed.add(r.at, r.at, Decoration.widget({ widget: new RemovedWords(r.text), side: 1 }));
  }
  return { marks: marks.finish(), removed: removed.finish() };
}

/**
 * The drawn states moved through `changes`, between two `design.cat` answers. A mark maps over text
 * inserted strictly inside it — CodeMirror widens a range around an insertion — which would tint new
 * words with the state of the words around them. New words are PROPOSED (D53.5), so every inserted
 * range is cut out of the marks it landed in and drawn PROPOSED, as text no span covers, until the
 * next answer redraws.
 */
export function mapStates(marks: DecorationSet, changes: ChangeDesc): DecorationSet {
  const mapped = marks.map(changes);
  const inserted: (readonly [number, number])[] = [];
  changes.iterChangedRanges((_fromA, _toA, fromB, toB) => {
    if (toB > fromB) inserted.push([fromB, toB]);
  });
  if (inserted.length === 0) return mapped;
  const out: Range<Decoration>[] = [];
  for (const it = mapped.iter(); it.value !== null; it.next()) {
    let from = it.from;
    for (const [a, b] of inserted) {
      if (b <= from || a >= it.to) continue;
      if (a > from) out.push(it.value.range(from, a));
      from = b;
    }
    if (it.to > from) out.push(it.value.range(from, it.to));
  }
  for (const [a, b] of inserted) out.push(MARKS.PROPOSED.free.range(a, b));
  return Decoration.set(out, true);
}

const drawnStates = StateField.define<Drawn>({
  create: () => ({ marks: Decoration.none, removed: Decoration.none }),
  update(value, tr) {
    for (const e of tr.effects) {
      if (e.is(setStateMap)) return draw(e.value, tr.newDoc.length);
    }
    // Between answers, the drawing moves with the text, and what is typed reads PROPOSED.
    return tr.docChanged ? { marks: mapStates(value.marks, tr.changes), removed: value.removed.map(tr.changes) } : value;
  },
  provide: (f) => [
    EditorView.decorations.from(f, (d) => d.marks),
    EditorView.decorations.from(f, (d) => d.removed),
  ],
});

class StateMarker extends GutterMarker {
  constructor(readonly state: SpanState) {
    super();
  }
  override eq(other: StateMarker): boolean {
    return other.state === this.state;
  }
  override toDOM(): Node {
    const el = document.createElement("span");
    el.className = `cm-state-bar cm-state-bar-${this.state.toLowerCase()}`;
    return explainedDom(el, EXPLAIN.design.spanState[this.state], true);
  }
}

const BARS: Partial<Record<SpanState, StateMarker>> = Object.fromEntries(MARKED_STATES.map((s) => [s, new StateMarker(s)]));

/** The margin's marker for a line in `state`: none for a line with no text, or one all finished. */
export function lineMarkerFor(state: SpanState | undefined): GutterMarker | null {
  return state === undefined ? null : (BARS[state] ?? null);
}

/** The least advanced state of the text on the line from `from` to `to`, if the line has text. */
export function lineState(marks: DecorationSet, from: number, to: number): SpanState | undefined {
  let least: SpanState | undefined;
  marks.between(from, to, (f, t, deco) => {
    // A run that only touches the line — ending at its start or starting at its end — is the
    // neighbouring line's.
    if ((t <= from && f < from) || (f >= to && to > from)) return;
    const s = (deco.spec as { state?: SpanState }).state;
    if (s !== undefined && (least === undefined || RANK[s] < RANK[least])) least = s;
  });
  return least;
}

/**
 * The span states: underlined text inside unfinished spans, and a bar per line in the margin in
 * the line's state, unless the line is all finished.
 */
export const spanStates: Extension = [
  drawnStates,
  gutter({
    class: "cm-state-gutter",
    lineMarker(view, line) {
      return lineMarkerFor(lineState(view.state.field(drawnStates).marks, line.from, line.to));
    },
    lineMarkerChange: (u) => u.docChanged || u.transactions.some((t) => t.effects.some((e) => e.is(setStateMap))),
  }),
];

// ---- Discuss ----------------------------------------------------------------------------------

/** What a selection offers, beside it: each action gets the selection as UTF-16 offsets. */
export interface SelectionActions {
  readonly comment: (from: number, to: number) => void;
  /** Always shown; disabled while `approveBlocked` says why it cannot be pressed. */
  readonly approve: (from: number, to: number) => void;
  /**
   * Why Approve cannot be pressed now — the caller is not the operator, or an action on this design
   * is still being sent — said under the actions while it is disabled. `undefined` when it can.
   */
  readonly approveBlocked?: string | undefined;
  readonly discuss: (from: number, to: number) => void;
  /** *Ask a session…*: the selection, with a question, to a running Claude session or a new one. */
  readonly ask: (from: number, to: number) => void;
}

/** Redraw the selection's actions: dispatched when what they read (`approveBlocked`) changed. */
export const refreshActions = StateEffect.define<null>();

type Action = "comment" | "approve" | "discuss" | "ask";

/** Each action's glyph and its word: a button says what it does on its face, never in a hover. */
const ICONS: Record<Action, { readonly glyph: string; readonly word: string }> = {
  comment: { glyph: "💬", word: "Comment" },
  approve: { glyph: "✓", word: "Approve" },
  discuss: { glyph: "✦", word: "Discuss" },
  ask: { glyph: ASK_GLYPH, word: "Ask a session…" },
};

/**
 * The selection's actions (operator feedback, 2026-10-11): a short column of icons at the right end
 * of the selection's first line, like Google Docs — *Comment*, *Approve* (the operator's) and
 * *Discuss*, which used to be a button floating over the selection, then *Ask a session…* (the Code
 * tab design, "Ask a session about a selection"). Not offered while `enabled()`
 * is false — before the design has loaded, and once its session has stopped. Approve is shown to
 * everyone, disabled with the reason said under the actions while `approveBlocked` says why; a
 * [`refreshActions`] effect redraws it when that changes.
 */
export function selectionActions(actions: () => SelectionActions, enabled: () => boolean = () => true): Extension {
  const tooltip = (state: EditorState): Tooltip | null => {
    const sel = state.selection.main;
    if (sel.empty || !enabled()) return null;
    return {
      pos: state.doc.lineAt(sel.from).to,
      above: false,
      create: () => {
        const dom = document.createElement("div");
        dom.className = "cm-selection-actions";
        const now = actions();
        for (const key of ["comment", "approve", "discuss", "ask"] as const) {
          const run = now[key];
          const blocked = key === "approve" ? now.approveBlocked : undefined;
          const button = document.createElement("button");
          button.type = "button";
          button.dataset["action"] = key;
          button.textContent = `${ICONS[key].glyph} ${ICONS[key].word}`;
          button.setAttribute("aria-description", EXPLAIN.design.selection[key]);
          if (blocked !== undefined) {
            button.disabled = true;
            button.setAttribute("aria-disabled", "true");
            const busy = blocked === APPROVE_BUSY;
            button.dataset["blocked"] = busy ? "busy" : "caller";
            if (busy) button.setAttribute("aria-busy", "true");
          }
          // Keep the selection: a press on the button must not move the cursor first.
          button.addEventListener("mousedown", (e) => e.preventDefault());
          button.addEventListener("click", () => {
            if (blocked === undefined) run(sel.from, sel.to);
          });
          dom.appendChild(button);
          // Why Approve cannot be pressed, said where it is seen; a send in flight says nothing.
          if (blocked !== undefined && blocked !== APPROVE_BUSY) {
            const note = document.createElement("p");
            note.className = "cm-selection-note";
            note.textContent = blocked;
            dom.appendChild(note);
          }
        }
        return { dom };
      },
    };
  };
  const field = StateField.define<Tooltip | null>({
    create: tooltip,
    // Re-read on a reconfigure too: that is how the pane says the session stopped or loaded.
    update: (value, tr) =>
      tr.docChanged || tr.selection !== undefined || tr.reconfigured || tr.effects.some((e) => e.is(refreshActions))
        ? tooltip(tr.state)
        : value,
    provide: (f) => showTooltip.from(f),
  });
  // The actions' colours come with them, so they read in light and dark alike.
  return [field, selectionTheme];
}
