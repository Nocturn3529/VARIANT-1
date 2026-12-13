import {detachedChatId} from "../runtime/viewIdentity";
import {openDetachedChat, chatIsDetached, dockChat} from "./chatWindowStore";
import {unregisterChatView, registerChatView, resolveChatPane, openChatView} from "./chatViewStore";
import {getSessionState} from "../state/sessionStore";
import {dockAllNativeWindows, nativeWindowPlacements, parseNativePlacements, type NativeWindowPlacement} from "./nativeWindowStore";
import {createExternalStore} from "../state/createModuleStore";
import {DECK_BREAKPOINT} from "../layout";
import {getAppearance} from "../state/appearanceStore";
import {canClosePreviewTabs,closePreview,closePreviewTabs,getPreviewState,closedPreviewOwner,reopenPreview,selectPreview} from "./previewStore";
import {isSidePane} from "./trackModel";
import {browserWindowSize, DEFAULT_BROWSER_VIEWPORT} from "./browserViewport";
import {closeNativePaneWindows, closeNativeWindow, focusNativeWindow, nativeSurfaceDocument, hasNativeWindow, nativePaneKey, openNativeWindow} from "./nativeWindowStore";
import {
  allPaneIds,
  findGroupOfPane,
  paneDropPosition,
  group,
  insertAtGroup,
  isLayoutNode,
  isChatPane,
  mapGroups,
  restoreWorkbenchLayout,
  movePane,
  normalize,
  removePane,
  reorderPane,
  setActivePane,
  setGroupMinimized,
  setGroupTabStrip,
  split,
  updateSplitWeights,
  type DropPosition,
  type LayoutNode,
  type TabStripMode,
} from "./layoutModel";

export const PANE = {
  history: "history",
  workspace: "workspace",
  files: "files",
  review: "review",
  terminal: "terminal",
} as const;


export function chatPaneId(kind:string,chatId=getSessionState().displayedSessionId || ""):string {
  return ["files","review","terminal"].includes(kind) && chatId ? `owned:${kind}:${chatId}` : kind;
}
export function paneOwner(id:string):string {return id.startsWith("owned:") ? id.split(":").slice(2).join(":") : "";}

const LAYOUT_KEY = "variant1.workbench.layout.v1";
const HIDDEN_KEY = "variant1.workbench.hidden.v1";
const CLOSED_KEY = "variant1.workbench.closed.v1";
const PRESETS_KEY = "variant1.workbench.presets.v1";
let restoredLayout = false;
let restoredVisibility = false;
let automaticEmptyChat: string | null = null;
let initialOwnerAdopted = false;

export type WorkbenchState = Readonly<{
  floating: Readonly<Record<string, {left: number; top: number; width: number; height: number}>>;
  layout: LayoutNode;
  hidden: Readonly<Record<string, boolean>>;
  activeGroupId: string;
  hoveredGroupId: string;
  editMode: boolean;
  lastClosed: readonly string[];
  compact: boolean;
  historyDrawer: boolean;
  overlayPaneId: string | null;
}>;

function defaultLayout(): LayoutNode {
  return split("row", [
    group([PANE.history], {id: "group-history"}),
    group([PANE.workspace], {id: "group-workspace"}),
    split("column", [
      split("row", [
        group([PANE.review], {id: "group-review"}),
        group([PANE.files], {id: "group-files"}),
      ], [1, 1.2], "split-right-top"),
      group([PANE.terminal], {id: "group-terminal", minimized: true}),
    ], [1.6, 1], "split-right"),
  ], [1, 3.4, 1.25], "split-root");
}

function builtInPreset(id: string): LayoutNode | null {
  if (id === "default") return defaultLayout();
  if (id === "focus") return split("row", [
    group([PANE.history]),
    group([PANE.workspace]), group([PANE.files, PANE.review, PANE.terminal]),
  ], [1, 4.6, 1]);
  if (id === "terminal-deck") return split("row", [
    group([PANE.history]),
    split("column", [
      split("row", [group([PANE.workspace]), group([PANE.files, PANE.review])], [3.2, 1.2]),
      group([PANE.terminal]),
    ], [3, 1]),
  ], [1, 4]);
  if (id === "quad") return split("row", [
    group([PANE.history]),
    split("column", [
      split("row", [group([PANE.workspace]), group([PANE.files])], [3, 1]),
      split("row", [group([PANE.terminal]), group([PANE.review])], [1.4, 1]),
    ], [3, 1]),
  ], [1, 4]);
  return null;
}

export type WorkbenchPreset = {id: string; name: string; user: boolean};

function presetPane(id: string): string {
  if (id.startsWith("preview:") || id.startsWith("chatview:")) return "";
  return id.startsWith("owned:") ? id.split(":")[1] : id;
}
function mapPresetLayout(node: LayoutNode, owner: string): LayoutNode {
  return node.type === "group" ? {...node,
    panes: node.panes.map(presetPane).filter(Boolean).map(id => chatPaneId(id, owner)),
    active: chatPaneId(presetPane(node.active), owner)} : {...node, children: node.children.map(child => mapPresetLayout(child, owner))};
}
function presetHidden(hidden: Readonly<Record<string, boolean>>, owner: string): Record<string, boolean> {
  return Object.fromEntries(Object.entries(hidden).flatMap(([id, value]) => {
    const key = id.startsWith("right:") ? (owner ? `right:${owner}` : "right") : id === "right" ? (owner ? `right:${owner}` : "right") : chatPaneId(presetPane(id), owner);
    return key ? [[key, value]] : [];
  }));
}

