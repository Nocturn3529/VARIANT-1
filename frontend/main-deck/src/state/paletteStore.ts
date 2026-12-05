import {createExternalStore} from "./createModuleStore";
import type {IconName} from "../ui/Icon";

export type PaletteAction = {id: string; label: string; group: string; icon: IconName; detail?: string; run: () => unknown};

export function filterPaletteActions(actions: readonly PaletteAction[], query: string) {
  const terms = query.toLowerCase().trim().split(/\s+/).filter(Boolean);
  return actions.filter(item => terms.every(term => `${item.label} ${item.group} ${item.detail || ""}`.toLowerCase().includes(term))).slice(0, 60);
}

const store = createExternalStore<{open: boolean; mode: "all" | "windows"}>({open: false, mode: "all"});
export const usePalette = store.useStore;
export function openPalette(mode: "all" | "windows" = "all"): void {
  void window.variant1Deck?.controlNativeWindow?.("deck", "focus");
  store.replaceState({open: true, mode});
}
export function closePalette(): void { store.setState({open: false}); }
