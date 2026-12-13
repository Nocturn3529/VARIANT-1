import {ChatViewPane,PersistentChatViews} from "./ChatViewPane";
import {useChatViews,chatViewId} from "./chatViewStore";
import {getSessionState,useSessionState} from "../state/sessionStore";
import {chooseChatProject,useChatProjects} from "../state/chatProjectStore";
import {primaryShortcut} from "../ui/keyboardShortcuts";
import {terminalShortcut} from "./terminalShortcuts";
import {chatPaneId,paneOwner} from "./workbenchStore";
import {usePaneChatOwner} from "./usePaneChatOwner";
import {openDirectoryPreview, previewPaneTitle, selectedBrowserId} from "./previewStore";
import {workbenchBrowserTargets} from "./browserBridge";
import {addBrowserReference} from "../chat/composer";
import {getChatState} from "../chat/stateCore";
import {navigateTo} from "../state/appStore";
import {Icon, type IconName} from "../ui/Icon";
import {
  Fragment,
  lazy,
  useEffect,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type CSSProperties,
  type DragEvent as ReactDragEvent,
  type MouseEvent as ReactMouseEvent,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
} from "react";
import {ChatDestination} from "../ChatDestination";
import {TerminalPanel} from "../context/TerminalPanel";
import {LazySurface} from "../ui/LazySurface";
import {getTerminalSnapshot, killTerminal, openNewTerminal, selectTerminal} from "../context/terminalStore";
import {HistoryRail} from "../shell/HistoryRail";
import {useAppState} from "../state/appStore";
import {PopupMenu} from "../ui/PopupMenu";
import {SurfaceDocumentContext, useSurfaceDocument} from "../ui/SurfaceDocument";
import {NativeSurface} from "./NativeSurface";
import {closeNativeWindow, hasNativeWindow, nativePaneKey, useNativeWindows} from "./nativeWindowStore";
import {useAppearance} from "../state/appearanceStore";
import {allocateTracks, childTracks, isSidePane, paneSide, trackFor, type TrackContext} from "./trackModel";
import type {RuntimeApi} from "../types";
import {
  closeSiblingPreviews,
  closePreview,
  previewCloseCandidates,
  getPreviewState,
  openBrowser,
  selectOrOpenBrowser,
  keepBrowserTab,
  agentTabRetention,
  takeBackgroundPlacement,
  usePreviewState,
  type PreviewTab,
} from "./previewStore";
import {
  activateFocusedSlot,
  closeCompactPane,
  detachWorkbenchPane,
  dockWorkbenchGroup,
  canCloseWorkbenchGroup,closeWorkbenchGroup,flushWorkbenchLayout,
  positionFloatingGroup,
  setWorkbenchCompact,
  workbenchViewport,
  paneUsesDrawer,
  closeFocusedPane,
  closePane,
  cycleFocusedGroup,
  forgetPane,
  hidePane,
  getWorkbenchState,
  moveWorkbenchPane,
  adoptWorkbenchOwner,
  revealInitialProjectPane,
  noteActiveGroup,
  noteHoveredGroup,
  PANE,
  reopenLastClosed,
  reorderWorkbenchPane,
  revealPane,
  revealPreviewPane,
  placePreviewPaneInBackground,
  selectPane,
  setWorkbenchEditMode,
  setWorkbenchSplitWeights,
  setWorkbenchTabStrip,
  toggleGroupMinimized,
  togglePane,
  useWorkbenchState,
  type WorkbenchState,
} from "./workbenchStore";
import {allPaneIds,findGroupOfPane, isChatPane, paneDropPosition, type DropPosition, type GroupNode, type LayoutNode, type SplitNode} from "./layoutModel";

const FilesPanel = lazy(() => import("../deferred/destinations").then(module => ({default: module.FilesPanel})));
const ReviewPanel = lazy(() => import("../deferred/destinations").then(module => ({default: module.ReviewPanel})));
const PreviewPane = lazy(() => import("../deferred/destinations").then(module => ({default: module.PreviewPane})));
const LayoutPresetEditor = lazy(() => import("../deferred/destinations").then(module => ({default: module.LayoutPresetEditor})));

type PaneDescriptor = {
  id: string;
  label: string;
  icon: IconName;
  close: "never" | "hide" | "close";
  render: () => ReactNode;
  newTab?: () => void;
  dirty?: boolean;
  tabless?: boolean;
  keepAlive?: boolean;
  browser?: boolean;
  agent?: AgentTabState;
  openedRunId?: string;
};

type AgentTabState = "temporary" | NonNullable<ReturnType<typeof agentTabRetention>>;

const AGENT_TAB_TITLE: Record<AgentTabState, string> = {
  temporary: "Opened by the agent · closes when the task ends",
  shown: "Opened by the agent · stays open until closed",
  deliverable: "Kept by the agent",
  handoff: "Kept for the next task",
};

function mentionInChat(tabId: string): void {
  const tab = workbenchBrowserTargets().find(row => row.id === tabId);
  if (!tab || !addBrowserReference({tabId, title: tab.title, url: tab.url}, tab.owner_chat_id)) return;
  keepBrowserTab(tabId);
  navigateTo("chat");
  requestAnimationFrame(() => document.querySelector<HTMLTextAreaElement>("#composer-input")?.focus());
}

