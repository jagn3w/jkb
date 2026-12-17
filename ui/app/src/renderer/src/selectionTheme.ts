//! The colours of a selection's actions (the column of buttons the Design document and the Code tab
//! draw at the right end of a selection's first line), from the app's tokens.
//
// CodeMirror's base theme paints every `.cm-tooltip` a light grey with a grey border, scoped under
// its light-theme class, so it outranks a plain stylesheet rule of the same specificity, and the app
// never tells CodeMirror it is dark. In dark mode that left light ink on a light ground. An editor
// theme is scoped under the editor's own class and mounted after the base theme, so these rules win
// in both modes; tokens.css gives each token its light and dark value. Layout stays in design.css.

import { EditorView } from "@codemirror/view";

/** The rules, kept as data so a test can read them. */
export const SELECTION_THEME_SPEC = {
  ".cm-tooltip:has(.cm-selection-actions)": {
    border: "0",
    backgroundColor: "transparent",
    color: "var(--ink)",
  },
  ".cm-selection-actions": {
    backgroundColor: "var(--bg)",
    color: "var(--ink)",
    border: "var(--hairline-width) solid var(--hairline-strong)",
  },
  ".cm-selection-actions button": {
    color: "var(--ink)",
    backgroundColor: "transparent",
  },
  ".cm-selection-actions button:hover": {
    backgroundColor: "var(--surface-hover)",
  },
  ".cm-selection-actions button[data-action='approve']": {
    color: "var(--accent-approved)",
  },
  ".cm-selection-actions button:disabled:hover": {
    backgroundColor: "transparent",
  },
  ".cm-selection-note": {
    color: "var(--ink-muted)",
  },
} as const;

/** The editor theme every editor that offers a selection's actions carries. */
export const selectionTheme = EditorView.theme(SELECTION_THEME_SPEC);
