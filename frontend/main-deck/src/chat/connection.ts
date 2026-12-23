import {handoffReview} from "./nativeHandoff";
import {pushWireStatus,createReconnectRefresh} from "../connectionUi";
import {
  emit,
  cachedChatStates,
  getChatState,
  patchChatState,
  replaceChatState,
  setSubtitle,
  disconnectSubmissionOrigin,
  sendChat,
  turnApi,
  withCachedChatState,
} from "./stateCore";
import {cancelMutationCheck, checkPendingMutation} from "./mutationSync";
import {refreshInputQueue} from "./inputQueue";
import {disconnectComposerGoal,refreshComposerGoal} from "./goals";
import {refreshAgentTeam} from "./agentTeam";
import {invalidateRecoveryNotices} from "./recovery";
import {traceAnnotationConnection} from "./annotations";
import {executionConnection} from "./executionRecovery";

const refreshPauseOnReconnect=createReconnectRefresh(()=>{
  const chats=new Map([getChatState(),...cachedChatStates()].map(chat=>[chat.sessionId,chat]));
  for(const chat of chats.values()) if(chat.sessionId) {
    withCachedChatState(chat.sessionId,refreshInputQueue);
    withCachedChatState(chat.sessionId,refreshComposerGoal);
    withCachedChatState(chat.sessionId,refreshAgentTeam);
    if (chat.mutationTogglePending) withCachedChatState(chat.sessionId, checkPendingMutation);
    else if((chat.turnActive || chat.runtime?.busy) && !chat.initialSubmission)sendChat({type:"chat:runtime:get",id:chat.sessionId});
    else if(chat.inputQueue.continuation && chat.sessionId===getChatState().sessionId)sendChat({type:"chat:session:get",id:chat.sessionId});
  }
});

export function setChatConnection(status: string) {
  executionConnection(status === "connected");
  traceAnnotationConnection(status === "connected");
  if(status!=="connected") {
    handoffReview?.cancel();
    disconnectSubmissionOrigin();
    invalidateRecoveryNotices();
    const chats=new Map([getChatState(),...cachedChatStates()].map(chat=>[chat.sessionId,chat]));
    for(const chat of chats.values()) if(chat.sessionId) {
      if (chat.mutationTogglePending) cancelMutationCheck(chat.sessionId);
      if(chat.initialSubmission) withCachedChatState(chat.sessionId,()=>patchChatState({
        initialSubmission:{...chat.initialSubmission!,uncertain:true,checkFailed:false,readId:undefined,readAt:undefined},
      }));
      if (chat.pendingActiveInputs.length) withCachedChatState(chat.sessionId, () => patchChatState({
        pendingActiveInputs: chat.pendingActiveInputs.map(item => ({
          ...item, uncertain: true, checkFailed: false, readId: undefined, readAt: undefined,
        })),
      }));
      if (chat.peerWaits?.length) withCachedChatState(chat.sessionId, () => patchChatState({peerWaits: undefined}));
      withCachedChatState(chat.sessionId,()=>{const team=getChatState().agentTeam;patchChatState({agentTeam:{...team,synced:false,readId:undefined,detailReadId:undefined,detailDirty:!!team.selectedId}});});
      withCachedChatState(chat.sessionId,disconnectComposerGoal);
    }
    for(const chat of chats.values()) if(chat.sessionId && (chat.inputQueue.synced || chat.inputQueue.refreshRequestId)) {
      withCachedChatState(chat.sessionId,()=>{const queue=getChatState().inputQueue;patchChatState({inputQueue:{...queue,synced:false,refreshRequestId:undefined,
        action:queue.action?{...queue.action,uncertain:true}:undefined}});});
    }
    for(const chat of chats.values()) if(chat.sessionId && chat.turnActive && (!chat.pause || chat.pause.synced || chat.pause.pending)) {
      withCachedChatState(chat.sessionId,()=>{
        const current=getChatState(),turn=turnApi().snapshot();
        patchChatState({pause:{admissionId:turn.admissionId || current.runtime?.activeAdmissionId || "",runId:turn.runId || current.runtime?.activeRunId || "",
          state:current.pause?.state || "running",revision:current.pause?.revision ?? -1,synced:false}});
      });
    }
  }
  refreshPauseOnReconnect(status);
  pushWireStatus("chat", status, online => {
    const state = getChatState();
    if (online) {
      if (state.connected && !state.turnActive && state.subtitle === "Connected locally") {
        return;
      }
      if (state.turnActive) setSubtitle("VARIANT-1 is working", "working");
      else setSubtitle("Connected locally", "ready");
      patchChatState({connected: true});
      return;
    }
    const subtitle = "Backend offline — reconnecting";
    if (!state.connected && state.subtitle === subtitle) return;
    replaceChatState({
      ...getChatState(),
      connected: false,
      stopPending: false,
      pause: getChatState().pause,
      subtitle,
      subtitleState: "offline",
    });
    emit();
  });
}

export function attachTurnBridge() {
  const api = turnApi();
  if (!api || typeof api.subscribe !== "function") return;
  api.subscribe((snap, prev) => {
    const state = getChatState();
    const owner=snap.sessionId || prev?.sessionId;
    if(state.sessionId && owner && owner!==state.sessionId)return;
    const was = !!(prev && prev.active);
    const now = !!snap.active;
    if (was === now && state.turnActive === now) {
      return;
    }
    if (now && !state.turnActive) {
      patchChatState({turnActive: true});
    } else if (!now && state.turnActive) {
      patchChatState({turnActive: false, streaming: false, queuedFollowUps: 0, stopPending: false, pause:null});
    }
  });
}
