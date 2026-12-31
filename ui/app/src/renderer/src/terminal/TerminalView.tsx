import { useEffect, useRef } from "react";

import type { TerminalSession } from "./session";
import { TerminalFind } from "./TerminalChrome";

/**
 * Where a terminal's screen is shown. The screen belongs to the session and is put in here once
 * (`TerminalSession.attach`), so it keeps its scrollback across re-renders. The view neither fits
 * nor focuses: its placement sizes it (`useBay`), and focus moves only when the person selects it
 * (`TerminalProvider`). Its find row is drawn over it, never beside it, so opening it never
 * resizes the terminal (`TerminalFind`).
 */
export function TerminalView({ session }: { readonly session: TerminalSession | undefined }): React.JSX.Element {
  const ref = useRef<HTMLDivElement>(null);
  const frame = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const el = ref.current;
    if (el !== null && session !== undefined) session.attach(el);
  }, [session]);

  return (
    <div ref={frame} className="terminal-frame">
      <div ref={ref} className="terminal-view" />
      {session !== undefined && <TerminalFind session={session} frame={frame} />}
    </div>
  );
}
