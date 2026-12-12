import {cachedChatStates,getChatContext,getChatState,getDisplayedChatState,notifyChat,patchChatState,sendChat,turnApi,withCachedChatState} from "./stateCore";
import {parseInputQueueSnapshot} from "../protocol/chatQueue";
import {applyInputQueue} from "./inputQueue";
import {normalizeActivityStatus, observedStep, unobservedStep} from "./activityModel";
import {acknowledgeActiveInput,confirmInitialAdmission,markActiveInputDelivered,rejectActiveInput,rejectOptimisticTurn} from "./composer";
import type {PendingActiveInput} from "./types";
import {isSettledTurnEvent} from "../state/turnStore";

const pending = new Map<string,{requestId:string;runId:string;admissionId:string;sentAt:number}>();
let timer:ReturnType<typeof setInterval>|null=null;

// A reconnected viewer may discover a different admission while its old turn is still on screen.
export function adoptBusyTurn(admissionId = "", runId = ""): void {
  const turn = turnApi(), prior = turn.snapshot();
  if (isSettledTurnEvent({admission_id: admissionId, run_id: runId})) return;
  const replaced = (prior.admissionId && admissionId && admissionId !== prior.admissionId)
    || (prior.runId && runId && runId !== prior.runId);
  if (replaced && prior.active) turn.end({status: "interrupted"});
  if (turn.isActive()) {
    turn.bind(admissionId, runId);
    return;
  }
  patchChatState({turnSteps: [], streamText: "", streamSegment: undefined, streaming: false,
    activeTurnId: null, pendingTurnCommit: undefined, peerWaits: undefined, stopPending: false, pause: null});
  turn.begin({sessionId: getChatState().sessionId || "", admissionId, runId});
  patchChatState({turnActive: true});
}

export function reconcileInitialSubmission(status:unknown, runId:string, admissionId:string, delivery:unknown="initial"):void {
  const state=getChatState(), initial=state.initialSubmission, id=state.sessionId;
  if(!id || !initial)return;
  if(status==="admitted" && admissionId) {
    if(!runId) {
      patchChatState({initialSubmission:{...initial,uncertain:true,checkFailed:true,readId:undefined}});
      return;
    }
    if(!turnApi().isActive())turnApi().begin({sessionId:id,clientId:state.clientId});
    turnApi().bind(admissionId,runId);
    confirmInitialAdmission();
    if(delivery==="steer" || delivery==="follow_up") {
      patchChatState({activeTurnId:null,messages:getChatState().messages.filter(row=>row.optimisticTurnId!==initial.id)});
    }
    patchChatState({turnActive:true,streaming:true});
  } else if(status==="absent" || status==="rejected") {
    turnApi().end({status:"not_admitted"});
    const detail=state.goal.composing ? "Your message was not admitted. Its draft will return when you leave Goal mode." :
      status==="absent" ? "Your message was not admitted. Review the restored draft and send when ready."
      : "Delivery was rejected. Your draft is back in the composer.";
    rejectOptimisticTurn(detail,status==="absent");
    notifyChat(detail);
  } else if(status==="queued" || status==="settled") {
    turnApi().end({status});
    if(status==="settled")confirmInitialAdmission();
    patchChatState({initialSubmission:undefined,activeTurnId:null,turnActive:false,streaming:false,pause:null,
      pendingTurnCommit:undefined,streamText:"",streamSegment:undefined,
      messages:status==="queued" ? state.messages.filter(row=>row.optimisticTurnId!==initial.id) : getChatState().messages});
  } else {
    patchChatState({initialSubmission:{...initial,uncertain:true,readId:undefined,checkFailed:true}});
    return;
  }
  sendChat({type:id===getDisplayedChatState().sessionId ? "chat:session:get" : "chat:runtime:get",id});
}

export function checkInitialSubmission(retry=false):void {
  const state=getChatState(), initial=state.initialSubmission;
  if(!state.sessionId || !initial?.uncertain || getChatContext()?.isOpen?.()===false)return;
  if(initial.readId) {
    if(Date.now()-(initial.readAt || 0)>=15_000)reconcileInitialSubmission("unknown","","");
    return;
  }
  if(initial.checkFailed && !retry)return;
  const readId=crypto.randomUUID();
  patchChatState({initialSubmission:{...initial,checkFailed:false,readId,readAt:Date.now()}});
  if(!sendChat({type:"chat:execution:get",session_id:state.sessionId,request_id:readId,ticket_id:initial.id})) {
    reconcileInitialSubmission("unknown","","");
  }
}

function updateActiveCheck(input: PendingActiveInput, readId?: string): void {
  patchChatState({pendingActiveInputs: getChatState().pendingActiveInputs.map(item =>
    item === input ? {...item, uncertain: true, checkFailed: !readId, readId, readAt: readId ? Date.now() : undefined} : item)});
}

