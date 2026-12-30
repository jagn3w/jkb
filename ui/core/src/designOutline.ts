//! One outline of a Design section's text (the Sessions design, "A design waiting on you"): the text
//! before its first heading, then each headed part in order, with its open questions and its
//! "Operator decisions:" tail named. The design tab draws its summary card and its folds from it, and
//! the Decisions page its approvals.
//
// NOTHING IS LOST: the section's `Design…:` heading line (`head`), then `lead.source`, then each
// part's `source`, concatenated, are the text exactly. Nothing is dropped, reordered or reflowed, and
// each line keeps its own break, because an approval names the digest of the whole text: folding
// changes what is drawn, never what was read. A wrong heading only adds a fold.
//
// Where "Operator decisions:" starts is not found again here: it is the suffix jkb's
// `approvals::operator_decisions` already cut (`decisions_text`), so there is one rule for it.

/** One line of a part, as drawn. */
export type DesignLine =
  | { readonly kind: "text"; readonly text: string; readonly indent: number }
  /** A list item: `- `, `* `, `+ `, `1. `, `1) `, `a. `. */
  | { readonly kind: "item"; readonly marker: string; readonly text: string; readonly indent: number }
  /** A line inside a ``` fence, verbatim. The fence lines themselves are kept in `source` only. */
  | { readonly kind: "code"; readonly text: string }
  | { readonly kind: "blank" };

/** A run of the text: before the first heading, or from one heading to the next. */
export interface DesignPart {
  /** The heading's words (`SUMMARY`, `1. THE PUSH`, `Rejected`, `Open questions`); null for the lead. */
  readonly heading: string | null;
  /** The part's exact characters, its heading line included. */
  readonly source: string;
  /** Its lines; a heading line's words after the heading are the first text line. */
  readonly lines: readonly DesignLine[];
}

export interface DesignOutline {
  /** The `Design…:` heading line, with its line break; empty when the text does not start with one. */
  readonly head: string;
  /** The text before the first heading; null when there is none. */
  readonly lead: DesignPart | null;
  /** Every headed part, in order, the questions and the decisions included. */
  readonly parts: readonly DesignPart[];
  /** The last part whose heading reads `Open questions…` (a `N. ` before it allowed). */
  readonly questions: DesignPart | null;
  /** The "Operator decisions:" tail: exactly `decisionsText`, never found again; the last part. */
  readonly decisions: DesignPart | null;
}

/** The text after a `Design…:` heading line's heading: `Design: <text>` or `Design (…): <text>`. */
export function headText(head: string): string {
  const line = head.replace(/\r?\n$/, "");
  if (line.startsWith("Design:")) return line.slice("Design:".length).trim();
  const at = line.indexOf("):");
  return at < 0 ? "" : line.slice(at + 2).trim();
}

