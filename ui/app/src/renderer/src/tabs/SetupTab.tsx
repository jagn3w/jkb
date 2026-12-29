import { useEffect, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from "react";

import { Explained } from "../Explained";
import { EXPLAIN } from "../explain";
import { useNavigation } from "../navigation";
import { inProgress, useContainerNeeds } from "../setup/containerNeeds";
import { DEFAULT_SETUP_SECTION, SETUP_SECTIONS, sectionForKey, type SetupSection } from "../tabs";
import { ContainerTab } from "./ContainerTab";
import { WorkflowsTab } from "./WorkflowsTab";

const SECTIONS: Record<SetupSection, () => React.JSX.Element> = {
  workflows: WorkflowsTab,
  container: ContainerTab,
};

/** The id of the Container section's dot, which describes its button (its name stays "Container"). */
const DOT_ID = "setup-container-needs";

/**
 * The Setup tab (the shell design, "Setup: Workflows and Container, one tab"): what is set up once
 * and rarely visited again, as two sections in a row of their own. Each section is what its tab was,
 * unchanged inside; both stay mounted, so each keeps its state across switches, and the Container
 * section keeps reading the container while Workflows is shown — which is what the dots draw.
 *
 * A jump lands in its section (`openSetup`, through the navigation's `setupRequest`), and the tab
 * reports its section as its place, so *Back* returns to it. Switching sections here is a move
 * within the tab and records nothing.
 */
export function SetupTab(): React.JSX.Element {
  const { setupRequest, here } = useNavigation();
  const { need } = useContainerNeeds();
  const [section, setSection] = useState<SetupSection>(DEFAULT_SETUP_SECTION);
  const buttons = useRef(new Map<SetupSection, HTMLButtonElement>());

  // A jump (or *Back*) asks for a section; a fresh `seq` asks again even for the same one.
  useEffect(() => {
    if (setupRequest !== undefined) setSection(setupRequest.section);
  }, [setupRequest]);

  useEffect(() => {
    here({ tab: "setup", section });
  }, [here, section]);

  const onKey = (e: ReactKeyboardEvent<HTMLDivElement>): void => {
    const next = sectionForKey(section, e.key);
    if (next === undefined) return;
    e.preventDefault();
    setSection(next);
    buttons.current.get(next)?.focus();
  };

  return (
    <div className="setup-tab">
      <div className="setup-sections" role="tablist" aria-label="Setup sections" onKeyDown={onKey}>
        {SETUP_SECTIONS.map((s) => {
          const dotted = s.id === "container" && need !== undefined;
          return (
            <button
              key={s.id}
              ref={(el) => {
                if (el) buttons.current.set(s.id, el);
                else buttons.current.delete(s.id);
              }}
              type="button"
              role="tab"
              id={`setup-tab-${s.id}`}
              className="view-tab"
              aria-selected={section === s.id}
              aria-controls={`setup-${s.id}`}
              aria-describedby={dotted ? DOT_ID : undefined}
              tabIndex={section === s.id ? 0 : -1}
              onClick={() => setSection(s.id)}
            >
              {s.label}
              {dotted && (
                <Explained text={EXPLAIN.container.sectionDot(need)} focusable={false} mark>
                  <span
                    id={DOT_ID}
                    className={inProgress(need) ? "needs-dot needs-dot-progress" : "needs-dot"}
                    aria-hidden="true"
                    aria-label={inProgress(need) ? "The container is being built" : "The container needs you"}
                  />
                </Explained>
              )}
            </button>
          );
        })}
      </div>
      {SETUP_SECTIONS.map((s) => {
        const Section = SECTIONS[s.id];
        return (
          <section
            key={s.id}
            id={`setup-${s.id}`}
            className="setup-section"
            role="tabpanel"
            aria-labelledby={`setup-tab-${s.id}`}
            data-section={s.id}
            hidden={section !== s.id}
          >
            <Section />
          </section>
        );
      })}
    </div>
  );
}
