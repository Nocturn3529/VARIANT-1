import {handoffStatus} from "./nativeHandoff";
import {activateTerminalSession} from "../context/terminalStore";
import {
  acceptIncomingSession,
  noteDisplayedSession,
} from "../state/sessionStore";
import {
  emit,
  activateChatState,
  getChatState,
  replaceChatState,
  setSubtitle,
  sharedTurnActive,
  turnApi,
} from "./stateCore";
import {
  mergeMessageEnrichment,
  parseMessages,
  parseTurnSteps,
  reconcileActiveTranscript,
} from "./messages";
import {pendingAfterSnapshot} from "./mutationSync";
import {ACTION_SURFACE} from "./runtimeProfile";
import type {ChatRuntimeState, ChatState, ChatTurnStep} from "./types";
import {MAX_TURN_STEPS} from "./preview";
import type {ChatNavigationOutcome} from "../protocol/chatEvents";
import {invalidatePendingChatAttachments} from "./attachments";
import {restorePauseFromRuntime,runtimeConflictsWithActiveRun} from "./pause";
import {parseInputQueueSnapshot} from "../protocol/chatQueue";
import {applyInputQueue,refreshInputQueue,reconcileContinuedHistory,hydrateActiveInputs} from "./inputQueue";
import {refreshComposerGoal} from "./goals";
import {refreshAgentTeam} from "./agentTeam";
import {restoreRecoveryNotice,dismissRecoveryNotice} from "./recovery";
import {persistTrace} from "./annotations";
import {adoptBusyTurn} from "./executionRecovery";

function parseRuntime(value: unknown): ChatRuntimeState | null {
  if (!value || typeof value !== "object") return null;
  const row = value as Record<string, unknown>;
  const kernel = row.kernel && typeof row.kernel === "object"
    ? row.kernel as Record<string, unknown>
    : {};
  const activeSlots = Array.isArray(row.active_slots) ? row.active_slots : [];
  const children = row.children && typeof row.children === "object"
    ? row.children as Record<string, unknown>
    : {};
  const actionSurface = String(row.action_surface || ACTION_SURFACE);
  const runtime: ChatRuntimeState = {
    nativeHandoff: handoffStatus(row),
    inputQueue:parseInputQueueSnapshot(row.input_queue) || undefined,
    busy: typeof row.busy === "boolean" ? row.busy : undefined,
    activeAdmissionId: String(row.active_admission_id || ""),
    activeRunId: String(row.active_run_id || ""),
    pauseState: ["pausing","paused","running","idle"].includes(String(row.pause_state)) ? row.pause_state as ChatRuntimeState["pauseState"] : undefined,
    pauseRevision: typeof row.pause_revision === "number" && Number.isSafeInteger(row.pause_revision) && row.pause_revision >= 0 ? row.pause_revision : undefined,
    actionSurface,
    trustProfile: String(row.trust_profile || "trusted-local.v1"),
    catalogReleaseId: String(row.catalog_release_id || ""),
    selectedCategoryId: String(row.selected_category_id || ""),
    mountRevision: Math.max(0, Number(row.mount_revision) || 0),
    overlayRevision: Math.max(0, Number(row.overlay_revision) || 0),
    kernelState: String(kernel.state || "absent"),
    kernelGeneration: Math.max(0, Number(kernel.generation) || 0),
    activeSlots: activeSlots.length,
    probationSlots: activeSlots.filter(item => {
      if (!item || typeof item !== "object") return false;
      const probation = (item as Record<string, unknown>).probation;
      return !!probation && typeof probation === "object"
        && String((probation as Record<string, unknown>).status || "") === "probation";
    }).length,
    activeChildren: Math.max(0, Number(children.active) || 0),
    queuedInputs: Math.max(0, Number(row.queued_inputs) || 0),
    continuationState: String(row.continuation_state || "ready"),
    warning: String(row.warning || ""),
    mutationEnabled: typeof row.mutation_enabled === "boolean"
      ? row.mutation_enabled
      : false,
    mutationEffectiveEnabled: typeof row.mutation_effective_enabled === "boolean"
      ? row.mutation_effective_enabled
      : Boolean(row.mutation_enabled),
    mutationAuthorityRevision: Math.max(
      0,
      Number(row.mutation_authority_revision) || 0,
    ),
    mutationToggleAvailable: Boolean(row.mutation_toggle_available),
    mutationToggleLocked: Boolean(row.mutation_toggle_locked),
    mutationToggleReason: String(row.mutation_toggle_reason || ""),
  };
  const previous = getChatState().runtime;
  const pending = getChatState().mutationTogglePending;
  if (previous && (runtime.mutationAuthorityRevision < previous.mutationAuthorityRevision
    || (pending && runtime.mutationAuthorityRevision === previous.mutationAuthorityRevision && runtime.mutationEnabled !== previous.mutationEnabled))) {
    return {...runtime, mutationEnabled: previous.mutationEnabled, mutationEffectiveEnabled: previous.mutationEffectiveEnabled,
      mutationAuthorityRevision: previous.mutationAuthorityRevision, mutationToggleAvailable: previous.mutationToggleAvailable,
      mutationToggleLocked: previous.mutationToggleLocked, mutationToggleReason: previous.mutationToggleReason};
  }
  return runtime;
}