function checkActiveSubmission(input: PendingActiveInput, retry = false): void {
  const {sessionId} = getChatState();
  if (!sessionId || getChatContext()?.isOpen?.() === false) return;
  if (!input.uncertain && Date.now() - (input.sentAt || 0) < 15_000) return;
  if (input.readId) {
    if (Date.now() - (input.readAt || 0) >= 15_000) updateActiveCheck(input);
    return;
  }
  if (input.checkFailed && !retry) return;
  const readId = crypto.randomUUID();
  updateActiveCheck(input, readId);
  if (!sendChat({type: "chat:execution:get", session_id: sessionId, request_id: readId, ticket_id: input.optimisticTurnId})) {
    const current = getChatState().pendingActiveInputs.find(item => item.readId === readId);
    if (current) updateActiveCheck(current);
  }
}

export function retryDeliveryCheck(sessionId: string | null, ticket: string): void {
  const state = getChatState();
  if (!sessionId || state.sessionId !== sessionId) return;
  if (state.initialSubmission?.id === ticket) return checkInitialSubmission(true);
  const input = state.pendingActiveInputs.find(item => item.optimisticTurnId === ticket);
  if (input?.checkFailed) checkActiveSubmission(input, true);
}

export function keepUnsentCopy(sessionId: string | null, ticket: string): void {
  const state = getChatState();
  if (!sessionId || state.sessionId !== sessionId) return;
  const detail = "Delivery is unconfirmed. Sending the saved copy may duplicate work.";
  if (state.initialSubmission?.id === ticket && state.initialSubmission.checkFailed) {
    // Release only an optimistic send. A real turn requires execution evidence.
    const turn = turnApi().snapshot();
    if (turn.active && (turn.admissionId || turn.runId)) return;
    if (turn.active) turnApi().end({status: "unconfirmed"});
    rejectOptimisticTurn(detail, true);
  } else {
    const input = state.pendingActiveInputs.find(item => item.optimisticTurnId === ticket);
    if (!input?.checkFailed || !rejectActiveInput(ticket)) return;
  }
  notifyChat(detail);
}

function reconcileActiveSubmission(input: PendingActiveInput, message: Record<string, unknown>): void {
  const ticket = input.optimisticTurnId;
  if (message.error && (!message.ticket_id || message.ticket_id === ticket)) return updateActiveCheck(input);
  const row = message.submission as Record<string, unknown> | null;
  if (message.ticket_id !== ticket || row?.ticket_id !== ticket) return;
  if (row.delivery && row.delivery !== input.delivery && row.delivery !== "initial") return updateActiveCheck(input);
  const queue = parseInputQueueSnapshot(message.queue);
  if (queue) applyInputQueue(queue);
  if (!getChatState().pendingActiveInputs.includes(input)) return;
  if (row.status === "absent" || row.status === "rejected") {
    rejectActiveInput(ticket);
    notifyChat(getChatState().goal.composing ? "The undelivered instruction will return when you leave Goal mode."
      : "The instruction was not delivered. Its text is back in the composer.");
    return;
  }
  if (row.status === "queued") acknowledgeActiveInput(ticket);
  else if (row.status === "admitted" || row.status === "settled") markActiveInputDelivered(ticket);
  else return updateActiveCheck(input);
  const id = getChatState().sessionId;
  if (id) sendChat({type: id === getDisplayedChatState().sessionId ? "chat:session:get" : "chat:runtime:get", id});
}

export function refreshExecutionStates(): void {
  const chats=new Map([getChatState(),...cachedChatStates()].map(chat=>[chat.sessionId,chat]));
  for(const id of pending.keys())if(!chats.has(id))pending.delete(id);
  for(const chat of chats.values()) if(chat.sessionId) withCachedChatState(chat.sessionId,()=>{
    for (const input of getChatState().pendingActiveInputs) checkActiveSubmission(input);
    const turn=turnApi().snapshot();
    const initial=getChatState().initialSubmission;
    if(initial) {
      if(!initial.uncertain && turn.startedAt && Date.now()-turn.startedAt>=15_000) {
        patchChatState({initialSubmission:{...initial,uncertain:true}});
      }
      checkInitialSubmission();
      return;
    }
    if(!turn.active || !turn.runId || !turn.admissionId){pending.delete(chat.sessionId!);return;}
    const prior=pending.get(chat.sessionId!);
    if(prior && Date.now()-prior.sentAt<10_000)return;
    const requestId=`execution-${crypto.randomUUID()}`;
    pending.set(chat.sessionId!,{requestId,runId:turn.runId,admissionId:turn.admissionId,sentAt:Date.now()});
    if(!sendChat({type:"chat:execution:get",session_id:chat.sessionId!,request_id:requestId,
      run_id:turn.runId,admission_id:turn.admissionId,
      call_ids:getChatState().turnSteps.map(step=>step.callId || "").filter(Boolean).slice(-256)}))pending.delete(chat.sessionId!);
  });
}

