//! The look's tokens (the Code Factory look design, "Tokens" and "Contrast, measured"), read from
//! tokens.css without Electron:
//! - every pair the design measured passes WCAG AA in both schemes: body ink, muted ink and the
//!   selected tab's text on their grounds, every state's and span state's ink tone as text, the dark
//!   ink on every neon fill, and the focus ring and the 2px line against the ground (3:1, non-text);
//! - each scheme's block sets every colour token, so one mode cannot miss one, and sets no token the
//!   other lacks;
//! - the terminal's selection is the app's selection;
//! - no other sheet names a colour (a hex, rgb(), hsl() or a named colour such as `red`), draws a
//!   gradient, a blurred box or text shadow, or a blur or drop shadow through a filter;
//! - the window's first frame (main/index.ts) is the page's own ground in each scheme.
//
// The contrast is WCAG 2's relative luminance, as terminal.test.mjs measures the ANSI colours.

import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import test from "node:test";

const src = path.join(import.meta.dirname, "..", "src");
const styles = path.join(src, "renderer", "src", "styles");
const tokensCss = fs.readFileSync(path.join(styles, "tokens.css"), "utf8");

/** CSS without its comments, so a token named in prose is never read as one set. */
const uncommented = (css) => css.replace(/\/\*[\s\S]*?\*\//g, "");

/** The custom properties a block of CSS sets, by name. */
const parse = (css) => Object.fromEntries([...uncommented(css).matchAll(/(--[a-z0-9-]+):\s*([^;]+);/g)].map((m) => [m[1], m[2].trim()]));

const DARK = "@media (prefers-color-scheme: dark)";
/** The Motion setting's rule, after the dark block: its --motion is no colour of either scheme. */
const REDUCED = ':root[data-motion="reduced"]';

/** The light block (the first :root), the dark block alone, and each scheme as the page sees it. */
function blocks(css = tokensCss) {
  const darkAt = css.indexOf(DARK);
  assert.notEqual(darkAt, -1, "tokens.css has a dark block");
  const reducedAt = css.indexOf(REDUCED);
  const light = parse(css.slice(0, darkAt));
  const dark = parse(css.slice(darkAt, reducedAt === -1 ? undefined : reducedAt));
  return { light, dark, schemes: { light, dark: { ...light, ...dark } } };
}

/** `name`'s value in `scheme`, every `var()` in it resolved. */
function resolve(scheme, name, seen = new Set()) {
  assert.ok(!seen.has(name), `${name} refers to itself`);
  const value = scheme[name];
  assert.ok(value !== undefined, `${name} is set`);
  return value.replace(/var\((--[a-z0-9-]+)\)/g, (_, ref) => resolve(scheme, ref, new Set([...seen, name])));
}

const HEX = /^#[0-9a-f]{6}$/i;

/** WCAG 2 contrast between two #rrggbb colours. */
function contrast(a, b) {
  const lum = (hex) => {
    const [r, g, bl] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255).map((c) => (c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4));
    return 0.2126 * r + 0.7152 * g + 0.0722 * bl;
  };
  const [x, y] = [lum(a), lum(b)].sort((p, q) => q - p);
  return (x + 0.05) / (y + 0.05);
}

