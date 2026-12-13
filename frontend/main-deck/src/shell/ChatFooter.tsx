import {LazySurface} from "../ui/LazySurface";
import {lazy, useLayoutEffect, useRef, useState} from "react";
import {createPortal} from "react-dom";
import {version} from "../../../../package.json";
import {setMutationWriteEnabled, shallowChatSelection, useChatSelection} from "../chatStore";
import {openUpdatesModal} from "../aboutStore";
import {Icon} from "../ui/Icon";
import {mutationToggleControlState} from "../chat/mutationControl";
import {useChatWindows} from "../workbench/chatWindowStore";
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
  const chat = useChatSelection(state => ({
    sessionId: state.sessionId, runtime: state.runtime, pending: state.mutationTogglePending,
    connected: state.connected, turnActive: state.turnActive,
  }), shallowChatSelection);
  const navigating = !!useSessionState().pendingAction;
  const context = useSessionContextState();
  const sameChat = !!chat.sessionId && context.sessionId === chat.sessionId;
  const changingModel = sameChat && !!context.settingsPending;
  const measured = sameChat && !navigating && !changingModel && context.status === "ready" && context.cachedInputTokensReported;
  const cached = context.cachedInputTokens;
  const cacheState = measured ? (cached > 0 ? "warm" : "cold") : "unknown";
  const cacheDetail = measured
    ? `The last model request in this chat reused ${cached.toLocaleString()} prompt tokens.`
    : "Prompt cache usage is unavailable for this chat’s latest request.";
  const mutation = mutationToggleControlState(chat);
  const blocked = navigating ? "Opening conversation…" : changingModel ? "Wait for the model change to finish" : "";
  return <>
    <button type="button" className="footer-cache" ref={anchor} data-cache={cacheState} title={cacheDetail}
      aria-label={`Prompt cache ${cacheState}. Open session runtime`} aria-haspopup="dialog" aria-expanded={open}
      onClick={() => setOpen(!open)}>
      <Icon name="cache"/>Cache {cacheState === "unknown" ? "—" : cacheState}
    </button>
    {open && <LazySurface label="Session runtime" onDismiss={() => setOpen(false)} fallback={null}><SessionRuntimePopover key={chat.sessionId} anchor={anchor}
      sessionId={navigating ? "" : chat.sessionId || ""} cache={measured ? cached : null}
      onClose={() => setOpen(false)}/></LazySurface>}
    {mutation.visible && <button type="button" className="footer-mutation" aria-label="Mutation"
      aria-pressed={mutation.checked} aria-busy={!!chat.pending || undefined} disabled={!!blocked || mutation.disabled}
      title={blocked || (mutation.disabled ? mutation.title : `${mutation.title}. Turn ${mutation.checked ? "off" : "on"} tool authoring for this chat.`)}
      onClick={() => setMutationWriteEnabled(!mutation.checked, chat.sessionId)}>
      <Icon name="helix"/>Mutation <span>{mutation.valueText}</span>
    </button>}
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
  const primaryId = useSessionState().displayedSessionId;
  const detached = useChatWindows().windows.some(row => row.chat_id === primaryId);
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
      {owner || detached ? null : <ChatFooterControls open={runtimeOpen} setOpen={setRuntimeOpen}/>}
    </div>
    <button type="button" className="footer-version" aria-haspopup="dialog" aria-label={`Open updates for VARIANT-1 v${version}`}
      title="Open updates" onClick={openUpdatesModal}>v{version}<Icon name="chevron"/></button>
  </div>;
}
