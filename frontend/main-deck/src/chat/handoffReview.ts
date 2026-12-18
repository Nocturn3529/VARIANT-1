import {useSyncExternalStore} from "react";
import {parseInputQueueSnapshot} from "../protocol/chatQueue";
import type {ChatRuntimeActionDoneMessage, ChatRuntimeActionRejectedMessage, ChatRuntimeMessage} from "../protocol/chatEvents";
import {detachedChatId} from "../runtime/viewIdentity";
import {getContextForSession} from "../sessionContextStore";
import {getSessionState} from "../state/sessionStore";
import {getDisplayedChatState, notifyChat, sendChat} from "./stateCore";
import {handoffStatus, setHandoffReview} from "./nativeHandoff";
import type {ChatState} from "./types";

type Row = Record<string, unknown>;
type Proof = Readonly<{nonce: string; release: string; version: number}>;
type Pending = Readonly<{id: string; request: string; until: number} & (
  {phase: "saving"} | {phase: "checking"; revision: number} | {phase: "review"; revision: number; proof: Proof}
)>;

let pending: Pending | undefined;
let timer: ReturnType<typeof setTimeout> | undefined;
const listeners = new Set<() => void>();
const subscribe = (fn: () => void) => { listeners.add(fn); return () => { listeners.delete(fn); }; };
export const useHandoffPhase = (id: string) =>
  useSyncExternalStore(subscribe, () => {
    if (pending?.id !== id) return;
    return pending.phase === "review" && pending.proof.release === "" ? "setup" : pending.phase;
  }, () => undefined);

function proof(row: Row, revision: number): Proof | undefined {
  const queue = parseInputQueueSnapshot(row.input_queue);
  if (!queue || queue.session_id !== row.chat_id || queue.revision !== revision
    || queue.items.some(item => item.state !== "parked")) return;
  const handoff = row.native_handoff as Row | undefined;
  const kernel = row.kernel as Row | undefined;
  if (handoff?.required !== true || handoff.recoverable !== true || handoff.reason !== ""
    || row.busy !== false || row.configuration_pending !== false || row.active_run_id || row.active_admission_id
    || kernel?.state !== "absent" || kernel.generation !== 0 || kernel.pid !== null) return;
  const {clear_nonce: nonce, catalog_release_id: release, runtime_version: version} = handoff;
  if (typeof nonce !== "string" || !/^[a-f0-9]{32}$/.test(nonce)
    || typeof release !== "string" || release.length > 512 || /\s/.test(release)
    || typeof version !== "number" || !Number.isSafeInteger(version) || version < 1
    || row.version !== version || row.catalog_release_id !== release) return;
  return {nonce, release, version};
}

export function chatIsIdle(chat: ChatState): boolean {
  const {snapshot, synced, action, refreshRequestId, continuation} = chat.inputQueue;
  return !!chat.connected && !chat.turnActive && !chat.streaming && !chat.stopPending
    && !chat.initialSubmission && !chat.mutationTogglePending && !chat.pendingActiveInputs.length
    && !action && !refreshRequestId && (!continuation || continuation.finished)
    && synced && !!snapshot && snapshot.session_id === chat.sessionId
    && snapshot.items.every(item => item.chat_id === chat.sessionId && item.state === "parked")
    && (!pending || pending.id !== chat.sessionId || pending.phase === "saving" || pending.revision === snapshot.revision)
    && !getContextForSession(snapshot.session_id).settingsPending
    && chat.runtime?.busy === false && !chat.runtime.activeAdmissionId && !chat.runtime.activeRunId;
}

function displayed(id: string): boolean {
  const chat = getDisplayedChatState();
  return !!id && !detachedChatId() && chat.sessionId === id && chat.connected && !getSessionState().pendingAction;
}

function canReview(id: string): boolean {
  const chat = getDisplayedChatState();
  return displayed(id) && chatIsIdle(chat) && chat.runtime?.nativeHandoff === "review";
}

export function refreshHandoff(id: string): void {
  if (displayed(id)) sendChat({type: "chat:runtime:get", id, request_id: crypto.randomUUID()});
}

function change(next?: Pending): void {
  clearTimeout(timer);
  pending = next;
  setHandoffReview(next ? {id:next.id, cancel:cancelHandoffReview, receive:receiveHandoff} : undefined);
  if (next) timer = setTimeout(() => {
    if (pending !== next) return;
    if (next.phase === "saving") finish(next.id, "Recovery wasn’t confirmed. Check the current tools before trying again.");
    else {
      change();
      if (displayed(next.id)) notifyChat("Recovery review expired. Review the current tools again.");
    }
  }, Math.max(0, next.until - Date.now()));
  for (const listener of listeners) listener();
}

export function cancelHandoffReview(id?: string): void {
  if (pending && (!id || pending.id === id)) change();
}

function finish(id: string, message: string): void {
  change();
  if (!displayed(id)) return;
  notifyChat(message);
  refreshHandoff(id);
}

export function reviewHandoff(id: string): void {
  const snapshot = getDisplayedChatState().inputQueue.snapshot;
  if (pending || !snapshot || !canReview(id)) return;
  const request = crypto.randomUUID();
  change({phase: "checking", id, request, revision: snapshot.revision, until: Date.now() + 15000});
  if (!sendChat({type: "chat:runtime:get", id, request_id: request})) {
    change();
    notifyChat("Unable to check the current tools.");
  }
}

export function confirmHandoff(id: string): void {
  const review = pending;
  if (review?.id !== id || review.phase !== "review") return;
  if (Date.now() >= review.until || !canReview(id)) { change(); return; }
  const request = crypto.randomUUID();
  change({phase: "saving", id, request, until: Date.now() + 15000});
  if (!sendChat({type: "chat:runtime:action", id, request_id: request, action: "recover_native_handoff", confirm: true,
    expected_native_clear_nonce: review.proof.nonce, expected_release_id: review.proof.release,
    expected_runtime_version: review.proof.version})) finish(id, "Recovery could not be sent. Check the current tools.");
}

function receiveHandoff(message: ChatRuntimeMessage | ChatRuntimeActionDoneMessage | ChatRuntimeActionRejectedMessage): void {
  const p = pending;
  if (!p || message.id !== p.id) return;
  if (!displayed(p.id)) { change(); return; }
  if (message.type !== "chat:runtime") {
    if (p.phase !== "saving" || message.request_id !== p.request || message.action !== "recover_native_handoff") return;
    if (message.type === "chat:runtime:action:done" && message.recoveryConfirmed && Date.now() < p.until) finish(p.id, "Python tools are ready for this chat. Mutation writes are off.");
    else finish(p.id, "Recovery wasn’t confirmed. Check the current tools before trying again.");
    return;
  }
  if (p.phase === "saving") return;
  const fresh = message.runtime.chat_id === p.id ? proof(message.runtime, p.revision) : undefined;
  if (p.phase === "review") {
    if (!fresh || p.proof.nonce !== fresh.nonce || p.proof.release !== fresh.release || p.proof.version !== fresh.version) change();
  } else if (p.phase === "checking" && message.request_id === p.request) {
    if (!fresh || !canReview(p.id) || Date.now() >= p.until) {
      change();
      if (!fresh && handoffStatus(message.runtime)==="review") notifyChat("The app could not verify the current chat for recovery.");
    }
    else change({phase: "review", id: p.id, request: p.request, revision: p.revision, until: Date.now() + 30000, proof: fresh});
  }
}
