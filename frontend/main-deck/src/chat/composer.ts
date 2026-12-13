import type {ChatSendCommand} from "../protocol";
import {getSessionState} from "../state/sessionStore";
import type {ChatAttachment, ChatBrowserReference, ChatMessage, PendingActiveInput} from "./types";
import {
  beginSharedTurn,
  endSharedTurn,
  emit,
  getChatState,
  getChatContext,
  getComposerRevision,
  restoreRejectedText,
  notifyChat,
  newSubmissionTicket,
  patchChatState,
  replaceChatState,
  sendChat,
  setSubtitle,
  sharedTurnActive,
  turnApi,
} from "./stateCore";
import {invalidatePendingChatAttachments} from "./attachments";
import {stopSpeech} from "./speech";
import {mutationToggleControlState} from "./mutationControl";
import {watchMutationChange} from "./mutationSync";
import {modelBlockReason, getContextForSession} from "../sessionContextStore";
import {queueAdmissionPending} from "./inputQueue";
import {parseGoalCommand} from "./goalCommand";
import {submitComposerGoal} from "./goals";
import {dismissRecoveryNotice} from "./recovery";

function newMutationRequestId(): string {
  return `mutation-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 9)}`;
}

function attachmentOnlyDisplayText(items: ChatMessage["attachments"]): string {
  const attachments = items || [];
  if (attachments.length === 1) {
    const item = attachments[0];
    return item.kind === "image" ? `📷 ${item.name}` : `Attached ${item.name}`;
  }
  const names = attachments.slice(0, 3).map(item => item.name || "file").join(", ");
  const more = attachments.length > 3 ? ` +${attachments.length - 3}` : "";
  return `Attached ${attachments.length} files: ${names}${more}`;
}

export function setMutationWriteEnabled(enabled: boolean, expectedSessionId = getChatState().sessionId): boolean {
  const state = getChatState();
  if (!state.sessionId || state.sessionId !== expectedSessionId || getSessionState().pendingAction) return false;
  const toggle = mutationToggleControlState({...state, pending: state.mutationTogglePending});
  if (!toggle.visible || toggle.disabled || getContextForSession(state.sessionId).settingsPending) return false;
  const requestId = newMutationRequestId();
  const baseRevision = Math.max(0, state.runtime?.mutationAuthorityRevision || 0);
  patchChatState({mutationTogglePending: {
    requestId,
    enabled: Boolean(enabled),
    baseRevision,
  }});
  const ok = sendChat({
    type: "chat:runtime:mutation:set",
    id: state.sessionId,
    enabled: Boolean(enabled),
    request_id: requestId,
    expected_revision: baseRevision,
  });
  if (!ok) {
    patchChatState({mutationTogglePending: null});
    notifyChat("Could not update mutation authority — still connecting");
    return false;
  }
  watchMutationChange(state.sessionId, requestId);
  notifyChat(`Turning mutation authoring ${enabled ? "on" : "off"} for this chat`);
  return true;
}

export function setChatDraft(value: string, expectedSessionId = getChatState().sessionId) {
  const state = getChatState();
  if(state.sessionId!==expectedSessionId)return;
  if (state.draft === value) return;
  patchChatState({draft: value});
}

const MAX_BROWSER_REFERENCES = 8;

export function addBrowserReference(reference: ChatBrowserReference, expectedSessionId = getChatState().sessionId): boolean {
  const state = getChatState();
  if (!expectedSessionId || state.sessionId !== expectedSessionId) return false;
  if (state.turnActive) { notifyChat("Mention browser tabs in your next message, after this task."); return false; }
  if (state.references.some(item => item.tabId === reference.tabId)) return true;
  if (state.references.length >= MAX_BROWSER_REFERENCES) { notifyChat(`Mention up to ${MAX_BROWSER_REFERENCES} browser tabs per message.`); return false; }
  patchChatState({references: [...state.references, {tabId: reference.tabId, title: reference.title, url: reference.url}]});
  return true;
}

export function removeBrowserReference(tabId: string, expectedSessionId = getChatState().sessionId): void {
  const state = getChatState();
  if (state.sessionId !== expectedSessionId || !state.references.some(item => item.tabId === tabId)) return;
  patchChatState({references: state.references.filter(item => item.tabId !== tabId)});
}