function userPresets(): Record<string, {name: string; layout: LayoutNode; hidden?: Record<string, boolean>; windows: NativeWindowPlacement[]}> {
  try {
    const raw: unknown = JSON.parse(window.localStorage?.getItem(PRESETS_KEY) || "{}");
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return {};
    return Object.fromEntries(Object.entries(raw as Record<string, unknown>).flatMap(([id, value]) => {
      if (!value || typeof value !== "object") return [];
      const row = value as Record<string, unknown>;
      return typeof row.name === "string" && isLayoutNode(row.layout) ? [[id, {name: row.name, layout: row.layout, windows: parseNativePlacements(row.windows),
        hidden: row.hidden && typeof row.hidden === "object" ? Object.fromEntries(Object.entries(row.hidden).filter(([, value]) => typeof value === "boolean")) as Record<string, boolean> : undefined}]] : [];
    }));
  } catch { return {}; }
}

export function listWorkbenchPresets(): WorkbenchPreset[] {
  return [
    {id: "default", name: "Default", user: false},
    {id: "focus", name: "Focus", user: false},
    {id: "terminal-deck", name: "Terminal deck", user: false},
    {id: "quad", name: "Quad", user: false},
    ...Object.entries(userPresets()).map(([id, value]) => ({id, name: value.name, user: true})),
  ];
}

export function getWorkbenchPreset(id: string) {
  const builtIn = builtInPreset(id);
  if (builtIn) return {layout: builtIn, hidden: undefined, windows: []};
  const saved = userPresets()[id];
  return saved && {...saved, layout: restoreWorkbenchLayout(saved.layout)};
}

function withLivePanes(layout: LayoutNode, owner: string): LayoutNode {
  const chat = findGroupOfPane(layout, PANE.workspace);
  if (!chat) return layout;
  let toolGroup = findGroupOfPane(layout, chatPaneId(PANE.files, owner));
  for (const tab of getPreviewState().tabs.filter(tab => (tab.ownerChatId || "") === owner)) {
    const pane = `preview:${tab.id}`;
    layout = insertAtGroup(layout, toolGroup?.id || chat.id, pane, toolGroup ? "center" : "right") || layout;
    toolGroup = findGroupOfPane(layout, pane);
  }
  let tile = chat;
  for (const pane of allPaneIds(store.getState().layout).filter(id => id.startsWith("chatview:"))) {
    layout = insertAtGroup(layout, tile.id, pane, "right") || layout;
    tile = findGroupOfPane(layout, pane) || tile;
  }
  return layout;
}

export function applyWorkbenchPreset(id: string): boolean {
  const saved = getWorkbenchPreset(id);
  if (!saved) return false;
  const owner = getSessionState().displayedSessionId || "";
  const base = normalize(mapPresetLayout(saved.layout, owner));
  if (!base) return false;
  const layout = withLivePanes(base, owner);
  const hidden: Record<string, boolean> = saved.hidden
    ? {...presetHidden(saved.hidden, owner), [PANE.workspace]: false}
    : {files: true, review: true, terminal: true};
  if (id === "focus") {
    for (const pane of allPaneIds(layout)) {
      if (pane !== PANE.history && !isChatPane(pane)) hidden[pane] = true;
    }
  }
  dockAllNativeWindows();
  replace({layout, floating: {}, hidden});
  for (const placement of saved.windows) {
    const isPane = placement.id.startsWith("pane:");
    const group = isPane ? findGroupById(layout, placement.id.slice(5)) : null;
    if (isPane && (!group || group.panes.some(id => id === PANE.workspace || id === PANE.history || id.startsWith("chatview:")))) continue;
    openNativeWindow(placement.id, placement.title, {...placement, screen: true});
  }
  return true;
}

export async function saveWorkbenchPreset(name: string): Promise<string | null> {
  const trimmed = name.trim();
  if (!trimmed) return null;
  const id = `user-${trimmed.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "") || Date.now().toString(36)}`;
  const current = getSessionState().displayedSessionId || "";
  let currentLayout = store.getState().layout;
  for (const id of allPaneIds(currentLayout)) if (paneOwner(id) && paneOwner(id) !== current) currentLayout = removePane(currentLayout, id) || currentLayout;
  const layout = normalize(mapPresetLayout(currentLayout, ""));
  if (!layout) return null;
  const hidden = presetHidden(Object.fromEntries(Object.entries(store.getState().hidden).filter(([id]) =>
    (!paneOwner(id) || paneOwner(id) === current) && (!id.startsWith("right:") || id === `right:${current}`))), "");
  let windows: NativeWindowPlacement[];
  try { windows = await nativeWindowPlacements(); } catch { return null; }
  const presets = userPresets();
  presets[id] = {name: trimmed, layout, hidden, windows};
  try { window.localStorage?.setItem(PRESETS_KEY, JSON.stringify(presets)); } catch { return null; }
  return id;
}

export function deleteWorkbenchPreset(id: string): void {
  const presets = userPresets();
  if (!presets[id]) return;
  delete presets[id];
  try { window.localStorage?.setItem(PRESETS_KEY, JSON.stringify(presets)); } catch {  }
}

function readLayout(): LayoutNode {
  try {
    const value: unknown = JSON.parse(window.localStorage?.getItem(LAYOUT_KEY) || "null");
    if (isLayoutNode(value) && allPaneIds(value).includes(PANE.workspace)) { restoredLayout = true; return restoreWorkbenchLayout(value); }
  } catch {
  }
  return defaultLayout();
}

