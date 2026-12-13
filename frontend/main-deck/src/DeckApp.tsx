import {installChatWindowInventory,useChatWindows,chatIsDetached} from "./workbench/chatWindowStore";
import {detachedChatId,isDockedChat} from "./runtime/viewIdentity";
import {StartupCover} from "./ui/StartupCover";
import {ChatDestination} from "./ChatDestination";
import {macKeyboard, primaryShortcut} from "./ui/keyboardShortcuts";
import {ActionPalette} from "./ui/ActionPalette";
import {openPalette} from "./state/paletteStore";
import {Icon} from "./ui/Icon";
import {Tip} from "./ui/Tip";
import {closeUpdatesModal, openUpdatesModal, useUpdatesModalOpen} from "./aboutStore";
import {lazy, useEffect, useState} from "react";
import {usePlatformState} from "./store";
import {useGeneralState} from "./generalStore";
import {setModelSetup} from "./state/modelSetup";
import {cancelChatTurn, notifyChat, shallowChatSelection, useChatSelection} from "./chatStore";
import {LazySurface} from "./ui/LazySurface";
import {focusMainComposer} from "./ui/SurfaceDocument";
import {Overlay, OverlayHeader} from "./ui/Overlay";
import {closeSettings, desktopSettingsCategory, isPrimaryView, navigateTo, selectSettingsCategory, useAppState} from "./state/appStore";
import type {RuntimeApi} from "./types";
import {ToastHost} from "./ui/ToastHost";
import {requestNewSession} from "./state/sessionStore";
import {toggleMic} from "./state/micStore";
import {Workbench} from "./workbench/Workbench";
import {findGroupOfPane} from "./workbench/layoutModel";
import {closeFocusedPane, getWorkbenchState, isWorkbenchPaneVisible, PANE, resetWorkbenchLayout, setWorkbenchEditMode, togglePane, useWorkbenchState, rightPanelsVisible,toggleRightPanels} from "./workbench/workbenchStore";
import {NativeSurface} from "./workbench/NativeSurface";
import {installNativeWindowBridge, nativeUtilityKey, openNativeWindow, useNativeWindows} from "./workbench/nativeWindowStore";
import {setOverviewDetached} from "./overviewStore";
import {HeaderTools, SessionsRailCap} from "./shell/HeaderTools";
import {DockedChatFooter, FooterStatus} from "./shell/ChatFooter";

const AutomationsDestination = lazy(() => import("./deferred/destinations").then(module => ({default: module.AutomationsDestination})));
const OverviewDestination = lazy(() => import("./deferred/destinations").then(module => ({default: module.OverviewDestination})));
const SettingsOverlay = lazy(() => import("./deferred/settings").then(module => ({default: module.SettingsOverlay})));
const UpdatesOverlay = lazy(() => import("./deferred/settings").then(module => ({default: module.UpdatesOverlay})));
const ModelSetup = lazy(() => import("./deferred/settings").then(module => ({default: module.ModelSetup})));
const closeUtility = () => navigateTo("chat");

// Do not fetch the settings chunk on an already configured launch. Once the
// flow starts, keep it mounted across pauses, reconnects and model changes.
function ModelSetupGate() {
  const {configLoaded, config} = usePlatformState();
  const {modelsLoaded, model, modelsSwitching} = useGeneralState();
  const [eligible, setEligible] = useState<boolean | null>(null);
  useEffect(() => {
    if (eligible === null && configLoaded && modelsLoaded && !modelsSwitching)
      setEligible(config.mode === "local" && config.model_ready === false && !model);
  }, [eligible, configLoaded, modelsLoaded, modelsSwitching, config.mode, config.model_ready, model]);
  return eligible && <LazySurface label="Model setup" fallback={null} onDismiss={() => {
    setEligible(false);
    setModelSetup({canResume: false, open: false});
  }}><ModelSetup/></LazySurface>;
}

function UtilitySurface({kind, api}: {kind: "overview" | "automations"; api: RuntimeApi | null}) {
  const app = useAppState();
  const records = useNativeWindows();
  const id = nativeUtilityKey(kind);
  const record = records[id];
  const title = kind === "overview" ? "Overview" : "Automations";
  const detached = !!record;
  useEffect(() => {
    if (kind === "overview") setOverviewDetached(detached);
    return () => { if (kind === "overview") setOverviewDetached(false); };
  }, [detached, kind]);
  useEffect(() => { if (detached && app.view === kind) navigateTo("chat"); }, [detached, kind, app.view]);
  if (app.view !== kind && !detached) return null;
  return <Overlay className={`utility-overlay utility-overlay--${kind}`} labelledBy={`${kind}-overlay-title`} open={app.view === kind && !detached} onClose={closeUtility}>
    <NativeSurface id={id} title={title} onClosed={dock => { if (dock) navigateTo(kind); }}>
      {!detached ? <OverlayHeader title={title} id={`${kind}-overlay-title`} onClose={closeUtility}
        onPopout={api?.supportsNativeWindows ? () => { openNativeWindow(id, title, {width: kind === "overview" ? 960 : 720, height: kind === "overview" ? 600 : 600}); } : undefined}/> : null}
      <div className={`native-utility-content utility-overlay utility-overlay--${kind}`}>
        {kind === "overview" ? <LazySurface label="Overview"><OverviewDestination/></LazySurface> : null}
        {kind === "automations" ? <LazySurface label="Automations"><AutomationsDestination/></LazySurface> : null}
      </div>
    </NativeSurface>
  </Overlay>;
}

