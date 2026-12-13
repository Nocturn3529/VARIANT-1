import {registerChatProjectionCleanup} from "../state/chatProjectionLifecycle";
import {getChatState, notifyChat, patchChatState, sendChat, sharedTurnActive, withCachedChatState} from "./stateCore";
import type {ChatRuntimeState} from "./types";

const pendingTimers = new Map<string, ReturnType<typeof setTimeout>>();
const settleTimers = new Map<string, ReturnType<typeof setTimeout>>();

export function cancelMutationCheck(id: string): void {
  clearTimeout(pendingTimers.get(id));
  pendingTimers.delete(id);
}

registerChatProjectionCleanup(id => {
  cancelMutationCheck(id);
  clearTimeout(settleTimers.get(id));
  settleTimers.delete(id);
});

// Tool activity reads runtime while the server still holds the turn lock.
// Refresh after release. Older servers may send only the terminal stream event.
export function refreshAfterTurn(settled: boolean): void {
  const {sessionId: id, runtime} = getChatState();
  if (!id || sharedTurnActive()) return;
  clearTimeout(settleTimers.get(id));
  settleTimers.delete(id);
  if (settled) sendChat({type: "chat:runtime:get", id});
  if (runtime?.busy) {
    settleTimers.set(id, setTimeout(() => {
      settleTimers.delete(id);
      withCachedChatState(id, () => {
        if (!sharedTurnActive() && getChatState().runtime === runtime) sendChat({type: "chat:runtime:get", id});
      });
    }, 1500));
  }
}

// Never replay a write. A lost acknowledgement gets a correlated read first.
export function watchMutationChange(id: string, requestId: string): void {
  cancelMutationCheck(id);
  if (getChatState().mutationTogglePending?.requestId !== requestId) return;
  pendingTimers.set(id, setTimeout(() => withCachedChatState(id, checkPendingMutation), 8000));
}

export function checkPendingMutation(): void {
  const {sessionId: id, mutationTogglePending: pending} = getChatState();
  if (!id || !pending) return;
  cancelMutationCheck(id);
  const readId = "mutation-check-" + globalThis.crypto.randomUUID();
  patchChatState({mutationTogglePending: {...pending, readId}});
  const expire = () => withCachedChatState(id, () => {
    if (getChatState().mutationTogglePending?.readId !== readId) return;
    cancelMutationCheck(id);
    patchChatState({mutationTogglePending: null});
    notifyChat("Couldn’t confirm the mutation setting. Check the current state before trying again.");
  });
  pendingTimers.set(id, setTimeout(expire, 5000));
  if (!sendChat({type: "chat:runtime:get", id, request_id: readId})) expire();
}

export function pendingAfterSnapshot(runtime: ChatRuntimeState | null, requestId?: string) {
  const {sessionId, mutationTogglePending: pending} = getChatState();
  if (!sessionId || !pending || !runtime) return pending;
  const checked = !!requestId && pending.readId === requestId;
  if (!checked && runtime.mutationAuthorityRevision <= pending.baseRevision) return pending;
  cancelMutationCheck(sessionId);
  if (runtime.mutationEnabled !== pending.enabled) {
    notifyChat(`Mutation is still ${runtime.mutationEnabled ? "on" : "off"}. ${runtime.mutationToggleReason || "Check the current setting and try again."}`);
  }
  return null;
}
