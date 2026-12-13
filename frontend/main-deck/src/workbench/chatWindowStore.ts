import {createExternalStore} from "../state/createModuleStore";
import {installDraftOwner, readChatDraft} from "./chatDraftHandoff";
import {notifyToast} from "../state/toastStore";
import type {RuntimeApi} from "../types";
type ChatWindow={chat_id:string;title:string;focused:boolean};
const store=createExternalStore<{revision:number;windows:ChatWindow[];error:string}>({revision:-1,windows:[],error:""});
export const useChatWindows=store.useStore;
export function chatIsDetached(id: string) {
  return !!id && store.getState().windows.some(row => row.chat_id === id);
}

export function focusDetachedChat(id: string): boolean {
  if (!chatIsDetached(id)) return false;
  void window.variant1Deck?.manageChatWindow?.(id, "focus");
  return true;
}

// Keep the Deck slot unavailable until Electron confirms that the owner closed.
// An accepted close request alone does not mean the window is gone.
export function dockChat(id: string, onDock?: () => void): void {
  if (!chatIsDetached(id)) { onDock?.(); return; }
  const api = window.variant1Deck;
  const stop = store.subscribe(() => {
    if (chatIsDetached(id)) return;
    finish();
    onDock?.();
  });
  let pending = true;
  const timer = setTimeout(failed, 5000);
  function finish() {
    pending = false;
    clearTimeout(timer);
    stop();
  }
  function failed() {
    if (!pending) return;
    finish();
    notifyToast("Could not dock this chat. Its window is still open.");
  }
  void api?.manageChatWindow?.(id, "close").then(result => {
    if (!result.ok && pending) failed();
  }, failed);
}

export function ingestChatWindows(raw:unknown):void {
  const value=raw as {revision?:number;windows?:ChatWindow[]}|null;
  if(!value || !Number.isSafeInteger(value.revision) || (value.revision ?? -1)<store.getState().revision || !Array.isArray(value.windows))return;
  store.replaceState({revision:value.revision!,windows:value.windows.filter(row=>row && typeof row.chat_id==="string" && typeof row.title==="string"),error:""});
}
export async function openDetachedChat(id: string, title: string): Promise<void> {
  try {
    const result = await window.variant1Deck?.openChatWindow?.(id, title, readChatDraft(id));
    if (!result?.ok) notifyToast(result?.error || "Could not open the chat window.");
  } catch {
    notifyToast("Could not open the chat window.");
  }
}
export function installChatWindowInventory(api:RuntimeApi|null):()=>void {
  const stopDrafts = installDraftOwner(api);
  let active=true;
  const stop=api?.onChatWindowsChanged?.(value=>{if(active)ingestChatWindows(value);});
  const failed = () => {
    if (active && store.getState().revision < 0) store.setState({error:"Could not read detached chat windows."});
  };
  void api?.listChatWindows?.().then(value => {
    if (!active) return;
    ingestChatWindows(value);
    if (store.getState().revision < 0) failed();
  }, failed);
  return()=>{active=false;stopDrafts();stop?.();};
}
