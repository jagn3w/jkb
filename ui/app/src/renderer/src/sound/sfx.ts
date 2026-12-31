//! The app's sounds (the Code Factory design, "Sound"): a few quiet cues, synthesized here with
//! WebAudio (oscillators, gain envelopes, a lowpass), so there is no audio file, no sample and
//! nothing to license or bundle. Off by default; the Appearance dialog turns them on and sets the
//! volume, which scales every cue's gain.
//!
//! Never on a keystroke, a hover or a scroll. A cue repeats at most once per 2 s (`jump`) or 10 s
//! (the rest). With the window not focused only the alerts (`failed`, `needs-you`) play.

import { EXEC_ENDED_STATES } from "@jkb/core";

/** The cues, and when each plays. */
export type Cue = "jump" | "landed" | "failed" | "needs-you";

/** One tone of a cue: a wave from `freq` (to `to`, swept), starting `at` ms in, lasting `ms`. */
export interface Tone {
  readonly wave: OscillatorType;
  readonly freq: number;
  readonly to?: number;
  readonly at: number;
  readonly ms: number;
}

export interface CueSpec {
  readonly tones: readonly Tone[];
  /** Its peak gain at volume 1. */
  readonly gain: number;
  /** A lowpass cut-off, Hz. */
  readonly lowpass?: number;
  /** The shortest time between two of it. */
  readonly everyMs: number;
  /** Plays with the window not focused. */
  readonly alert: boolean;
}

/** The cue table, as data. */
export const CUES: Readonly<Record<Cue, CueSpec>> = {
  // A flight found its landing: a short square-wave chirp down an octave.
  jump: { tones: [{ wave: "square", freq: 1320, to: 660, at: 0, ms: 70 }], gain: 0.04, lowpass: 3000, everyMs: 2000, alert: false },
  // A landing run request ended with exit 0: two rising notes.
  landed: {
    tones: [
      { wave: "triangle", freq: 660, at: 0, ms: 60 },
      { wave: "triangle", freq: 990, at: 60, ms: 60 },
    ],
    gain: 0.06,
    everyMs: 10_000,
    alert: false,
  },
  // A run request the operator ran ended non-zero: a low falling buzz.
  failed: { tones: [{ wave: "sawtooth", freq: 160, to: 110, at: 0, ms: 160 }], gain: 0.07, lowpass: 900, everyMs: 10_000, alert: true },
  // The needs-you count rose: two short pulses.
  "needs-you": {
    tones: [
      { wave: "triangle", freq: 880, at: 0, ms: 50 },
      { wave: "triangle", freq: 880, at: 100, ms: 50 },
    ],
    gain: 0.06,
    everyMs: 10_000,
    alert: true,
  },
};

/** How long a cue sounds, ms. */
export function cueLength(cue: Cue): number {
  return Math.max(...CUES[cue].tones.map((t) => t.at + t.ms));
}

/** The sound setting (Appearance). */
export interface SoundSetting {
  readonly on: boolean;
  /** 0-1: scales every cue's gain. */
  readonly volume: number;
}

/** What `shouldPlay` weighs: the setting, the window's focus, the time, and when each cue last played. */
export interface PlayState {
  readonly sound: SoundSetting;
  readonly focused: boolean;
  readonly now: number;
  readonly last: ReadonlyMap<Cue, number>;
}

/** Whether `cue` plays now. */
export function shouldPlay(cue: Cue, state: PlayState): boolean {
  if (!state.sound.on || !(state.sound.volume > 0)) return false;
  const spec = CUES[cue];
  if (!state.focused && !spec.alert) return false;
  const last = state.last.get(cue);
  return last === undefined || state.now - last >= spec.everyMs;
}

/** The parts of an `AudioContext` a cue uses (a fake one in the tests: Xvfb has no audio). */
export type AudioLike = Pick<AudioContext, "currentTime" | "destination" | "createOscillator" | "createGain" | "createBiquadFilter"> & {
  resume?: () => Promise<void>;
};