export function applyRuntimeSnapshot(id: string, value: unknown, requestId?: string): void {
  const state = getChatState();
  if (id && state.sessionId && id !== state.sessionId) return;
  if (requestId?.startsWith("mutation-check-") && requestId !== state.mutationTogglePending?.readId) return;
  const runtime = parseRuntime(value);
  if (!runtime) return;
  if(runtime.inputQueue)applyInputQueue(runtime.inputQueue);
  else refreshInputQueue();
  if (runtimeConflictsWithActiveRun(runtime)) return;
  hydrateTurn(runtime);
  replaceChatState({
    ...getChatState(),
    connected: true,
    runtime,
    pause:runtime.busy===false ? null : getChatState().pause,
    stopPending: runtime.busy === false ? false : getChatState().stopPending,
    mutationTogglePending: pendingAfterSnapshot(runtime, requestId),
  });
  restorePauseFromRuntime(runtime);
  emit();
}

function hydrateTurn(runtime: ChatRuntimeState | null): void {
  if (!runtime) return;
  const turn = turnApi(), state = getChatState();
  if (state.initialSubmission) return;
  if (runtime.busy) {
    dismissRecoveryNotice();
    adoptBusyTurn(runtime.activeAdmissionId, runtime.activeRunId);
  } else if (runtime.busy === false && turn.snapshot().admissionId) turn.end({status:"complete"});
}

type RunSnapshot = {steps: ChatTurnStep[]; segment?: number; text: string; omittedBefore:number};
const appliedSnapshots = new Map<string, number>();

function parseRunSnapshot(value: unknown, runId: string, admissionId: string): RunSnapshot | null {
  if (!value || typeof value !== "object" || !runId) return null;
  const row = value as Record<string, unknown>;
  if (row.run_id !== runId) return null;
  const snapshotAdmission = typeof row.admission_id === "string" ? row.admission_id : "";
  if (admissionId && snapshotAdmission !== admissionId) return null;
  const fence = `${runId}:${snapshotAdmission}`;
  const segment = Number.isSafeInteger(row.segment) && (row.segment as number) > 0 ? row.segment as number : undefined;
  const steps = (parseTurnSteps(row.steps, true) || []).map(step => step.callId && !step.key ? {...step, key: `call:${step.callId}`} : step);
  const revision = Number.isSafeInteger(row.revision) ? row.revision as number : 0;
  if (revision && revision < (appliedSnapshots.get(fence) ?? 0)) return null;
  if (revision) {
    appliedSnapshots.set(fence, revision);
    while (appliedSnapshots.size > 64) appliedSnapshots.delete(appliedSnapshots.keys().next().value!);
  }
  return {steps, segment, text: typeof row.text === "string" ? row.text : "",
    omittedBefore:Math.max(0,Math.min(1_000_000,Number(row.omitted_before)||0)) + steps.reduce((n,step)=>n+(step.omittedBefore || 0),0)};
}

function mergeRunSnapshot(state: ChatState, snapshot: RunSnapshot): Pick<ChatState, "turnSteps" | "streamText" | "streamSegment" | "streaming"> {
  const local = state.turnSteps;
  const localOmitted=local.reduce((n,step)=>n+(step.omittedBefore || 0),0);
  const identity = (step: ChatTurnStep) => step.kind === "text" && step.segment ? `text:${step.segment}` : step.callId || step.id;
  const remote = new Map(snapshot.steps.map(step => [identity(step), step]));
  const merged = local.map(step => {
    const newer = remote.get(identity(step));
    if (!newer) return step;
    remote.delete(identity(step));
    if (newer.summaryState && step.summaryState && (newer.summaryRevision !== undefined || step.summaryRevision !== undefined)) {
      const advances = (newer.summaryRevision ?? -1) > (step.summaryRevision ?? -1);
      return advances && (step.summaryState === "running" || newer.summaryState !== "running")
        ? {...step, ...newer, id: step.id} : step;
    }
    if (step.status === "running" && newer.status !== "running") return {...step, ...newer, id: step.id};
    return newer.cellAction && step.status === newer.status ? {...step, cellAction: newer.cellAction} : step;
  });
  const oldest=snapshot.steps[0]?.ts ?? 0;
  const steps = [...merged, ...remote.values()].filter(step=>!snapshot.omittedBefore || !oldest || step.ts>=oldest)
    .map((step, order) => ({step, order}))
    .sort((a, b) => (a.step.ts - b.step.ts) || (a.order - b.order)).map(({step}) => {
      const {omittedBefore:_omitted,...retained}=step;return retained;
    });
  const omitted=Math.min(1_000_000,Math.max(localOmitted,snapshot.omittedBefore + Math.max(0,steps.length-MAX_TURN_STEPS)));
  const retained:ChatTurnStep[]=steps.slice(-MAX_TURN_STEPS);
  if(omitted && retained.length)retained[0]={...retained[0],omittedBefore:omitted};
  const seenSegment = state.streamSegment ?? 0, remoteSegment = snapshot.segment ?? 0;
  const keepLocal = seenSegment > remoteSegment || (seenSegment === remoteSegment && state.streamText.length >= snapshot.text.length);
  let streamText = keepLocal ? state.streamText : snapshot.text;
  const streamSegment = keepLocal ? state.streamSegment : snapshot.segment;
  if (streamSegment && steps.some(step => step.kind === "text" && step.segment === streamSegment)) streamText = "";
  return {turnSteps: retained, streamText, streamSegment, streaming: state.streaming || !!streamText};
}

