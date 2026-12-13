import {useLayoutEffect, useRef, useState} from "react";
import {createPortal} from "react-dom";
import {BrandMark} from "../ui/BrandMark";
import {Icon, type IconName} from "../ui/Icon";
import {Tip} from "../ui/Tip";
import {navigateTo, revealHistory, useAppState} from "../state/appStore";
import {openUpdatesModal, useAboutState} from "../aboutStore";
import {useQuestionChatIds} from "../state/clarificationStore";
import {useSessionState} from "../state/sessionStore";
import {openBrowser, selectedBrowserId, usePreviewState} from "../workbench/previewStore";
import {isWorkbenchPaneVisible, PANE, togglePane, useWorkbenchState} from "../workbench/workbenchStore";

type PanelTool = "files" | "terminal" | "review" | "browser";
const PANEL_TOOLS: ReadonlyArray<{id: PanelTool; label: string; icon: IconName}> = [
  {id: "files", label: "Files", icon: "folder"},
  {id: "terminal", label: "Terminal", icon: "terminal"},
  {id: "review", label: "Review", icon: "review"},
  {id: "browser", label: "Browser", icon: "browser"},
];

export function HeaderTools() {
  const app = useAppState();
  const questionChats = useQuestionChatIds();
  const workbench = useWorkbenchState();
  const previews = usePreviewState();
  const chatId = useSessionState().displayedSessionId || "";
  const browserTabs = previews.tabs.filter(tab => tab.target.kind === "url" && (tab.ownerChatId || "") === chatId);
  const update = useAboutState().update;
  const updatePill = update?.status === "available" ? "Update available"
    : update?.status === "downloading" ? `Update ${Math.round(update.percent)}%`
    : update?.status === "downloaded" ? "Update ready" : "";

  function pressed(kind: PanelTool): boolean {
    if (kind === "browser") return browserTabs.some(tab => isWorkbenchPaneVisible(`preview:${tab.id}`, workbench));
    return isWorkbenchPaneVisible(kind, workbench);
  }

  function toggle(kind: PanelTool): void {
    if (kind === "browser") {
      const tab = selectedBrowserId(browserTabs);
      if (!tab) openBrowser();
      else togglePane(`preview:${tab}`, "right");
      return;
    }
    togglePane(kind === "terminal" ? PANE.terminal : kind === "review" ? PANE.review : PANE.files, kind === "terminal" ? "bottom" : "right");
  }

  return <div className="titlebar-thread-tools" role="toolbar" aria-label="Thread tools">
    {updatePill ? <Tip label={`VARIANT-1 ${update?.version || ""} · open updates`.trim()}><button type="button" className="titlebar-thread-tools__update"
      aria-haspopup="dialog" onClick={openUpdatesModal}>{updatePill}</button></Tip> : null}
    {questionChats.length ? <Tip label="Chats needing answers"><button type="button" className="titlebar-thread-tools__question" aria-label="Chats needing answers" onClick={revealHistory}>?<span>{questionChats.length}</span></button></Tip> : null}
    {PANEL_TOOLS.map(item => {
      const active = pressed(item.id);
      return <Tip key={item.id} label={item.label}><button type="button" className={active ? "is-active" : ""} aria-pressed={active} aria-label={item.label} onClick={() => toggle(item.id)}>
        <Icon name={item.icon}/>
      </button></Tip>;
    })}
    <i className="titlebar-thread-tools__divider" aria-hidden="true"/>
    <Tip label="Settings"><button type="button" data-view="settings" aria-label="Settings" aria-haspopup="dialog" aria-expanded={app.view === "settings"} onClick={() => navigateTo("settings")}>
      <Icon name="settings"/>
    </button></Tip>
  </div>;
}

export function SessionsRailCap({nativeControls}: {nativeControls?: boolean}) {
  const workbench = useWorkbenchState();
  const cap = useRef<HTMLDivElement>(null);
  const [brandSlot, setBrandSlot] = useState<HTMLElement | null>(null);
  useLayoutEffect(() => {
    let observer: ResizeObserver | null = null;
    const attach = () => {
      observer?.disconnect();
      observer = null;
      const panel = workbench.historyDrawer ? null : document.querySelector<HTMLElement>(".workbench .workbench-group:not(.is-floating) .history-panel");
      const workspace = document.querySelector<HTMLElement>(".app-shell > .workspace");
      const slot = panel?.querySelector<HTMLElement>(".history-panel__brand-slot");
      if (!panel || !workspace || !slot) { setBrandSlot(null); return; }
      const measure = () => {
        const p = panel.getBoundingClientRect(), w = workspace.getBoundingClientRect();
        const corner = p.width > 0 && p.height > 0 && Math.abs(p.top - w.top) < 1 && Math.abs(p.left - w.left) < 1;
        if (corner) cap.current?.parentElement?.style.setProperty("--rail-width", `${p.width}px`);
        setBrandSlot(corner ? slot : null);
      };
      measure();
      observer = new ResizeObserver(measure);
      observer.observe(panel);
      observer.observe(workspace);
    };
    attach();
    window.addEventListener("variant1:surface-document", attach);
    return () => { window.removeEventListener("variant1:surface-document", attach); observer?.disconnect(); };
  }, [workbench.layout, workbench.hidden, workbench.historyDrawer, workbench.floating, workbench.editMode]);
  const brand = <BrandMark variant="wordmark" height={16} className="sessions-wordmark" label="VARIANT-1"/>;
  return <div ref={cap} className="titlebar__rail" hidden={!brandSlot}>
    {nativeControls && brandSlot ? createPortal(brand, brandSlot) : brand}
  </div>;
}
