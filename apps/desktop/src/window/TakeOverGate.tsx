import { useEffect, useState, type ReactNode } from "react";
import { OtherTabScreen } from "../components/OtherTabScreen.js";
import { shellAvailable } from "../tauri-bridge/transport.js";
import { askOtherTab, mustAsk, unsavedFiles, wasReloaded, type OtherTab } from "./oneTab.js";

interface Deps {
  /** The Mac app has one window per project: there is no other tab. */
  shell: boolean;
  ask(): Promise<OtherTab | null>;
  reloaded: boolean;
}

/** Draws `children` (the app, whose first socket takes the project over)
 *  once this tab may: no other tab of this browser holds the project, or
 *  the person chose this one. */
export function TakeOverGate({ children, deps }: { children: ReactNode; deps?: Deps }) {
  const [{ shell, ask, reloaded }] = useState<Deps>(
    () => deps ?? { shell: shellAvailable(), ask: () => askOtherTab(), reloaded: wasReloaded() },
  );
  const [mine, setMine] = useState(shell);
  const [other, setOther] = useState<OtherTab | null>(null);
  useEffect(() => {
    if (shell) return;
    let gone = false;
    void ask().then((found) => {
      if (gone) return;
      if (mustAsk(found, reloaded)) setOther(found);
      else setMine(true);
    });
    return () => {
      gone = true;
    };
  }, [shell, ask, reloaded]);
  if (mine) return <>{children}</>;
  if (!other) return null;
  return (
    <OtherTabScreen testId="take-over" onUseHere={() => setMine(true)}>
      {other.unsaved > 0 ? (
        <div data-testid="take-over-unsaved" style={{ maxWidth: 420 }}>
          {unsavedFiles(other.unsaved)} in that tab. Save them there first, or they are lost when you use it here.
        </div>
      ) : null}
    </OtherTabScreen>
  );
}
