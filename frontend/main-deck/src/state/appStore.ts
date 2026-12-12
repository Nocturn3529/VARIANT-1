import DECK_ROUTES from "../../../../deck-routes.json";
import {SETTINGS_PAGES} from "./settingsCatalog";
import {closeCompactPane, hidePane, PANE, revealPane} from "../workbench/workbenchStore";
import {getDeckRuntime} from "../runtime/runtimeBridge";
import {createExternalStore} from "./createModuleStore";
import {focusNativeWindow, nativeUtilityKey} from "../workbench/nativeWindowStore";

export type PrimaryView =
  | "chat"
  | "memory"
  | "automations"
  | "overview"
  | "runtime"
  | "settings";

export type WorkspaceView = Exclude<PrimaryView, "settings">;

export type SettingsCategory =
  | "general"
  | "providers"
  | "provider-keys"
  | "custom-endpoints"
  | "local-models"
  | "provider-routing"
  | "tools-keys"
  | "search"
  | "browser"
  | "desktop"
  | "voice"
  | "messaging"
  | "plugins"
  | "session-context"
  | "about";

export type AppState = Readonly<{
  view: PrimaryView;
  runtimeOpen: boolean;
  settingsReturnView: WorkspaceView;
  settingsCategory: SettingsCategory;
}>;

const initialView = new URLSearchParams(window.location.search).get("view");
export const PRIMARY_VIEWS = DECK_ROUTES.primary as PrimaryView[];
const validViews = new Set<PrimaryView>(PRIMARY_VIEWS);
export function isPrimaryView(value: string): value is PrimaryView {
  return validViews.has(value as PrimaryView);
}
export function desktopSettingsCategory(view: string | null): SettingsCategory | undefined {
  return SETTINGS_PAGES.find(({id}) => DECK_ROUTES.desktopSettings.includes(id) && view === `settings:${id}`)?.id;
}
const initialCategory = desktopSettingsCategory(initialView);
const requestedInitialView = initialCategory ? "settings" : validViews.has(initialView as PrimaryView)
  ? initialView as PrimaryView
  : "chat";
const store = createExternalStore<AppState>({
  view: requestedInitialView === "memory" ? "settings" : requestedInitialView === "runtime" ? "chat" : requestedInitialView,
  runtimeOpen: requestedInitialView === "runtime",
  settingsReturnView: "chat",
  settingsCategory: requestedInitialView === "memory" ? "session-context" : initialCategory ?? "general",
});

export function navigateTo(view: PrimaryView): void {
  const runtimeOpen = view === "runtime";
  if (runtimeOpen) view = "chat";
  if (store.getState().runtimeOpen !== runtimeOpen) store.setState({runtimeOpen});
  if (["overview", "automations"].includes(view) && focusNativeWindow(nativeUtilityKey(view))) return;
  if (view === "memory") {
    selectSettingsCategory("session-context");
    navigateTo("settings");
    return;
  }
  const state = store.getState();
  if (state.view === view) return;
  closeCompactPane();
  if (view === "settings") {
    store.setState({
      view,
      settingsReturnView: "chat",
    });
    getDeckRuntime()?.setView(view);
    return;
  }
  store.setState({
    view,
    settingsReturnView: "chat",
  });
  getDeckRuntime()?.setView(view);
}

export function closeSettings(): void {
  const state = store.getState();
  if (state.view !== "settings") return;
  navigateTo(state.settingsReturnView);
}

export function selectSettingsCategory(category: SettingsCategory): void {
  const state = store.getState();
  if (state.settingsCategory === category) return;
  store.setState({settingsCategory: category});
  getDeckRuntime()?.setSettingsCategory(category);
}

export function collapseHistory(): void {
  hidePane(PANE.history);
}

export function revealHistory(): void {
  revealPane(PANE.history, "left");
}

export function closeMobileHistory(): void {
  closeCompactPane(PANE.history);
}

export function getAppState(): AppState {
  return store.getState();
}

export function useAppState(): AppState {
  return store.useStore();
}