export function setChatDelivery(deliveryMode: "steer" | "follow_up", expectedSessionId = getChatState().sessionId) {
  if(getChatState().sessionId!==expectedSessionId)return;
  patchChatState({deliveryMode});
}

function pendingInputIndex(
  pending: PendingActiveInput[],
  ticketId = "",
): number {
  const exact = ticketId
    ? pending.findIndex(item => item.optimisticTurnId === ticketId)
    : -1;
  return ticketId ? exact : (pending.length === 1 ? 0 : -1);
}

export function acknowledgeActiveInput(ticketId = ""): PendingActiveInput | null {
  const state = getChatState();
  const index = pendingInputIndex(state.pendingActiveInputs, ticketId);
  if (index < 0) return null;
  const item = state.pendingActiveInputs[index];
  replaceChatState({
    ...state,
    messages: state.messages.map(message => (
      message.localId === item.localId && ticketId
        ? {
            ...message,
            ticketId,
            activeInputAccepted: true,
            activeInputState: "queued" as const,
          }
        : message
    )),
    pendingActiveInputs: state.pendingActiveInputs.filter((_, i) => i !== index),
  });
  emit();
  return item;
}

export function markActiveInputDelivered(ticketId: string): boolean {
  const id = String(ticketId || "");
  if (!id) return false;
  const state = getChatState();
  let changed = false;
  const messages = state.messages.map(message => {
    if (
      message.ticketId !== id
      && message.optimisticTurnId !== id
    ) return message;
    changed = true;
    return {
      ...message,
      activeInputAccepted: true,
      activeInputState: "delivered" as const,
    };
  });
  const pendingActiveInputs = state.pendingActiveInputs.filter(item => item.optimisticTurnId !== id);
  if (!changed && pendingActiveInputs.length === state.pendingActiveInputs.length) return false;
  patchChatState({messages, pendingActiveInputs});
  return true;
}

// Normal message drafts and Goal objectives must never share the same recovery target.
function recoverInstruction(text: string) {
  const held = getChatState().recoveredInput;
  return {
    text: restoreRejectedText(held?.text || "", text),
    attachments: held?.attachments || [],
    references: held?.references || [],
  };
}

export function rejectActiveInput(ticketId = ""): PendingActiveInput | null {
  const state = getChatState();
  const index = pendingInputIndex(state.pendingActiveInputs, ticketId);
  if (index < 0) return null;
  const item = state.pendingActiveInputs[index];
  replaceChatState({
    ...state,
    messages: state.messages.filter(message => message.localId !== item.localId),
    recoveredInput: recoverInstruction(item.text),
    pendingActiveInputs: state.pendingActiveInputs.filter((_, i) => i !== index),
  });
  emit();
  return item;
}

export function settleActiveInputTickets(ticketIds: readonly string[]): number {
  const ids = new Set(ticketIds.filter(Boolean));
  if (!ids.size) return 0;
  const state = getChatState();
  const rejectedMessages = state.messages.filter(message => (
    (message.ticketId && ids.has(message.ticketId))
    || (message.optimisticTurnId && ids.has(message.optimisticTurnId))
  ));
  const rejectedPending = state.pendingActiveInputs.filter(item => (
    ids.has(item.optimisticTurnId)
  ));
  const pendingOnly = rejectedPending.filter(
    item => !rejectedMessages.some(message => message.localId === item.localId),
  );
  const texts = [
    ...rejectedMessages.filter(message => message.role === "user").map(message =>
      rejectedPending.find(item => item.localId === message.localId)?.text ?? message.text),
    ...pendingOnly.map(item => item.text),
  ];
  if (!rejectedMessages.length && !rejectedPending.length) return 0;
  replaceChatState({
    ...state,
    messages: state.messages.filter(message => !(
      (message.ticketId && ids.has(message.ticketId))
      || (message.optimisticTurnId && ids.has(message.optimisticTurnId))
    )),
    recoveredInput: recoverInstruction(texts.join("\n\n")),
    pendingActiveInputs: state.pendingActiveInputs.filter(
      item => !ids.has(item.optimisticTurnId),
    ),
  });
  emit();
  return rejectedMessages.length + pendingOnly.length;
}