/** Draw `cue` on `ctx` at `volume`. */
export function render(ctx: AudioLike, cue: Cue, volume: number): void {
  const spec = CUES[cue];
  const t0 = ctx.currentTime;
  const peak = spec.gain * Math.min(1, Math.max(0, volume));
  let out: AudioNode = ctx.destination;
  if (spec.lowpass !== undefined) {
    const f = ctx.createBiquadFilter();
    f.type = "lowpass";
    f.frequency.setValueAtTime(spec.lowpass, t0);
    f.connect(ctx.destination);
    out = f;
  }
  for (const tone of spec.tones) {
    const start = t0 + tone.at / 1000;
    const end = start + tone.ms / 1000;
    const osc = ctx.createOscillator();
    osc.type = tone.wave;
    osc.frequency.setValueAtTime(tone.freq, start);
    if (tone.to !== undefined) osc.frequency.exponentialRampToValueAtTime(tone.to, end);
    const g = ctx.createGain();
    // A 5 ms attack and a decay to silence: no click at either end.
    g.gain.setValueAtTime(0, start);
    g.gain.linearRampToValueAtTime(peak, start + 0.005);
    g.gain.exponentialRampToValueAtTime(0.0001, end);
    osc.connect(g);
    g.connect(out);
    osc.start(start);
    osc.stop(end + 0.01);
  }
}

/** A player: the setting, when each cue last played, and an `AudioContext` made on the first cue. */
export class Sfx {
  private sound: SoundSetting = { on: false, volume: 0.5 };
  private readonly last = new Map<Cue, number>();
  private ctx: AudioLike | undefined;

  constructor(
    private readonly audio: () => AudioLike | undefined,
    private readonly focused: () => boolean,
    private readonly now: () => number = () => Date.now(),
  ) {}

  /** Take the Appearance dialog's sound setting. */
  configure(sound: SoundSetting): void {
    this.sound = { on: sound.on === true, volume: Math.min(1, Math.max(0, Number(sound.volume) || 0)) };
  }

  /** Play `cue` if `shouldPlay` says so; answers whether it did. `force` skips the focus and rate checks (the dialog's sample). */
  play(cue: Cue, force = false): boolean {
    const now = this.now();
    const state: PlayState = { sound: this.sound, focused: force || this.focused(), now, last: force ? new Map() : this.last };
    if (!shouldPlay(cue, state)) return false;
    this.ctx ??= this.audio();
    if (this.ctx === undefined) return false;
    this.last.set(cue, now);
    void this.ctx.resume?.().catch(() => undefined);
    render(this.ctx, cue, this.sound.volume);
    return true;
  }
}

/** The window's player. */
export const sfx = new Sfx(
  () => (typeof AudioContext === "undefined" ? undefined : new AudioContext()),
  () => typeof document !== "undefined" && document.hasFocus(),
);

/** What a requests read says to play, against the ids open at the read before (`undefined`: the first read). */
export function cuesForEnds(
  wasOpen: ReadonlySet<string> | undefined,
  ended: readonly { readonly id: string; readonly kind?: string; readonly exit_status?: number; readonly state: string }[],
): Cue[] {
  if (wasOpen === undefined) return [];
  const out: Cue[] = [];
  for (const v of ended) {
    if (!wasOpen.has(v.id) || v.exit_status === undefined) continue;
    if (v.kind === "land") {
      if (v.exit_status === 0 && !out.includes("landed")) out.push("landed");
    } else if (v.exit_status !== 0 && !out.includes("failed")) out.push("failed");
  }
  return out;
}

/**
 * The ids open at a read, for the next read's `cuesForEnds`: the pending, the running, and any `all`
 * shows still open, less any `all` shows ended (in an ended state, or with an exit).
 *
 * Every list is a witness, not only the running one: a read can be overtaken by a newer one and
 * dropped, and the three lists are answered at different moments, so a run that fails at once may
 * never be seen running. It may be seen only pending, or only as an open row of `all` whose pending
 * and running lists were answered after it left them. Carried from whichever list saw it open, its
 * end still sounds at the read that shows it. And a request that ends between the reads is listed
 * both as open and as ended: its cue plays at this read, and must not play again at the next.
 */
export function openAfter(read: {
  readonly pending: readonly { readonly id: string }[];
  readonly running: readonly { readonly id: string }[];
  readonly all: readonly { readonly id: string; readonly state: string; readonly exit_status?: number }[];
}): ReadonlySet<string> {
  const isEnded = (v: { readonly state: string; readonly exit_status?: number }): boolean =>
    v.exit_status !== undefined || EXEC_ENDED_STATES.includes(v.state);
  const ended = new Set(read.all.filter(isEnded).map((v) => v.id));
  const open = [...read.pending, ...read.running, ...read.all.filter((v) => !isEnded(v))].map((v) => v.id);
  return new Set(open.filter((id) => !ended.has(id)));
}
