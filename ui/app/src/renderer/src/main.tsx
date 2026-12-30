import "@fontsource-variable/inter";
import "@fontsource-variable/jetbrains-mono";
import "./styles/tokens.css";
import "./styles/looks.css";
import "@xterm/xterm/css/xterm.css";
import "./styles/app.css";
import "./styles/terminal.css";
import "./styles/design.css";
import "./styles/plan.css";
import "./styles/prompts.css";
import "./styles/workflows.css";
import "./styles/container.css";
import "./styles/sessions.css";
import "./styles/executions.css";
import "./styles/code.css";
import "./styles/queue.css";
import "./styles/board.css";
import "./styles/morph.css";
import "./styles/floor.css";

import { StrictMode } from "react";
import { createRoot } from "react-dom/client";

import { App } from "./App";
import { startAppearance } from "./appearance/useAppearance";
import { installMorph } from "./morph/engine";
import { sfx } from "./sound/sfx";
import { guardFileDrops } from "./terminal/drop";

// A file dropped outside a terminal is refused, never navigated to.
guardFileDrops(window);
// The app's own preferences (jkb ▸ Appearance…): <html data-motion> and the sound setting, before
// the first frame.
startAppearance();
// Link jumps morph the shared text into place: heard here once, declared by `data-morph` and
// `data-morph-land` where the links and their landings are drawn.
installMorph(document, { onLanding: () => sfx.play("jump") });

const root = document.getElementById("root");
if (root === null) throw new Error("index.html has no #root");

createRoot(root).render(
  <StrictMode>
    <App />
  </StrictMode>,
);