function submissionContents(text:string, attachments:ChatAttachment[], references:ChatBrowserReference[]) {
  return JSON.stringify([text.trim(),attachments.map(item=>item.id),references]);
}

export function confirmInitialAdmission():void {
  const state=getChatState(), initial=state.initialSubmission;
  if(!initial)return;
  patchChatState({initialSubmission:undefined,messages:state.messages.map(row=>row.optimisticTurnId===initial.id
    ? {...row,optimisticAttachmentRetry:undefined} : row)});
}

export function rejectOptimisticTurn(error: string, allowRetry=false): boolean {
  const state = getChatState();
  const turnId = state.initialSubmission?.id || state.activeTurnId;
  if (!turnId) return false;
  const optimistic = state.messages.filter(
    message => message.optimisticTurnId === turnId,
  );
  const user = state.initialSubmission?.user || optimistic.find(message => message.role === "user");
  const retryableAttachments = (
    user?.optimisticAttachmentRetry || user?.attachments || []
  ).filter(item => (
    !!item.path || !!item.data || item.text != null
  ));
  const held=state.recoveredInput;
  const rejectedText = user?.optimisticDraft ?? user?.text ?? "";
  replaceChatState({
    ...state,
    messages: state.messages.filter(message => message.optimisticTurnId !== turnId),
    recoveredInput: {
      text: restoreRejectedText(rejectedText,held?.text || ""),
      attachments: [...(held?.attachments || []), ...retryableAttachments],
      references: [...(held?.references || []), ...(user?.references || [])],
    },
    turnActive: false,
    stopPending: false,
    pause: null,
    streaming: false,
    streamText: "",
    turnSteps: [],
    queuedFollowUps: 0,
    activeTurnId: null,
    initialSubmission: undefined,
    retrySubmission: allowRetry && user ? {
      id:turnId,contents:submissionContents(user.optimisticDraft ?? user.text,retryableAttachments,user.references || []),
    } : undefined,
    lastError: error,
  });
  emit();
  return true;
}

export type UserInputBundle = {
  source: "composer"; text: string; sessionId: string | null; revision: number; attachments: ChatAttachment[];
} | {source: "voice" | "command"; text: string; sessionId: string};

export function sendUserMessage(text: string, delivery: "steer" | "follow_up" = "steer"): boolean {
  const state = getChatState();
  return submitUserInput({source: "composer", text, sessionId: state.sessionId,
    revision: getComposerRevision(), attachments: state.attachments}, delivery);
}