function readHidden(): Record<string, boolean> {
  try {
    const value: unknown = JSON.parse(window.localStorage?.getItem(HIDDEN_KEY) || "null");
    if (value && typeof value === "object" && !Array.isArray(value)) {
      restoredVisibility = true;
      return Object.fromEntries(Object.entries(value as Record<string, unknown>).filter(([key]) => key !== PANE.workspace).map(([key, hidden]) => [key, !!hidden]));
    }
  } catch {
  }
  return {review: true,files:true,terminal:true};
}

function readClosed(): string[] {
  try {
    const value: unknown = JSON.parse(window.localStorage?.getItem(CLOSED_KEY) || "[]");
    return Array.isArray(value) ? value.filter(item => typeof item === "string").slice(-20) : [];
  } catch {
    return [];
  }
}

export function workbenchViewport(width: number, density = getAppearance().density) {
  const compact = width <= DECK_BREAKPOINT.narrow;
  return {compact, historyDrawer: compact || (density === "comfortable" && width <= DECK_BREAKPOINT.wide)};
}

export function paneUsesDrawer(id: string, state: Pick<WorkbenchState, "compact" | "historyDrawer">): boolean {
  return id === PANE.history ? state.historyDrawer : state.compact && isSidePane(id);
}

const store = createExternalStore<WorkbenchState>({
  floating: {},
  layout: readLayout(),
  hidden: readHidden(),
  activeGroupId: "group-workspace",
  hoveredGroupId: "",
  editMode: false,
  lastClosed: readClosed(),
  ...workbenchViewport(window.innerWidth),
  overlayPaneId: null,
});

// Native windows are never restored automatically. Fold any visible popout
// back into its owner's dock, including when the user hid the dock separately.
function saveDockedLayout() {
  if (detachedChatId()) return;
  const state = store.getState();
  const hidden = {...state.hidden};
  let changed = false;
  for (const pane of allPaneIds(state.layout)) {
    if (!isWorkbenchPaneDetached(pane, state) || !isWorkbenchPaneVisible(pane, state)) continue;
    const owner = paneOwner(pane) || getPreviewState().tabs.find(t => `preview:${t.id}` === pane)?.ownerChatId;
    if (owner && hidden[`right:${owner}`]) {
      delete hidden[`right:${owner}`];
      changed = true;
    }
  }
  if (changed) {
    try { window.localStorage?.setItem(HIDDEN_KEY, JSON.stringify(hidden)); } catch {}
  }
}
if (typeof window !== "undefined") window.addEventListener?.("pagehide", saveDockedLayout);

function persist(state: WorkbenchState): void {
  if(detachedChatId())return;
  try {
    window.localStorage?.setItem(LAYOUT_KEY, JSON.stringify(state.layout));
    window.localStorage?.setItem(HIDDEN_KEY, JSON.stringify(state.hidden));
    window.localStorage?.setItem(CLOSED_KEY, JSON.stringify(state.lastClosed));
  } catch {
  }
}

function replace(patch: Partial<WorkbenchState>, automatic = false): void {
  if (!automatic && (patch.hidden || patch.layout)) automaticEmptyChat = null;
  const next = {...store.getState(), ...patch};
  store.replaceState(next);
  persist(next);
}

export function getWorkbenchState(): WorkbenchState {
  return store.getState();
}

export function useWorkbenchState(): WorkbenchState {
  return store.useStore();
}

function paneChat(id: string): string {
  return id === PANE.workspace ? getSessionState().displayedSessionId || "" : id.startsWith("chatview:") ? id.slice(9) : "";
}

export function isWorkbenchPaneDetached(paneId: string, state = store.getState()): boolean {
  if (isChatPane(paneId)) return chatIsDetached(paneChat(paneId));
  paneId=chatPaneId(paneId);
  const groupValue = findGroupOfPane(state.layout, paneId);
  return !!groupValue && hasNativeWindow(nativePaneKey(groupValue.id));
}

export function detachWorkbenchPane(paneId: string): void {
  if(paneId.startsWith("chatview:")) {
    const id=paneId.slice(9),title=getSessionState().items.find(s=>s.id===id)?.title || "Chat";
    void openDetachedChat(id,title);return;
  }
  paneId=chatPaneId(paneId);
  const state = store.getState();
  let groupValue = findGroupOfPane(state.layout, paneId);
  if ((state.compact && !window.variant1Deck?.supportsNativeWindows) || !groupValue || paneId === PANE.workspace || paneId === PANE.history) return;
  const element = document.querySelector<HTMLElement>(`[data-group-id="${CSS.escape(groupValue.id)}"]`);
  const rect = element?.getBoundingClientRect();
  const host = document.querySelector<HTMLElement>(".workbench")?.getBoundingClientRect();
  if (!rect || !host) return;
  if (groupValue.panes.includes(PANE.workspace) || groupValue.panes.includes(PANE.history) || groupValue.panes.some(id=>id.startsWith("chatview:"))) {
    if (!window.variant1Deck?.supportsNativeWindows) return;
    const layout = movePane(state.layout, paneId, {groupId: groupValue.id, position: "right"});
    groupValue = findGroupOfPane(layout, paneId);
    if (!groupValue || groupValue.panes.includes(PANE.workspace)) return;
    replace({layout, hidden: {...state.hidden, [paneId]: false}});
  }
  if (window.variant1Deck?.supportsNativeWindows) {
    closeCompactPane();
    if (groupValue.minimized) replace({layout: setGroupMinimized(store.getState().layout, groupValue.id, false)});
    const title = paneId === PANE.history ? "Agent sessions" : element?.querySelector(".workbench-tab.is-active span")?.textContent
      || ((paneId.startsWith("owned:") ? paneId.split(":")[1] : paneId).replace(/^./, letter => letter.toUpperCase()));
    const browserSizes = getPreviewState().tabs.filter(tab => tab.target.kind === "url" && groupValue!.panes.includes(`preview:${tab.id}`))
      .map(tab => browserWindowSize(tab.viewport || DEFAULT_BROWSER_VIEWPORT));
    openNativeWindow(nativePaneKey(groupValue.id), title, {
      width: Math.max(340, rect.width, ...browserSizes.map(size => size.width)),
      height: Math.max(360, rect.height, ...browserSizes.map(size => size.height)), left: rect.left + 24, top: rect.top + 24,
    });
    return;
  }
  const width = Math.min(Math.max(rect.width, 280), Math.max(200, host.width - 24));
  const height = Math.min(Math.max(rect.height, 300), Math.max(160, host.height - 24));
  replace({layout: groupValue.minimized ? setGroupMinimized(state.layout, groupValue.id, false) : state.layout, floating: {...state.floating, [groupValue.id]: {
    width, height,
    left: Math.max(host.left + 12, Math.min(rect.left + 12, host.right - width - 12)),
    top: Math.max(host.top + 12, Math.min(rect.top + 12, host.bottom - height - 12)),
  }}});
}

