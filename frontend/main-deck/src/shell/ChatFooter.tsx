import {lazy, Suspense, useLayoutEffect, useRef, useState} from "react";
import {createPortal} from "react-dom";
import {useChatSelection} from "../chatStore";
import {Icon} from "../ui/Icon";
import {useSessionState} from "../state/sessionStore";
import {useSessionContextState} from "../sessionContextStore";
import {detachedChatId} from "../runtime/viewIdentity";
import {findGroup, findGroupOfPane} from "../workbench/layoutModel";
import {isWorkbenchPaneVisible, PANE, useWorkbenchState} from "../workbench/workbenchStore";
import {navigateTo, useAppState} from "../state/appStore";

const SessionRuntimePopover = lazy(() => import("../deferred/destinations").then(module => ({default: module.SessionRuntimePopover})));
const footerChanged = "variant1:chat-footer";
const runtimeRequested = "variant1:footer-runtime";
const setRuntimeOpen = (open: boolean) => navigateTo(open ? "runtime" : "chat");

function ChatFooterControls({open, setOpen}: {open: boolean; setOpen: (value: boolean) => void}) {
  const anchor = useRef<HTMLButtonElement>(null);
  const sessionId = useChatSelection(state => state.sessionId);
  const navigating = !!useSessionState().pendingAction;
  const context = useSessionContextState();
  const sameChat = !!sessionId && context.sessionId === sessionId;
  const changingModel = sameChat && !!context.settingsPending;
  const measured = sameChat && !navigating && !changingModel && context.status === "ready" && context.cachedInputTokensReported;
  const cached = context.cachedInputTokens;
  const cacheState = measured ? (cached > 0 ? "warm" : "cold") : "unknown";
  const cacheDetail = measured
    ? `The last model request in this chat reused ${cached.toLocaleString()} prompt tokens.`
    : "Prompt cache usage is unavailable for this chat’s latest request.";
  return <>
    <button type="button" className="footer-cache" ref={anchor} data-cache={cacheState} title={cacheDetail}
      aria-label={`Prompt cache ${cacheState}. Open session runtime`} aria-haspopup="dialog" aria-expanded={open}
      onClick={() => setOpen(!open)}>
      <Icon name="layers"/>Cache {cacheState === "unknown" ? "—" : cacheState}
    </button>
    {open && <Suspense fallback={null}><SessionRuntimePopover key={sessionId} anchor={anchor}
      sessionId={navigating ? "" : sessionId || ""} cache={measured ? cached : null}
      onClose={() => setOpen(false)}/></Suspense>}
  </>;
}

export function DockedChatFooter() {
  const [target, setTarget] = useState<HTMLElement | null>(null);
  const [open, setOpen] = useState(false);
  useLayoutEffect(() => {
    const parent = window.parent;
    if (parent === window || parent.location.origin !== location.origin) return;
    const update = () => {
      const slot = parent.document.querySelector<HTMLElement>("[data-footer-chat]");
      setTarget(slot?.dataset.footerChat === detachedChatId() ? slot : null);
      setOpen(slot?.dataset.runtimeOpen === "true");
    };
    update();
    parent.addEventListener(footerChanged, update);
    return () => parent.removeEventListener(footerChanged, update);
  }, []);
  return target ? createPortal(<ChatFooterControls open={open} setOpen={value =>
    target.dispatchEvent(new CustomEvent(runtimeRequested, {bubbles: true, detail: value}))}/>, target) : null;
}

export function FooterStatus() {
  const workbench = useWorkbenchState();
  const {runtimeOpen} = useAppState();
  const focused = findGroup(workbench.layout, workbench.activeGroupId)?.active;
  const primary = findGroupOfPane(workbench.layout, PANE.workspace)?.active;
  const docked = !detachedChatId() && [focused, primary].find(pane =>
    pane?.startsWith("chatview:") && isWorkbenchPaneVisible(pane, workbench));
  const owner = docked ? docked.slice("chatview:".length) : "";
  useLayoutEffect(() => {
    const requested = (event: Event) => setRuntimeOpen((event as CustomEvent<boolean>).detail);
    window.addEventListener(runtimeRequested, requested);
    return () => window.removeEventListener(runtimeRequested, requested);
  }, []);
  useLayoutEffect(() => { window.dispatchEvent(new Event(footerChanged)); }, [owner, runtimeOpen]);
  return <div className="section-footer__status">
    <div className="section-footer__session" key={owner} data-footer-chat={owner} data-runtime-open={runtimeOpen}>
      {owner ? null : <ChatFooterControls open={runtimeOpen} setOpen={setRuntimeOpen}/>}
    </div>
  </div>;
}
