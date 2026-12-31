//! The Work floor's pixel sprites: 12×12 pictures drawn as SVG rects, one character a pixel. A
//! sprite is decoration only: it is `aria-hidden`, and the words beside it say everything it shows.
//! A working agent's sprite has two frames, which the stylesheet steps between once a second
//! (`steps(2)`) and holds still under the Motion setting and the system's reduce-motion.

import type { FloorVerdict } from "@jkb/core";

/** The side of a sprite, in pixels. */
export const SPRITE_SIZE = 12;

/** What each pixel character paints. `.` is clear. */
export const PALETTE: Readonly<Record<string, string>> = {
  h: "var(--ink)",
  s: "#e8b88a",
  b: "currentColor",
  l: "var(--ink-muted)",
  L: "var(--ink)",
  p: "var(--ink-muted)",
  F: "var(--accent-approved)",
  g: "var(--ink-faint)",
  o: "#e07a2f",
  w: "#f4f4f4",
};

/** A sprite: its frames (each `SPRITE_SIZE` rows of `SPRITE_SIZE` characters), animated when two. */
export interface Sprite {
  readonly frames: readonly (readonly string[])[];
}

const FIGURE = [
  "....hhhh....",
  "...hhhhhh...",
  "...hssssh...",
  "...ssssss...",
  "....ssss....",
  "..bbbbbbbb..",
  ".s.bbbbbb.s.",
  ".s.bbbbbb.s.",
  "...bbbbbb...",
  "...ll..ll...",
  "...ll..ll...",
  "..LLL..LLL..",
];

const FIGURE_ARM_UP = [
  "....hhhh....",
  "...hhhhhh..s",
  "...hssssh.s.",
  "...ssssss.s.",
  "....ssss.s..",
  "..bbbbbbbb..",
  ".s.bbbbbb...",
  ".s.bbbbbb...",
  "...bbbbbb...",
  "...ll..ll...",
  "...ll..ll...",
  "..LLL..LLL..",
];

const SITTING = [
  "............",
  "............",
  "....hhhh....",
  "...hhhhhh...",
  "...hssssh...",
  "...ssssss...",
  "....ssss....",
  "..bbbbbbbb..",
  ".s.bbbbbb.s.",
  "...bbbbbb...",
  "..llllllll..",
  "..LL....LL..",
];

const FLAG = [
  "..p.........",
  "..pFFFFF....",
  "..pFFFFFF...",
  "..pFFFFF....",
  "..p.........",
  "..p.........",
  "..p.........",
  "..p.........",
  "..p.........",
  ".ggggg......",
  "ggggggggg...",
  "............",
];

const CONE = [
  "............",
  ".....oo.....",
  ".....oo.....",
  "....owwo....",
  "....oooo....",
  "...oooooo...",
  "...owwwwo...",
  "..oooooooo..",
  "..oooooooo..",
  ".gggggggggg.",
  "............",
  "............",
];

/** Every sprite the floor draws. */
export const SPRITES = {
  working: { frames: [FIGURE, FIGURE_ARM_UP] },
  standing: { frames: [FIGURE] },
  sitting: { frames: [SITTING] },
  landed: { frames: [FLAG] },
  empty: { frames: [CONE] },
} as const satisfies Readonly<Record<string, Sprite>>;

export type SpriteKind = keyof typeof SPRITES;

/** The sprite beside a worker's verdict: at work, standing by, or sitting idle. */
export function verdictSprite(v: FloorVerdict): SpriteKind {
  switch (v) {
    case "working":
      return "working";
    case "waiting_on_you":
    case "stuck":
    case "abandoned":
      return "standing";
    default:
      return "sitting";
  }
}

/** One painted pixel. */
export interface Pixel {
  readonly x: number;
  readonly y: number;
  readonly fill: string;
}

/** A frame's painted pixels, offset by `dx` (frames sit side by side, a sprite sheet). */
export function framePixels(frame: readonly string[], dx = 0): readonly Pixel[] {
  const out: Pixel[] = [];
  frame.forEach((row, y) => {
    [...row].forEach((c, x) => {
      const fill = PALETTE[c];
      if (fill !== undefined) out.push({ x: x + dx, y, fill });
    });
  });
  return out;
}