export function dockWorkbenchGroup(groupId: string): void {
  closeNativeWindow(nativePaneKey(groupId), true);
  const floating = {...store.getState().floating};
  delete floating[groupId];
  store.setState({floating});
}
export function canCloseWorkbenchGroup(groupId:string):boolean {
  const groupValue=findGroupOfPane(store.getState().layout,findGroupActivePane(store.getState().layout,groupId));
  return canClosePreviewTabs((groupValue?.panes || []).filter(id=>id.startsWith("preview:")).map(id=>id.slice(8)));
}
export function closeWorkbenchGroup(groupId:string,confirmed=false):void {
  if(!confirmed && !canCloseWorkbenchGroup(groupId))return;
  const state=store.getState(),groupValue=findGroupOfPane(state.layout,findGroupActivePane(state.layout,groupId));
  if(!groupValue)return;
  const panes=groupValue.panes.filter(id=>id!==PANE.workspace && id!==PANE.history);
  closePreviewTabs(panes.filter(id=>id.startsWith("preview:")).map(id=>id.slice(8)),true);
  const hidden={...store.getState().hidden};for(const id of panes)hidden[id]=true;
  let layout=store.getState().layout;for(const id of panes)if(id.startsWith("preview:") || id.startsWith("chatview:")){
    layout=removePane(layout,id) || layout;
    if(id.startsWith("chatview:"))unregisterChatView(id.slice(9));
  }
  replace({layout,hidden,lastClosed:[...state.lastClosed.filter(id=>!panes.includes(id)),...panes].slice(-20),overlayPaneId:panes.includes(state.overlayPaneId || "") ? null : state.overlayPaneId});
}

export function positionFloatingGroup(groupId: string, left: number, top: number): void {
  const state = store.getState();
  const value = state.floating[groupId];
  if (value) store.setState({floating: {...state.floating, [groupId]: {...value, left, top}}});
}

export function isWorkbenchPaneVisible(
  paneId: string,
  state: WorkbenchState = store.getState(),
): boolean {
  paneId=chatPaneId(paneId);
  const groupValue = findGroupOfPane(state.layout, paneId);
  if (isChatPane(paneId) && (resolveChatPane(paneId) !== paneId || chatIsDetached(paneChat(paneId)))) return false;
  if (groupValue && hasNativeWindow(nativePaneKey(groupValue.id))) return !state.hidden[paneId] && groupValue.active === paneId;
  const owner = paneOwner(paneId) || (paneId.startsWith("preview:") ? getPreviewState().tabs.find(tab => `preview:${tab.id}` === paneId)?.ownerChatId || "" : "");
  if (owner && state.hidden[`right:${owner}`]) return false;
  if (paneUsesDrawer(paneId, state)) return state.overlayPaneId === paneId;
  if (!groupValue || state.hidden[paneId] || groupValue.minimized) return false;
  const visible = groupValue.panes.filter(id => !state.hidden[id] && !paneUsesDrawer(id, state));
  return (visible.includes(groupValue.active) ? groupValue.active : visible[0]) === paneId;
}

export function noteActiveGroup(groupId: string): void {
  if (store.getState().activeGroupId !== groupId) replace({activeGroupId: groupId});
}

export function noteHoveredGroup(groupId: string): void {
  if (store.getState().hoveredGroupId !== groupId) replace({hoveredGroupId: groupId});
}

export function selectPane(groupId: string, paneId: string): void {
  const state = store.getState();
  if (findGroupOfPane(state.layout, paneId)?.id !== groupId) return;
  replace({
    layout: setActivePane(state.layout, groupId, paneId),
    hidden: {...state.hidden, [paneId]: false},
    activeGroupId: groupId,
    ...(paneUsesDrawer(paneId, state) && !hasNativeWindow(nativePaneKey(groupId)) ? {overlayPaneId: paneId} : {}),
  });
  if (paneId.startsWith("preview:")) selectPreview(paneId.slice("preview:".length));
}

function insertionAnchor(layout: LayoutNode, placement: "left" | "right" | "bottom" | "main"): {
  groupId: string;
  position: DropPosition;
} {
  const workspace = findGroupOfPane(layout, PANE.workspace);
  if (placement === "left") return {groupId: workspace?.id || "group-workspace", position: "left"};
  if (placement === "bottom") return {groupId: workspace?.id || "group-workspace", position: "bottom"};
  if (placement === "main") return {groupId: workspace?.id || "group-workspace", position: "center"};
  const files = findGroupOfPane(layout, chatPaneId(PANE.files));
  return {groupId: files?.id || workspace?.id || "group-workspace", position: "right"};
}

