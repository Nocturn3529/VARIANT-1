import {destroyRetainedBrowser} from "./retainedBrowserView";
import {detachedChatId} from "../runtime/viewIdentity";
import {getSessionState} from "../state/sessionStore";
import {createExternalStore} from "../state/createModuleStore";
import {notifyToast} from "../state/toastStore";
import {forgetFileDocument, getFileDocument, isFileDocumentDirty} from "./fileDocumentStore";
import {parseBrowserViewport, type ViewportSize} from "./browserViewport";

export type PreviewKind = "url" | "file" | "output" | "directory";

export type PreviewTarget = Readonly<{
  kind: PreviewKind;
  source: string;
  url: string;
  label: string;
  path?: string;
  mediaType?: string;
  content?: string;
  renderMode?: "source" | "preview" | "diff";
  line?: number;
}>;

export type PreviewTab = Readonly<{
  id: string;
  ownerChatId?: string;
  target: PreviewTarget;
  dirty?: boolean;
  navigation?: {revision: number; url: string};
  committedUrl?: string;
  openerId?: string;
  viewport?: ViewportSize;
  origin?: "agent";
  agentRunId?: string;
  openedRunId?: string;
  shownByAgent?: true;
  agentMark?: Readonly<{kind: "deliverable" | "handoff"; runId: string}>;
}>;

export type BrowserPageState = Readonly<{
  title: string;
  url: string;
  canGoBack: boolean;
  canGoForward: boolean;
  loading: boolean;
}>;

type PreviewState = Readonly<{
  tabs: readonly PreviewTab[];
  selectedId: string;
  pages: Readonly<Record<string, BrowserPageState>>;
}>;

const STORAGE_KEY = "variant1.workbench.preview-tabs.v1";

const browserSelection = new Map<string, string>();

function persistedTabs(): PreviewTab[] {
  try {
    const raw: unknown = JSON.parse(window.localStorage?.getItem(STORAGE_KEY) || "[]");
    if (!Array.isArray(raw)) return [];
    return raw.flatMap(value => {
      if (!value || typeof value !== "object") return [];
      const tab = value as Record<string, unknown>;
      const target = tab.target as Record<string, unknown> | undefined;
      if (!target) return [];
      const kind = target?.kind;
      if ((kind !== "url" && kind !== "file" && kind !== "directory") || typeof tab.id !== "string") return [];
      const committedUrl = kind === "url" ? safePageUrl(tab.committedUrl) : "";
      const restoredUrl = kind === "url" ? committedUrl || safePageUrl(target.url) || "about:blank" : undefined;
      let viewport: ViewportSize | undefined;
      try { if (kind === "url" && tab.viewport) viewport = parseBrowserViewport(tab.viewport as Record<string, unknown>) || undefined; } catch {  }
      if (kind === "url" && tab.selectedBrowser === true) browserSelection.set(String(tab.ownerChatId || ""), tab.id);
      const mark = tab.agentMark as Record<string, unknown> | undefined;
      const agent = kind === "url" && tab.origin === "agent" && typeof tab.agentRunId === "string" && !!tab.agentRunId;
      return [{
        id: tab.id,
        ownerChatId: String(tab.ownerChatId || ""),
        ...(kind === "url" && typeof tab.openedRunId === "string" ? {openedRunId: tab.openedRunId} : {}),
        ...(committedUrl ? {committedUrl} : {}),
        ...(kind === "url" && tab.shownByAgent === true ? {shownByAgent: true as const} : {}),
        viewport,
        ...(agent ? {origin: "agent" as const, agentRunId: tab.agentRunId as string,
          ...((mark?.kind === "deliverable" || mark?.kind === "handoff") && typeof mark.runId === "string"
            ? {agentMark: {kind: mark.kind, runId: mark.runId}} : {})} : {}),
        target: {
          kind,
          source: restoredUrl ?? String(target.source || target.url || ""),
          url: restoredUrl ?? String(target.url || ""),
          label: String(target.label || (kind === "url" ? "Browser" : "Preview")),
          path: typeof target.path === "string" ? target.path : undefined,
          mediaType: typeof target.mediaType === "string" ? target.mediaType : undefined,
          renderMode: target.renderMode === "preview" || target.renderMode === "diff" ? target.renderMode : "source",
        },
      }];
    });
  } catch {
    return [];
  }
}

