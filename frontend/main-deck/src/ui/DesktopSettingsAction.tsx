import type {ReactNode} from "react";
import {detachedChatId} from "../runtime/viewIdentity";
import type {SettingsCategory} from "../state/appStore";
import {notifyToast} from "../state/toastStore";
import {Button} from "./Button";

export function DesktopSettingsAction({category, children}: {category: SettingsCategory; children: ReactNode}) {
  if (!detachedChatId()) return children;

  async function open() {
    try {
      if ((await window.variant1Deck?.openDeckSettings?.(category))?.ok) return;
    } catch { /* Show the same recovery message for unavailable IPC. */ }
    notifyToast("Could not open settings in the main window.");
  }
  return <Button tone="quiet" onClick={open}>Open in main window</Button>;
}