export function revealPane(
  paneId: string,
  placement: "left" | "right" | "bottom" | "main" = "right",
  stackWith?: string,
): void {
  paneId=resolveChatPane(chatPaneId(paneId));
  const state = store.getState();
  let layout = state.layout;
  let target = findGroupOfPane(layout, paneId);
  if (paneId === PANE.history && state.historyDrawer && !state.compact && target) {
    store.setState({overlayPaneId: paneId});
    return;
  }
  if (!target) {
    const stack = stackWith ? findGroupOfPane(layout, stackWith) : null;
    const anchor = stack
      ? {groupId: stack.id, position: "center" as const}
      : insertionAnchor(layout, placement);
    layout = insertAtGroup(layout, anchor.groupId, paneId, anchor.position) || layout;
    target = findGroupOfPane(layout, paneId);
  }
  if (target) layout = setActivePane(layout, target.id, paneId);
  if (target && focusNativeWindow(nativePaneKey(target.id))) {
    replace({layout, hidden: {...state.hidden, [paneId]: false}});
    return;
  }
  replace({layout, hidden: {...state.hidden, [paneId]: false, [`right:${paneOwner(paneId) || getPreviewState().tabs.find(t=>`preview:${t.id}`===paneId)?.ownerChatId || getSessionState().displayedSessionId || ""}`]:false}, activeGroupId: target?.id || state.activeGroupId,
    ...(paneUsesDrawer(paneId, state) ? {overlayPaneId: paneId} : {})});
}

function previewStackAnchor(tabId: string, fromAgent = false): string | undefined {
  const tabs = getPreviewState().tabs;
  const tab = tabs.find(item => item.id === tabId);
  if (!tab) return undefined;
  const {layout, activeGroupId} = store.getState();
  if (tab.openerId && findGroupOfPane(layout, `preview:${tab.openerId}`)) return `preview:${tab.openerId}`;
  const candidates = tabs.filter(item => item.id !== tabId && item.ownerChatId === tab.ownerChatId
    && findGroupOfPane(layout, `preview:${item.id}`));
  if (tab.target.kind === "url") {
    // A browser popout is the chat's browser surface, even while the dock is hidden.
    const detached = candidates.filter(item => item.target.kind === "url" && isWorkbenchPaneDetached(`preview:${item.id}`));
    const preferred = detached.find(item => findGroupOfPane(layout, `preview:${item.id}`)?.id === activeGroupId) || detached[0];
    if (preferred) return `preview:${preferred.id}`;
  }
  const anchor = candidates.find(item => item.target.kind === tab.target.kind)
    || candidates.find(item => !fromAgent || !isWorkbenchPaneDetached(`preview:${item.id}`));
  const files = chatPaneId("files", tab.ownerChatId || "");
  return tab.target.kind === "directory" && findGroupOfPane(layout, files) ? files : anchor ? `preview:${anchor.id}` : undefined;
}

export function browserDetachedForOwner(tabId: string): boolean {
  const {layout} = store.getState();
  const pane = `preview:${tabId}`;
  const group = findGroupOfPane(layout, pane) || findGroupOfPane(layout, previewStackAnchor(tabId, true) || "");
  if (!group || !hasNativeWindow(nativePaneKey(group.id))) return false;
  const surface = nativeSurfaceDocument(nativePaneKey(group.id));
  return !!surface && !surface.hidden;
}

export function revealPreviewPane(tabId: string, {fromAgent = false} = {}): boolean {
  if (!getPreviewState().tabs.some(item => item.id === tabId)) return false;
  const pane = `preview:${tabId}`;
  const state = store.getState();
  const existing = findGroupOfPane(state.layout, pane);
  const stack = existing ? undefined : previewStackAnchor(tabId, fromAgent);
  const group = existing || (stack && findGroupOfPane(state.layout, stack));
  if (fromAgent && group && hasNativeWindow(nativePaneKey(group.id))) {
    // Switch tabs in place. Do not raise the window or reopen the main sidebar.
    const layout = existing ? setActivePane(state.layout, group.id, pane)
      : insertAtGroup(state.layout, group.id, pane, "center");
    if (!layout) return false;
    replace({layout, hidden: {...state.hidden, [pane]: false}});
  } else {
    revealPane(pane, "right", stack);
  }
  return isWorkbenchPaneVisible(pane);
}

export function placePreviewPaneInBackground(tabId: string): void {
  if (!getPreviewState().tabs.some(item => item.id === tabId)) return;
  const paneId = `preview:${tabId}`;
  const state = store.getState();
  if (findGroupOfPane(state.layout, paneId)) return;
  const stack = previewStackAnchor(tabId, true);
  const group = stack ? findGroupOfPane(state.layout, stack) : null;
  const anchor = group ? {groupId: group.id, position: "center" as const} : insertionAnchor(state.layout, "right");
  const layout = insertAtGroup(state.layout, anchor.groupId, paneId, anchor.position) || state.layout;
  const inserted = findGroupOfPane(layout, paneId);
  const previous = group?.active && group.active !== paneId ? group.active : "";
  replace({layout: inserted && previous ? setActivePane(layout, inserted.id, previous) : layout, hidden: {...state.hidden, [paneId]: true}});
}

export function setWorkbenchCompact(compact: boolean, historyDrawer = compact): void {
  const state = store.getState();
  if (state.compact !== compact || state.historyDrawer !== historyDrawer) store.setState({compact, historyDrawer, overlayPaneId: null});
}