// A restored tab has one identity even if an old snapshot lists it twice.
// Distinct browser tabs may of course have the same URL.
const restored = [...new Map(persistedTabs().map(tab => [tab.id, tab])).values()];
const store = createExternalStore<PreviewState>({
  tabs: restored,
  selectedId: "",
  pages: {},
});

function persist(tabs: readonly PreviewTab[]): void {
  if(detachedChatId())return;
  try {
    window.localStorage?.setItem(STORAGE_KEY, JSON.stringify(
      tabs.filter(tab => !tab.openerId && (tab.target.kind === "url" || tab.target.kind === "file" || tab.target.kind === "directory"))
        .map(tab => ({...tab, selectedBrowser: browserSelection.get(tab.ownerChatId || "") === tab.id || undefined, navigation: undefined, dirty: false, target: {...tab.target, content: undefined}})),
    ));
  } catch {
  }
}

function patch(value: Partial<PreviewState>): void {
  const next = {...store.getState(), ...value};
  if (value.selectedId) {
    const selected = next.tabs.find(tab => tab.id === value.selectedId);
    if (selected?.target.kind === "url") browserSelection.set(selected.ownerChatId || "", selected.id);
  }
  store.replaceState(next);
  if (value.tabs || value.selectedId) persist(next.tabs);
}

function uniqueId(prefix: string): string {
  const id = globalThis.crypto?.randomUUID?.() || `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
  return `${prefix}:${id}`;
}

function fileTabId(target: PreviewTarget): string {
  return `${target.kind}:${target.path || target.source || target.url}`;
}

export function browserPartition(owner = ""): string {
  return owner ? "variant1-preview-chat-" + Array.from(new TextEncoder().encode(owner),
    byte => byte.toString(16).padStart(2, "0")).join("") : "variant1-preview-unowned";
}

export function selectedBrowserId(tabs: readonly PreviewTab[]): string | undefined {
  const id = browserSelection.get(tabs[0]?.ownerChatId || "");
  return tabs.find(tab => tab.id === id && tab.target.kind === "url")?.id
    || [...tabs].reverse().find(tab => tab.target.kind === "url")?.id;
}

export function usePreviewState(): PreviewState {
  return store.useStore();
}

export function getPreviewState(): PreviewState {
  return store.getState();
}

const backgroundPlacements = new Set<string>();
export function takeBackgroundPlacement(id: string): boolean {
  return backgroundPlacements.delete(id);
}

export function openPreview(target: PreviewTarget, options: {newBrowser?: boolean; ownerChatId?: string; background?: boolean; agentRun?: string} = {}): string {
  const state = store.getState();
  const ownerChatId = options.ownerChatId ?? getSessionState().displayedSessionId ?? "";
  const owned = state.tabs.filter(tab => (tab.ownerChatId || "") === ownerChatId);
  const existingFile = owned.find(tab => tab.target.kind === target.kind && fileTabId(tab.target) === fileTabId(target));
  const preferredId = `${ownerChatId}:${fileTabId(target)}`;
  const occupied = [...state.tabs, ...closedTabs].some(tab => tab.id === preferredId && fileTabId(tab.target) !== fileTabId(target));
  const id = target.kind === "url"
    ? (options.newBrowser ? uniqueId("url") : selectedBrowserId(owned) || uniqueId("url"))
    : existingFile?.id ?? (occupied ? uniqueId(target.kind) : preferredId);
  const existing = state.tabs.findIndex(tab => tab.id === id);
  const navigation = target.kind === "url" ? {revision: (state.tabs[existing]?.navigation?.revision || 0) + 1, url: target.url} : undefined;
  const next: PreviewTab = {id, ownerChatId, target, navigation,
    ...(target.kind === "url" && options.agentRun ? {origin: "agent" as const, agentRunId: options.agentRun, openedRunId: options.agentRun} : {})};
  if (options.background && existing < 0) backgroundPlacements.add(id);
  patch({
    tabs: existing < 0
      ? [...state.tabs, next]
      : state.tabs.map((tab, index) => index === existing ? {...tab, target, navigation} : tab),
    ...(options.background ? {} : {selectedId: id}),
  });
  return id;
}

function safePageUrl(value: unknown): string {
  if (value === "about:blank") return value;
  if (typeof value !== "string") return "";
  try {
    const url = new URL(value);
    return (url.protocol === "http:" || url.protocol === "https:") && !url.username && !url.password ? url.href : "";
  } catch { return ""; }
}

export function allowedBrowserUrl(value: unknown): string {
  const raw = String(value || "").trim();
  if (!raw || raw.toLowerCase() === "about:blank") return "about:blank";
  if (/^(localhost|127\.0\.0\.1)(:\d+)?(?:\/|$)/i.test(raw)) return `http://${raw}`;
  const withScheme = /^[a-z][a-z0-9+.-]*:/i.test(raw)
    ? raw
    : (raw.includes(".") && !raw.includes(" ") ? `https://${raw}` : "");
  if (withScheme) return safePageUrl(withScheme) || "about:blank";
  return `https://www.google.com/search?q=${encodeURIComponent(raw)}`;
}

