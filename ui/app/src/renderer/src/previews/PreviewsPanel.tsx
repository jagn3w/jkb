import { useCallback, useEffect, useRef, useState } from "react";

import { isListenAddress, type Forward, type Listener } from "../../../shared/preview";
import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { groupListeners, strayForwards } from "./group";

/** How often the listeners are read again while the strip is open and shown. */
export const LISTENERS_POLL_MS = 5_000;

type Loaded =
  | { readonly kind: "loading" }
  | { readonly kind: "loaded"; readonly value: readonly Listener[] }
  | { readonly kind: "failed"; readonly message: string };

/** A forward's facts and its buttons: where it is on this Mac, its connections, its last error. */
function ForwardFacts({
  forward,
  onOpen,
  onClose,
  onCopy,
}: {
  readonly forward: Forward;
  readonly onOpen: () => void;
  readonly onClose: () => void;
  readonly onCopy: () => void;
}): React.JSX.Element {
  return (
    <>
      <Explained text={EXPLAIN.previews.forwarded(forward.hostPort, forward.containerPort)} className="preview-host">
        Mac 127.0.0.1:{forward.hostPort}
      </Explained>
      <Explained text={EXPLAIN.previews.connections(forward.connections, forward.refused)} className="muted">
        {forward.connections} {forward.connections === 1 ? "connection" : "connections"}
      </Explained>
      <button type="button" className="terminal-action" aria-description={EXPLAIN.previews.openAgain} onClick={onOpen}>
        Open again
      </button>
      <button type="button" className="terminal-action" aria-description={EXPLAIN.previews.copy} onClick={onCopy}>
        Copy URL
      </button>
      <button type="button" className="terminal-action" aria-description={EXPLAIN.previews.close} onClick={onClose}>
        Close
      </button>
      {forward.lastError !== null && (
        <Explained text={EXPLAIN.previews.lastError(forward.lastError)} className="preview-error">
          {forward.lastError.split("\n").at(-1)}
        </Explained>
      )}
    </>
  );
}

/**
 * The Previews strip (the Code Factory Preview design), above the shell tabs: the TCP listeners in
 * the dev container, grouped by the repository (then the session's copy) each one's process runs in,
 * with *Open* on each. *Open* asks main to forward that container port to this Mac's 127.0.0.1 and
 * open it in the browser; the window names only the port and the address it listens on, and main
 * builds everything else. A forwarded row shows where it is on this Mac, its connections, and *Open
 * again*, *Copy URL* and *Close*.
 *
 * The listeners are read when the strip is shown and every `LISTENERS_POLL_MS` while it is open and
 * visible; the forwards are main's, pushed whenever they change. Open, the strip has a fixed height
 * (it scrolls), so the shells' size depends on the window and the toggle alone.
 */