export function closeCompactPane(id?: string): void {
  if (!id || store.getState().overlayPaneId === id) store.setState({overlayPaneId: null});
}

export function hidePane(paneId: string): void {
  paneId=chatPaneId(paneId);
  const state = store.getState();
  if (paneId === PANE.history && state.historyDrawer && !state.compact) { closeCompactPane(paneId); return; }
  if (paneId === PANE.workspace) return;
  replace({hidden: {...state.hidden, [paneId]: true}, overlayPaneId: state.overlayPaneId === paneId ? null : state.overlayPaneId});
}

export function togglePane(paneId: string, placement: "left" | "right" | "bottom" | "main" = "right"): void {
  paneId=chatPaneId(paneId);
  const state = store.getState();
  const nativeGroup = findGroupOfPane(state.layout, paneId);
  if (nativeGroup && hasNativeWindow(nativePaneKey(nativeGroup.id))) { revealPane(paneId, placement); return; }
  if (paneUsesDrawer(paneId, state) && state.overlayPaneId === paneId) {
    closeCompactPane();
    return;
  }
  if (isWorkbenchPaneVisible(paneId, state)) hidePane(paneId);
  else revealPane(paneId, placement);
}

export function closePane(paneId: string): void {
  paneId=chatPaneId(paneId);
  if (paneId === PANE.workspace) return;
  if (paneId.startsWith("owned:") && ["files","review","terminal"].includes(paneId.split(":")[1])) {hidePane(paneId);return;}
  if (([PANE.workspace, PANE.history, PANE.files, PANE.review] as readonly string[]).includes(paneId)) {
    hidePane(paneId);
    return;
  }
  if (paneId === PANE.terminal) {
    hidePane(paneId);
    return;
  }
  if (paneId.startsWith("preview:") && !closePreview(paneId.slice("preview:".length))) return;
  if (paneId.startsWith("chatview:")) unregisterChatView(paneId.slice(9));
  const state = store.getState();
  const layout = removePane(state.layout, paneId) || state.layout;
  replace({
    layout,
    hidden: {...state.hidden, [paneId]: true},
    lastClosed: [...state.lastClosed.filter(item => item !== paneId), paneId].slice(-20),
  });
}

export function forgetPane(paneId: string): void {
  const state = store.getState();
  const layout = removePane(state.layout, paneId) || state.layout;
  const hidden = {...state.hidden};
  delete hidden[paneId];
  if (paneId.startsWith("chatview:")) unregisterChatView(paneId.slice(9));
  replace({layout, hidden,lastClosed:state.lastClosed.filter(id=>id!==paneId)});
}

export function reopenLastClosed(owner = getSessionState().displayedSessionId || "", groupId?: string): string | null {
  const state = store.getState();
  const paneId = [...state.lastClosed].reverse().find(id => {
    if (id.startsWith("preview:")) return closedPreviewOwner(id.slice(8)) === owner;
    if (groupId) return false;
    return id.startsWith("chatview:") ? id.slice(9) === owner : paneOwner(id) === owner;
  });
  if (paneId) replace({lastClosed: state.lastClosed.filter(id => id !== paneId)});
  if (!paneId || paneId.startsWith("preview:")) {
    const id = reopenPreview(paneId?.slice(8), owner);
    if (!id) return null;
    const group = groupId && findGroupById(state.layout, groupId);
    if (group) revealPane(`preview:${id}`, "right", group.active);
    else revealPreviewPane(id);
    return `preview:${id}`;
  }
  if (paneId.startsWith("chatview:")) {
    const id = paneId.slice(9);
    openChatView(id, getSessionState().items.find(row => row.id === id)?.title || "Chat");
  } else revealPane(paneId, "right");
  return paneId;
}

// Preview and commit must reject the same destinations and move the same
// pane. In particular, never create a second chat from a history drag.
export function planWorkbenchMove(
  rawId: string, groupId: string, requested: DropPosition, before?: string | null,
) {
  const state = store.getState();
  const paneId = resolveChatPane(rawId);
  const source = findGroupOfPane(state.layout, paneId);
  const target = findGroupById(state.layout, groupId);
  const position = target && paneDropPosition(paneId, target, requested);
  if (!target || !position || before === paneId || paneUsesDrawer(paneId, state)) return null;
  if (hasNativeWindow(nativePaneKey(groupId)) || state.floating[groupId]) return null;
  if (source && hasNativeWindow(nativePaneKey(source.id))) return null;
  const chatId = paneChat(paneId);
  const sessions = getSessionState();
  const session = !source && chatId && (sessions.items.find(item => item.id === chatId)
    || sessions.searchResults?.find(item => item.id === chatId));
  if (!source && !session) return null;
  if (position === "center") {
    const owner = (id: string) => paneOwner(id) || getPreviewState().tabs.find(tab => `preview:${tab.id}` === id)?.ownerChatId;
    const from = owner(paneId);
    if (from && target.panes.some(id => owner(id) && owner(id) !== from)) return null;
  }
  let layout = movePane(state.layout, paneId, {groupId, position, before});
  if (layout === state.layout) return null;
  const destination = findGroupOfPane(layout, paneId);
  if (!destination) return null;
  if (position === "center" && source?.id === groupId) {
    // Reordering an inactive or collapsed tab must not also open it.
    layout = reorderPane(state.layout, groupId, paneId, before ?? null);
  } else if (destination.minimized || destination.tabStrip === "never") {
    layout = setActivePane(setGroupTabStrip(layout, destination.id, undefined), destination.id, paneId);
  }
  return {layout, paneId, position, destination: destination.id, session, chatId, source};
}

