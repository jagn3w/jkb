//! A pixel sprite (sprites.ts) as an inline SVG: hidden from assistive technology, since the words
//! beside it say what it shows. Two frames sit side by side in one sheet, which the stylesheet steps
//! across (`floor.css`, `.floor-sprite-sheet`).

import { framePixels, SPRITE_SIZE, SPRITES, type SpriteKind } from "./sprites";

export function Sprite({ kind }: { readonly kind: SpriteKind }): React.JSX.Element {
  const frames = SPRITES[kind].frames;
  const animated = frames.length > 1;
  return (
    <svg className="floor-sprite" data-sprite={kind} data-animated={animated || undefined} viewBox={`0 0 ${SPRITE_SIZE} ${SPRITE_SIZE}`} width={SPRITE_SIZE * 1.5} height={SPRITE_SIZE * 1.5} aria-hidden="true" focusable="false" shapeRendering="crispEdges">
      <g className={animated ? "floor-sprite-sheet" : undefined}>
        {frames.flatMap((f, i) => framePixels(f, i * SPRITE_SIZE)).map((p) => (
          <rect key={`${p.x}:${p.y}`} x={p.x} y={p.y} width={1} height={1} fill={p.fill} />
        ))}
      </g>
    </svg>
  );
}