export function PreviewsPanel(): React.JSX.Element {
  const [open, setOpen] = useState(true);
  const [listeners, setListeners] = useState<Loaded>({ kind: "loading" });
  const [forwards, setForwards] = useState<readonly Forward[]>([]);
  const [notice, setNotice] = useState<string | undefined>(undefined);
  const [opening, setOpening] = useState<ReadonlySet<number>>(new Set());
  const [visible, setVisible] = useState(false);
  const strip = useRef<HTMLElement>(null);
  const live = useRef(true);
  const reading = useRef(false);

  const refresh = useCallback(async (): Promise<void> => {
    if (reading.current) return;
    reading.current = true;
    try {
      const answer = await window.jkb.preview.listeners();
      if (!live.current) return;
      setListeners(answer.ok ? { kind: "loaded", value: answer.value } : { kind: "failed", message: answer.error });
    } catch (e) {
      if (live.current) setListeners({ kind: "failed", message: e instanceof Error ? e.message : String(e) });
    } finally {
      reading.current = false;
    }
  }, []);

  useEffect(() => {
    live.current = true;
    const off = window.jkb.preview.onChange((all) => setForwards(all));
    void window.jkb.preview.list().then(
      (all) => {
        if (live.current) setForwards(all);
      },
      () => undefined,
    );
    return () => {
      live.current = false;
      off();
    };
  }, []);

  // Shown or not: the tab's pane is `hidden` while another tab is up, which takes the strip off screen.
  useEffect(() => {
    const el = strip.current;
    if (el === null || typeof IntersectionObserver === "undefined") return undefined;
    const watch = new IntersectionObserver((entries) => setVisible(entries.some((e) => e.isIntersecting)));
    watch.observe(el);
    return () => watch.disconnect();
  }, []);

  useEffect(() => {
    if (!open || !visible) return undefined;
    void refresh();
    const timer = setInterval(() => {
      if (!document.hidden) void refresh();
    }, LISTENERS_POLL_MS);
    return () => clearInterval(timer);
  }, [open, visible, refresh]);

  const openPort = useCallback(async (listener: Listener): Promise<void> => {
    const { port, address } = listener;
    if (!isListenAddress(address)) return;
    setOpening((s) => new Set(s).add(port));
    try {
      const answer = await window.jkb.preview.open(port, address);
      if (live.current) setNotice(answer.ok ? undefined : answer.error);
    } finally {
      if (live.current)
        setOpening((s) => {
          const next = new Set(s);
          next.delete(port);
          return next;
        });
    }
  }, []);

  const reopen = useCallback(async (forward: Forward): Promise<void> => {
    const answer = await window.jkb.preview.open(forward.containerPort, forward.target === "tcp4" ? "127.0.0.1" : "::1");
    if (live.current) setNotice(answer.ok ? undefined : answer.error);
  }, []);

  const closeForward = useCallback(async (forward: Forward): Promise<void> => {
    const answer = await window.jkb.preview.close(forward.id);
    if (live.current) setNotice(answer.ok ? undefined : answer.error);
  }, []);

  const copy = useCallback((forward: Forward): void => {
    void navigator.clipboard.writeText(forward.url).then(
      () => setNotice(undefined),
      () => setNotice("the clipboard refused the copy"),
    );
  }, []);

  const groups = listeners.kind === "loaded" ? groupListeners(listeners.value, forwards) : [];
  const stray = strayForwards(listeners.kind === "loaded" ? listeners.value : [], forwards);

  return (
    <section ref={strip} className="previews-strip" data-open={open ? "true" : "false"} aria-label="Previews">
      <header className="previews-bar">
        <button
          type="button"
          className="terminal-action previews-toggle"
          aria-expanded={open}
          aria-description={EXPLAIN.previews.toggle}
          onClick={() => setOpen((o) => !o)}
        >
          {open ? "▾" : "▸"} Previews
        </button>
        <Explained text={EXPLAIN.previews.strip} className="muted">
          {forwards.length === 0 ? "nothing forwarded" : `${forwards.length} forwarded`}
        </Explained>
        <span className="spacer" />
        {open && (
          <button type="button" className="terminal-action" aria-description={EXPLAIN.previews.refresh} onClick={() => void refresh()}>
            Refresh
          </button>
        )}
      </header>
      {open && (
        <div className="previews-body">
          {notice !== undefined && (
            <p className="preview-error" role="status">
              {notice}
            </p>
          )}
          {listeners.kind === "failed" && (
            <p className="preview-error" role="status">
              {listeners.message}
            </p>
          )}
          {listeners.kind === "loading" && <p className="muted">Reading what listens in the container…</p>}
          {listeners.kind === "loaded" && listeners.value.length === 0 && <p className="muted">Nothing listens in the container.</p>}
          {groups.map((g) => (
            <div key={g.repo ?? "\0other"} className="preview-group">
              {g.checkouts.map((c) => (
                <div key={c.checkout ?? "\0own"} className="preview-checkout">
                  <h3 className="preview-heading">
                    <Explained text={EXPLAIN.previews.group(g.repo, c.checkout)}>
                      {g.repo === null ? "Other" : c.checkout === null ? g.repo : `${g.repo} · ${c.checkout}`}
                    </Explained>
                  </h3>
                  <ul className="preview-rows">
                    {c.rows.map(({ forward: f, ...row }) => (
                      <li key={`${row.listener.address} ${row.listener.port}`} className="preview-row" data-forwarded={f !== undefined ? "true" : "false"}>
                        <code className="preview-port">{row.listener.port}</code>
                        <Explained text={EXPLAIN.previews.process(row.listener.command, row.listener.pid, row.listener.cwd)} className="muted">
                          {row.listener.command ?? "unknown program"}
                        </Explained>
                        {f !== undefined ? (
                          <ForwardFacts forward={f} onOpen={() => void reopen(f)} onClose={() => void closeForward(f)} onCopy={() => copy(f)} />
                        ) : row.forwardable ? (
                          <button
                            type="button"
                            className="terminal-action"
                            aria-label={`Open port ${row.listener.port}`}
                            aria-description={EXPLAIN.previews.open}
                            disabled={opening.has(row.listener.port)}
                            onClick={() => void openPort(row.listener)}
                          >
                            Open
                          </button>
                        ) : (
                          <Explained text={EXPLAIN.previews.unreachable(row.listener.address)} className="muted">
                            listening on {row.listener.address}; a preview reaches loopback only
                          </Explained>
                        )}
                      </li>
                    ))}
                  </ul>
                </div>
              ))}
            </div>
          ))}
          {stray.length > 0 && (
            <div className="preview-group">
              <h3 className="preview-heading">
                <Explained text={EXPLAIN.previews.stray}>Forwarded, not listening now</Explained>
              </h3>
              <ul className="preview-rows">
                {stray.map((f) => (
                  <li key={f.id} className="preview-row" data-forwarded="true">
                    <code className="preview-port">{f.containerPort}</code>
                    <ForwardFacts forward={f} onOpen={() => void reopen(f)} onClose={() => void closeForward(f)} onCopy={() => copy(f)} />
                  </li>
                ))}
              </ul>
            </div>
          )}
        </div>
      )}
    </section>
  );
}
