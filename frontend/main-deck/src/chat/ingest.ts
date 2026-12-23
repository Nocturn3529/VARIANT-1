import type {
  ChatWsMessage,
  StreamErrorMessage,
} from "../protocol";
import {handoffReview} from "./nativeHandoff";
import {CHAT_STREAM_TYPES} from "../protocol";
import {isGoalTurnSource} from "../protocol/goals";
import {
  beginSharedTurn,
  emit,
  endSharedTurn,
  getChatState,
  sendChat,
  getDisplayedChatState,
  cachedChatStates,
  withCachedChatState,
  notifyChat,
  patchChatState,
  replaceChatState,
  setSubtitle,
  setSubmissionOrigin,
  sharedTurnActive,
  turnApi,
} from "./stateCore";
import {
  handleAutoSpeak,
  handleTtsPreview,
} from "./speech";
import {beginTurnReceipt} from "./receipt";
import {acknowledgeTrace} from "./annotations";
import {ingestPauseState,currentPause} from "./pause";
import {unobservedStep} from "./activityModel";
import {applyInputQueue,ingestInputQueueResult,refreshInputQueue,ingestInputDelivery,hydrateActiveInputs,isQueueContinueStart,canAdoptQueueStart,startQueueContinuation,finishQueueContinuation} from "./inputQueue";
import {activeTurnSessionIds,isSettledTurnEvent} from "../state/turnStore";
import {ingestComposerGoal} from "./goals";
import {recordRecoveryNotice,dismissRecoveryNotice} from "./recovery";
import {ingestAgentTeam,ingestAgentWorkEvent,ingestAgentChanged} from "./agentTeam";
import {noteChildActivity} from "./childActivity";
import {cancelMutationCheck, checkPendingMutation, refreshAfterTurn} from "./mutationSync";
import {requestSessionContext} from "../sessionContextStore";
import {applyRuntimeSnapshot, applySession} from "./session";
import {ingestExecutionState,reconcileInitialSubmission,settleMissedTurn} from "./executionRecovery";
import {
  acknowledgeActiveInput,
  confirmInitialAdmission,
  markActiveInputDelivered,
  rejectActiveInput,
  rejectOptimisticTurn,
  settleActiveInputTickets,
} from "./composer";
import {
  activeTurnClientIds,
  applySettledReceipt,
  enrichToolResult,
  finishStream,
  handleAppended,
  ingestActivityMessage,
  isForeignStream,
  pushTurnStep,
  settleRunningThinking,
} from "./turn";

function isTurnScopedError(message: StreamErrorMessage): boolean {
  if (!sharedTurnActive()) return false;
  if (isForeignStream(message)) return false;
  const client = message.client_id || "";
  const source = message.source || "";
  const turn = turnApi();
  if (client) {
    if (activeTurnClientIds().has(client)) return true;
    return false;
  }
  if (source) {
    if (source !== "chat") return false;
    return !turn || turn.getSource() === "chat";
  }
  return false;
}

function isConfigSurfaceError(err: string): boolean {
  return /credential_|fallbacks_|provider_options|handler_failed:|unknown_type:/i.test(err);
}

function ownsInitialReply(message:{request_id?:string;ticket_id?:string;id?:string}):boolean {
  const initial=getChatState().initialSubmission;
  if(!initial || (message.ticket_id && message.ticket_id!==initial.id))return false;
  return message.request_id ? message.request_id===initial.requestId : (message.ticket_id || message.id)===initial.id;
}