export function submitUserInput(input: UserInputBundle, delivery: "steer" | "follow_up" = "steer"): boolean {
  const state = getChatState();
  const ownsComposer = input.source === "composer";
  if(queueAdmissionPending()){notifyChat("Wait for the selected queued message to start. Your draft is kept.");return false;}
  if (!state.sessionId) { notifyChat("The chat is still loading");return false; }
  if (input.sessionId !== state.sessionId || (input.source === "composer" && input.revision !== getComposerRevision())) return false;
  if (getChatContext()?.isOpen?.() === false) {
    notifyChat("Reconnect to send. Your draft is kept.");
    return false;
  }
  if (state.stopPending || state.attachmentsPreparing > 0) {
    notifyChat(state.stopPending ? "Wait for this task to stop before sending." : "Files are still preparing. Your draft is kept.");
    return false;
  }
  if(getContextForSession(state.sessionId).settingsPending) {
    notifyChat("Waiting for the model setting to be confirmed. Your draft is kept.");return false;
  }
  if (getSessionState().pendingAction) {
    notifyChat("Finishing the chat change — try again in a moment");
    return false;
  }
  const value = String(input.text || "").trim();
  const goalObjective=!ownsComposer ? null : state.goal.composing ? value : parseGoalCommand(value)?.objective ?? null;
  const blockReason=modelBlockReason(getContextForSession(state.sessionId));
  if ((goalObjective !== null || (!state.turnActive && !sharedTurnActive())) && blockReason) {
    notifyChat(blockReason+" Your draft is kept.");
    return false;
  }
  if(goalObjective!==null)return submitComposerGoal(goalObjective);
  if (state.initialSubmission) {
    notifyChat("Waiting for confirmation of your previous message. Your draft is kept.");
    return false;
  }
  const pending = input.source === "composer" ? input.attachments : [];
  const references = ownsComposer ? state.references : [];
  if (!value && !pending.length && !references.length) return false;
  if (sharedTurnActive() || state.turnActive) {
    if (pending.length || references.length) {
      notifyChat(pending.length ? "Wait for VARIANT-1 to finish before attaching files" : "Wait for VARIANT-1 to finish before mentioning browser tabs");
      return false;
    }
    if (!value) return false;
    const now = Date.now() / 1000;
    const turnId = newSubmissionTicket();
    if (!turnId) {notifyChat("Waiting for the chat connection. Your draft is kept.");return false;}
    const localId = `active-input-${now}-${Math.random().toString(36).slice(2, 7)}`;
    const queuedMessage: ChatMessage = {
      role: "user",
      text: value,
      ts: now,
      localId,
      optimisticTurnId: turnId,
      ticketId: turnId,
      activeInputAccepted: false,
      optimisticOwnsComposer: ownsComposer,
      delivery,
      inputBoundary:true,
    };
    const pendingInput: PendingActiveInput = {
      ownsComposer,
      optimisticTurnId: turnId,
      localId,
      text: input.text,
      sentAt: Date.now(),
      delivery,
    };
    replaceChatState({
      ...state,
      messages: [...state.messages, queuedMessage],
      draft: ownsComposer ? "" : state.draft,
      pendingActiveInputs: [...state.pendingActiveInputs, pendingInput],
    });
    emit();
    const ok = sendChat({
      type: "chat",
      text: value,
      client_id: state.clientId,
      session_id: state.sessionId,
      ...(turnApi().snapshot().admissionId ? {admission_id:turnApi().snapshot().admissionId} : {}),
      ...(turnApi().snapshot().runId ? {run_id:turnApi().snapshot().runId} : {}),
      delivery,
      ticket_id: turnId,
      request_id: turnId,
    });
    if (!ok) {
      const current = getChatState();
      replaceChatState({
        ...current,
        messages: current.messages.filter(item => item.localId !== queuedMessage.localId),
        recoveredInput: ownsComposer ? recoverInstruction(input.text) : current.recoveredInput,
        pendingActiveInputs: current.pendingActiveInputs.filter(
          item => item.optimisticTurnId !== turnId,
        ),
      });
      setSubtitle("Backend offline — reconnecting", "offline");
      emit();
    }
    return ok;
  }
  const now = Date.now() / 1000;
  const files = pending.filter(item => item.kind !== "peer");
  const mentions = pending.filter(item => item.kind === "peer").map(item => item.text).join(" ");
  const messageText = [value, mentions].filter(Boolean).join("\n\n");
  const displayText = messageText || (files.length ? attachmentOnlyDisplayText(files) : "");
  const bubbleAtts = files.map(a => ({
    id: a.id,
    name: a.name,
    kind: a.kind,
    mime: a.mime,
    size: a.size,
    previewUrl: a.previewUrl,
  }));
  const contents=submissionContents(value,pending,references);
  const retryId=ownsComposer && state.retrySubmission?.contents===contents ? state.retrySubmission.id : undefined;
  const turnId=retryId || newSubmissionTicket();
  if (!turnId) {notifyChat("Waiting for the chat connection. Your draft is kept.");return false;}
  const requestId=retryId ? crypto.randomUUID() : turnId;
  const userMsg: ChatMessage = {
    role: "user",
    text: displayText,
    ts: now,
    localId: `u-${now}`,
    optimisticTurnId: turnId,
    // A toolbar command runs independently of the user’s draft, including on rejection.
    optimisticDraft: input.source === "command" ? "" : input.text,
    optimisticOwnsComposer: ownsComposer,
    optimisticAttachmentRetry: pending.map(item => ({...item})),
    attachments: bubbleAtts.length ? bubbleAtts : undefined,
    references: references.length ? references : undefined,
  };
  const wireAttachments = files.map(a => ({
    name: a.name,
    kind: a.kind,
    mime: a.mime,
    ...(a.data ? {data: a.data} : {}),
    ...(a.text != null ? {text: a.text} : {}),
    ...(a.path ? {path: a.path} : {}),
  }));
  const payload: ChatSendCommand = {
    type: "chat", text: messageText, client_id: state.clientId, session_id: state.sessionId,
    request_id: requestId, ticket_id: turnId,
  };
  if (wireAttachments.length) payload.attachments = wireAttachments;
  if (references.length) payload.references = references.map(item => ({
    kind: "browser_tab", tab_id: item.tabId, owner_chat_id: state.sessionId!, title: item.title, url: item.url,
  }));
  const limit=16 * 1024 * 1024;
  const imageBytes=wireAttachments.reduce((sum,item)=>sum+(item.data?.length || 0),0);
  if (imageBytes>limit || new Blob([JSON.stringify(payload)]).size>limit) {
    notifyChat("This message exceeds the 16 MiB limit. Shorten the text or remove an attachment and send again.");
    return false;
  }
  if (ownsComposer) invalidatePendingChatAttachments();
  replaceChatState({
    ...state,
    messages: [...state.messages, userMsg],
    draft: ownsComposer ? "" : state.draft,
    attachments: ownsComposer ? [] : state.attachments,
    references: ownsComposer ? [] : state.references,
    turnActive: true,
    stopPending: false,
    pause: null,
    streaming: true,
    streamText: "",
    lastError: "",
    activeTurnId: turnId,
    initialSubmission: {id:turnId,requestId,user:userMsg},
    retrySubmission: undefined,
  });
  setSubtitle("VARIANT-1 is thinking", "working");
  beginSharedTurn({
    clientId: getChatState().clientId,
    source: "chat",
    sessionId: getChatState().sessionId,
  });
  patchChatState({turnSteps: []});
  const ok = sendChat(payload);
  if (!ok) {
    endSharedTurn("error");
    const cur = getChatState();
    replaceChatState({
      ...cur,
      turnActive: false,
      streaming: false,
      streamText: "",
      attachments: ownsComposer && !cur.attachments.length ? pending : cur.attachments,
      references: ownsComposer && !cur.references.length ? references : cur.references,
      messages: cur.messages.filter(m => m.localId !== userMsg.localId),
      draft: ownsComposer ? restoreRejectedText(cur.draft, input.text) : cur.draft,
      activeTurnId: null,
      initialSubmission: undefined,
      retrySubmission: state.retrySubmission,
    });
    setSubtitle("Backend offline — reconnecting", "offline");
    emit();
  }
  return ok;
}

