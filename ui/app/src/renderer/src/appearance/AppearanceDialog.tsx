import { useEffect, useRef, useState } from "react";

import type { Appearance } from "../../../shared/bridge";
import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { sfx } from "../sound/sfx";
import { setAppearance, systemMotionNow, useAppearance } from "./useAppearance";

const SCHEMES: readonly { readonly value: Appearance["scheme"]; readonly label: string }[] = [
  { value: "system", label: "System" },
  { value: "light", label: "Light" },
  { value: "dark", label: "Dark" },
];

const MOTIONS: readonly { readonly value: Appearance["motion"]; readonly label: string }[] = [
  { value: "system", label: "System" },
  { value: "on", label: "On" },
  { value: "reduced", label: "Reduced" },
  { value: "off", label: "Off" },
];

/** The time between the sample's two sounds. */
const SAMPLE_GAP_MS = 450;

/**
 * *jkb ▸ Appearance…* (Cmd/Ctrl+,): the app's own preferences, the same in every window — colour
 * scheme, motion and sound. Each choice applies at once and there is no Save. Modal over the window;
 * Escape or Close closes it. Not in Setup, which configures the agents and their sandbox.
 */
export function AppearanceDialog({ onClose }: { readonly onClose: () => void }): React.JSX.Element {
  const value = useAppearance();
  const close = useRef<HTMLButtonElement>(null);
  const [system, setSystem] = useState(systemMotionNow);
  useEffect(() => {
    close.current?.focus();
    const query = window.matchMedia("(prefers-reduced-motion: reduce)");
    const on = (): void => setSystem(systemMotionNow());
    query.addEventListener("change", on);
    return () => query.removeEventListener("change", on);
  }, []);
  useEffect(() => {
    const onKey = (e: KeyboardEvent): void => {
      if (e.key !== "Escape") return;
      e.preventDefault();
      e.stopPropagation();
      onClose();
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [onClose]);
  const sample = (): void => {
    sfx.play("jump", true);
    window.setTimeout(() => sfx.play("needs-you", true), SAMPLE_GAP_MS);
  };
  return (
    <div className="confirm-backdrop">
      <div className="appearance-dialog" role="dialog" aria-modal="true" aria-labelledby="appearance-title">
        <p id="appearance-title" className="confirm-title">
          Appearance
        </p>
        <p className="confirm-detail muted">
          <Explained text={EXPLAIN.appearance.stored}>For this app on this computer.</Explained>
        </p>
        <fieldset className="appearance-group">
          <legend>
            <Explained text={EXPLAIN.appearance.scheme}>Colour scheme</Explained>
          </legend>
          {SCHEMES.map((c) => (
            <label key={c.value} className="appearance-choice">
              <input type="radio" name="appearance-scheme" checked={value.scheme === c.value} onChange={() => setAppearance({ scheme: c.value })} />
              <Explained text={EXPLAIN.appearance.schemeChoice(c.value)} focusable={false}>
                {c.label}
              </Explained>
            </label>
          ))}
        </fieldset>
        <fieldset className="appearance-group">
          <legend>
            <Explained text={EXPLAIN.appearance.motion}>Motion</Explained>
          </legend>
          {MOTIONS.map((c) => (
            <label key={c.value} className="appearance-choice">
              <input type="radio" name="appearance-motion" checked={value.motion === c.value} onChange={() => setAppearance({ motion: c.value })} />
              <Explained text={EXPLAIN.appearance.motionChoice(c.value, system)} focusable={false}>
                {c.value === "system" ? `System (${system === "reduced" ? "Reduced" : "On"} now)` : c.label}
              </Explained>
            </label>
          ))}
        </fieldset>
        <fieldset className="appearance-group">
          <legend>
            <Explained text={EXPLAIN.appearance.sound}>Sound</Explained>
          </legend>
          <label className="appearance-choice">
            <input type="radio" name="appearance-sound" checked={!value.sound.on} onChange={() => setAppearance({ sound: { on: false } })} />
            Off
          </label>
          <label className="appearance-choice">
            <input type="radio" name="appearance-sound" checked={value.sound.on} onChange={() => setAppearance({ sound: { on: true } })} />
            On
          </label>
          <label className="appearance-volume">
            <Explained text={EXPLAIN.appearance.volume} focusable={false}>
              Volume
            </Explained>
            <input
              type="range"
              min={0}
              max={1}
              step={0.05}
              value={value.sound.volume}
              disabled={!value.sound.on}
              onChange={(e) => setAppearance({ sound: { volume: Number(e.target.value) } })}
            />
          </label>
          <button type="button" className="bar-button" disabled={!value.sound.on} onClick={sample} aria-description={EXPLAIN.appearance.sample}>
            Play a sample
          </button>
        </fieldset>
        <div className="confirm-buttons">
          <button ref={close} type="button" className="bar-button" onClick={onClose}>
            Close
          </button>
        </div>
      </div>
    </div>
  );
}