/** Every pair the design measured: [what, foreground token, background token, the least ratio]. */
function pairs(scheme) {
  const out = [];
  const add = (what, fg, bg, need) => out.push([what, fg, bg, need]);
  for (const ground of ["--bg", "--surface", "--surface-active"]) {
    add("body ink", "--ink", ground, 4.5);
    add("muted ink", "--ink-muted", ground, 4.5);
  }
  add("the selected tab's text", "--bg", "--ink", 4.5);
  add("the 2px line, non-text", "--line", "--bg", 3);
  add("disabled ink, non-text", "--ink-faint", "--bg", 3);
  for (const ground of ["--bg", "--surface"]) add("the focus ring, non-text", "--focus", ground, 3);
  const neons = Object.keys(scheme).filter((n) => /^--neon-[a-z]+$/.test(n));
  assert.ok(neons.length >= 6, `the neon fills were found (${neons})`);
  for (const fill of neons) add("dark ink on a neon fill", "--on-neon", fill, 4.5);
  const states = Object.keys(scheme).filter((n) => /^--state-[a-z]+$/.test(n));
  assert.deepEqual(states.sort(), ["--state-blocked", "--state-failed", "--state-landed", "--state-waiting", "--state-working"]);
  for (const s of states) add("dark ink on a state's fill", "--on-neon", s, 4.5);
  const inks = [
    ...neons.map((n) => `${n}-ink`),
    ...states.map((s) => `${s}-ink`),
    "--accent-proposed",
    "--accent-approved",
    "--accent-staged",
    "--accent-implemented",
    "--alert",
  ];
  for (const ink of inks) for (const ground of ["--bg", "--surface"]) add("an ink tone as text", ink, ground, 4.5);
  // Find's matches (find/, CodeMirror's search): text stays readable on every match, and the current
  // one stands apart from the others, by its fill and by its ink.
  add("ink on a find match", "--ink", "--find-match", 4.5);
  add("muted ink on a find match", "--ink-muted", "--find-match", 3);
  add("the current match's ink on its fill", "--find-current-ink", "--find-current", 4.5);
  add("the current match against the other matches, non-text", "--find-current", "--find-match", 3);
  return out;
}

for (const name of ["light", "dark"]) {
  test(`every measured pair passes WCAG AA in the ${name} scheme`, () => {
    const scheme = blocks().schemes[name];
    const failed = [];
    for (const [what, fg, bg, need] of pairs(scheme)) {
      const [a, b] = [resolve(scheme, fg), resolve(scheme, bg)];
      assert.match(a, HEX, `${fg} is a colour (${a})`);
      assert.match(b, HEX, `${bg} is a colour (${b})`);
      const r = contrast(a, b);
      if (r < need) failed.push(`${what}: ${fg} ${a} on ${bg} ${b} is ${r.toFixed(2)}:1, under ${need}:1`);
    }
    assert.deepEqual(failed, [], name);
  });
}