function agentTabState(tab: PreviewTab): AgentTabState | undefined {
  if (tab.origin !== "agent") return undefined;
  return agentTabRetention(tab) || "temporary";
}

type MenuState = {
  ownerDocument: Document;
  x: number;
  y: number;
  groupId: string;
  paneId: string;
  visiblePreviews: string[];
} | null;

const PREVIEW_PREFIX = "preview:";

const previewPaneId = (tabId: string) => `${PREVIEW_PREFIX}${tabId}`;
const previewTabId = (paneId: string) => paneId.startsWith(PREVIEW_PREFIX) ? paneId.slice(PREVIEW_PREFIX.length) : "";

function SplitView({node, renderNode, context}: {
  node: SplitNode;
  renderNode: (node: LayoutNode) => ReactNode;
  context: TrackContext;
}) {
  const host = useRef<HTMLDivElement>(null);
  const [available, setAvailable] = useState(0);
  const items = childTracks(node, node.orientation, context);
  const weights = items.map(item => node.weights[item.index] || 1);
  const dockedCount = items.filter(item => item.track.max > 0).length;
  const sizes = allocateTracks(items.map(item => item.track), available - Math.max(0, dockedCount - 1), weights);
  const startRef = useRef<{pointerId: number; at: number; coordinate: number; sizes: number[]} | null>(null);
  const resizeFrame=useRef(0),pendingResize=useRef<{at:number;sizes:number[];delta:number}|null>(null);
  useEffect(()=>()=>{if(resizeFrame.current)cancelAnimationFrame(resizeFrame.current);pendingResize.current=null;flushWorkbenchLayout();},[]);
  useLayoutEffect(() => {
    const measure = () => {
      const rect = host.current?.getBoundingClientRect();
      const value = node.orientation === "row" ? rect?.width : rect?.height;
      if (value) setAvailable(value);
    };
    measure();
    let frame = 0;
    const observer = new ResizeObserver(() => {
      if (!frame) frame = requestAnimationFrame(() => { frame = 0; measure(); });
    });
    if (host.current) observer.observe(host.current);
    return () => { observer.disconnect(); if (frame) cancelAnimationFrame(frame); document.body.classList.remove("workbench-resizing"); };
  }, [node.orientation]);

  function resize(at: number, initial: number[], delta: number,transient=false): void {
    const nextIndex = items.findIndex((item, index) => index > at && item.track.max > 0);
    if (nextIndex < 0) return;
    const before = items[at].track;
    const after = items[nextIndex].track;
    const low = Math.max(Math.min(before.min, initial[at]) - initial[at], initial[nextIndex] - after.max);
    const high = Math.min(before.max - initial[at], initial[nextIndex] - Math.min(after.min, initial[nextIndex]));
    const change = Math.max(low, Math.min(high, delta));
    const next = [...initial];
    next[at] += change; next[nextIndex] -= change;
    const nextWeights = [...node.weights];
    const fixed = {...node.sizes};
    items.forEach((item, index) => {
      if (item.track.preferred === null) nextWeights[item.index] = Math.max(.05, next[index]);
      else if (item.track.max > item.track.min) fixed[item.child.id] = next[index];
    });
    setWorkbenchSplitWeights(node.id, nextWeights, fixed,transient);
  }

  function end(event: ReactPointerEvent<HTMLDivElement>): void {
    if (startRef.current?.pointerId !== event.pointerId) return;
    if(resizeFrame.current)cancelAnimationFrame(resizeFrame.current);resizeFrame.current=0;
    if(pendingResize.current){const last=pendingResize.current;pendingResize.current=null;resize(last.at,last.sizes,last.delta,true);}
    flushWorkbenchLayout();
    startRef.current = null;
    if (event.currentTarget.hasPointerCapture(event.pointerId)) event.currentTarget.releasePointerCapture(event.pointerId);
    document.body.classList.remove("workbench-resizing");
  }

  const overflow = available > 0 && sizes.reduce((total, size) => total + size, Math.max(0, dockedCount - 1)) > available + 1;
  return <div ref={host} className={`workbench-split workbench-split--${node.orientation}${overflow ? " is-overflowing" : ""}`} data-split-id={node.id}>
    {items.map(({child, track}, index) => <Fragment key={child.id}>
      <div className="workbench-split__child" data-split-child={child.id}
        style={track.max === 0 ? {flex: "0 0 0px"} : available && (items.length > 1 || overflow) ? {flex: `0 0 ${sizes[index]}px`} : {flex: 1}}>{renderNode(child)}</div>
      {track.max > 0 && items.some((item, i) => i > index && item.track.max > 0) ? <div
        className={`workbench-sash workbench-sash--${node.orientation}`}
        role="separator" tabIndex={0} aria-label="Resize panes"
        aria-orientation={node.orientation === "row" ? "vertical" : "horizontal"}
        aria-valuenow={Math.round(sizes[index] || 0)} aria-valuemin={0} aria-valuemax={Math.round(Math.max(available, sizes[index] || 0))}
        onPointerDown={event => {
          if (event.button !== 0) return;
          event.preventDefault();
          startRef.current = {pointerId: event.pointerId, at: index,
            coordinate: node.orientation === "row" ? event.clientX : event.clientY, sizes: [...sizes]};
          event.currentTarget.setPointerCapture(event.pointerId);
          document.body.classList.add("workbench-resizing");
        }}
        onPointerMove={event => {
          const start = startRef.current;
          if (!start || start.pointerId !== event.pointerId) return;
          pendingResize.current={at:start.at,sizes:start.sizes,delta:(node.orientation === "row" ? event.clientX : event.clientY)-start.coordinate};
          if(!resizeFrame.current)resizeFrame.current=requestAnimationFrame(()=>{resizeFrame.current=0;const next=pendingResize.current;pendingResize.current=null;if(next)resize(next.at,next.sizes,next.delta,true);});
        }}
        onPointerUp={end} onPointerCancel={end}
        onKeyDown={event => {
          const keys = node.orientation === "row" ? ["ArrowLeft", "ArrowRight"] : ["ArrowUp", "ArrowDown"];
          if (!keys.includes(event.key)) return;
          event.preventDefault(); resize(index, sizes, event.key === keys[0] ? -16 : 16);
        }}
      /> : null}
    </Fragment>)}
  </div>;
}