export function moveWorkbenchPane(
  rawId: string, groupId: string, position: DropPosition, before?: string | null,
): void {
  const plan = planWorkbenchMove(rawId, groupId, position, before);
  if (!plan) return;
  if (chatIsDetached(plan.chatId)) {
    dockChat(plan.chatId, () => moveWorkbenchPane(`chatview:${plan.chatId}`, groupId, position, before));
    return;
  }
  const {layout, session, paneId, destination, source} = plan;
  if (session) registerChatView(session.id, session.title || "New chat");
  const state = store.getState();
  if (source && state.floating[source.id]) dockWorkbenchGroup(source.id);
  replace({layout, hidden: {...state.hidden, [paneId]: false}, activeGroupId: destination,
    overlayPaneId: null, hoveredGroupId: ""});
  if (paneId.startsWith("preview:") && (plan.position !== "center" || source?.id !== groupId)) selectPreview(paneId.slice(8));
}

export function reorderWorkbenchPane(groupId: string, paneId: string, before: string | null): void {
  const state = store.getState();
  if(findGroupOfPane(state.layout,paneId)?.id!==groupId){moveWorkbenchPane(paneId,groupId,"center",before);return;}
  replace({layout: reorderPane(state.layout, groupId, paneId, before)});
}

let layoutSaveTimer:ReturnType<typeof setTimeout>|null=null;
export function flushWorkbenchLayout():void {if(layoutSaveTimer)clearTimeout(layoutSaveTimer);layoutSaveTimer=null;persist(store.getState());}
export function setWorkbenchSplitWeights(splitId: string, weights: readonly number[], sizes?: Readonly<Record<string, number>>, transient=false): void {
  const state = store.getState();
  if(!transient){replace({layout:updateSplitWeights(state.layout,splitId,weights,sizes)});return;}
  store.replaceState({...state,layout:updateSplitWeights(state.layout,splitId,weights,sizes)});
  if(layoutSaveTimer)clearTimeout(layoutSaveTimer);layoutSaveTimer=setTimeout(flushWorkbenchLayout,150);
}

export function forgetChatWorkbench(chatId:string,previewIds:readonly string[]):void {
  const removed=new Set([...previewIds.map(id=>`preview:${id}`),`chatview:${chatId}`]);
  for(const id of allPaneIds(store.getState().layout))if(paneOwner(id)===chatId)removed.add(id);
  const groups=new Set([...removed].map(id=>findGroupOfPane(store.getState().layout,id)?.id).filter((id):id is string=>!!id));
  for(const id of groups)closeNativeWindow(nativePaneKey(id),true);
  const state=store.getState(),hidden={...state.hidden},floating={...state.floating};let layout=state.layout;
  for(const id of removed){layout=removePane(layout,id)||layout;delete hidden[id];}
  delete hidden[`right:${chatId}`];for(const id of groups)delete floating[id];
  unregisterChatView(chatId);
  replace({layout,hidden,floating,lastClosed:state.lastClosed.filter(id=>!removed.has(id)),overlayPaneId:removed.has(state.overlayPaneId||"")?null:state.overlayPaneId});
}

export function toggleGroupMinimized(groupId: string): void {
  const state = store.getState();
  const groupValue = findGroupOfPane(state.layout, findGroupActivePane(state.layout, groupId));
  replace({layout: setGroupMinimized(state.layout, groupId, !groupValue?.minimized)});
}

function findGroupActivePane(node: LayoutNode, groupId: string): string {
  if (node.type === "group") return node.id === groupId ? node.active : "";
  for (const child of node.children) {
    const value = findGroupActivePane(child, groupId);
    if (value) return value;
  }
  return "";
}

export function setWorkbenchTabStrip(groupId: string, mode?: TabStripMode): void {
  const state = store.getState();
  replace({layout: setGroupTabStrip(state.layout, groupId, mode)});
}

export function setWorkbenchEditMode(editMode: boolean): void {
  replace({editMode});
}

export function resetWorkbenchLayout(): void {
  closeNativePaneWindows();
  const owner=getSessionState().displayedSessionId || "";
  const layout=normalize(mapPresetLayout(defaultLayout(),owner))!;
  replace({
    floating: {},
    layout: withLivePanes(layout,owner),
    hidden: {files:true,review:true,terminal:true},
    activeGroupId: "group-workspace",
    hoveredGroupId: "",
    editMode: false,
    overlayPaneId: null,
  });
}


export function adoptWorkbenchOwner(owner: string): void {
  if (!owner) return;
  // Old layouts can have a pinned copy of the primary chat. Remove only
  // the redundant slot, never the session, draft or its owned tools.
  const alias = `chatview:${owner}`;
  if (findGroupOfPane(store.getState().layout, alias)) forgetPane(alias);
  const current = store.getState().layout;
  const stale = allPaneIds(current).some(id => id === PANE.files || id === PANE.review || id === PANE.terminal);
  if (!stale) return;
  const mapped = normalize(mapGroups(current, group => ({
    ...group,
    panes: group.panes.map(id => chatPaneId(id, owner)),
    active: chatPaneId(group.active, owner),
  })));
  if (!mapped) return;
  let hidden = store.getState().hidden;
  if (!initialOwnerAdopted && !restoredLayout && !restoredVisibility) {
    hidden = {...hidden, [chatPaneId("files", owner)]: true,
      [chatPaneId("review", owner)]: true, [chatPaneId("terminal", owner)]: true};
    automaticEmptyChat = owner;
  }
  initialOwnerAdopted = true;
  replace({layout: mapped, hidden}, true);
}

