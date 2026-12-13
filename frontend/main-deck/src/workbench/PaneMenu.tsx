import {PopupMenu} from "../ui/PopupMenu";
import {SurfaceDocumentContext} from "../ui/SurfaceDocument";
import {navigateTo} from "../state/appStore";
import {addBrowserReference} from "../chat/composer";
import {getChatState} from "../chat/stateCore";
import {workbenchBrowserTargets} from "./browserBridge";
import {findGroupOfPane} from "./layoutModel";
import {hasNativeWindow, nativePaneKey} from "./nativeWindowStore";
import {closePreview, closeSiblingPreviews, keepBrowserTab, openBrowser, previewCloseCandidates, usePreviewState} from "./previewStore";
import {PANE, closePane, detachWorkbenchPane, dockWorkbenchGroup, getWorkbenchState, moveWorkbenchPane,
  setWorkbenchTabStrip, toggleGroupMinimized} from "./workbenchStore";

function mentionInChat(tabId: string): void {
  const tab = workbenchBrowserTargets().find(row => row.id === tabId);
  if (!tab || !addBrowserReference({tabId, title: tab.title, url: tab.url}, tab.owner_chat_id)) return;
  keepBrowserTab(tabId);
  navigateTo("chat");
  requestAnimationFrame(() => document.querySelector<HTMLTextAreaElement>("#composer-input")?.focus());
}

export type MenuState = {
  ownerDocument: Document;
  x: number;
  y: number;
  groupId: string;
  paneId: string;
  visiblePreviews: string[];
};

export function PaneMenu({menu, close}: {menu: MenuState; close: () => void}) {
  const tabId = menu.paneId.startsWith("preview:") ? menu.paneId.slice(8) : "";
  const preview = usePreviewState();
  const selected = preview.tabs.find(tab => tab.id === tabId);
  const {others, right} = previewCloseCandidates(tabId, menu.visiblePreviews);
  const native = hasNativeWindow(nativePaneKey(menu.groupId));
  const group = findGroupOfPane(getWorkbenchState().layout, menu.paneId);
  const retainsBrowser = group?.panes.some(id => preview.tabs.some(tab => `preview:${tab.id}` === id && tab.target.kind === "url"));
  function action(run: () => void): void { run(); close(); }
  return <SurfaceDocumentContext.Provider value={menu.ownerDocument}><PopupMenu className="workbench-menu" x={menu.x} y={menu.y} onClose={close}>
    {menu.paneId !== PANE.workspace && menu.paneId !== PANE.history ? <button role="menuitem" title={retainsBrowser ? "Browser pages stay open when moving between windows" : undefined}
      onClick={() => action(() => native ? dockWorkbenchGroup(menu.groupId) : detachWorkbenchPane(menu.paneId))}>{native ? "Dock panel" : "Detach panel"}</button> : null}
    {selected?.target.kind === "url" ? <>
      <button role="menuitem" onClick={() => action(() => openBrowser("about:blank", {newTab: true,ownerChatId:selected?.ownerChatId}))}>New browser tab</button>
      <button role="menuitem" disabled={!selected.committedUrl || selected.committedUrl === "about:blank"} onClick={() => action(() => selected.committedUrl && window.variant1Deck?.openExternal?.(selected.committedUrl))}>Open external</button>
      <button role="menuitem" disabled={(selected.ownerChatId || "") !== (getChatState().sessionId || "")} onClick={() => action(() => mentionInChat(selected.id))}>Mention in chat</button>
      {selected.origin === "agent" ? <button role="menuitem" title="The tab stays open after the agent's task ends" onClick={() => action(() => keepBrowserTab(selected.id))}>Keep tab</button> : null}
      <hr/>
    </> : null}
    {!native ? <>
    <button role="menuitem" onClick={() => action(() => moveWorkbenchPane(menu.paneId, menu.groupId, "left"))}>Split left</button>
    <button role="menuitem" onClick={() => action(() => moveWorkbenchPane(menu.paneId, menu.groupId, "right"))}>Split right</button>
    <button role="menuitem" onClick={() => action(() => moveWorkbenchPane(menu.paneId, menu.groupId, "top"))}>Split up</button>
    <button role="menuitem" onClick={() => action(() => moveWorkbenchPane(menu.paneId, menu.groupId, "bottom"))}>Split down</button>
    <hr/>
    <button role="menuitem" onClick={() => action(() => setWorkbenchTabStrip(menu.groupId, "never"))}>Hide tab strip</button>
    <button role="menuitem" onClick={() => action(() => toggleGroupMinimized(menu.groupId))}>Minimize zone</button>
    </> : null}
    {tabId ? <>
      <hr/>
      <button role="menuitem" disabled={!others.length} onClick={() => action(() => closeSiblingPreviews(tabId, others))}>Close others</button>
      <button role="menuitem" disabled={!right.length} onClick={() => action(() => closeSiblingPreviews(tabId, right))}>Close to right</button>
      <button role="menuitem" onClick={() => action(() => closePreview(tabId))}>Close</button>
    </> : menu.paneId !== PANE.workspace ? <button role="menuitem" onClick={() => action(() => closePane(menu.paneId))}>Hide</button> : null}
  </PopupMenu></SurfaceDocumentContext.Provider>;
}