export function openBrowser(url = "about:blank", options: {newTab?: boolean; ownerChatId?: string; background?: boolean; agentRun?: string} = {}): string {
  const safe = allowedBrowserUrl(url);
  return openPreview({kind: "url", source: safe, url: safe, label: "Browser"}, {newBrowser: options.newTab, ownerChatId: options.ownerChatId, background: options.background, agentRun: options.agentRun});
}

export function selectOrOpenBrowser(chatId: string): string {
  const id = selectedBrowserId(store.getState().tabs.filter(tab => (tab.ownerChatId || "") === chatId));
  if (!id) return openBrowser("about:blank", {newTab:true, ownerChatId:chatId});
  selectPreview(id);
  return id;
}

export function requestBrowserNavigation(id: string, url: string): void {
  const safe = allowedBrowserUrl(url);
  const state = store.getState();
  patch({tabs: state.tabs.map(tab => tab.id === id && tab.target.kind === "url" ? {
    ...userOwned(tab), target: {...tab.target, url: safe, source: safe}, navigation: {revision: (tab.navigation?.revision || 0) + 1, url: safe},
  } : tab)});
}

function userOwned(tab: PreviewTab): PreviewTab {
  const {origin: _origin, agentRunId: _run, agentMark: _mark, ...rest} = tab;
  return rest;
}

export function keepBrowserTab(id: string): void {
  const state = store.getState();
  if (!state.tabs.some(tab => tab.id === id && tab.origin === "agent")) return;
  patch({tabs: state.tabs.map(tab => tab.id === id ? userOwned(tab) : tab)});
}

export function noteAgentRun(id: string, runId: string): void {
  const state = store.getState();
  if (!runId || !state.tabs.some(tab => tab.id === id && tab.origin === "agent" && tab.agentRunId !== runId)) return;
  patch({tabs: state.tabs.map(tab => tab.id === id ? {...tab, agentRunId: runId} : tab)});
}

export function markAgentTab(id: string, kind: "deliverable" | "handoff", runId: string): boolean {
  const state = store.getState();
  if (!runId || !state.tabs.some(tab => tab.id === id && tab.origin === "agent")) return false;
  patch({tabs: state.tabs.map(tab => tab.id === id ? {...tab, agentRunId: runId, agentMark: {kind, runId}} : tab)});
  return true;
}