function PanelOwner({chatId}: {chatId: string}) {
  const owner = usePaneChatOwner(chatId);
  return <small className="workbench-owner" title={`${owner.label}\n${chatId}`}>
    {owner.title}{owner.project && <span> · {owner.project}</span>}
  </small>;
}

function GroupView({
  owner,
  node,
  descriptors,
  visible, active,
  dragging,
  setDragging,
  openMenu,
  parentAxis = "column",
  floating,
  compact = false,
  native = false,
  unfocused = false,
}: {
  owner?: string;
  node: GroupNode;
  descriptors: ReadonlyMap<string, PaneDescriptor>;
  visible: string[];
  active: string;
  dragging: string;
  setDragging: (id: string) => void;
  openMenu: (event: ReactMouseEvent, groupId: string, paneId: string) => void;
  parentAxis?: "row" | "column";
  floating?: WorkbenchState["floating"][string];
  compact?: boolean;
  native?: boolean;
  unfocused?: boolean;
}) {
  const ownerDocument = useSurfaceDocument();
  const surface = useRef<HTMLElement>(null);
  const wasFloating = useRef(false);
  const dragStart = useRef<{x: number; y: number; left: number; top: number} | null>(null);
  const background = !visible.length && !!active;
  const descriptor = active ? descriptors.get(active) : null;
  const [dropPosition, setDropPosition] = useState<DropPosition | "">("");
  const isFloating = !!floating && !compact && !native;
  useEffect(() => {
    if (native && !visible.length && !background) closeNativeWindow(nativePaneKey(node.id));
  }, [native, visible.length, node.id]);
  useLayoutEffect(() => {
    const element = surface.current;
    if (!element) return;
    if (isFloating && !element.matches(":popover-open")) element.showPopover();
    else if (!isFloating && element.matches(":popover-open")) element.hidePopover();
    if (isFloating && !wasFloating.current) element.querySelector<HTMLButtonElement>(".workbench-float-grip")?.focus({preventScroll: true});
    if (!isFloating && wasFloating.current) element.querySelector<HTMLButtonElement>(".workbench-tabs__detach, .history-panel__actions button")?.focus({preventScroll: true});
    wasFloating.current = isFloating;
  }, [isFloating, active]);
  function moveTo(left: number, top: number) {
    const rect = surface.current?.getBoundingClientRect();
    const host = document.querySelector(".workbench")?.getBoundingClientRect();
    if (!rect || !host) return;
    positionFloatingGroup(node.id,
      Math.max(host.left + 8, Math.min(left, host.right - rect.width - 8)),
      Math.max(host.top + 8, Math.min(top, host.bottom - rect.height - 8)));
  }
  useEffect(() => {
    if (!isFloating || !floating) return;
    const resize = () => moveTo(floating.left, floating.top);
    window.addEventListener("resize", resize);
    return () => window.removeEventListener("resize", resize);
  }, [isFloating, floating]);
  if (!descriptor || !active) return null;
  const chatTile = isChatPane(active);
  const showTabs = active !== PANE.history && !chatTile && (node.minimized || node.tabStrip === "always"
    || (node.tabStrip !== "never" && (visible.length > 1 || !descriptor.tabless)));

  function startDrag(event: ReactDragEvent, paneId: string) {
    setDragging(paneId);
    event.dataTransfer.effectAllowed = "move";
    event.dataTransfer.setData("application/x-variant1-pane", paneId);
  }

  function drop(event: ReactDragEvent<HTMLDivElement>): void {
    event.preventDefault();
    const paneId = dragging || event.dataTransfer.getData("application/x-variant1-pane");
    if (paneId && paneId !== active) moveWorkbenchPane(paneId, node.id, locateDrop(event));
    setDropPosition("");
    setDragging("");
  }

  function locateDrop(event: ReactDragEvent<HTMLElement>): DropPosition {
    const rect = event.currentTarget.getBoundingClientRect();
    const x = (event.clientX - rect.left) / Math.max(1, rect.width);
    const y = (event.clientY - rect.top) / Math.max(1, rect.height);
    if (x < 0.22) return "left";
    if (x > 0.78) return "right";
    if (y < 0.22) return "top";
    if (y > 0.78) return "bottom";
    return "center";
  }

  return <section
    ref={surface}
    popover={isFloating ? "manual" : undefined}
    aria-label={isFloating ? `Detached ${descriptor.label} panel` : chatTile && !descriptor.tabless ? `${descriptor.label} chat tile` : undefined}
    style={background ? {position:"fixed",left:-12000,top:0,width:900,height:700,visibility:"hidden",pointerEvents:"none"} : isFloating ? floating : undefined}
    aria-hidden={background || undefined}
    className={`workbench-group${isFloating ? " is-floating" : ""}${node.minimized ? ` is-minimized is-minimized--${parentAxis}` : ""}${dragging ? " is-dragging" : ""}`}
    data-group-id={node.id}
    data-pane-unfocused={unfocused && !isFloating && !native ? "true" : undefined}
    onPointerDown={() => noteActiveGroup(node.id)}
    onPointerEnter={() => noteHoveredGroup(node.id)}
    onPointerLeave={() => noteHoveredGroup("")}
    onDragOver={event => {
      if (!dragging || dragging === active) return;
      const position = paneDropPosition(dragging, node, locateDrop(event));
      if (position) event.preventDefault();
      setDropPosition(position || "");
    }}
    onDragLeave={event => { if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setDropPosition(""); }}
    onDrop={drop}
  >
    {isFloating ? <header className="workbench-float-heading">
      <button type="button" className="workbench-float-grip" aria-label={`Move ${descriptor.label} panel; use arrow keys`} onPointerDown={event => {
        if (event.button !== 0) return;
        const rect = surface.current!.getBoundingClientRect();
        dragStart.current = {x: event.clientX, y: event.clientY, left: rect.left, top: rect.top};
        event.currentTarget.setPointerCapture(event.pointerId);
      }} onPointerMove={event => {
        const start = dragStart.current;
        if (start) moveTo(start.left + event.clientX - start.x, start.top + event.clientY - start.y);
      }} onPointerUp={() => { dragStart.current = null; }} onPointerCancel={() => { dragStart.current = null; }}
        onKeyDown={event => {
          const offsets: Record<string, number[]> = {ArrowLeft: [-16, 0], ArrowRight: [16, 0], ArrowUp: [0, -16], ArrowDown: [0, 16]};
          const offset = offsets[event.key];
          if (offset && floating) { event.preventDefault(); moveTo(floating.left + offset[0], floating.top + offset[1]); }
        }}><Icon name="grip"/> <span>{descriptor.label}</span></button>
      <button type="button" aria-label={`Dock ${descriptor.label} panel`} onClick={() => dockWorkbenchGroup(node.id)}>Dock</button>
      <button type="button" aria-label={`Hide ${descriptor.label} panel`} onClick={() => { node.panes.forEach(id => hidePane(id)); dockWorkbenchGroup(node.id); }}><Icon name="close"/></button>
    </header> : null}
    {chatTile && !descriptor.tabless ? <header className="workbench-chat-heading" data-chat-tile={active}
      draggable={!native} onDragStart={event => startDrag(event, active)} onDragEnd={() => setDragging("")}>
      <Icon name="grip"/><strong title={descriptor.label}>{descriptor.label}</strong>
      {active !== PANE.workspace && <>
        {window.variant1Deck?.openChatWindow && <button type="button" aria-label={`Open ${descriptor.label} in a new window`} onClick={() => detachWorkbenchPane(active)}><Icon name="popout"/></button>}
        <button type="button" aria-label={`Close ${descriptor.label} tile`} onClick={() => closePane(active)}><Icon name="close"/></button>
      </>}
    </header> : null}
    {showTabs && !native && !node.minimized && owner && <PanelOwner chatId={owner}/>}
    {showTabs ? <header className="workbench-tabs" role="tablist" aria-label="Pane tabs">
      <div className="workbench-tabs__scroll">
        {visible.map((paneId, index) => {
          const item = descriptors.get(paneId)!;
          const selected = active === paneId;
          return <div
            className={`workbench-tab${selected ? " is-active" : ""}`}
            data-pane-tab={paneId}
            draggable={!native}
            onDragStart={event => startDrag(event, paneId)}
            onDragEnd={() => setDragging("")}
            onDragOver={event => event.preventDefault()}
            onDrop={event => {
              event.stopPropagation();
              const moved = dragging || event.dataTransfer.getData("application/x-variant1-pane");
              if (moved) reorderWorkbenchPane(node.id, moved, paneId);
              setDropPosition("");
              setDragging("");
            }}
            onAuxClick={event => { if (event.button === 1 && item.close !== "never") closePane(paneId); }}
            onContextMenu={event => openMenu(event, node.id, paneId)}
            key={paneId}
          >
            <button
              type="button"
              role="tab"
              aria-selected={selected}
              tabIndex={selected ? 0 : -1}
              onClick={() => selectPane(node.id, paneId)}
              onKeyDown={event => {
                if (event.key === "ArrowRight" || event.key === "ArrowLeft") {
                  event.preventDefault();
                  const direction = event.key === "ArrowRight" ? 1 : -1;
                  const next = visible[(index + direction + visible.length) % visible.length];
                  selectPane(node.id, next);
                  ownerDocument.querySelector<HTMLElement>(`[data-pane-tab="${CSS.escape(next)}"] button`)?.focus();
                }
              }}
            >
              <Icon name={item.icon}/>
              <span>{item.label}</span>
              {item.dirty ? <em aria-label="Unsaved changes"/> : null}
              {item.agent ? <i className="workbench-tab__agent" data-agent-tab={item.agent} title={item.openedRunId ? `${AGENT_TAB_TITLE[item.agent]}\nOpening run · ${item.openedRunId}` : AGENT_TAB_TITLE[item.agent]} aria-label={AGENT_TAB_TITLE[item.agent]}/> : null}
            </button>
            {item.close !== "never" ? <button className="workbench-tab__close" aria-label={`Close ${item.label}`} onClick={() => {
              closePane(paneId);
            }}><Icon name="close"/></button> : null}
          </div>;
        })}
      </div>
      {descriptor.newTab ? <button className="workbench-tabs__new" aria-label={`New ${descriptor.label}`} onClick={descriptor.newTab}><Icon name="plus"/></button> : null}
      {(!compact || window.variant1Deck?.supportsNativeWindows) && !isFloating && !native && !node.panes.includes(PANE.workspace) && !node.panes.includes(PANE.history) ? <button type="button" className="workbench-tabs__detach" aria-label={`Detach ${descriptor.label} panel`}
        title={node.panes.some(id => descriptors.get(id)?.browser) ? "Open in a separate window (browser pages stay open)" : "Detach panel"}
        aria-description={node.panes.some(id => descriptors.get(id)?.browser) ? "Browser pages and their live state stay open when moving this panel between windows." : undefined}
        onClick={() => detachWorkbenchPane(active)}><Icon name="popout"/></button> : null}
      {!native ? <button className="workbench-tabs__collapse" aria-label={node.minimized ? "Restore pane" : "Minimize pane"} onClick={() => toggleGroupMinimized(node.id)}><Icon name="down" className={node.minimized ? "is-reversed" : ""}/></button> : null}
    </header> : null}
    <div className="workbench-group__content" data-pane-id={active} hidden={node.minimized}>
      {node.panes.filter(paneId => (visible.includes(paneId) && paneId === active) || descriptors.get(paneId)?.keepAlive).map(paneId => {
        const pane = descriptors.get(paneId)!;
        return <div
          className={`workbench-pane-layer${paneId === active ? " is-active" : ""}`}
          aria-hidden={paneId === active ? undefined : true}
          inert={paneId === active ? undefined : true}
          key={paneId}
        >{pane.render()}</div>;
      })}
    </div>
    {dragging && dropPosition ? <div className={`workbench-drop workbench-drop--${dropPosition}`} aria-hidden="true"/> : null}
  </section>;
}