test("the contrast check fails a pale ink tone", () => {
  // The proof the measurement can fire: one ink tone set to a pale value.
  const pale = tokensCss.replace(/--neon-mint-ink: #[0-9a-f]{6};/, "--neon-mint-ink: #b8f5dc;");
  assert.notEqual(pale, tokensCss, "the light mint ink was found to replace");
  const scheme = blocks(pale).schemes.light;
  const low = pairs(scheme).filter(([, fg, bg, need]) => contrast(resolve(scheme, fg), resolve(scheme, bg)) < need);
  assert.ok(low.some(([, fg]) => fg === "--neon-mint-ink" || fg === "--state-landed-ink" || fg === "--accent-implemented"), "the pale mint is caught");
});

test("each scheme's block sets every colour token, and neither sets a token the other lacks", () => {
  const { light, dark, schemes } = blocks();
  const colour = (scheme, n) => HEX.test(resolve(scheme, n));
  const lightColours = Object.keys(light).filter((n) => /^#|^var\(--[a-z0-9-]+\)$/.test(light[n]) && colour(schemes.light, n));
  assert.ok(lightColours.length > 40, `the colour tokens were found (${lightColours.length})`);
  const missing = lightColours.filter((n) => dark[n] === undefined);
  assert.deepEqual(missing, [], "colour tokens the dark block does not set");
  const extra = Object.keys(dark).filter((n) => light[n] === undefined);
  assert.deepEqual(extra, [], "tokens only the dark block sets");
  for (const n of Object.keys(dark)) assert.ok(colour(schemes.dark, n), `${n} is a colour in the dark scheme (${resolve(schemes.dark, n)})`);
});

test("the terminal's selection is the app's selection, in both schemes", () => {
  for (const [name, scheme] of Object.entries(blocks().schemes)) {
    assert.equal(resolve(scheme, "--terminal-selection"), resolve(scheme, "--selection"), name);
  }
});

/**
 * CSS's named colours (CSS Color 4), lower-cased. `transparent` and `currentColor` are not among them:
 * neither is a colour of its own, so a sheet may name them, as it may `inherit`.
 */
const NAMED_COLOURS = new Set(
  `aliceblue antiquewhite aqua aquamarine azure beige bisque black blanchedalmond blue blueviolet brown
   burlywood cadetblue chartreuse chocolate coral cornflowerblue cornsilk crimson cyan darkblue darkcyan
   darkgoldenrod darkgray darkgreen darkgrey darkkhaki darkmagenta darkolivegreen darkorange darkorchid
   darkred darksalmon darkseagreen darkslateblue darkslategray darkslategrey darkturquoise darkviolet
   deeppink deepskyblue dimgray dimgrey dodgerblue firebrick floralwhite forestgreen fuchsia gainsboro
   ghostwhite gold goldenrod gray green greenyellow grey honeydew hotpink indianred indigo ivory khaki
   lavender lavenderblush lawngreen lemonchiffon lightblue lightcoral lightcyan lightgoldenrodyellow
   lightgray lightgreen lightgrey lightpink lightsalmon lightseagreen lightskyblue lightslategray
   lightslategrey lightsteelblue lightyellow lime limegreen linen magenta maroon mediumaquamarine
   mediumblue mediumorchid mediumpurple mediumseagreen mediumslateblue mediumspringgreen
   mediumturquoise mediumvioletred midnightblue mintcream mistyrose moccasin navajowhite navy oldlace
   olive olivedrab orange orangered orchid palegoldenrod palegreen paleturquoise palevioletred
   papayawhip peachpuff peru pink plum powderblue purple rebeccapurple red rosybrown royalblue
   saddlebrown salmon sandybrown seagreen seashell sienna silver skyblue slateblue slategray slategrey
   snow springgreen steelblue tan teal thistle tomato turquoise violet wheat white whitesmoke yellow
   yellowgreen`.split(/\s+/),
);

/** A property whose value can hold a colour: these and every custom property. */
const COLOUR_PROPERTY = /^(?:--[a-z0-9-]+|color|background(?:-color)?|(?:border|outline|column-rule|text-decoration|text-emphasis)(?:-[a-z-]+)?|fill|stroke|caret-color|accent-color|scrollbar-color|(?:box|text)-shadow|filter|backdrop-filter)$/;

/** Each declaration in `css`: its property (lower-cased) and its value. */
const declarations = (css) => [...css.matchAll(/(?:^|[;{\s])(-{0,2}[a-zA-Z][a-zA-Z0-9-]*)\s*:\s*([^;{}]+)(?=[;}])/g)].map((m) => [m[1].toLowerCase(), m[2].trim()]);

/**
 * What `file`'s `css` breaks of the look: a colour literal or a named colour outside tokens.css, a
 * gradient, a blurred box or text shadow, or a filter that blurs or draws a (soft) drop shadow.
 */
function sheetFaults(file, text) {
  const faults = [];
  const css = uncommented(text);
  if (file !== "tokens.css") {
    for (const m of css.matchAll(/#[0-9a-f]{3,8}\b|\b(?:rgba?|hsla?)\(/gi)) faults.push(`${file}: a colour literal ${m[0]}`);
    for (const [prop, value] of declarations(css)) {
      if (!COLOUR_PROPERTY.test(prop)) continue;
      // A token's name, a string and a url are not colours, whatever words they hold.
      const words = value.replace(/var\([^)]*\)|"[^"]*"|'[^']*'|url\([^)]*\)/g, " ").match(/[a-z]+/gi) ?? [];
      for (const w of words) if (NAMED_COLOURS.has(w.toLowerCase())) faults.push(`${file}: a named colour ${prop}: ${value}`);
    }
  }
  for (const m of css.matchAll(/[a-z-]*gradient\(/gi)) faults.push(`${file}: a gradient ${m[0]}`);
  for (const [prop, value] of declarations(css)) {
    if ((prop === "filter" || prop === "backdrop-filter") && /\b(?:blur|drop-shadow)\(/i.test(value)) faults.push(`${file}: a blurring filter ${prop}: ${value}`);
  }
  for (const [prop, value] of declarations(css)) {
    if (!/^(?:--shadow-[a-z]+|box-shadow|text-shadow)$/.test(prop)) continue;
    // --shadow-ink is the shadows' colour, not a shadow.
    if (value.startsWith("#")) continue;
    // Each shadow in the list: its lengths are x, y, then the blur, which must be 0.
    for (const one of value.split(/,(?![^(]*\))/)) {
      const lengths = one.replace(/var\([^)]*\)/g, "").match(/-?\d*\.?\d+(?:px|em|rem)?\b/g) ?? [];
      if (lengths.length >= 3 && parseFloat(lengths[2]) !== 0) faults.push(`${file}: a blurred shadow ${prop}: ${value}`);
    }
  }
  return faults;
}

test("only tokens.css names a colour, and nothing draws a gradient or a blurred shadow", () => {
  const sheets = fs.readdirSync(styles).filter((f) => f.endsWith(".css"));
  assert.ok(sheets.length > 10 && sheets.includes("sessions.css"), `the sheets were found (${sheets})`);
  assert.deepEqual(
    sheets.flatMap((file) => sheetFaults(file, fs.readFileSync(path.join(styles, file), "utf8"))),
    [],
  );
});

test("the sheet check fires on a colour literal, a named colour, a gradient, a blurred shadow and a blur filter, and passes the look's own", () => {
  const bad = ".x {\n  color: #123456;\n  background: linear-gradient(to right, transparent, var(--bg));\n  box-shadow: 0 2px 8px rgb(0 0 0 / 0.12);\n}\n";
  const found = sheetFaults("x.css", bad);
  assert.equal(found.filter((f) => f.includes("colour literal")).length, 2, found.join("\n"));
  assert.equal(found.filter((f) => f.includes("gradient")).length, 1, found.join("\n"));
  assert.equal(found.filter((f) => f.includes("blurred shadow")).length, 1, found.join("\n"));
  // Each alone, as the review appended them to board.css: every one is caught.
  const one = (css, kind) => {
    const got = sheetFaults("board.css", css);
    assert.ok(got.some((f) => f.includes(kind)), `${css} is ${kind}: ${got.join("; ") || "nothing found"}`);
  };
  one(".z{color:red}", "named colour");
  one(".z { border: 2px solid Navy; }", "named colour");
  one(".z { --chip-edge: tomato; }", "named colour");
  one(".z { box-shadow: 2px 2px 0 0 black; }", "named colour");
  one(".z{text-shadow: 0 0 6px var(--focus)}", "blurred shadow");
  one(".z{filter: blur(4px)}", "blurring filter");
  one(".z{backdrop-filter: blur(3px)}", "blurring filter");
  one(".z { filter: drop-shadow(2px 2px 0 var(--shadow-ink)); }", "blurring filter");
  assert.equal(sheetFaults("board.css", ".z{filter: blur(4px); backdrop-filter: blur(3px)}").length, 2, "both filters");
  const good = [
    ".x {\n  box-shadow: var(--shadow-sm);\n}",
    ".y {\n  box-shadow: inset 4px 0 0 var(--neon-violet);\n}",
    "/* #123456 and red in prose */",
    ".z { color: currentColor; background: transparent; border-color: inherit; outline: 2px solid var(--line); }",
    ".z { text-shadow: 1px 1px 0 var(--shadow-ink); filter: grayscale(1); }",
    ".z { content: \"red\"; background: url(\"white.svg\"); transition: color 150ms; font-weight: 600; }",
  ].join("\n");
  assert.deepEqual(sheetFaults("x.css", good), []);
  // tokens.css is where the colours are named: a named colour there is its business.
  assert.deepEqual(sheetFaults("tokens.css", ":root { --x: red; }"), []);
});

test("the window's first frame is the page's own ground in each scheme", () => {
  const main = fs.readFileSync(path.join(src, "main", "index.ts"), "utf8");
  const m = /backgroundColor: nativeTheme\.shouldUseDarkColors \? "(#[0-9a-f]{6})" : "(#[0-9a-f]{6})"/i.exec(main);
  assert.ok(m, "createWindow picks its backgroundColor by nativeTheme");
  const { schemes } = blocks();
  assert.equal(m[1].toLowerCase(), resolve(schemes.dark, "--bg").toLowerCase(), "dark");
  assert.equal(m[2].toLowerCase(), resolve(schemes.light, "--bg").toLowerCase(), "light");
});