export function resumeOrphanedTask(): boolean {
  const state = getChatState();
  if (!state.connected || !state.sessionId || !state.orphanedTask || state.turnActive) return false;
  if(String(state.orphanedTask.session_id || state.orphanedTask.chat_id || "")!==state.sessionId || getSessionState().pendingAction)return false;
  const ok = sendChat({
    type: "chat",
    text: "",
    client_id: state.clientId,
    session_id: state.sessionId,
    resume: true,
  });
  if (ok) {
    dismissRecoveryNotice();
    patchChatState({orphanedTask: null, lastError: ""});
    setSubtitle("Resuming interrupted task…", "working");
  }
  return ok;
}

export function cancelChatTurn(expectedSessionId?: string | null, expectedAdmissionId?: string) {
  stopSpeech();
  if (!sharedTurnActive() || getChatState().stopPending) return;
  const owner = turnApi().snapshot(), id = getChatState().sessionId;
  if (expectedSessionId !== undefined && expectedSessionId !== id) return;
  if (expectedAdmissionId && expectedAdmissionId !== owner.admissionId) return;
  if (!id || (owner.sessionId && owner.sessionId !== id)) return;
  if (!sendChat({type: "cancel", session_id:id,
    ...(owner.admissionId ? {admission_id:owner.admissionId} : {}), ...(owner.runId ? {run_id:owner.runId} : {})})) {
    setSubtitle("Backend offline — reconnecting", "offline");
    emit();
    return;
  }
  setSubtitle("Stopping task…", "working");
  patchChatState({stopPending:true});
}

export function refreshChat() {
  const state = getChatState();
  if (getSessionState().pendingAction) return;
  if (state.sessionId) {
    sendChat({type: "chat:session:get", id: state.sessionId});
  } else {
    sendChat({type: "chat:session:get"});
  }
  sendChat({type: "chat:sessions"});
}
