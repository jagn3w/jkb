import { useEffect, useRef } from "react";

import type { TerminalSession } from "./session";

/**
 * Where a terminal's screen is shown. The screen belongs to the session and is put in here once
 * (`TerminalSession.attach`), so it keeps its scrollback across re-renders. The view neither fits
 * nor focuses: its placement sizes it (`useBay`), and focus moves only when the person selects it
 * (`TerminalProvider`).
 */
export function TerminalView({ session }: { readonly session: TerminalSession | undefined }): React.JSX.Element {
  const ref = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const el = ref.current;
    if (el !== null && session !== undefined) session.attach(el);
  }, [session]);

  return <div ref={ref} className="terminal-view" />;
}
