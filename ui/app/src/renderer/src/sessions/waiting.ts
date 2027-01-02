//! Every design waiting on you, in any session or none (`workflow.waiting`), as the rail's Read &
//! decide lists it. Read when the hook mounts and again each time `card` (the shown session's
//! summary, re-read on its own triggers) or `feed` (the exec feed's version) moves, never on a timer
//! of its own, and not at all while `active` is false (the Sessions tab is hidden): one read in
//! flight, a trigger meanwhile joining the next one.

import { useEffect, useRef, useState } from "react";

import { decodeWaiting, waitingOp, type WaitingDesign } from "@jkb/core";

const op = (request: Parameters<typeof window.jkb.op>[0]) => window.jkb.op(request);

/** What the read holds: the designs, `undefined` until the first answer; the last error, if the last read failed. */
export interface WaitingRead {
  readonly designs: readonly WaitingDesign[] | undefined;
  readonly error: string | undefined;
}

export function useWaitingDesigns(card: unknown, feed: unknown, active: boolean): WaitingRead {
  const [read, setRead] = useState<WaitingRead>({ designs: undefined, error: undefined });
  const inFlight = useRef(false);
  const again = useRef(false);
  const live = useRef(true);
  useEffect(() => {
    live.current = true;
    return () => {
      live.current = false;
    };
  }, []);
  useEffect(() => {
    if (!active) return;
    if (inFlight.current) {
      again.current = true;
      return;
    }
    inFlight.current = true;
    void (async () => {
      try {
        do {
          again.current = false;
          const d = decodeWaiting(await op(waitingOp()));
          if (!live.current) return;
          // A failed read keeps the designs last read, so a blip does not empty the list.
          setRead((was) => (d.ok ? { designs: d.value, error: undefined } : { designs: was.designs, error: d.error.message }));
        } while (again.current && live.current);
      } finally {
        inFlight.current = false;
      }
    })();
  }, [card, feed, active]);
  return read;
}