const DESIGN_HEAD = /^Design[:( ]/;
const FENCE = /^\s*```/;
const ITEM = /^(\s*)([-*+]|\d+[.)]|[a-z][.)])\s+(.*)$/;
const H1 = /^#{1,6}\s+\S/;
const H3 = /^[A-Z][^.!?]{0,78}:$/;
const UPPER_RUN = /^(\d+[.)]\s+)?([A-Z0-9 ',/&:-]+)/;
const QUESTIONS = /^open questions\b/i;
const NUMBERED = /^\d+[.)]\s+/;
const NUMBERED_CODE = /^\d+[.)]\s+`[^`]+`/;

/** A line without its break. */
const bare = (line: string): string => line.replace(/\r?\n$/, "");
const blank = (line: string): boolean => bare(line).trim() === "";

/** The words after a heading that ends at `after`: the line's end, ". ", ":" or " ("; else undefined. */
function restAfter(after: string): string | undefined {
  if (after === "" || after === ".") return "";
  if (after.startsWith(". ")) return after.slice(2).trim();
  if (after.startsWith(":")) return after.slice(1).trim();
  if (after.startsWith(" (")) return after.slice(1).trim();
  return undefined;
}

/**
 * H2's upper-case lead: the heading and the words after it, or undefined. A numbered section whose
 * title is one code span ("5. `scripts/scrub-scan.sh` (kept…)") heads a part the same way, as the
 * numbered sections around it do.
 */
function upperLead(line: string): { readonly heading: string; readonly rest: string } | undefined {
  const coded = NUMBERED_CODE.exec(line);
  if (coded !== null) {
    const rest = restAfter(line.slice(coded[0].length));
    if (rest !== undefined) return { heading: coded[0], rest };
  }
  const m = UPPER_RUN.exec(line);
  if (m === null) return undefined;
  const prefix = m[1] ?? "";
  const run = m[2] ?? "";
  // The longest run that ends where a heading may.
  for (let k = run.length; k > 0; k -= 1) {
    const words = run.slice(0, k);
    if (!/^[A-Z]/.test(words) || words !== words.trimEnd()) continue;
    if ((words.match(/[A-Z]/g) ?? []).length < 4) break;
    const rest = restAfter(line.slice(prefix.length + k));
    if (rest === undefined) continue;
    return { heading: (prefix + words).replace(/[\s:]+$/, ""), rest };
  }
  return undefined;
}

/**
 * Whether line `i` of `lines` (each with its break) heads a part, and its heading and the words after
 * it. H1 a Markdown heading; H2 an upper-case lead; H3 a label line ending in ":"; H4 a bare title of
 * at most five words between a blank line (or the start) and a non-blank one.
 */
function headingAt(lines: readonly string[], i: number): { readonly heading: string; readonly rest: string } | undefined {
  const line = bare(lines[i] ?? "");
  if (H1.test(line)) return { heading: line.replace(/^#+\s+/, "").trim(), rest: "" };
  if (line !== line.trimStart()) return undefined;
  const upper = upperLead(line);
  if (upper !== undefined) return upper;
  if (H3.test(line)) return { heading: line.slice(0, -1), rest: "" };
  const next = lines[i + 1];
  const title =
    /^[A-Z]/.test(line) &&
    line === line.trim() &&
    line.split(/\s+/).length <= 5 &&
    !/[.!?:;,]$/.test(line) &&
    !line.includes(":") &&
    !line.includes("`") &&
    !ITEM.test(line) &&
    (i === 0 || blank(lines[i - 1] ?? "")) &&
    next !== undefined &&
    !blank(next);
  return title ? { heading: line, rest: "" } : undefined;
}

/** One line (not a fence line) as drawn. */
function lineOf(line: string, inFence: boolean): DesignLine {
  const text = bare(line);
  if (inFence) return { kind: "code", text };
  if (text.trim() === "") return { kind: "blank" };
  const item = ITEM.exec(text);
  if (item !== null) return { kind: "item", marker: `${item[2] ?? ""} `, text: item[3] ?? "", indent: (item[1] ?? "").length };
  const body = text.trimStart();
  return { kind: "text", text: body, indent: text.length - body.length };
}

/** The drawn lines of `lines`; when `rest` is given the first line is a heading's, and only `rest`, its words after the heading, is drawn of it. */
function linesOf(lines: readonly string[], rest: string | undefined): DesignLine[] {
  const out: DesignLine[] = [];
  let fence = false;
  lines.forEach((line, i) => {
    if (i === 0 && rest !== undefined) {
      if (rest !== "") out.push({ kind: "text", text: rest, indent: 0 });
      return;
    }
    if (FENCE.test(line)) {
      fence = !fence;
      return;
    }
    out.push(lineOf(line, fence));
  });
  return out;
}

/** `text` split after each line break, every character kept. */
const splitLines = (text: string): string[] => (text === "" ? [] : (text.match(/[^\n]*\n|[^\n]+$/g) ?? []));

/** A text with no headings in it, as one part: an approval's decisions, say. */
export function designPart(text: string, heading: string | null = null): DesignPart {
  return { heading, source: text, lines: linesOf(splitLines(text), undefined) };
}

/** The outline of Design section `text`, its "Operator decisions:" tail being `decisionsText`. */
export function designOutline(text: string, decisionsText: string | null): DesignOutline {
  const firstBreak = text.indexOf("\n");
  const firstLine = firstBreak < 0 ? text : text.slice(0, firstBreak + 1);
  const head = DESIGN_HEAD.test(firstLine) ? firstLine : "";
  const body = text.slice(head.length);
  // The decisions tail: jkb's cut, when it is a suffix starting a line of the body.
  let cut = body.length;
  let decisions: DesignPart | null = null;
  if (decisionsText !== null && decisionsText !== "" && body.endsWith(decisionsText)) {
    const at = body.length - decisionsText.length;
    if (at === 0 || body[at - 1] === "\n") {
      cut = at;
      const lines = splitLines(decisionsText);
      const first = bare(lines[0] ?? "").trim();
      const label = /^Operator decisions:/.exec(first);
      decisions = {
        heading: "Operator decisions",
        source: decisionsText,
        lines: linesOf(lines, label === null ? undefined : first.slice(label[0].length).trim()),
      };
    }
  }
  const lines = splitLines(body.slice(0, cut));
  // Where each part starts, skipping fenced lines.
  const starts: { readonly at: number; readonly heading: string; readonly rest: string }[] = [];
  let fence = false;
  lines.forEach((line, i) => {
    if (FENCE.test(line)) {
      fence = !fence;
      return;
    }
    if (fence) return;
    const h = headingAt(lines, i);
    if (h !== undefined) starts.push({ at: i, ...h });
  });
  const firstAt = starts[0]?.at ?? lines.length;
  const leadLines = lines.slice(0, firstAt);
  const lead: DesignPart | null = leadLines.length === 0 ? null : { heading: null, source: leadLines.join(""), lines: linesOf(leadLines, undefined) };
  const parts: DesignPart[] = starts.map((s, n) => {
    const own = lines.slice(s.at, starts[n + 1]?.at ?? lines.length);
    return { heading: s.heading, source: own.join(""), lines: linesOf(own, s.rest) };
  });
  const questions = [...parts].reverse().find((p) => p.heading !== null && QUESTIONS.test(p.heading.replace(NUMBERED, ""))) ?? null;
  if (decisions !== null) parts.push(decisions);
  return { head, lead, parts, questions, decisions };
}

/** How many lines a part's source holds. */
export function partLineCount(part: DesignPart): number {
  return splitLines(part.source).length;
}
