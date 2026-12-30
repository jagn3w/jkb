import { escapeSegments, headText, type DesignLine, type DesignOutline, type DesignPart } from "@jkb/core";

import { Segments } from "../executions/Escaped";

/**
 * A line's words, with each `code`-quoted span split out in the mono font. Every piece goes through
 * `Segments`, so nothing becomes HTML and a control, bidi or invisible character is drawn apart.
 */
function Inline({ text }: { readonly text: string }): React.JSX.Element {
  const pieces = text.split(/(`[^`\n]+`)/);
  return (
    <>
      {pieces.map((p, i) =>
        p.length > 2 && p.startsWith("`") && p.endsWith("`") ? (
          <code key={i} className="design-code-span">
            <Segments segments={escapeSegments(p.slice(1, -1))} />
          </code>
        ) : p === "" ? null : (
          <Segments key={i} segments={escapeSegments(p)} />
        ),
      )}
    </>
  );
}

/** The lines of a part, fenced runs gathered into one mono block each. */
function Lines({ lines }: { readonly lines: readonly DesignLine[] }): React.JSX.Element {
  const out: React.JSX.Element[] = [];
  for (let i = 0; i < lines.length; i += 1) {
    const l = lines[i];
    if (l === undefined) continue;
    if (l.kind === "code") {
      const run: string[] = [];
      while (i < lines.length && lines[i]?.kind === "code") {
        const c = lines[i] as { readonly text: string };
        run.push(c.text);
        i += 1;
      }
      i -= 1;
      out.push(
        <pre key={i} className="design-codeblock">
          <Segments segments={escapeSegments(run.join("\n"))} />
        </pre>,
      );
    } else if (l.kind === "blank") {
      out.push(<div key={i} className="design-blank" aria-hidden="true" />);
    } else if (l.kind === "item") {
      // A hanging indent: the marker hangs in the padding, wrapped lines start under the words.
      const hang = `calc(${l.indent}ch + ${l.marker.length}ch)`;
      out.push(
        <p key={i} className="design-line design-item" style={{ paddingLeft: hang, textIndent: `-${l.marker.length}ch` }}>
          <span className="design-marker">{l.marker}</span>
          <Inline text={l.text} />
        </p>,
      );
    } else {
      out.push(
        <p key={i} className="design-line" style={l.indent > 0 ? { paddingLeft: `${l.indent}ch` } : undefined}>
          <Inline text={l.text} />
        </p>,
      );
    }
  }
  return <>{out}</>;
}

/** A part's heading words, as drawn in a fold's summary or the Contents. */
export function DesignHeading({ heading }: { readonly heading: string }): React.JSX.Element {
  return (
    <span className="design-heading-words">
      <Inline text={heading} />
    </span>
  );
}

/** One part of a design as prose: its heading (unless `heading` is false) and its lines. */
export function DesignText({ part, heading = true }: { readonly part: DesignPart; readonly heading?: boolean }): React.JSX.Element {
  return (
    <div className="design-prose">
      {heading && part.heading !== null && (
        <h4 className="design-heading">
          <Inline text={part.heading} />
        </h4>
      )}
      <Lines lines={part.lines} />
    </div>
  );
}

/** A whole outline, every part open with its heading: the words on its head line, the lead, then each part. */
export function DesignOutlineText({ outline }: { readonly outline: DesignOutline }): React.JSX.Element {
  const words = headText(outline.head);
  return (
    <>
      {words !== "" && (
        <div className="design-prose">
          <p className="design-line">
            <Inline text={words} />
          </p>
        </div>
      )}
      {outline.lead !== null && <DesignText part={outline.lead} />}
      {outline.parts.map((p, i) => (
        <DesignText key={i} part={p} />
      ))}
    </>
  );
}