export function executionConnection(connected:boolean): void {
  if(timer)clearInterval(timer);
  timer=null;pending.clear();
  if(!connected)return;
  refreshExecutionStates();
  timer=setInterval(refreshExecutionStates,5_000);
  (timer as unknown as {unref?:()=>void}).unref?.();
}

export function settleMissedTurn(status:string): void {
  const state=getChatState();
  patchChatState({turnSteps:state.turnSteps.map(step=>step.status==="running" ? unobservedStep(step) : step),
    turnActive:false,streaming:false,stopPending:false,pause:null});
  turnApi().end({status});
}

export function ingestExecutionState(message:Record<string,unknown>): void {
  const id=String(message.session_id || ""),request=pending.get(id);
  if(!id)return;
  withCachedChatState(id,()=>{
    if (typeof message.request_id !== "string" || !message.request_id) return;
    const input = getChatState().pendingActiveInputs.find(item => item.readId === message.request_id);
    if (input) return reconcileActiveSubmission(input, message);
    const initial=getChatState().initialSubmission;
    if(!initial) return;
    const lookup=message.request_id===initial.readId;
    if(!lookup && message.request_id!==initial.requestId)return;
    if(lookup && message.error && (!message.ticket_id || message.ticket_id===initial.id)) {reconcileInitialSubmission("unknown","","");return;}
    const row=message.submission as Record<string,unknown>|null;
    if(message.ticket_id!==initial.id || !row || row.ticket_id!==initial.id)return;
    const queue=parseInputQueueSnapshot(message.queue);
    if(queue)applyInputQueue(queue);
    reconcileInitialSubmission(row.status,typeof row.run_id==="string"?row.run_id:"",
      typeof row.admission_id==="string"?row.admission_id:"",row.delivery);
    if(!getChatState().initialSubmission && !turnApi().isActive() && message.busy===true &&
      typeof message.active_admission_id==="string" && message.active_admission_id &&
      typeof message.active_run_id==="string" && message.active_run_id) {
      adoptBusyTurn(message.active_admission_id, message.active_run_id);
    }
  });
  if(!request || message.request_id!==request.requestId)return;
  pending.delete(id);
  if(message.error || message.observed_run_id!==request.runId || message.observed_admission_id!==request.admissionId
    || typeof message.busy!=="boolean")return;
  const busy=message.busy;
  withCachedChatState(id,()=>{
    const turn=turnApi().snapshot();
    if(!turn.active || turn.runId!==request.runId || turn.admissionId!==request.admissionId)return;
    const rows=Array.isArray(message.calls)?message.calls as Record<string,unknown>[]:[];
    const calls=new Map(rows.filter(row=>row.state!=="dispatched").map(row=>[String(row.call_id),row]));
    patchChatState({turnSteps:getChatState().turnSteps.map(step=>{
      const call=step.callId?calls.get(step.callId):undefined;
      if(!call || (step.status!=="running" && step.rawStatus!=="result_unobserved"))return step;
      const raw=String(call.status || call.state),completedAt=Number(call.updated_at)*1000;
      return {...observedStep(step),status:normalizeActivityStatus(raw,"tool:result"),rawStatus:raw,
        completedAt:Number.isFinite(completedAt)?completedAt:undefined,
        durationMs:typeof call.duration_ms==="number"?call.duration_ms:step.durationMs};
    })});
    const queue=parseInputQueueSnapshot(message.queue);if(queue)applyInputQueue(queue);
    const nextAdmission=String(message.active_admission_id || ""),nextRun=String(message.active_run_id || "");
    if(busy && nextAdmission===turn.admissionId && nextRun===turn.runId)return;
    const settlement=message.settlement && typeof message.settlement==='object'
      ? message.settlement as Record<string,unknown> : null;
    const receipt=settlement?.receipt && typeof settlement.receipt==='object'
      ? settlement.receipt as Record<string,unknown> : null;
    const exactSettlement=settlement?.chat_id===id && settlement?.run_id===request.runId
      && settlement?.admission_id===request.admissionId && receipt?.run_id===request.runId && receipt?.settled===true;
    const terminal=String(receipt?.status || '');
    settleMissedTurn(exactSettlement && ['ok','error','failed','cancelled','interrupted'].includes(terminal) ? terminal : 'interrupted');
    const runtime=getChatState().runtime;
    patchChatState({runtime:runtime?{...runtime,busy,activeAdmissionId:nextAdmission,activeRunId:nextRun}:runtime});
    if(busy && nextAdmission) {
      adoptBusyTurn(nextAdmission, nextRun);
    }
    sendChat({type:id===getDisplayedChatState().sessionId ? "chat:session:get" : "chat:runtime:get",id});
  });
}
