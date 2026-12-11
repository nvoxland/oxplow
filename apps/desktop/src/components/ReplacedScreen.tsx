import { useEffect, useState } from "react";
import { isReplaced, onRemoteConnectionState } from "../tauri-bridge/transport.js";
import { unsavedFiles } from "../window/oneTab.js";
import { OtherTabScreen } from "./OtherTabScreen.js";

/** Over everything once another page load of this device took over (the
 *  daemon keeps one per device and project): this window asks nothing more.
 *  Use it here loads the window again, and the new load takes the device
 *  back; `unsaved` counts the files whose edits that drops. `reload` is the
 *  page's own; a test passes its stand-in. */
export function ReplacedScreen({
  unsaved,
  reload = () => window.location.reload(),
}: {
  unsaved: () => number;
  reload?: () => void;
}) {
  const [shown, setShown] = useState(isReplaced);
  useEffect(
    () =>
      onRemoteConnectionState((state) => {
        if (state === "replaced") setShown(true);
      }),
    [],
  );
  if (!shown) return null;
  const lost = unsaved();
  return (
    <OtherTabScreen testId="replaced" onUseHere={reload}>
      {lost > 0 ? (
        <div data-testid="replaced-unsaved" style={{ maxWidth: 420 }}>
          {unsavedFiles(lost)} here. Use it here loads this tab again, without those edits.
        </div>
      ) : null}
    </OtherTabScreen>
  );
}