// Presentation lasts for the tab's lifetime. An explicit mark describes only
// the current run, so a later read must not undo a previous reveal.
export function noteBrowserShown(id: string): void {
  backgroundPlacements.delete(id);
  const {tabs} = store.getState();
  if (!tabs.some(tab => tab.id === id && !tab.shownByAgent)) return;
  patch({tabs: tabs.map(tab => tab.id === id ? {...tab, shownByAgent: true} : tab)});
}

export function agentTabRetention(tab: PreviewTab) {
  if (tab.origin !== "agent") return;
  if (tab.agentMark && tab.agentMark.runId === tab.agentRunId) return tab.agentMark.kind;
  return tab.shownByAgent ? "shown" : undefined;
}

function temporaryFor(tab: PreviewTab, ended: (runId: string) => boolean): boolean {
  return tab.origin === "agent" && !!tab.agentRunId && ended(tab.agentRunId) && !agentTabRetention(tab);
}

export function closeAgentRunTabs(ownerChatId: string, runId: string): string[] {
  const ids = store.getState().tabs.filter(tab => (tab.ownerChatId || "") === ownerChatId && temporaryFor(tab, run => run === runId)).map(tab => tab.id);
  if (ids.length) closeTabs(ids, true);
  return ids;
}

export function reconcileAgentTabs(activeRunIds: ReadonlySet<string>): string[] {
  const ids = store.getState().tabs.filter(tab => temporaryFor(tab, run => !activeRunIds.has(run))).map(tab => tab.id);
  if (ids.length) closeTabs(ids, true);
  return ids;
}

export function setBrowserViewport(id: string, viewport: ViewportSize | null): void {
  const tabs = store.getState().tabs;
  const tab = tabs.find(item => item.id === id && item.target.kind === "url");
  if (!tab || (tab.viewport?.width === viewport?.width && tab.viewport?.height === viewport?.height)) return;
  patch({tabs: tabs.map(item => item.id === id ? {...item, viewport: viewport || undefined} : item)});
}

// Script-opened tabs belong to a live opener. A restored URL would be
// disconnected from that document and could replay a one-time callback.
export function adoptBrowserPopup(id: string, openerId: string, raw: unknown, background: boolean): boolean {
  const state = store.getState();
  const opener = state.tabs.find(tab => tab.id === openerId && tab.target.kind === "url");
  const url = safePageUrl(raw);
  if (!opener || !url || state.tabs.some(tab => tab.id === id)) return false;
  const tab: PreviewTab = {id, ...(id.startsWith("popup:") ? {openerId} : {}), ownerChatId: opener.ownerChatId,
    target: {kind: "url", source: url, url, label: "Browser"}};
  if (background) backgroundPlacements.add(id);
  patch({tabs:[...state.tabs, tab], ...(background ? {} : {selectedId:id})});
  return true;
}

export function adoptBrowserTab(id: string, url: string, ownerChatId = getSessionState().displayedSessionId || "", background = false, agentRun = ""): void {
  const state = store.getState();
  const safe = allowedBrowserUrl(url);
  const target: PreviewTarget = {kind: "url", source: safe, url: safe, label: "Browser"};
  const index = state.tabs.findIndex(tab => tab.id === id);
  if (background && index < 0) backgroundPlacements.add(id);
  patch({
    tabs: index < 0 ? [...state.tabs, {id, target, ownerChatId, ...(agentRun ? {origin: "agent" as const, agentRunId: agentRun, openedRunId: agentRun} : {})}]
      : state.tabs.map((tab, at) => at === index ? {...tab, target} : tab),
    ...(background ? {} : {selectedId: id}),
  });
}

export function openFilePreview(path: string, label?: string, ownerChatId?:string, line?:number): string {
  return openPreview({
    kind: "file",
    source: path,
    url: path,
    path,
    label: label || path.split(path.startsWith("/") ? "/" : /[\\/]/).pop() || "Preview",
    renderMode: "source",
    line: line && Number.isSafeInteger(line) ? Math.max(1,line) : undefined,
  },{ownerChatId});
}