export function ingestChat(message: ChatWsMessage) {
  if ((message.type === "cancelling" || (message.type === "chat:runtime:action:done" && message.action === "stop_cell"))
    && message.goal_pause?.status === "failed") {
    const id = message.type === "cancelling" ? message.session_id : message.id;
    const chat = id && id !== getDisplayedChatState().sessionId
      ? cachedChatStates().find(row => row.sessionId === id)?.title || id : "";
    const detail = message.goal_pause.error?.trim();
    const stop = message.type === "cancelling" && message.accepted === false ? "Stop was not accepted. " : "";
    notifyChat(`${stop}Could not pause the Goal${chat ? ` in ${chat}` : ""}. It may continue running.${detail ? " " + detail : ""}`);
  }
  if (message.type === "chat:session" && handoffReview?.id === message.session.id) handoffReview?.cancel();
  if (message.type === "chat:runtime" || message.type === "chat:runtime:action:done" || message.type === "chat:runtime:action:rejected") handoffReview?.receive(message);
  if (message.type === "chat:runtime:action:done" || message.type === "chat:runtime:action:rejected") return;
  if(message.type==="chat:execution"){ingestExecutionState(message);return;}
  if(message.type==="children:changed"){ingestAgentChanged(message);return;}
  if(message.type==="work:event")ingestAgentWorkEvent(message);
  if((message.type==="activity" || message.type==="tool:activity") && message.source==="subagent")noteChildActivity(message);
  const routed = message as ChatWsMessage & {session_id?:string;id?:string};
  let id = routed.session_id || (["chat:runtime", "chat:runtime:mutation:set:done", "chat:runtime:mutation:set:rejected"].includes(message.type) ? routed.id : "");
  if (!id && (message.type === "chat:queued" || message.type === "chat:queue_rejected" || message.type === "chat:rejected")) {
    const ticket = message.ticket_id || routed.id || message.request_id;
    if (ticket) id = [getDisplayedChatState(), ...cachedChatStates()].find(chat =>
      chat.pendingActiveInputs.some(input => input.optimisticTurnId === ticket)
      || chat.initialSubmission?.id === ticket)?.sessionId || "";
  }
  if (!id && !routed.id && ["chat:queued", "chat:queue_rejected"].includes(message.type)) {
    const owners = new Map([getDisplayedChatState(), ...cachedChatStates()].filter(chat => chat.pendingActiveInputs.length).map(chat => [chat.sessionId, chat]));
    if (owners.size !== 1) return;
    id = owners.values().next().value?.sessionId || "";
  }
  const scoped = CHAT_STREAM_TYPES.has(message.type) || ["chat:queued", "chat:queue_rejected", "chat:rejected", "chat:appended"].includes(message.type);
  if (!id && scoped && activeTurnSessionIds().some(id => id !== getDisplayedChatState().sessionId)) return;
  if (message.type !== "chat:session" && id && id !== getDisplayedChatState().sessionId) {
    if (message.type === "speak" || message.type === "tts:preview") return;
    withCachedChatState(id, () => ingestOwnedChat(message));return;
  }
  ingestOwnedChat(message);
}

