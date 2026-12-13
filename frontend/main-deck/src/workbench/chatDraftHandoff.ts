import {getCachedChatState, getDisplayedChatState, restoreChatDraft, subscribe, type ChatDraft} from "../chat/stateCore";
import {detachedChatId, isDockedChat} from "../runtime/viewIdentity";
import {getSessionState} from "../state/sessionStore";
import type {RuntimeApi} from "../types";

// Blob URLs die with their originating view. Only the prepared attachment
// payload can travel between renderers.
function portable(attachments: ChatDraft["attachments"]) {
  return attachments.map(({previewUrl: _url, ...file}) => file.kind === "image" && file.data
    ? {...file, previewUrl: `data:${file.mime};base64,${file.data}`} : file);
}

export function readChatDraft(id: string): ChatDraft | undefined {
  const state = getCachedChatState(id);
  if (!state || !(state.draft || state.attachments.length || state.references.length || state.goal.composing)) return;
  return {draft: state.draft, attachments: portable(state.attachments), references: state.references,
    composing: !!state.goal.composing};
}

const channel = "variant1:tile-composer";
type Handoff = {input?: ChatDraft; update?: Partial<ChatDraft>};

export function installDraftOwner(api: RuntimeApi | null) {
  // Same-origin tile requests are synchronous so a drag immediately after an
  // edit can detach the tile without destroying the last edit.
  function tile(event: Event) {
    const frame = event.target;
    if (!(frame instanceof HTMLIFrameElement) || !frame.matches(".workbench-chat-frame")) return;
    const id = frame.dataset.chatId;
    if (!id || !frame.isConnected || id === getDisplayedChatState().sessionId) return;
    const detail = (event as CustomEvent<Handoff>).detail;
    if (detail.update) {
      const state = getCachedChatState(id);
      const {draft = "", composing = false, attachments = state?.attachments || [], references = state?.references || []} = structuredClone(detail.update);
      restoreChatDraft(id, {draft, composing, attachments, references});
    } else detail.input = readChatDraft(id);
  }
  document.addEventListener(channel, tile);
  const stop = api?.onReturnChatDraft?.((id, draft) => {
    // A deletion can close the window after its chat cache was cleared.
    const sessions = getSessionState();
    if (getCachedChatState(id) || sessions.items.some(item => item.id === id)) restoreChatDraft(id, draft);
  });
  return () => {
    document.removeEventListener(channel, tile);
    stop?.();
  };
}

export async function bindChatDraft(api: RuntimeApi | null) {
  const id = detachedChatId();
  const frame = isDockedChat() && window.frameElement;
  const exchange = (update?: Partial<ChatDraft>) => {
    if (!frame) return api?.chatWindowDraft?.(update);
    const detail: Handoff = {update};
    frame.dispatchEvent(new CustomEvent(channel, {bubbles: true, detail}));
    return detail.input;
  };
  const input = await exchange();
  if (input) restoreChatDraft(id, input);
  let last = getCachedChatState(id);
  subscribe(() => {
    const state = getDisplayedChatState();
    if (state.sessionId !== id) return;
    const composing = !!state.goal.composing;
    const changed = last && (state.draft !== last.draft || composing !== !!last.goal.composing ||
      state.attachments !== last.attachments || state.references !== last.references);
    if (changed || (!last && (state.draft || composing || state.attachments.length || state.references.length))) {
      // Large attachments need to cross the bridge only when they change.
      void exchange({draft: state.draft, composing,
        ...(last?.attachments === state.attachments ? {} : {attachments: portable(state.attachments)}),
        ...(last?.references === state.references ? {} : {references: state.references})});
    }
    last = state;
  });
}