function PaneMenu({menu, close}: {menu: Exclude<MenuState, null>; close: () => void}) {
  const tabId = previewTabId(menu.paneId);
  const preview = usePreviewState();
  const selected = preview.tabs.find(tab => tab.id === tabId);
  const {others, right} = previewCloseCandidates(tabId, menu.visiblePreviews);
  const native = hasNativeWindow(nativePaneKey(menu.groupId));
  const group = findGroupOfPane(getWorkbenchState().layout, menu.paneId);
  const retainsBrowser = group?.panes.some(id => preview.tabs.some(tab => previewPaneId(tab.id) === id && tab.target.kind === "url"));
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

export function Workbench({api}: {api: RuntimeApi | null}) {
  const {density} = useAppearance();
  const nativeWindows = useNativeWindows();
  const sessions=useSessionState();
  const chatViews=useChatViews();
  const projects=useChatProjects();
  const chatId=sessions.displayedSessionId || "";
  const app = useAppState();
  const state = useWorkbenchState();
  const preview = usePreviewState();
  const knownProjects=useRef<Record<string,string>>({});
  useEffect(()=>{ if(chatId)adoptWorkbenchOwner(chatId); },[chatId]);
  useEffect(()=>{
    const root=projects.projects[chatId]?.root;
    if (chatId && root) revealInitialProjectPane(chatId);
    if(chatId && root && (!findGroupOfPane(getWorkbenchState().layout,chatPaneId("files",chatId)) || (knownProjects.current[chatId] && knownProjects.current[chatId]!==root)))revealPane(chatPaneId("files",chatId),"right");
    if(chatId)knownProjects.current[chatId]=root || "";
  },[chatId,projects.projects[chatId]?.root]);
  const previousPreviewIds = useRef<Set<string>>(new Set());
  const [dragging, setDragging] = useState("");
  const [menu, setMenu] = useState<MenuState>(null);
  const [presetId, setPresetId] = useState("default");

  useEffect(() => {
    const current = new Set(preview.tabs.map(tab => previewPaneId(tab.id)));
    for (const paneId of current) {
      if (!findPreviewPaneInLayout(paneId)) {
        const tabId = previewTabId(paneId);
        if (takeBackgroundPlacement(tabId)) placePreviewPaneInBackground(tabId);
        else revealPreviewPane(tabId);
      }
    }
    for (const paneId of previousPreviewIds.current) {
      if (!current.has(paneId)) forgetPane(paneId);
    }
    previousPreviewIds.current = current;
  }, [preview.tabs, state.layout]);

  useEffect(() => {
    if (!preview.selectedId || preview.tabs.find(t=>t.id===preview.selectedId)?.ownerChatId !== chatId) return;
    const paneId = previewPaneId(preview.selectedId);
    const group = findPreviewPaneInLayout(paneId);
    if (group) selectPane(group, paneId);
  }, [preview.selectedId]);


  useEffect(() => {
    const key = (event: KeyboardEvent) => {
      const ownerDocument = event.currentTarget as Document;
      if (event.defaultPrevented || (ownerDocument === document && app.view !== "chat") || ownerDocument.querySelector("dialog[open], [data-deck-menu]")) return;
      const terminalAction = terminalShortcut(event);
      const command = primaryShortcut(event);
      if (!command && !terminalAction && !(event.ctrlKey && event.key === "Tab")) return;
      const groupId = ownerDocument !== document ? ownerDocument.querySelector<HTMLElement>(".workbench-group")?.dataset.groupId : undefined;
      const nativePane=ownerDocument !== document ? ownerDocument.querySelector<HTMLElement>("[data-pane-id]")?.dataset.paneId || "" : "";
      const actionChat = ownerDocument === document ? getSessionState().displayedSessionId || ""
        : nativePane.startsWith("chatview:") ? nativePane.slice("chatview:".length)
        : paneOwner(nativePane) || getPreviewState().tabs.find(t=>previewPaneId(t.id)===nativePane)?.ownerChatId;
      if (actionChat === undefined) return;
      if (groupId) { noteHoveredGroup(""); noteActiveGroup(groupId); }
      // A tab reached by keyboard owns tab shortcuts even when the pointer
      // happens to be over a different pane. Preserve hover routing elsewhere.
      const strip = ownerDocument.activeElement?.closest("[data-pane-tab]")?.closest<HTMLElement>("[data-group-id]");
      const focusSelectedTab = (id: string | null) => {
        if (strip && id) strip.querySelector<HTMLElement>(`[data-pane-tab="${CSS.escape(id)}"] [role="tab"]`)?.focus();
      };
      if (command && event.key.toLowerCase() === "j") {
        event.preventDefault(); togglePane(chatPaneId(PANE.files,actionChat), "right");
      } else if (command && event.key.toLowerCase() === "g") {
        event.preventDefault(); togglePane(chatPaneId(PANE.review,actionChat), "right");
      } else if (command && event.shiftKey && event.key.toLowerCase() === "l") {
        event.preventDefault();
        revealPreviewPane(selectOrOpenBrowser(actionChat));
      } else if (terminalAction === "toggle" || terminalAction === "open") {
        event.preventDefault();
        if (terminalAction === "open") { revealPane(chatPaneId(PANE.terminal,actionChat), "bottom"); void openNewTerminal(undefined,actionChat); }
        else togglePane(chatPaneId(PANE.terminal,actionChat), "bottom");
      } else if (terminalAction === "next" || terminalAction === "previous") {
        const terminal = getTerminalSnapshot(actionChat);
        if (terminal.terminals.length) {
          event.preventDefault();
          const index = Math.max(0, terminal.terminals.findIndex(item => item.id === terminal.activeId));
          const direction = terminalAction === "next" ? 1 : -1;
          selectTerminal(terminal.terminals[(index + direction + terminal.terminals.length) % terminal.terminals.length].id,actionChat);
          revealPane(chatPaneId(PANE.terminal,actionChat), "bottom");
        }
      } else if (terminalAction === "close") {
        event.preventDefault(); killTerminal(actionChat);
      } else if (command && event.key.toLowerCase() === "w") {
        if ((event.target as HTMLElement | null)?.closest("input,textarea,[contenteditable=true]")) return;
        event.preventDefault(); closeFocusedPane(strip?.dataset.groupId, groupId);
      } else if (command && event.shiftKey && event.key.toLowerCase() === "t") {
        event.preventDefault(); reopenLastClosed(actionChat, groupId);
      } else if (event.ctrlKey && event.key === "Tab") {
        event.preventDefault();
        focusSelectedTab(cycleFocusedGroup(event.shiftKey ? -1 : 1, strip?.dataset.groupId, groupId));
      } else if (command && /^[1-9]$/.test(event.key)) {
        const selected = activateFocusedSlot(Number(event.key), strip?.dataset.groupId, groupId);
        if (selected) { event.preventDefault(); focusSelectedTab(selected); }
      } else if (command && event.key === "\\") {
        event.preventDefault();
        if (event.shiftKey) setWorkbenchEditMode(!getWorkbenchState().editMode);

      }
    };
    const documents = [document, ...Object.entries(nativeWindows).flatMap(([id, record]) => id.startsWith("pane:") && record.document ? [record.document] : [])];
    documents.forEach(owner => owner.addEventListener("keydown", key));
    return () => documents.forEach(owner => owner.removeEventListener("keydown", key));
  }, [preview.tabs, state.editMode, app.view, nativeWindows]);

  const tiledViews = useMemo(() => {
    const panes = new Set(allPaneIds(state.layout));
    return chatViews.filter(view => panes.has(chatViewId(view.id)));
  }, [state.layout, chatViews]);
  const showChatHeadings = tiledViews.some(view => !state.hidden[chatViewId(view.id)]);
  const descriptors = useMemo(() => {
    const rows = new Map<string, PaneDescriptor>();
    rows.set(PANE.history, {id: PANE.history, label: "Agent sessions", icon: "history", close: "hide", tabless: true, render: () => <div className="history-panel"><HistoryRail/></div>});
    rows.set(PANE.workspace, {id: PANE.workspace, label: sessions.items.find(s=>s.id===chatId)?.title || "Chat", icon: "kernel", close: "never", tabless: !showChatHeadings, keepAlive: true, render: () => <main className="chat-workspace"><ChatDestination/></main>});
    for(const view of chatViews) {
      const title=sessions.items.find(s=>s.id===view.id)?.title || view.title;
      rows.set(chatViewId(view.id),{id:chatViewId(view.id),label:title,icon:"history",close:"close",keepAlive:true,render:()=> <ChatViewPane chatId={view.id} title={title}/>});
    }
    for(const session of sessions.items) {
      const owner=session.id, project=projects.projects[owner] !== undefined ? projects.projects[owner] : session.project;
      const picker=<div className="workbench-preview__state"><p>No project selected for this chat.</p><button onClick={()=>void chooseChatProject(owner)}>Choose project folder</button>{projects.errors[owner] ? <p role="alert">{projects.errors[owner]}</p>:null}</div>;
      const moreFiles=async()=>{const path=await api?.pickFolder?.();if(path)openDirectoryPreview(path,owner);};
      rows.set(chatPaneId("files",owner), {id:chatPaneId("files",owner),label:"Files",icon:"folder",close:"hide",newTab:()=>void moreFiles(),render:()=> <>{project ? <LazySurface label="Files"><FilesPanel key={project.root} directory={project.root} chatId={owner} onChooseProject={()=>void chooseChatProject(owner)}/></LazySurface> : picker}</>});
      rows.set(chatPaneId("review",owner),{id:chatPaneId("review",owner),label:"Review",icon:"review",close:"hide",render:()=>project ? <LazySurface label="Review"><ReviewPanel key={project.root} directory={project.root} chatId={owner}/></LazySurface> : picker});
      rows.set(chatPaneId("terminal",owner),{id:chatPaneId("terminal",owner),label:"Terminal",icon:"terminal",close:"hide",render:()=> <TerminalPanel chatId={owner}/>});
    }
    for (const tab of preview.tabs) {
      rows.set(previewPaneId(tab.id), {
        id: previewPaneId(tab.id),
        label: previewPaneTitle(tab),
        icon: tab.target.kind === "url" ? "browser" : tab.target.kind === "directory" ? "folder" : tab.target.kind === "file" ? "file" : "image",
        close: "close",
        render: () => <LazySurface label="Preview"><PreviewPane tabId={tab.id} api={api}/></LazySurface>,
        newTab: tab.target.kind === "url" ? () => openBrowser("about:blank", {newTab: true,ownerChatId:tab.ownerChatId}) : undefined,
        dirty: !!tab.dirty,
        keepAlive: true,
        browser: tab.target.kind === "url",
        agent: agentTabState(tab), openedRunId: tab.openedRunId,
      });
    }
    return rows;
  }, [api, preview.tabs, preview.pages, sessions.items, projects,chatViews,chatId,showChatHeadings]);

  const hidden: Record<string, boolean> = {...state.hidden, [PANE.workspace]: false};
  if (state.historyDrawer && state.overlayPaneId === PANE.history) hidden[PANE.history] = false;
  for(const id of descriptors.keys()) {
    const owner=paneOwner(id) || (id.startsWith("preview:") ? preview.tabs.find(t=>previewPaneId(t.id)===id)?.ownerChatId : "");
    const group=findGroupOfPane(state.layout,id);
    if(owner && (owner!==chatId || state.hidden[`right:${owner}`]) && !(group && hasNativeWindow(nativePaneKey(group.id))))hidden[id]=true;
    if(id.startsWith("preview:") && !owner && chatId)hidden[id]=true;
  }

  const nativeGroups = new Set(Object.keys(nativeWindows).filter(id => id.startsWith("pane:")).map(id => id.slice(5)));
  const gridHidden = {...hidden};
  if (state.compact) {
    for (const id of descriptors.keys()) if (isSidePane(id)) gridHidden[id] = true;
  } else if (state.historyDrawer) gridHidden[PANE.history] = true;
  const context: TrackContext = {hidden: gridHidden, known: new Set(descriptors.keys()), compact: state.compact, height: window.innerHeight, floatingGroups: new Set(Object.keys(state.floating)), nativeGroups};

  const dockedContentGroups = useMemo(() => {
    const ids: string[] = [];
    const visit = (item: LayoutNode) => {
      if (item.type === "split") { item.children.forEach(visit); return; }
      if (nativeGroups.has(item.id) || state.floating[item.id] || item.minimized) return;
      const visiblePanes = item.panes.filter(id => descriptors.has(id) && !gridHidden[id]);
      if (visiblePanes.length && !visiblePanes.every(id => id === PANE.history)) ids.push(item.id);
    };
    visit(state.layout);
    return ids;
  }, [state.layout, state.floating, descriptors, gridHidden, nativeGroups]);
  const focusedContentGroup = dockedContentGroups.length > 1 && dockedContentGroups.includes(state.activeGroupId) ? state.activeGroupId : "";
  const groupView = (node: GroupNode, parentAxis: "row" | "column", groupHidden = gridHidden) => {
    const visibility = nativeGroups.has(node.id) ? hidden : groupHidden;
    const visible = node.panes.filter(id => descriptors.has(id) && !visibility[id]);
    const active = visible.includes(node.active) ? node.active : visible[0] || node.panes.find(id => descriptors.get(id)?.browser) || "";
    const owner = active.startsWith("chatview:") ? active.slice("chatview:".length) :
      paneOwner(active) || preview.tabs.find(tab => previewPaneId(tab.id) === active)?.ownerChatId;
    return <NativeSurface id={nativePaneKey(node.id)} title={descriptors.get(active)?.label || "Panel"} ownerChatId={owner}
      onBeforeClose={()=>canCloseWorkbenchGroup(node.id)} onClosed={dock => { if(!dock)closeWorkbenchGroup(node.id,true);else if(state.compact && isSidePane(node.active))revealPane(node.active); }}>
      <GroupView node={node} owner={owner} descriptors={descriptors} visible={visible} active={active} parentAxis={parentAxis}
        native={nativeGroups.has(node.id)} floating={state.floating[node.id]} compact={state.compact}
        unfocused={!!focusedContentGroup && focusedContentGroup !== node.id && dockedContentGroups.includes(node.id)}
        dragging={dragging} setDragging={setDragging}
        openMenu={(event, groupId, paneId) => {
          event.preventDefault(); event.stopPropagation();
          setMenu({x:event.clientX, y:event.clientY, groupId, paneId, ownerDocument:event.currentTarget.ownerDocument,
            visiblePreviews:visible.map(previewTabId).filter(Boolean)});
        }}/>
    </NativeSurface>;
  };
  const renderNode = (node: LayoutNode, parentAxis: "row" | "column" = "row"): ReactNode => {
    if (!trackFor(node, parentAxis, context)) return null;
    if (node.type === "group") return groupView(node, parentAxis);
    const visible = childTracks(node, node.orientation, context);
    return <SplitView node={node} context={context} renderNode={child => renderNode(child, visible.length === 1 ? parentAxis : node.orientation)}/>;
  };
  const overlayId = state.overlayPaneId;
  const overlayGroup = overlayId ? findGroupOfPane(state.layout, overlayId) : null;
  const overlayTitle = overlayId ? descriptors.get(overlayId)?.label : "";
  const overlayRef = useRef<HTMLElement>(null);
  useEffect(() => {
    const update = () => {
      const {compact, historyDrawer} = workbenchViewport(window.innerWidth, density);
      setWorkbenchCompact(compact, historyDrawer);
    };
    update();
    window.addEventListener("resize", update);
    return () => window.removeEventListener("resize", update);
  }, [density]);
  useEffect(() => {
    if (!overlayId) return;
    const previous = document.activeElement as HTMLElement | null;
    overlayRef.current?.querySelector<HTMLButtonElement>("button")?.focus();
    const escape = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || document.querySelector("dialog[open], [data-deck-menu], .runtime-session-menu")) return;
      event.preventDefault(); event.stopImmediatePropagation(); closeCompactPane();
    };
    document.addEventListener("keydown", escape, true);
    return () => {
      document.removeEventListener("keydown", escape, true);
      requestAnimationFrame(() => { if (previous?.isConnected && document.activeElement === document.body) previous.focus(); });
    };
  }, [overlayId]);

  return <div onDragStart={event=>setDragging(event.dataTransfer.getData("application/x-variant1-pane"))} onDragEnd={()=>setDragging("")} className={`workbench${state.editMode ? " is-editing" : ""}${overlayId === PANE.history ? " history-mobile-open" : ""}`} style={{"--workbench-titlebar-offset": "0px"} as CSSProperties}>
    {renderNode(state.layout)}
    {overlayGroup && overlayId && !hidden[overlayId] ? <>
      <button className="workbench-overlay-dismiss" tabIndex={-1} aria-label="Dismiss side panel" onClick={() => closeCompactPane()}/>
      <section ref={overlayRef} className={`workbench-side-overlay workbench-side-overlay--${paneSide(state.layout, overlayId)}`} aria-label={`${overlayTitle} panel`}>
        <header className="workbench-overlay-heading"><strong>{overlayTitle}</strong><button aria-label={`Close ${overlayTitle} panel`} onClick={() => closeCompactPane()}><Icon name="close"/></button></header>
        {groupView({...overlayGroup, panes: overlayGroup.panes.filter(id => paneUsesDrawer(id, state) && !hidden[id]), active: overlayId, minimized: false, tabStrip: "always"}, "column", hidden)}
      </section>
    </> : null}
    <PersistentChatViews views={tiledViews} dragging={!!dragging}/>
    {state.editMode ? <LazySurface label="Layout editor"><LayoutPresetEditor presetId={presetId} setPresetId={setPresetId}/></LazySurface> : null}
    {menu ? <PaneMenu menu={menu} close={() => setMenu(null)}/> : null}
  </div>;
}

function findPreviewPaneInLayout(paneId: string): string {
  const root = getWorkbenchState().layout;
  const search = (node: LayoutNode): string => {
    if (node.type === "group") return node.panes.includes(paneId) ? node.id : "";
    for (const child of node.children) {
      const match = search(child);
      if (match) return match;
    }
    return "";
  };
  return search(root);
}

export function toggleWorkbenchPane(id: "files" | "review" | "terminal" | "browser"): void {
  if (id === "browser") {
    const browser = selectedBrowserId(getPreviewTabs());
    if (!browser) openBrowser();
    else togglePane(previewPaneId(browser), "right");
    return;
  }
  togglePane(id, id === "terminal" ? "bottom" : "right");
}

function getPreviewTabs() {
  return getPreviewState().tabs.filter(t=>(t.ownerChatId || "") === (getSessionState().displayedSessionId || ""));
}