function SettingsOverlayFallback() {
  return <Overlay className="utility-overlay" labelledBy="settings-loading-title" onClose={closeSettings}>
    <OverlayHeader title="Settings" id="settings-loading-title" onClose={closeSettings}/>
    <p className="deck-overlay__loading" role="status">Loading settings…</p>
  </Overlay>;
}

function WindowControls({api}: {api: RuntimeApi | null}) {
  if (api?.nativeWindowControls) return null;
  return <div className="window-actions" aria-label="Window controls">
    <button type="button" aria-label="Minimize" onClick={() => api?.minimize?.()}><Icon name="minimize"/></button>
    <button type="button" aria-label="Maximize or restore" onClick={() => api?.toggleMaximize?.()}><Icon name="maximize"/></button>
    <button type="button" className="window-actions__close" aria-label="Close" onClick={() => api?.close?.()}><Icon name="close"/></button>
  </div>;
}

function WorkbenchTitlebarTools() {
  const nativeWindows = useNativeWindows();
  const chatWindows=useChatWindows().windows;
  const workbench = useWorkbenchState();
  const historyVisible = isWorkbenchPaneVisible(PANE.history, workbench);
  const panelVisible=rightPanelsVisible();
  const filesLabel = panelVisible ? "Hide right panel" : "Show right panel";
  const historyLabel = historyVisible ? "Hide agent sessions" : "Show agent sessions";
  const history = <Tip label={historyLabel}>
    <button type="button" aria-label={historyLabel} aria-expanded={historyVisible} onClick={() => togglePane(PANE.history, "left")}><Icon name="history"/></button>
  </Tip>;
  return <>
    <div className="titlebar__history">{history}</div>
    <div className="titlebar-workbench-tools" role="group" aria-label="Workbench layout">
      {history}
      <Tip label="Edit layout · Shift-click resets">
        <button type="button" className={workbench.editMode ? "is-active" : ""} aria-label="Edit layout" aria-pressed={workbench.editMode} onClick={event => event.shiftKey ? resetWorkbenchLayout() : setWorkbenchEditMode(!workbench.editMode)}><Icon name="layout"/></button>
      </Tip>
      <Tip label={filesLabel}>
        <button type="button" aria-label={filesLabel} aria-pressed={panelVisible} onClick={toggleRightPanels}><Icon name="panels"/></button>
      </Tip>
      <Tip label="Panels and windows">
        <button type="button" className="titlebar-workbench-tools__windows" aria-label="Panels and windows" onClick={() => openPalette("windows")}><Icon name="windows"/>{(Object.keys(nativeWindows).length+chatWindows.length) ? <small className="window-count">{Object.keys(nativeWindows).length+chatWindows.length}</small> : null}</button>
      </Tip>
      <Tip label="Find an action or chat" hint={macKeyboard() ? "⌘ K" : "Ctrl K"}>
        <button type="button" className="titlebar-search" aria-label="Find an action or chat" onClick={() => openPalette()}><Icon name="search"/><kbd aria-hidden="true">{macKeyboard() ? "⌘ K" : "Ctrl K"}</kbd></button>
      </Tip>
    </div>
  </>;
}

function SectionFooter({api}: {api: RuntimeApi | null}) {
  const app = useAppState();
  return <footer className="section-footer" aria-label="Main Deck footer">
    <div className="section-footer__nav" aria-label="Utilities">
      <button type="button" className="section-footer__button" aria-label="Log monitor" onClick={async () => {
        try {
          const result = await api?.openMonitor?.();
          if (!result?.ok) notifyChat(result?.reason || "Log monitor is available in the desktop app.");
        } catch { notifyChat("Could not open Log monitor."); }
      }}><Icon name="logMonitor"/><span>Log monitor</span></button>
      <button type="button" className="section-footer__button" aria-label="Overview" aria-haspopup="dialog" aria-expanded={app.view === "overview"} onClick={() => navigateTo("overview")}><Icon name="gauge"/><span>Overview</span></button>
    </div>
    <FooterStatus/>
  </footer>;
}

