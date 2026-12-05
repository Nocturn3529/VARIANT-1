import {lazy, Suspense, useEffect} from "react";
import {openPalette, usePalette} from "../state/paletteStore";
import {useNativeWindows} from "../workbench/nativeWindowStore";
import {primaryShortcut} from "./keyboardShortcuts";

export {filterPaletteActions, type PaletteAction} from "../state/paletteStore";

const PaletteDialog = lazy(() => import("../deferred/destinations").then(module => ({default: module.PaletteDialog})));

export function ActionPalette() {
  const state = usePalette();
  const windows = useNativeWindows();
  useEffect(() => {
    const key = (event: KeyboardEvent) => {
      if (primaryShortcut(event) && !event.shiftKey && !event.altKey && event.key.toLowerCase() === "k" && !event.isComposing) {
        event.preventDefault(); event.stopPropagation(); openPalette();
      }
    };
    const documents = [document, ...Object.values(windows).flatMap(record => record.document ? [record.document] : [])];
    documents.forEach(owner => owner.addEventListener("keydown", key, true));
    return () => documents.forEach(owner => owner.removeEventListener("keydown", key, true));
  }, [windows]);
  return state.open ? <Suspense fallback={null}><PaletteDialog key={state.mode} mode={state.mode}/></Suspense> : null;
}