function ingestOwnedChat(message: ChatWsMessage) {
  const type = message.type;
  const turn = turnApi();
  const state = getChatState();

  if (message.type === "chat:queue_rejected" || message.type === "chat:rejected") {
    if (message.client_id && message.client_id !== state.clientId) return;
    const id = message.type === "chat:queue_rejected" ? message.id : undefined;
    const ticket = message.ticket_id || id || message.request_id;
    if (ticket && state.pendingActiveInputs.some(item => item.optimisticTurnId === ticket)) {
      if ((message.request_id && message.request_id !== ticket) || (id && id !== ticket)) return;
      const rejected = rejectActiveInput(ticket);
      if (rejected) {
        refreshInputQueue();
        notifyChat(state.goal.composing ? "The rejected instruction will return when you leave Goal mode."
          : "The instruction was rejected. Its text is back in the composer.");
      }
      return;
    }
  }

  if (CHAT_STREAM_TYPES.has(type)) {
    const original = message as import("../protocol/chatEvents").StreamRouting;
    const nativeChat=!!original.session_id && !!original.admission_id
      && (original.source?.startsWith("goal") || original.source==="peer" || original.source?.startsWith("peer:"));
    const routing = {...message,source:original.source==="queue_continue" || nativeChat ? "chat":original.source};
    if (isForeignStream(routing)) return;
    if((message.type==="activity" || message.type==="tool:activity") && message.durable_replay) {
      if(!routing.source || routing.source==="chat")ingestActivityMessage(message);
      return;
    }
    const settled = isSettledTurnEvent(original);
    if ((message.type === "activity" || message.type === "tool:activity") && message.event === "tool:result"
      && (settled || state.turnSteps.some(step => step.rawStatus === "result_unobserved" && step.callId === message.call_id))) {
      if (!routing.source || routing.source === "chat") enrichToolResult(message, true);
      return;
    }
    if (settled) return;
    if(state.initialSubmission && type!=="start" && (state.initialSubmission.uncertain
      || (original.ticket_id && original.ticket_id!==state.initialSubmission.id)))return;
    if(type!=="start" && type!=="error" && !turn.isActive())return;
    const queueStart=type==="start" && isQueueContinueStart(original);
    if(queueStart && !turn.isActive() && !canAdoptQueueStart(original)){refreshInputQueue();if(state.sessionId)sendChat({type:"chat:runtime:get",id:state.sessionId});return;}
    if (turn && !(queueStart && !turn.isActive()) && !turn.matchesEvent(routing)) return;
  }

  switch (message.type) {
    case "children:snapshot":
    case "children:detail":
    case "children:rejected":
      ingestAgentTeam(message);return;
    case "goal:accepted":
    case "goal:rejected":
    case "goal:current":
    case "goal:updated":
      ingestComposerGoal(message);return;
    case "work:event":
      return;
    case "chat:unknown":
      if(message.originalType==="chat:queue_snapshot" && message.request_id && message.session_id) {
        ingestInputQueueResult({type:"chat:queue_result",operation:"get",session_id:message.session_id,request_id:message.request_id,accepted:false,error:"Queue response was invalid. Refresh to try again.",queue:null});
      }
      return;
    case "chat:queue_snapshot":
      applyInputQueue(message);return;
    case "chat:queue_result":
      ingestInputQueueResult(message);return;
    case "chat:pause_state":
      ingestPauseState(message);
      return;
    case "hello":
      setSubmissionOrigin(message.submission_origin);
      patchChatState({
        connected: true,
      });
      recordRecoveryNotice(message.orphaned_task);
      return;

    case "orphaned_task":
      recordRecoveryNotice(message.task);
      return;

    case "config":
    case "engine":
      patchChatState({connected: true});
      return;

    case "chat:session":
      if (message.session) applySession(message.session, message.navigation);
      return;

    case "chat:runtime":
      applyRuntimeSnapshot(message.id, message.runtime, message.request_id);
      return;

    case "chat:session:error":
      if (message.operation !== "chat:session:delete") notifyChat(message.error || "Could not update session");
      return;

    case "chat:runtime:mutation:set:done":
    case "chat:runtime:mutation:set:rejected": {
      const {sessionId, runtime, mutationTogglePending: pending} = getChatState();
      if (!sessionId || message.id !== sessionId || !pending || pending.requestId !== message.request_id) return;
      cancelMutationCheck(sessionId);
      if (message.type === "chat:runtime:mutation:set:rejected") {
        patchChatState({mutationTogglePending: null});
        notifyChat(message.error || "Mutation authority change was rejected");
        sendChat({type: "chat:runtime:get", id: sessionId});
        return;
      }
      if (!runtime || message.authority_revision < runtime.mutationAuthorityRevision || message.enabled !== pending.enabled) {
        checkPendingMutation();
        return;
      }
      patchChatState({
        mutationTogglePending: null,
        runtime: {...runtime, mutationEnabled: message.enabled, mutationEffectiveEnabled: message.effective_enabled,
          mutationAuthorityRevision: message.authority_revision, mutationToggleReason: ""},
      });
      notifyChat(message.enabled
        ? "Mutation authoring is on for this chat"
        : "Mutation authoring is off. Activated session tools remain available.");
      return;
    }

    case "chat:queued": {
      if (ownsInitialReply(message)) {
        if (message.queue) applyInputQueue(message.queue);
        reconcileInitialSubmission("queued","","");
        return;
      }
      if(message.queue){applyInputQueue(message.queue);return;}
      refreshInputQueue();
      if(getChatState().inputQueue.snapshot)return;
      const count = Math.max(0, message.queue_size);
      if (!acknowledgeActiveInput(message.ticket_id || message.id || message.request_id)) return;
      patchChatState({queuedFollowUps: count});
      notifyChat(
        message.delivery === "steer"
          ? "Instruction queued for the next model or tool boundary"
          : "Follow-up queued for after the active task",
      );
      return;
    }

    case "chat:queue_rejected": {
      refreshInputQueue();
      const id=message.ticket_id || message.id || message.request_id;
      if (ownsInitialReply(message)) {
        endSharedTurn("rejected");
        const detail=state.goal.composing ? "The message was rejected. Its draft will return when you leave Goal mode." :
          message.error==="active_input_attachments_not_supported" || message.error==="active_input_empty"
          ? "This chat already has an active turn. Your message and attachments are back in the composer."
          : "The message was rejected. Your draft is back in the composer.";
        rejectOptimisticTurn(detail);
        setSubtitle("Connected locally","ready");
        notifyChat(detail);
        if (state.sessionId) sendChat({type:"chat:runtime:get",id:state.sessionId});
        return;
      }
      const rejected = rejectActiveInput(id);
      if (!rejected) return;
      const label = rejected?.delivery === "steer" ? "steering instruction" : "follow-up";
      notifyChat(`Could not queue the ${label}: ${message.error || "rejected"}`);
      return;
    }

    case "chat:queue_progress": {
      if (state.sessionId && message.session_id
          && state.sessionId !== message.session_id) return;
      if(message.queue || message.input || message.admission_id){ingestInputDelivery(message);return;}
      refreshInputQueue();if(getChatState().inputQueue.snapshot)return;
      markActiveInputDelivered(message.id);
      patchChatState({queuedFollowUps: Math.max(0, message.queue_size)});
      return;
    }

    case "chat:queue_settled": {
      if (state.sessionId && message.session_id
          && state.sessionId !== message.session_id) return;
      refreshInputQueue();if(getChatState().inputQueue.snapshot)return;
      const settled = settleActiveInputTickets(message.ids);
      patchChatState({queuedFollowUps: Math.max(0, message.queue_size)});
      if (settled) {
        notifyChat(`Queued input was not delivered: ${message.reason}`);
      }
      return;
    }

    case "chat:rejected": {
      const continuation=!!message.request_id && message.request_id===state.inputQueue.continuation?.requestId;
      if (!continuation && (((message.request_id || message.ticket_id) && !ownsInitialReply(message))
        || (message.client_id && message.client_id!==state.clientId)
        || (state.initialSubmission?.uncertain && !message.request_id && !message.ticket_id)
        || (!state.initialSubmission && turn.snapshot().active && !!turn.snapshot().admissionId))) return;
      finishQueueContinuation(message);
      const err = message.text || message.error || "Could not start this turn";
      endSharedTurn("error");
      if (!rejectOptimisticTurn(err)) {
        replaceChatState({
          ...getChatState(),
          lastError: err,
          turnActive: false,
          stopPending: false,
          streaming: false,
          streamText: "",
          turnSteps: [],
          queuedFollowUps: 0,
          activeTurnId: null,
        });
      }
      setSubtitle("Connected locally", "ready");
      notifyChat(err);
      emit();
      return;
    }

    case "chat:session:annotated":
      acknowledgeTrace(message);return;
    case "chat:appended":
      handleAppended(message);
      return;

    case "chat:transcript_failed": {
      const current = getChatState();
      if (
        current.sessionId
        && message.session_id
        && current.sessionId !== message.session_id
      ) return;
      const turn = turnApi().snapshot();
      const runId = message.run_id || "";
      const matchesActive = (!message.admission_id || message.admission_id === turn.admissionId)
        && (!runId || !turn.runId || runId === turn.runId);
      const messages = [...current.messages];
      let matched = false;
      for (let index = messages.length - 1; index >= 0; index -= 1) {
        if (messages[index].role !== "assistant" || !(runId ? messages[index].runId === runId
          : current.activeTurnId && messages[index].optimisticTurnId === current.activeTurnId)) continue;
        messages[index] = {...messages[index], durability: "failed"};
        matched = true;
        break;
      }
      const owner = current.activeTurnId || turn.runId;
      if (!matched && (!turn.active || !owner || !matchesActive)) return;
      replaceChatState({
        ...current,
        messages,
        ...(!matched ? {pendingTurnCommit: {owner, failed: true}} : {}),
        lastError: "This reply is visible but was not saved to chat history.",
      });
      notifyChat("Reply could not be saved. Resume the interrupted task before continuing.");
      emit();
      return;
    }

    case "tts:preview":
      handleTtsPreview(message);
      return;

    case "speak":
      handleAutoSpeak(message);
      return;

    case "start": {
      if (state.initialSubmission) {
        const matches=message.ticket_id ? message.ticket_id===state.initialSubmission.id
          : message.request_id ? message.request_id===state.initialSubmission.requestId : !state.initialSubmission.uncertain;
        if (!matches) return;
        confirmInitialAdmission();
      }
      const followed=turn.snapshot();
      if (isGoalTurnSource(message.source) && message.session_id === state.sessionId && message.admission_id && message.run_id) {
        const group = "active-root-" + message.admission_id;
        if (state.activeTurnId !== group) patchChatState({activeTurnId: group});
      }
      if(followed.active && message.admission_id && message.admission_id===followed.admissionId
        && message.run_id===followed.runId) {
        hydrateActiveInputs(message.active_inputs);
        return;
      }
      const eventClient = message.client_id || "";
      if (!sharedTurnActive()) {
        if (eventClient && eventClient !== state.clientId && !message.admission_id) return;
        beginSharedTurn({
          clientId: eventClient || state.clientId,
          source: "chat",
          sessionId: state.sessionId,
        });
      }
      turn.bind(message.admission_id, message.run_id);
      startQueueContinuation(message);
      dismissRecoveryNotice();
      replaceChatState({
        ...getChatState(),
        orphanedTask:null,
        pause: currentPause(),
        streamText: "",
        streamSegment: undefined,
        streaming: true,
        turnActive: true,
        lastError: "",
        turnSteps: [],
        pendingTurnCommit: undefined,
        peerWaits: undefined,
        runtime:getChatState().runtime ? {...getChatState().runtime!,busy:true,activeAdmissionId:message.admission_id || "",activeRunId:message.run_id || ""} : null,
      });
      beginTurnReceipt();
      hydrateActiveInputs(message.active_inputs);
      requestSessionContext(getChatState().sessionId, getChatState().sessionId === getDisplayedChatState().sessionId);
      setSubtitle("VARIANT-1 is responding", "working");
      emit();
      return;
    }

    case "token": {
      settleRunningThinking();
      const cur = getChatState();
      const segment = message.segment ?? cur.streamSegment;
      const joiner = segment !== cur.streamSegment && cur.streamText.trim() && !/\n\s*$/.test(cur.streamText) ? "\n\n" : "";
      patchChatState({
        streaming: true,
        turnActive: true,
        streamText: `${cur.streamText || ""}${joiner}${message.token}`,
        streamSegment: segment,
      });
      return;
    }

    case "thinking": {
      const text = message.text;
      const snapshot = !!message.summary_source && !!message.summary_id;
      if (snapshot && !text && !getChatState().turnSteps.some(step => step.id === message.summary_id)) return;
      if (text || snapshot) {
        const startedAt = message.ts ? (message.ts < 1e12 ? message.ts * 1000 : message.ts) : Date.now();
        pushTurnStep({
          id: snapshot ? message.summary_id : undefined,
          summarySource: message.summary_source,
          segment: message.segment,
          summaryState: snapshot ? message.status : undefined,
          summaryRevision: snapshot ? message.summary_revision : undefined,
          kind: "thinking",
          label: "Thinking",
          detail: snapshot ? text : text || undefined,
          appendDetail: !snapshot,
          status: snapshot && message.status !== "running" ? "done" : "running",
          key: snapshot ? message.summary_id : "thinking",
          startedAt,
          ...(snapshot && message.status !== "running" ? {completedAt: Date.now(), durationMs: Math.max(0, Date.now() - startedAt)} : {}),
        });
        if (!snapshot) setSubtitle("Thinking", "working");
      }
      return;
    }

    case "tool:activity":
    case "activity":
      ingestActivityMessage(message);
      return;

    case "done":
      if(state.initialSubmission)confirmInitialAdmission();
      finishStream(message);
      finishQueueContinuation(message);
      refreshAfterTurn(false);
      return;

    case "run:settled":
      if(sharedTurnActive() && message.session_id===state.sessionId
        && message.run_id===turn.snapshot().runId
        && message.admission_id && message.admission_id===turn.snapshot().admissionId) {
        settleMissedTurn(message.status);
        if(state.sessionId)sendChat({type:"chat:session:get",id:state.sessionId});
      }
      applySettledReceipt(message.receipt, message.session_id, message.run_id);
      requestSessionContext(message.session_id || getChatState().sessionId, getChatState().sessionId === getDisplayedChatState().sessionId);
      if (message.session_id && message.session_id === state.sessionId) refreshAfterTurn(true);
      if (!sharedTurnActive()) setSubtitle("Connected locally", "ready");
      emit();
      return;

    case "cancelling":
      if (message.accepted === false) {
        patchChatState({stopPending:false});
        if (message.goal_pause?.status !== "failed") {
          notifyChat(message.error === "stale_run" ? "That task has changed. Refreshing its current status." : message.error || "Stop was not accepted.");
        }
        const id = getChatState().sessionId;
        if (id) sendChat({type:"chat:runtime:get",id});
        return;
      }
      setSubtitle("Stopping task…", "working");
      patchChatState({stopPending:true});
      return;

    case "error": {
      if(message.request_id)return;
      const err = message.error || "VARIANT-1 backend error";
      if (!isTurnScopedError(message)) {
        if (!sharedTurnActive()) {
          if (!isConfigSurfaceError(err)) notifyChat(err);
        } else if (!isConfigSurfaceError(err)) {
          notifyChat(err);
        }
        return;
      }
      const completedAt = Date.now();
      const failedSteps = getChatState().turnSteps.map(step => (
        step.kind === "tool" && step.status === "running" ? unobservedStep(step) :
        step.status === "running" ? {
          ...step,
          status: "error" as const,
          rawStatus: step.rawStatus || "turn_failed",
          completedAt,
          durationMs: step.startedAt ? Math.max(0, completedAt - step.startedAt) : step.durationMs,
          ts: completedAt,
        } : step
      ));
      endSharedTurn("error");
      finishQueueContinuation(message);
      replaceChatState({
        ...getChatState(),
        lastError: err,
        turnActive: false,
        stopPending: false,
        streaming: false,
        turnSteps: failedSteps,
        queuedFollowUps: 0,
        activeTurnId: null,
        initialSubmission: undefined,
      });
      refreshAfterTurn(false);
      notifyChat(err);
      setSubtitle("Connected locally", "ready");
      emit();
      return;
    }

    default:
      return;
  }
}
