import {createExternalStore} from "../state/createModuleStore";
import {getWorkbenchState, isWorkbenchPaneVisible, noteActiveGroup, PANE, revealChatPane} from "./workbenchStore";
import {dockChat, focusDetachedChat} from "./chatWindowStore";
import {getSessionState, switchSession} from "../state/sessionStore";
import {focusMainComposer} from "../ui/SurfaceDocument";
import {findGroupOfPane} from "./layoutModel";
type ChatView={id:string;title:string};
const KEY="variant1.workbench.chat-views.v1";
function read(): ChatView[] {
  try {
    const rows = JSON.parse(window.localStorage.getItem(KEY) || "[]");
    if (Array.isArray(rows)) {
      const valid = new Map<string, ChatView>();
      for (const row of rows) {
        if (typeof row?.id === "string" && /^[\w.:-]{1,256}$/.test(row.id) && typeof row.title === "string")
          valid.set(row.id, row);
      }
      return [...valid.values()];
    }
  } catch {}
  return [];
}
const store=createExternalStore<ChatView[]>(read());
export const useChatViews=store.useStore;
export const getChatViews=store.getState;
export const chatViewId=(id:string)=>`chatview:${id}`;
export function registerChatView(id:string,title:string):string {
  const current=store.getState();
  const next=current.some(row=>row.id===id) ? current.map(row=>row.id===id ? {...row,title} : row) : [...current,{id,title}];
  store.replaceState(next);try{window.localStorage.setItem(KEY,JSON.stringify(next));}catch{ }
  return chatViewId(id);
}
export function unregisterChatView(id:string):void {
  const next=store.getState().filter(row=>row.id!==id);
  store.replaceState(next);try{window.localStorage.setItem(KEY,JSON.stringify(next));}catch{ }
}
// The main workspace is a moving alias for one session. Never allocate a
// second tile for that session, including when it is dragged from history.
export function resolveChatPane(pane: string) {
  const id = getSessionState().displayedSessionId;
  return id && pane === chatViewId(id) ? PANE.workspace : pane;
}

export function focusChat(id: string) {
  if (focusDetachedChat(id)) return;
  const pane = resolveChatPane(chatViewId(id));
  const state = getWorkbenchState();
  const group = findGroupOfPane(state.layout, pane);
  if (group && isWorkbenchPaneVisible(pane)) {
    noteActiveGroup(group.id);
    if (pane !== PANE.workspace) {
      void window.variant1Deck?.controlNativeWindow?.("deck", "focus");
      const frame = [...document.querySelectorAll<HTMLIFrameElement>(".workbench-chat-frame")]
        .find(item => item.dataset.chatId === id);
      document.querySelector(`[data-pane-id="${CSS.escape(pane)}"]`)?.scrollIntoView({block:"nearest", inline:"nearest"});
      frame?.contentWindow?.focus();
      frame?.contentDocument?.getElementById("composer-input")?.focus();
      return;
    }
  }
  switchSession(id);
  focusMainComposer();
}

export function openChatView(id: string, title: string, placement: "right" | "bottom" = "right"): void {
  dockChat(id, () => {
    if (getSessionState().displayedSessionId === id) return revealChatPane(PANE.workspace);
    revealChatPane(registerChatView(id, title), placement);
  });
}