export function renamePreviewPath(oldPath: string, newPath: string): void {
  if (oldPath === newPath) return;
  const separator = oldPath.startsWith("/") ? "/" : "\\";
  const rename = (tab: PreviewTab): PreviewTab => {
    const {target} = tab;
    if ((target.kind !== "file" && target.kind !== "directory") || !target.path) return tab;
    if (target.path !== oldPath && !target.path.startsWith(oldPath + separator)) return tab;
    const path = newPath + target.path.slice(oldPath.length);
    const label = target.path === oldPath ? newPath.split(separator).pop() || newPath : target.label;
    return {...tab, target: {...target, path, source: path, url: path, label}};
  };
  for (let i = 0; i < closedTabs.length; i++) closedTabs[i] = rename(closedTabs[i]);
  patch({tabs: store.getState().tabs.map(rename)});
}

export function openOutputPreview(target: Omit<PreviewTarget, "kind">, ownerChatId?: string): string {
  return openPreview({...target, kind: "output"}, {ownerChatId});
}

export function selectPreview(id: string): void {
  const state=store.getState();
  if (state.selectedId !== id && state.tabs.some(tab => tab.id === id)) patch({selectedId: id});
}

const closedTabs: PreviewTab[] = [];

export function previewPaneTitle(tab: PreviewTab): string {
  if (tab.target.kind === "url") {
    const page = getPreviewState().pages[tab.id];
    if (page?.title && page.title !== page.url) return page.title;
    try { return new URL(page?.url || tab.target.url).hostname.replace(/^www\./, "") || "Browser"; }
    catch { return "Browser"; }
  }
  return tab.target.label || tab.target.path?.split(/[\\/]/).pop() || "Preview";
}

export function canClosePreviewTabs(ids?: readonly string[], confirmDiscard: (message: string) => boolean = message => window.confirm(message)):boolean {
  const state = store.getState();
  const closing = ids ? state.tabs.filter(tab => ids.includes(tab.id)) : state.tabs;
  if (closing.some(tab => getFileDocument(tab.id)?.saving)) {
    notifyToast("Wait for the file to finish saving");
    return false;
  }
  const dirty = closing.filter(tab => getFileDocument(tab.id) ? isFileDocumentDirty(tab.id) : tab.dirty);
  if (dirty.length && !confirmDiscard(`Discard unsaved changes in ${dirty.map(tab => tab.target.label).join(", ")}?`)) return false;
  return true;
}

export function guardEditorUnload(view: Window, confirmDiscard?: (message: string) => boolean) {
  view.addEventListener("beforeunload", event => {
    if (!canClosePreviewTabs(undefined, confirmDiscard)) {
      event.preventDefault();
      event.returnValue = "";
    }
  });
}
function closeTabs(ids: readonly string[],confirmed=false): boolean {
  if(!confirmed && !canClosePreviewTabs(ids))return false;
  const state=store.getState();
  const removed = new Set(ids);
  // Children are appended after their opener, including nested popups.
  for (const tab of state.tabs) if (tab.openerId && removed.has(tab.openerId)) removed.add(tab.id);
  const closing = state.tabs.filter(tab => removed.has(tab.id));
  const tabs = state.tabs.filter(tab => !removed.has(tab.id));
  const neighbor = (tab: PreviewTab, browserOnly = false) => {
    const owned = state.tabs.filter(item => item.ownerChatId === tab.ownerChatId
      && (!browserOnly || item.target.kind === "url"));
    const available = owned.filter(item => !removed.has(item.id));
    return available.find(item => item.id === tab.openerId)
      || owned.slice(owned.indexOf(tab) + 1).find(item => !removed.has(item.id)) || available.at(-1);
  };
  const selected = closing.find(tab => tab.id === state.selectedId);
  const pages = {...state.pages};
  for (const tab of closing) {
    if(tab.target.kind==="url")destroyRetainedBrowser(tab.id);
    forgetFileDocument(tab.id);
    delete pages[tab.id];
    backgroundPlacements.delete(tab.id);
    const owner = tab.ownerChatId || "";
    if (browserSelection.get(owner) === tab.id) {
      const next = neighbor(tab, true);
      if (next) browserSelection.set(owner, next.id);
      else browserSelection.delete(owner);
    }
    if (!tab.openerId) closedTabs.push({...tab, dirty: false});
  }
  if (closedTabs.length > 20) closedTabs.splice(0, closedTabs.length - 20);
  patch({
    tabs, pages,
    ...(selected ? {selectedId:neighbor(selected)?.id || ""} : {}),
  });
  return true;
}