export function revealInitialProjectPane(owner: string): boolean {
  if (!owner || automaticEmptyChat !== owner) return false;
  automaticEmptyChat = null;
  revealPane(chatPaneId("files", owner), "right");
  return true;
}


function keyboardPanes(group: NonNullable<ReturnType<typeof findGroupOfPane>>, state: WorkbenchState): string[] {
  if (group.minimized) return [];
  const detached = hasNativeWindow(nativePaneKey(group.id)), current = getSessionState().displayedSessionId || "";
  return group.panes.filter(id => {
    if (state.hidden[id]) return false;
    if (detached) return true;
    const owner = paneOwner(id) || getPreviewState().tabs.find(tab => `preview:${tab.id}` === id)?.ownerChatId || "";
    if (["files","review","terminal"].includes(id)) return !current;
    if (id.startsWith("preview:") && !owner && current) return false;
    return !owner || (owner === current && !state.hidden[`right:${owner}`]);
  });
}

// Fallback focus and hover can belong to a different native window.
function shortcutGroup(state: WorkbenchState, focused?: string, nativeGroup?: string) {
  const id = nativeGroup || focused || state.hoveredGroupId || state.activeGroupId;
  if (hasNativeWindow(nativePaneKey(id)) !== !!nativeGroup) return null;
  return findGroupById(state.layout, id);
}

export function cycleFocusedGroup(direction: 1 | -1, focusedGroup?: string, nativeGroup?: string): string | null {
  const state = store.getState();
  const groupValue = shortcutGroup(state, focusedGroup, nativeGroup);
  if (!groupValue || groupValue.panes.length < 2) return null;
  const visible = keyboardPanes(groupValue, state);
  if (visible.length < 2) return null;
  const index = Math.max(0, visible.indexOf(groupValue.active));
  const paneId = visible[(index + direction + visible.length) % visible.length];
  selectPane(groupValue.id, paneId);
  return paneId;
}

export function activateFocusedSlot(slot: number, focusedGroup?: string, nativeGroup?: string): string | null {
  const state = store.getState();
  const groupValue = shortcutGroup(state, focusedGroup, nativeGroup);
  const panes = groupValue ? keyboardPanes(groupValue, state) : [];
  const paneId = panes[slot - 1];
  if (!groupValue || !paneId) return null;
  selectPane(groupValue.id, paneId);
  return paneId;
}

function findGroupById(node: LayoutNode, groupId: string): ReturnType<typeof findGroupOfPane> {
  if (node.type === "group") return node.id === groupId ? node : null;
  for (const child of node.children) {
    const match = findGroupById(child, groupId);
    if (match) return match;
  }
  return null;
}

export function closeFocusedPane(groupId?: string, nativeGroup?: string): string | null {
  const state = store.getState();
  const groupValue = shortcutGroup(state, groupId, nativeGroup);
  if (!groupValue || !keyboardPanes(groupValue, state).includes(groupValue.active)
    || !isWorkbenchPaneVisible(groupValue.active, state)) return null;
  if (groupValue.active === PANE.workspace) return null;
  closePane(groupValue.active);
  return groupValue.active;
}

export function __resetWorkbenchForTests(pristine = false): void {
  restoredLayout = !pristine;
  restoredVisibility = !pristine;
  initialOwnerAdopted = false;
  automaticEmptyChat = null;
  if(layoutSaveTimer)clearTimeout(layoutSaveTimer);layoutSaveTimer=null;
  store.replaceState({
    floating: {},
    layout: defaultLayout(),
    hidden: {review: true},
    activeGroupId: "group-workspace",
    hoveredGroupId: "",
    editMode: false,
    lastClosed: [],
    ...workbenchViewport(window.innerWidth),
    overlayPaneId: null,
  });
}

export function rightPanelsHidden(chatId=getSessionState().displayedSessionId || ""):boolean {return !!store.getState().hidden[`right:${chatId}`];}
export function toggleRightPanels():void {
  const owner=getSessionState().displayedSessionId || "",state=store.getState();
  const key=`right:${owner}`;
  const hasPane=allPaneIds(state.layout).some(id=>(paneOwner(id)===owner && !!owner || getPreviewState().tabs.some(t=>`preview:${t.id}`===id && t.ownerChatId===owner)) && !state.hidden[id]);
  if(!hasPane && !state.hidden[key]){revealPane(PANE.files,"right");return;}
  replace({hidden:{...state.hidden,[key]:!state.hidden[key]}});
}

export function rightPanelsVisible():boolean {
  const owner=getSessionState().displayedSessionId || "",state=store.getState();
  if(rightPanelsHidden(owner))return false;
  return allPaneIds(state.layout).some(id=>{
    const group=findGroupOfPane(state.layout,id);
    if(!group || hasNativeWindow(nativePaneKey(group.id)) || state.hidden[id])return false;
    return (!!owner && paneOwner(id)===owner) || getPreviewState().tabs.some(t=>`preview:${t.id}`===id && t.ownerChatId===owner);
  });
}

export function revealChatPane(paneId:string,placement:"right"|"bottom"="right"):void {
  paneId = resolveChatPane(paneId);
  const state=store.getState();let layout=state.layout;
  let target=findGroupOfPane(layout,paneId);
  if(!target) {const anchor=findGroupOfPane(layout,PANE.workspace);if(!anchor)return;layout=insertAtGroup(layout,anchor.id,paneId,placement) || layout;target=findGroupOfPane(layout,paneId);}
  if(target)layout=setActivePane(layout,target.id,paneId);
  replace({layout,hidden:{...state.hidden,[paneId]:false},activeGroupId:target?.id || state.activeGroupId});
}