export function applySession(session: Record<string, unknown>, navigation?: ChatNavigationOutcome) {
  const prior = getChatState();
  const id = String(session.id || session.session_id || "") || null;
  if (!acceptIncomingSession(id || "", prior.sessionId, navigation) || !id) return;
  if (id !== prior.sessionId) invalidatePendingChatAttachments();
  activateChatState(id);
  restoreRecoveryNotice();
  let state = getChatState();
  const title = String(session.title || "New chat");
  const messages = parseMessages(session.messages);
  const sessionChanged = prior.sessionId !== id;
  const candidateRuntime = parseRuntime(session.runtime);
  const parsedRuntime = candidateRuntime && !runtimeConflictsWithActiveRun(candidateRuntime) ? candidateRuntime : null;
  hydrateTurn(parsedRuntime);state = getChatState();
  const mutationTogglePending = pendingAfterSnapshot(parsedRuntime);

  if (sharedTurnActive()) {
    const turnSession = turnApi()?.getSessionId() || state.sessionId || "";
    if (id && turnSession && id !== turnSession) return;
    const acceptPrefix=!state.initialSubmission && (!candidateRuntime || !runtimeConflictsWithActiveRun(candidateRuntime));
    const delivered=new Set(acceptPrefix?messages.filter(row=>row.role==="user").map(row=>row.ticketId).filter((id):id is string=>!!id):[]);
    const snapshot = acceptPrefix ? parseRunSnapshot(session.run_snapshot, turnApi().snapshot().runId || parsedRuntime?.activeRunId || "",
      turnApi().snapshot().admissionId || parsedRuntime?.activeAdmissionId || "") : null;
    replaceChatState({
      ...state,
      ...(snapshot ? {...mergeRunSnapshot(state, snapshot), turnActive: true} : parsedRuntime?.busy ? {turnActive: true} : {}),
      connected: true,
      sessionId: state.sessionId || id,
      title: (!id || id === state.sessionId) ? (title || state.title) : state.title,
      messages: acceptPrefix?reconcileActiveTranscript(state.messages,messages,state.activeTurnId):state.messages,
      pendingActiveInputs:state.pendingActiveInputs.filter(input=>!delivered.has(input.optimisticTurnId)),
      runtime: parsedRuntime || state.runtime,
      mutationTogglePending,
    });
    noteDisplayedSession(id);
    restorePauseFromRuntime(parsedRuntime);
    if(candidateRuntime?.inputQueue)applyInputQueue(candidateRuntime.inputQueue);else refreshInputQueue();
    hydrateActiveInputs(acceptPrefix ? session.active_inputs : null);
    refreshComposerGoal();
    refreshAgentTeam();
    emit();
    activateTerminalSession();
    return;
  }

  const delivered = new Set(messages.filter(row => row.role === "user").map(row => row.ticketId));
  let nextMessages = messages;
  let recoveredTrace = false;
  const recoveredRun=turnApi().snapshot().runId;
  if(!sessionChanged && !turnApi().isActive() && state.turnSteps.length && recoveredRun) {
    nextMessages=nextMessages.map(message=>{
      if(message.role!=="assistant" || message.runId!==recoveredRun || message.steps?.some(step=>!step.peerMessage))return message;
      recoveredTrace=true;
      return {...message,admissionId:message.admissionId || turnApi().snapshot().admissionId,steps:state.turnSteps};
    });
  }
  if (!sessionChanged) {
    nextMessages = mergeMessageEnrichment(nextMessages, state.messages);
  }

  replaceChatState({
    ...state,
    connected: true,
    sessionId: id,
    title,
    messages: nextMessages,
    turnActive: false,
    stopPending: false,
    pause: null,
    streaming: false,
    streamText: "",
    queuedFollowUps: 0,
    activeTurnId: null,
    turnSteps: [],
    pendingActiveInputs: state.pendingActiveInputs.filter(item => !delivered.has(item.optimisticTurnId)),
    mutationTogglePending,
    runtime: parsedRuntime || (candidateRuntime ? state.runtime : null),
  });
  setSubtitle("Connected locally", "ready");
  if(recoveredTrace)persistTrace({type:"chat:session:annotate",id,run_id:recoveredRun!,steps:state.turnSteps});
  if(candidateRuntime?.inputQueue)applyInputQueue(candidateRuntime.inputQueue);else refreshInputQueue();
    refreshComposerGoal();
    refreshAgentTeam();
  reconcileContinuedHistory();
  noteDisplayedSession(id);
  emit();
  activateTerminalSession();
}