export function closePreview(id: string): boolean {
  return closeTabs([id]);
}
export function closePreviewTabs(ids:readonly string[],confirmed=false):boolean{return closeTabs(ids,confirmed);}
export function forgetChatPreviews(chatId:string):string[] {
  const ids=[...store.getState().tabs,...closedTabs].filter(tab=>tab.ownerChatId===chatId).map(tab=>tab.id);
  closeTabs(ids,true);
  for(let i=closedTabs.length-1;i>=0;i--)if(closedTabs[i].ownerChatId===chatId)closedTabs.splice(i,1);
  return [...new Set(ids)];
}

export function closedPreviewOwner(id: string): string | undefined {
  return [...closedTabs].reverse().find(tab => tab.id === id)?.ownerChatId;
}

export function reopenPreview(id?: string, owner?: string): string | null {
  let index = closedTabs.length - 1;
  while (index >= 0 && ((id && closedTabs[index].id !== id)
    || (owner !== undefined && closedTabs[index].ownerChatId !== owner))) index--;
  if (index < 0) return null;
  const tab = userOwned(closedTabs.splice(index, 1)[0]);
  const state = store.getState();
  patch({tabs: state.tabs.some(item => item.id === tab.id) ? state.tabs : [...state.tabs, tab], selectedId: tab.id});
  return tab.id;
}

export function previewCloseCandidates(id: string, visibleIds: readonly string[]) {
  const {tabs} = store.getState();
  const tab = tabs.find(item => item.id === id);
  if (!tab || !visibleIds.includes(id)) return {others:[], right:[]};
  const owned = new Set(tabs.filter(item => item.ownerChatId === tab.ownerChatId).map(item => item.id));
  const group = visibleIds.filter(item => owned.has(item));
  return {others:group.filter(item => item !== id), right:group.slice(group.indexOf(id) + 1)};
}

export function closeSiblingPreviews(id: string, candidates: readonly string[]): boolean {
  const selecting = candidates.includes(store.getState().selectedId);
  if (!closeTabs(candidates)) return false;
  if (selecting) selectPreview(id);
  return true;
}

export function setPreviewDirty(id: string, dirty: boolean): void {
  const state = store.getState();
  if (!state.tabs.some(tab => tab.id === id && !!tab.dirty !== dirty)) return;
  patch({tabs: state.tabs.map(tab => tab.id === id ? {...tab, dirty} : tab)});
}

export function noteBrowserPage(id: string, page: BrowserPageState, committed = false): void {
  const state = store.getState();
  const url = committed ? safePageUrl(page.url) : "";
  const changed = !!url && state.tabs.some(tab => tab.id === id && tab.target.kind === "url" && tab.committedUrl !== url);
  const previous=state.pages[id];
  if(!changed && previous && previous.url===page.url && previous.title===page.title && previous.loading===page.loading && previous.canGoBack===page.canGoBack && previous.canGoForward===page.canGoForward)return;
  patch({pages: {...state.pages, [id]: page},
    ...(changed ? {tabs: state.tabs.map(tab => tab.id === id ? {...tab, committedUrl: url} : tab)} : {}),
  });
}

export function openDirectoryPreview(path: string, ownerChatId = getSessionState().displayedSessionId || ""): string {
  return openPreview({kind:"directory", source:path, url:path, path, label:path.split(/[\\/]/).pop() || path},{ownerChatId});
}