export function DeckApp({api}: {api: RuntimeApi | null}) {
  const [started, setStarted] = useState(false);
  const nativeWindows = useNativeWindows();
  const app = useAppState();
  const chat = useChatSelection(
    state => ({title: state.title, turnActive: state.turnActive, id: state.sessionId}),
    shallowChatSelection,
  );
  const updatesModalOpen = useUpdatesModalOpen();
  const workbench = useWorkbenchState();
  useEffect(() => installNativeWindowBridge(api), [api]);
  useEffect(()=>!detachedChatId() ? installChatWindowInventory(api) : undefined,[api]);
  useEffect(() => {
    if (detachedChatId()) return;
    if (new URLSearchParams(window.location.search).get("view") === "updates") openUpdatesModal();
    return api?.onNavigate?.(view => {
      const category = desktopSettingsCategory(view);
      if (category) {
        selectSettingsCategory(category);
        navigateTo("settings");
      } else if (view === "updates") openUpdatesModal();
      else if (isPrimaryView(view)) navigateTo(view);
    });
  }, [api]);
  useEffect(() => {
    const unsubscribe = api?.onVoiceToggle?.(() => { navigateTo("chat"); toggleMic(); });
    return typeof unsubscribe === "function" ? unsubscribe : undefined;
  }, [api]);
  useEffect(() => api?.onCloseFocusedPane?.(tabId => {
    if (document.querySelector("dialog[open]")) return;
    const focusedGroup = document.activeElement?.closest<HTMLElement>("[data-group-id]")?.dataset.groupId;
    const {layout, activeGroupId} = getWorkbenchState();
    if (tabId) {
      const group = findGroupOfPane(layout, `preview:${tabId}`);
      if (group?.active === `preview:${tabId}`) closeFocusedPane(group.id);
      return;
    }
    const target = focusedGroup || activeGroupId;
    if (app.view === "chat" && (closeFocusedPane(target) || target !== findGroupOfPane(layout, PANE.workspace)?.id)) return;
    api.close?.();
  }), [api, app.view]);

  useEffect(() => {
    const key = (event: KeyboardEvent) => {
      const ownerDocument = event.currentTarget as Document;
      if (event.defaultPrevented || (ownerDocument === document && app.view !== "chat") || ownerDocument.querySelector("dialog[open]")) return;
      if (primaryShortcut(event) && event.key.toLowerCase() === "n") {
        event.preventDefault();
        if (requestNewSession()) focusMainComposer();
      } else if (event.key === "Escape" && chat.turnActive && !chatIsDetached(chat.id || "")) {
        const target = event.target as HTMLElement | null;
        if (ownerDocument.querySelector(".runtime-session-menu, .composer-command-menu, .model-picker, .context-meter-menu") || target?.closest("[role='menu'], [role='listbox'], [popover]")) return;
        event.preventDefault(); cancelChatTurn();
      }
    };
    const documents = [document, ...Object.values(nativeWindows).flatMap(record => record.document ? [record.document] : [])];
    documents.forEach(owner => owner.addEventListener("keydown", key));
    return () => documents.forEach(owner => owner.removeEventListener("keydown", key));
  }, [app.view, chat.turnActive, chat.id, nativeWindows]);

  const settingsOpen = app.view === "settings";
  const settings = settingsOpen && <LazySurface label="Settings" onDismiss={closeSettings} fallback={<SettingsOverlayFallback/>}><SettingsOverlay category={app.settingsCategory} onClose={closeSettings}/></LazySurface>;
  const nativeControls = api?.nativeWindowControls || undefined;
  if(detachedChatId())return <div className="app-shell chat-shell chat-active compact-chat">
    {!isDockedChat() ? <header className="titlebar" data-native-controls={nativeControls}><div className="titlebar__drag"><span className="titlebar__name">{chat.title || "Chat"}</span></div><WindowControls api={api}/></header>:null}
    <main className="chat-workspace"><ChatDestination/></main>
    {isDockedChat() ? <DockedChatFooter/> : <footer className="section-footer" aria-label="Chat footer"><FooterStatus/></footer>}
    {settings}<StartupCover/><ToastHost/>
  </div>;
  return <div className={["app-shell chat-shell chat-active", settingsOpen ? "settings-open" : "", workbench.hidden[PANE.history] ? "history-collapsed" : "", workbench.overlayPaneId === PANE.history ? "history-open-mobile" : ""].filter(Boolean).join(" ")} id="app-shell">
    <header className="titlebar" data-native-controls={nativeControls}>
      <SessionsRailCap nativeControls={nativeControls}/>
      <div className="titlebar__drag"/>
      <WorkbenchTitlebarTools/>
      <div className="titlebar__end"><HeaderTools/><WindowControls api={api}/></div>
    </header>
    <div className="workspace"><main className="workbench-view"><Workbench api={api}/></main></div>
    <SectionFooter api={api}/>
    <UtilitySurface kind="overview" api={api}/>
    <UtilitySurface kind="automations" api={api}/>
    {settings}
    {updatesModalOpen ? <LazySurface label="Updates" onDismiss={closeUpdatesModal} fallback={null}><UpdatesOverlay/></LazySurface> : null}
    <ActionPalette/>
    <ToastHost/><StartupCover onReady={setStarted}/>
    {started && api?.modelSetupOwner && <ModelSetupGate/>}
  </div>;
}
