import assert from "node:assert/strict";
import {__resetChatStoreForTests} from "../frontend/main-deck/src/chatStore";
import {initialChatState,setChatState,setChatContext,getChatState,sharedTurnActive,activateChatState,getCachedChatState,patchChatState} from "../frontend/main-deck/src/chat/stateCore";
import {__resetTurnStoreForTests} from "../frontend/main-deck/src/state/turnStore";
import {__resetSessionStoreForTests,noteDisplayedSession} from "../frontend/main-deck/src/state/sessionStore";
import {sendUserMessage,setChatDraft} from "../frontend/main-deck/src/chat/composer";
import {ingestChat} from "../frontend/main-deck/src/chat/ingest";
import {parseChatWsMessage} from "../frontend/main-deck/src/protocol";
import {applySession} from "../frontend/main-deck/src/chat/session";
import {parseTurnSteps} from "../frontend/main-deck/src/chat/messages";
import {adoptBrowserTab,getPreviewState,closePreview} from "../frontend/main-deck/src/workbench/previewStore";
import {hidePane,isWorkbenchPaneVisible} from "../frontend/main-deck/src/workbench/workbenchStore";
import {setChatConnection} from "../frontend/main-deck/src/chat/connection";
import {resetWireStatus} from "../frontend/main-deck/src/connectionUi";
import {normalizeActivityStatus} from "../frontend/main-deck/src/chat/activityModel";
import {traceSummary} from "../frontend/main-deck/src/chat/traceModel";
import {persistTrace,traceAnnotationConnection,acknowledgeTrace,resetTraceAnnotations} from "../frontend/main-deck/src/chat/annotations";
import {parseInputQueueSnapshot} from "../frontend/main-deck/src/protocol/chatQueue";

export async function run() {
  const sent:Array<Record<string,unknown>>=[];
  function reset() {
    __resetChatStoreForTests();__resetTurnStoreForTests();__resetSessionStoreForTests();
    resetWireStatus("chat");
    setChatContext({send:row=>{sent.push(row);return true;},isOpen:()=>true,notify(){}});
    setChatState({...initialChatState(),sessionId:"A",clientId:"client",connected:true});noteDisplayedSession("A");
    for(const tab of getPreviewState().tabs)closePreview(tab.id);
  }
  const route=(id="one",session="A")=>({session_id:session,client_id:"client",source:"chat",admission_id:`admission-${id}`,run_id:`run-${id}`});
  const incoming=(row:Record<string,unknown>)=>ingestChat(parseChatWsMessage(row));
  const start=(id="one")=>incoming({type:"start",...route(id)});
  const done=(id="one",text="Answer")=>incoming({type:"done",...route(id),text});
  const append=(id:string,messages:Record<string,unknown>[])=>incoming({type:"chat:appended",...route(id),messages,user:messages[0],assistant:messages.at(-1)});
  const activity=(id:string,event:string,call_id:string,replay:boolean)=>incoming({type:"activity",...route(id),event,tool:"browser_navigate",call_id,status:event==="tool:result"?"ok":"running",text:replay?"Replayed result":"Live call",durable_replay:replay});
  reset();sendUserMessage("Edit");start("edit");
  const edit = {type:"activity",...route("edit"),tool:"apply_patch",call_id:"edit-call",text:"Edit"};
  incoming({...edit,event:"tool:start",status:"running"});
  assert.equal(isWorkbenchPaneVisible("review"),true,"live edits still open Review");
  done("edit");hidePane("review");
  incoming({...edit,event:"tool:result",status:"ok",durable_replay:true});
  assert.equal(isWorkbenchPaneVisible("review"),false,"replay cannot reopen Review");

  reset();sendUserMessage("Question");start();activity("one","tool:start","call-one",false);
  assert.equal(getChatState().turnSteps.at(-1)?.callId,"call-one","browser activity still enters the trace");
  assert.equal(getPreviewState().tabs.length,0,"a progress event must not open a placeholder before the real tab arrives");
  adoptBrowserTab("live-page","https://fixture.test/","A",false,"run-one");
  done();const completed=getChatState().messages.length;done();
  assert.equal(getChatState().messages.length,completed,"duplicate done is idempotent");
  incoming({type:"token",...route(),token:"late"});incoming({type:"thinking",...route(),text:"late thought"});
  start();assert.equal(sharedTurnActive(),false,"duplicate settled start cannot revive the same admission");
  assert.equal(getChatState().turnActive,false);assert.equal(getChatState().streamText,"");
  for(const tab of getPreviewState().tabs)closePreview(tab.id);
  const receiptBefore=JSON.stringify(getChatState().messages.at(-1)?.receipt);
  activity("one","tool:start","unknown-replay",true);activity("one","tool:result","call-one",true);
  activity("one","tool:result","call-one",true);
  assert.equal(JSON.stringify(getChatState().messages.at(-1)?.receipt),receiptBefore,"replay does not recount tool usage");
  assert.equal(getPreviewState().tabs.length,0,"settled replay cannot reopen a closed browser");
  assert.equal(getChatState().turnSteps.length,0);
  assert.equal(getChatState().messages.at(-1)?.steps?.[0].resultPreview,"Replayed result","late replay may enrich an exact existing call");
  const committed=[{role:"user",text:"Question"},{role:"assistant",text:"Answer"}];
  append("one",committed);append("one",committed);done();
  assert.equal(getChatState().messages.length,2,"late durable commit and duplicate terminal do not duplicate rows");
  assert.equal(getChatState().messages[1].steps?.[0].resultPreview,"Replayed result");
  sendUserMessage("Second question");
  incoming({type:"token",...route(),token:"old admission"});done();start();
  assert.equal(sharedTurnActive(),true);assert.equal(getChatState().streamText,"");assert.equal(getChatState().messages.length,3,"old terminal cannot finish a new unbound turn");
  start("two");activity("two","tool:start","unknown-replay",true);
  assert.equal(getChatState().turnSteps.length,0);assert.equal(getPreviewState().tabs.length,0);
  incoming({type:"token",...route("two"),token:"Current"});assert.equal(getChatState().streamText,"Current");
  incoming({type:"done",...route("two"),text:"Stopped answer",cancelled:true});
  activity("two","tool:start","late-live",false);incoming({type:"token",...route("two"),token:"ghost"});
  assert.equal(getChatState().turnActive,false);assert.equal(getPreviewState().tabs.length,0);
  // A real resumed run can retain a run ID but must have a fresh admission.
  incoming({type:"start",...route("three"),run_id:"run-two"});
  assert.equal(sharedTurnActive(),true);
  incoming({type:"token",session_id:"A",client_id:"client",source:"chat",run_id:"run-two",token:"Resumed token"});
  assert.equal(getChatState().streamText,"Resumed token","fresh admission accepts run-only frames of its resumed logical run");
  incoming({type:"done",...route("three"),run_id:"run-two",text:"Resumed"});

  reset();setChatState({...getChatState(),messages:[{role:"user",text:"repeat"},{role:"assistant",text:"Earlier answer"}]});
  sendUserMessage("repeat");start("active");incoming({type:"token",...route("active"),token:"in-flight token"});
  sendUserMessage("delivered steer");const delivered=getChatState().pendingActiveInputs.at(-1)!.optimisticTurnId;
  sendUserMessage("undelivered tail");const tail=getChatState().pendingActiveInputs.at(-1)!.optimisticTurnId;
  setChatDraft("keep draft");patchChatState({attachments:[{id:"draft-file",kind:"text",name:"draft.txt",mime:"text/plain",size:1,text:"x"}]});
  const history=[{role:"user",text:"repeat"},{role:"assistant",text:"Earlier answer"},{role:"user",text:"repeat"},
    {role:"assistant",text:"Missed intermediate reply"},{role:"user",text:"delivered steer",ticket_id:delivered,delivery:"steer"},
    {role:"assistant",text:"Second intermediate reply"}];
  const runtime={busy:true,active_admission_id:"admission-active",active_run_id:"run-active",pause_state:"running",pause_revision:1};
  const pendingBeforeReconnect=getChatState().pendingActiveInputs.length;
  setChatConnection("offline");setChatConnection("connected");await new Promise(resolve=>setTimeout(resolve,230));
  assert.equal(getChatState().pendingActiveInputs.length,pendingBeforeReconnect,"disconnect does not discard or replay optimistic input");
  applySession({id:"A",messages:history,runtime});applySession({id:"A",messages:history,runtime});
  assert.deepEqual(getChatState().messages.map(row=>row.text),[...history.map(row=>row.text),"undelivered tail"]);
  assert.deepEqual(getChatState().pendingActiveInputs.map(row=>row.optimisticTurnId),[tail]);
  assert.equal(getChatState().streamText,"in-flight token");assert.equal(getChatState().draft,"keep draft");assert.equal(getChatState().attachments.length,1);
  const beforeConflict=getChatState().messages;
  applySession({id:"A",messages:[{role:"user",text:"Different admission prefix"}],runtime:{busy:true,active_admission_id:"other",active_run_id:"other"}});
  assert.deepEqual(getChatState().messages,beforeConflict,"conflicting runtime cannot replace the live transcript");
  done("active","Final active reply");
  append("active",[...history.slice(2),{role:"assistant",text:"Final active reply"}]);
  done("active","Final active reply");
  assert.deepEqual(getChatState().messages.map(row=>row.text),[...history.map(row=>row.text),"Final active reply","undelivered tail"],"durable final append consumes recovered intermediate rows once, preserving undelivered input");
  activateChatState("B");noteDisplayedSession("B");setChatDraft("B draft");sendUserMessage("B work");
  incoming({type:"start",...route("B","B")});const bCount=getChatState().messages.length;
  done("active");append("active",[...history.slice(2),{role:"assistant",text:"Final active reply"}]);
  assert.equal(getChatState().messages.length,bCount);assert.equal(getChatState().sessionId,"B");assert.equal(sharedTurnActive(),true);
  assert.equal(getCachedChatState("A")?.messages.filter(row=>row.text==="Final active reply").length,1);
  reset();sendUserMessage("Send a peer message");start("peer-send");
  const peer={message_id:"canonical-send",sender_peer_id:"chat:A",target_peer_id:"grok:native",target_display_name:"Grok Build",content:"Check the boundary conditions",message_kind:"request",state:"queued",sender_invocation:{chat_id:"A",run_id:"run-peer-send",outer_tool_call_id:"outer-cell",nested_call_id:"nested-send",cell_execution_id:"cell-1"}};
  const event={type:"activity",...route("peer-send"),event:"peer:sent",call_id:"nested-send",peer_message:peer};incoming(event);incoming(event);
  assert.equal(getChatState().turnSteps.filter(step=>step.peerMessage).length,1,"duplicate send events create only one outgoing trace row");
  assert.equal(getChatState().turnSteps[0].peerMessage?.content,peer.content);
  const waitFrame={type:"activity",...route("peer-send"),event:"peer:wait",outer_call_id:"wait-cell",call_id:"wait-1",message_id:peer.message_id,status:"running"};
  incoming(waitFrame);
  assert.equal(getChatState().peerWaits,undefined,"a queued send and an unknown outer call cannot claim a wait");
  incoming({type:"tool:activity",...route("peer-send"),event:"tool:start",tool:"ipython",call_id:"wait-cell",args_preview:'{"code":"request.wait()"}'});
  incoming({...waitFrame,run_id:"other-run"});incoming({...waitFrame,durable_replay:true});
  assert.equal(getChatState().peerWaits,undefined);
  incoming(waitFrame);incoming(waitFrame);
  incoming({...waitFrame,call_id:"another-wait",status:"done"});incoming({...waitFrame,message_id:"another-request",status:"done"});
  assert.equal(getChatState().peerWaits?.length,1,"duplicate starts and unrelated ends leave one correlated wait");
  incoming({...waitFrame,call_id:"second-wait"});incoming({...waitFrame,status:"done"});
  assert.deepEqual(getChatState().peerWaits?.map(wait=>wait.callId),["second-wait"]);
  incoming({...waitFrame,call_id:"second-wait",status:"done"});
  assert.equal(getChatState().peerWaits?.length,0);
  assert.equal(getChatState().turnSteps.length,2,"a wait is a transient hint on the Python call");
  const publicStep={kind:"thinking",id:"summary_"+"b".repeat(32),label:"Thought",source:"provider_summary",status:"done",detail:"Checking the response.",ts:Date.now()};
  done("peer-send","Message queued");append("peer-send",[{role:"user",text:"Send a peer message"},{role:"assistant",text:"Message queued",steps:[publicStep],peer_sent:[{...peer,state:"replied"}],run_id:"run-peer-send"}]);
  const saved=getChatState().messages.at(-1)?.steps || [];
  assert.equal(saved.filter(step=>step.peerMessage).length,1,"canonical historical sends merge without duplicate trace rows");
  assert.equal(saved.find(step=>step.peerMessage)?.peerMessage?.state,"replied");
  assert.ok(saved.findIndex(step=>step.callId==="wait-cell")>saved.findIndex(step=>step.peerMessage),"a commit containing only server summaries and receipts retains the original tool sequence");
  assert.equal(getChatState().peerWaits,undefined);

  reset();sendUserMessage("Keep this live");start("snapshot");
  incoming({type:"token",...route("snapshot"),token:"still streaming"});
  for(const runtime of [{busy:false},{busy:false,active_admission_id:"old",active_run_id:"old"}]) {
    incoming({type:"chat:runtime",id:"A",runtime});
    applySession({id:"A",messages:[{role:"assistant",text:"Old snapshot"}],runtime});
    assert.equal(sharedTurnActive(),true,"unowned idle snapshots cannot settle a bound admission");
    assert.equal(getChatState().streamText,"still streaming");
    assert.equal(getChatState().messages[0].text,"Keep this live");
  }
  incoming({type:"token",...route("snapshot"),token:" and accepting tokens"});
  done("snapshot","Completed normally");assert.equal(getChatState().messages.at(-1)?.text,"Completed normally");

  reset();sendUserMessage("Initial request");start("early");
  patchChatState({messages:getChatState().messages.map(row=>({...row,optimisticAttachmentRetry:[{id:"retry",kind:"image",name:"image.png",mime:"image/png",size:4,data:"data-to-release"}]}))});
  sendUserMessage("Also check this","steer");const ticket=getChatState().pendingActiveInputs.at(-1)!.optimisticTurnId;
  const durable=[{role:"user",text:"Initial request"},{role:"assistant",text:"Intermediate",run_id:"run-early"},
    {role:"user",text:"Also check this",ticket_id:ticket,delivery:"steer"},{role:"assistant",text:"Stopped",run_id:"run-early"}];
  append("early",durable);assert.ok(getChatState().pendingTurnCommit?.appended,"persist-before-done is retained");
  incoming({type:"done",...route("early"),text:"Stopped",cancelled:true});
  assert.deepEqual(getChatState().messages.map(row=>row.text),durable.map(row=>row.text));
  assert.equal(getChatState().activeTurnId,null);assert.equal(getChatState().pendingActiveInputs.length,0);
  assert.ok(getChatState().messages.every(row=>!row.optimisticAttachmentRetry && !row.optimisticTurnId));
  append("early",durable);assert.equal(getChatState().messages.length,4,"duplicate durable terminal cannot append again");

  reset();sendUserMessage("Previous");start("previous");done("previous","Previous reply");
  sendUserMessage("Fail this commit");start("failed");
  incoming({type:"chat:transcript_failed",...route("failed"),error:"persistence_failed"});
  assert.equal(getChatState().messages[1].durability,undefined,"early failure cannot mark previous reply");
  done("failed","Unsaved reply");assert.equal(getChatState().messages.at(-1)?.durability,"failed");
  sendUserMessage("Newer");start("newer");done("newer","Newer reply");
  const latestReceipt=getChatState().messages.at(-1)?.receipt;
  const receiptEvent={type:"run:settled",...route("previous"),receipt:{model:"first-model",duration_ms:1234,prompt_tokens:77}};
  incoming(receiptEvent);
  assert.equal(getChatState().messages[1].receipt?.promptTokens,77);
  assert.deepEqual(getChatState().messages.at(-1)?.receipt,latestReceipt,"late receipt belongs to its exact run");
  assert.equal(sent.at(-2)?.run_id || sent.at(-1)?.run_id,"run-previous");
  const annotationCount=sent.filter(row=>row.type==="chat:session:annotate").length;
  incoming(receiptEvent);incoming({...receiptEvent,run_id:"unknown"});
  assert.equal(sent.filter(row=>row.type==="chat:session:annotate").length,annotationCount,"duplicate or unknown receipt cannot annotate the latest row");
  resetWireStatus("chat");
  reset();sendUserMessage("Inspect the project");start("live-thoughts");
  const summaryId="summary_0123456789abcdef0123456789abcdef";
  const thinking=(status:string,revision:number,text:string,id=summaryId)=>incoming({type:"thinking",...route("live-thoughts"),summary_source:"provider_summary",summary_id:id,status,summary_revision:revision,text,ts:Date.now()});
  thinking("running",0,"");assert.equal(getChatState().turnSteps.length,0,"empty public summary creates no placeholder row");
  thinking("running",1,"**Inspecting**");thinking("running",2,"**Inspecting files**\nChecking project settings.");
  assert.equal(getChatState().turnSteps.length,1);assert.equal(getChatState().turnSteps[0].detail,"**Inspecting files**\nChecking project settings.","public text snapshots replace rather than concatenate");
  thinking("running",1,"old snapshot");assert.equal(getChatState().turnSteps[0].summaryRevision,2);
  thinking("running",3,"");assert.equal(getChatState().turnSteps[0].detail,"","a newer empty snapshot clears supplied text");
  thinking("running",4,"Current summary");thinking("discarded",5,"Current summary");thinking("running",6,"cannot reopen");
  assert.equal(getChatState().turnSteps[0].summaryState,"discarded");
  const retryId="summary_fedcba9876543210fedcba9876543210";
  thinking("running",1,"Independent retry",retryId);thinking("done",2,"Accepted summary",retryId);
  assert.equal(getChatState().turnSteps.length,2);assert.equal(getChatState().turnSteps[1].detail,"Accepted summary");
  for(const status of ["discarded","cancelled","running"]) {
    const [step]=parseTurnSteps([{id:summaryId,kind:"thinking",label:"Thought",source:"provider_summary",status,summary_revision:5,detail:"Public text"}])!;
    assert.equal(step.summaryState,status==="running"?"cancelled":status,"reload retains interrupted/discarded provenance");
    assert.equal(step.status,"done");
  }
  done("live-thoughts","Finished");
  reset();
  for (const id of ["first-run", "second-run"]) {
    sendUserMessage("Check the process");start(id);
    const event = (fields: Record<string,unknown>) => incoming({...route(id), ...fields});
    event({type:"token",segment:1,token:"I’ll check the process logs."});
    event({type:"tool:activity",event:"tool:start",tool:"ipython",call_id:"shared",status:"running"});
    event({type:"activity",event:"tool:result",tool:"ipython",call_id:"shared",status:"ok",cell_action:"Read process logs"});
    event({type:"activity",event:"tool:result",tool:"ipython",call_id:"silent",status:"error",cell_action:"Requested stop and confirmed exit"});
    event({type:"token",segment:3,token:"The lookup failed. I’ll list the processes again."});
    event({type:"tool:activity",event:"tool:start",tool:"ipython",call_id:"retry",status:"running"});
    event({type:"activity",event:"tool:result",tool:"ipython",call_id:"retry",status:"ok",cell_action:"Listed processes"});
    event({type:"activity",event:"task:done",status:"ok",text:"Finished."});
    const rows=getChatState().turnSteps;
    assert.deepEqual(rows.map(s=>s.kind), ["text","tool","tool","text","tool"]);
    assert.deepEqual(rows.filter(s=>s.kind==="tool").map(s=>s.cellAction), ["Read process logs",undefined,"Listed processes"]);
    done(id,"Finished.");
  }
  incoming({...route("first-run"),type:"activity",event:"tool:result",tool:"ipython",call_id:"shared",
    status:"ok",cell_action:"Checked process state",durable_replay:true});
  const sameId=getChatState().messages.filter(m=>m.role==="assistant").map(m=>m.steps?.find(s=>s.callId==="shared"));
  assert.deepEqual(sameId.map(s=>s?.cellAction),["Checked process state","Read process logs"],"a replay enriches only its own run");
  reset();sendUserMessage("Audit");start("trace-audit");
  const audit=(event:string,extra:Record<string,unknown>={})=>incoming({type:"tool:activity",...route("trace-audit"),event,tool:"read_file",status:"running",surface:"both",...extra});
  audit("tool:start",{call_id:"a"});audit("tool:result",{call_id:"a",status:"error",text:"Synthetic diagnostic"});
  audit("tool:start",{call_id:"a"});
  assert.equal(getChatState().turnSteps[0].status,"error","duplicate start cannot revive failure");
  audit("tool:result",{call_id:"a",status:"ok",text:"Contradictory duplicate"});
  assert.equal(getChatState().turnSteps[0].status,"error");assert.equal(getChatState().turnSteps[0].resultPreview,"Synthetic diagnostic","a conflicting duplicate cannot erase settled failure evidence");
  audit("tool:start",{call_id:"b"});audit("tool:result",{call_id:"b",status:"running",text:"Pending output"});
  assert.equal(getChatState().turnSteps[1].resultPreview,"Pending output");assert.equal(getChatState().turnSteps[1].completedAt,undefined);
  audit("tool:result",{call_id:"b",status:"cancelled_before_start",text:"Stopped"});
  assert.equal(getChatState().turnSteps[1].status,"cancelled");
  audit("tool:result",{call_id:"c",status:"ok",text:"X".repeat(400)});
  assert.equal(getChatState().turnSteps[2].resultPreview?.length,400,"retain the full bounded backend projection");
  const beforeSide=getChatState().turnSteps.length;
  audit("note",{surface:"side",text:"Side note"});audit("loop:detail",{surface:"side",text:"Side detail"});
  assert.equal(getChatState().turnSteps.length,beforeSide,"side-only frames cannot bypass the surface filter");
  audit("tool:start",{call_id:"side-call",surface:"side"});audit("tool:result",{call_id:"side-call",surface:"side",status:"ok",text:"Correlated result"});
  assert.equal(getChatState().turnSteps.at(-1)?.resultPreview,"Correlated result","legacy placement tags cannot hide exact call outcomes");
  audit("tool:start",{args_preview:"first"});audit("tool:start",{args_preview:"second"});audit("tool:result",{status:"ok",text:"Unidentified result"});
  assert.equal(getChatState().turnSteps.at(-1)?.argsPreview,undefined,"do not invent legacy concurrent pairing");
  audit("task:done",{tool:"",status:"error",text:"Task failed"});
  assert.ok(traceSummary(getChatState().turnSteps).errors>0,"terminal failure is visible without an individual result");
  assert.equal(getChatState().turnSteps.at(-1)?.status,"error");
  for(const [raw,expected] of [["cancelled","cancelled"],["timed_out","timed_out"],["skipped","skipped"],["degraded","degraded"],["future_status","unknown"]])assert.equal(normalizeActivityStatus(raw,"tool:result"),expected);
  assert.equal(parseTurnSteps([{label:"Stopped",status:"cancelled"}])?.[0].status,"cancelled");
  assert.equal(parseTurnSteps([{label:"Unfinished",status:"running"}])?.[0].status,"interrupted");
  done("trace-audit");
  reset();setChatState({...getChatState(),messages:[{role:"assistant",runId:"saved-run",text:"Durable reply"},{role:"assistant",runId:"later-run",text:"Later reply"}]});
  persistTrace({type:"chat:session:annotate",id:"A",run_id:"saved-run",steps:[]});
  const firstAnnotation=sent.at(-1)!;
  assert.equal(getChatState().messages[0].tracePersistence,"pending");
  traceAnnotationConnection(false);traceAnnotationConnection(true);
  const retried=sent.at(-1)!;assert.equal(retried.request_id,firstAnnotation.request_id,"retry preserves request identity");
  acknowledgeTrace({id:"A",run_id:"saved-run",request_id:"stale",ok:true});assert.equal(getChatState().messages[0].tracePersistence,"pending");
  acknowledgeTrace({id:"A",run_id:"saved-run",request_id:String(retried.request_id),ok:false});
  assert.equal(getChatState().messages[0].tracePersistence,"failed");assert.equal(getChatState().messages[1].tracePersistence,undefined,"ack cannot mark a later turn");
  traceAnnotationConnection(false);traceAnnotationConnection(true);
  incoming({type:"chat:session:annotated",id:"A",run_id:"saved-run",request_id:retried.request_id,ok:true});
  assert.equal(getChatState().messages[0].tracePersistence,"saved");
  const settledCount=sent.length;traceAnnotationConnection(false);traceAnnotationConnection(true);assert.equal(sent.length,settledCount,"confirmed annotation is not resent");
  persistTrace({type:"chat:session:annotate",id:"A",steps:[]});assert.equal(sent.length,settledCount,"uncorrelated legacy annotation cannot retry against latest");
  resetTraceAnnotations();
  const realTimeout=globalThis.setTimeout,realClearTimeout=globalThis.clearTimeout;
  const annotationTimers=new Map<number,()=>void>();let nextAnnotationTimer=0;
  try {
    globalThis.setTimeout=((callback:()=>void)=>{const id=++nextAnnotationTimer;annotationTimers.set(id,callback);return id;}) as typeof globalThis.setTimeout;
    globalThis.clearTimeout=((id:number)=>{annotationTimers.delete(id);}) as typeof globalThis.clearTimeout;
    const beforeRetries=sent.length;
    persistTrace({type:"chat:session:annotate",id:"A",run_id:"saved-run",steps:[]});
    while(annotationTimers.size){const [id,callback]=annotationTimers.entries().next().value!;annotationTimers.delete(id);callback();}
    assert.equal(sent.length-beforeRetries,3,"unacknowledged writes have a finite retry budget");
    assert.equal(getChatState().messages[0].tracePersistence,"failed");
  } finally {resetTraceAnnotations();globalThis.setTimeout=realTimeout;globalThis.clearTimeout=realClearTimeout;}
  reset();sendUserMessage("Missing append");start("lost-append");activity("lost-append","tool:start","lost-call",false);activity("lost-append","tool:result","lost-call",false);
  incoming({type:"done",...route("lost-append"),text:"Committed reply",durable:true});
  const withoutAppend=sent.at(-1)!;
  assert.equal(withoutAppend.type,"chat:session:annotate","explicit commit proof does not depend on a later appended notification");
  assert.equal(withoutAppend.run_id,"run-lost-append");assert.equal(getChatState().messages.at(-1)?.tracePersistence,"pending");
  traceAnnotationConnection(false);traceAnnotationConnection(true);
  assert.equal(sent.at(-1)?.request_id,withoutAppend.request_id,"a post-commit transport loss retains the correlated trace for retry");
  incoming({type:"chat:session:annotated",id:"A",run_id:withoutAppend.run_id,request_id:withoutAppend.request_id,ok:true});
  assert.equal(getChatState().messages.at(-1)?.tracePersistence,"saved");resetTraceAnnotations();
  reset();sendUserMessage("Long trace");start("trace-audit");
  for(let index=0;index<60;index++)audit("tool:result",{call_id:`long-${index}`,status:index===59?"error":"ok",text:`Result ${index}`});
  assert.equal(getChatState().turnSteps.length,48);assert.equal(getChatState().turnSteps[0].omittedBefore,12);
  assert.equal(getChatState().turnSteps.at(-1)?.status,"error");
  for(let index=0;index<60;index++)audit("loop:progress",{tool:"",loop_id:"progress",status:"ok",text:`Progress ${index}`});
  assert.equal(getChatState().turnSteps.length,48,"loop progress coalesces instead of evicting sixty calls");
  assert.equal(getChatState().turnSteps[0].omittedBefore,13);
  assert.equal(getChatState().turnSteps.at(-1)?.label,"Progress 59");
  assert.equal(traceSummary(getChatState().turnSteps).errors,1);
  assert.equal(traceSummary(getChatState().turnSteps).label,"Read files 46 times · 1 issue · 13 earlier events omitted","46 successful reads and one failed call; progress notes are not actions");
  const retained=parseTurnSteps(Array.from({length:60},(_,index)=>({id:`history-${index}`,label:"Action",status:index===59?"error":"ok"})))!;
  assert.equal(retained[0].id,"history-12");assert.equal(retained[0].omittedBefore,12);
  done("trace-audit");

  // A model call that streams text and then calls tools was narrating: its
  // text joins the timeline in order and the next call streams fresh.
  const kinds=()=>getChatState().turnSteps.map(step=>step.kind==="text"?`text:${step.detail}`:step.kind);
  const cell=(id:string,event:string,call_id:string)=>incoming(event==="tool:start"
    ?{type:"tool:activity",...route(id),event,tool:"ipython",call_id,status:"running",args_preview:"{}"}
    :{type:"activity",session_id:"A",source:"chat",run_id:`run-${id}`,event,tool:"ipython",call_id,status:"ok",surface:"side"});
  reset();sendUserMessage("Narrate");start("narrate");
  incoming({type:"thinking",...route("narrate"),text:"Plan the check.",segment:1});
  incoming({type:"token",...route("narrate"),token:"Let me check the team.",segment:1});
  cell("narrate","tool:start","n1");cell("narrate","tool:result","n1");
  incoming({type:"token",...route("narrate"),token:"Peers found.",segment:2});
  cell("narrate","tool:start","n2");cell("narrate","tool:result","n2");
  incoming({type:"token",...route("narrate"),token:"All done.",segment:3});
  assert.deepEqual(kinds(),["thinking","text:Let me check the team.","tool","text:Peers found.","tool"],"narration keeps its place between calls");
  assert.equal(getChatState().streamText,"All done.","only the current call streams as the reply");
  done("narrate","All done.");
  assert.deepEqual(getChatState().messages.at(-1)!.steps!.filter(step=>step.kind==="text").map(step=>step.segment),[1,2]);
  assert.equal(getChatState().messages.at(-1)!.text,"All done.");
  sent.length=0;
  persistTrace({type:"chat:session:annotate",id:"A",run_id:"run-narrate",steps:getChatState().messages.at(-1)!.steps!});
  assert.deepEqual((sent.at(-1)!.steps as {kind:string}[]).map(step=>step.kind),["thinking","tool","tool"],"the backend saves narration itself; annotations carry the rest");
  reset();sendUserMessage("Continue");start("continue");
  incoming({type:"token",...route("continue"),token:"First part.",segment:1});incoming({type:"token",...route("continue"),token:"Second part.",segment:2});
  assert.equal(getChatState().streamText,"First part.\n\nSecond part.","a call without tools in between continues the reply in a new paragraph");
  assert.equal(getChatState().turnSteps.length,0);
  reset();sendUserMessage("Stop me");start("stop");done("stop","Task stopped.");
  incoming({type:"done",...route("stop"),text:"Task stopped.",cancelled:true});
  assert.equal(getChatState().messages.at(-1)!.outcome,undefined,"an uncancelled done records no outcome");
  reset();sendUserMessage("Stop me");start("stop2");incoming({type:"done",...route("stop2"),text:"Task stopped.",cancelled:true});
  assert.equal(getChatState().messages.at(-1)!.outcome,"stopped");
  reset();sendUserMessage("Fail");start("fail");incoming({type:"done",...route("fail"),text:"Model error: boom",status:"error"});
  assert.equal(getChatState().messages.at(-1)!.outcome,"error");

  // Opening a chat mid-run starts from the backend's run snapshot, and live
  // frames continue it.
  reset();activateChatState("C");noteDisplayedSession("C");
  incoming({type:"chat:session",session:{id:"C",title:"Busy",messages:[{role:"user",text:"Go",ts:1}],
    runtime:{busy:true,active_run_id:"run-busy",active_admission_id:"admission-busy"},
    run_snapshot:{run_id:"run-busy",admission_id:"admission-busy",revision:4,segment:3,text:"Writing the rep",steps:[
      {id:"s-n1",kind:"text",label:"Narration",detail:"Reading inputs.",status:"done",ts:1000,segment:1},
      {id:"k1",kind:"tool",call_id:"k1",tool:"ipython",label:"ipython",status:"ok",ts:1100,started_at:1100,completed_at:1900},
      {id:"k2",kind:"tool",call_id:"k2",tool:"ipython",label:"ipython",status:"running",ts:2000,started_at:2000}]}}});
  assert.equal(getChatState().turnActive,true,"a running chat opens live");
  assert.deepEqual(getChatState().turnSteps.map(step=>`${step.kind}:${step.status}`),["text:done","tool:ok","tool:running"]);
  assert.equal(getChatState().streamText,"Writing the rep");
  incoming({type:"token",session_id:"C",client_id:"client",source:"chat",admission_id:"admission-busy",run_id:"run-busy",token:"ort.",segment:3});
  incoming({type:"activity",session_id:"C",source:"chat",run_id:"run-busy",event:"tool:result",tool:"ipython",call_id:"k2",status:"ok",surface:"side"});
  assert.equal(getChatState().streamText,"Writing the report.");
  assert.deepEqual(getChatState().turnSteps.map(step=>step.status),["done","ok","ok"],"a live result settles the snapshot's running cell in place");

  // Snapshots are fenced: another admission of the same logical run, an older
  // revision, or an earlier model call never replaces newer observed text.
  const busySession=(snapshot:Record<string,unknown>)=>incoming({type:"chat:session",session:{id:"C",title:"Busy",messages:[{role:"user",text:"Go",ts:1}],
    runtime:{busy:true,active_run_id:"run-busy",active_admission_id:"admission-busy"},run_snapshot:{run_id:"run-busy",steps:[],...snapshot}}});
  busySession({admission_id:"admission-old",revision:9,segment:1,text:"Old admission output"});
  assert.equal(getChatState().streamText,"Writing the report.","an old admission's snapshot is ignored");
  assert.equal(getChatState().streamSegment,3);
  busySession({admission_id:"admission-busy",revision:3,segment:3,text:"Stale"});
  assert.equal(getChatState().streamText,"Writing the report.","an older revision is ignored");
  busySession({admission_id:"admission-busy",revision:5,segment:2,text:"Earlier call"});
  assert.deepEqual([getChatState().streamText,getChatState().streamSegment],["Writing the report.",3],"an earlier call never replaces newer text");
  busySession({admission_id:"admission-busy",revision:6,segment:0,text:"",steps:[{id:"n3",kind:"text",label:"Narration",detail:"Writing the report.",status:"done",ts:3000,segment:3}]});
  assert.equal(getChatState().streamText,"","text the backend saved as narration is not also the live reply");
  assert.equal(getChatState().turnSteps.filter(step=>step.kind==="text" && step.segment===3).length,1);
  const restored={...publicStep,status:"running",summary_revision:1,ts:4000};
  busySession({admission_id:"admission-busy",revision:7,steps:[restored]});
  const observed=()=>getChatState().turnSteps.filter(step=>step.id===restored.id);
  assert.equal(observed()[0].status,"running","a bound live snapshot can carry a running provider summary");
  incoming({type:"thinking",session_id:"C",run_id:"run-busy",summary_id:restored.id,summary_source:"provider_summary",status:"running",summary_revision:2,text:"Counting the rows."});
  assert.deepEqual(observed().map(step=>step.detail),["Counting the rows."],"the next streamed revision updates the restored row in place");
  busySession({admission_id:"admission-busy",revision:8,steps:[{...restored,status:"done",summary_revision:1}]});
  assert.equal(observed()[0].status,"running","a stale thought snapshot cannot settle a newer one");
  busySession({admission_id:"admission-busy",revision:9,steps:[{...restored,status:"done",summary_revision:3,detail:"Rows counted."}]});
  assert.deepEqual(observed().map(step=>[step.status,step.detail]),[["done","Rows counted."]]);

  // The revision moves on bindings and step changes, not as one call's text
  // grows. These two snapshots were captured from backend run_snapshot() over
  // one growing live buffer: same revision, longer text. Recovery must show it.
  const grown=[
    {run_id:"run-grow",admission_id:"admission-grow",revision:1,steps:[],segment:1,text:"Initial"},
    {run_id:"run-grow",admission_id:"admission-grow",revision:1,steps:[],segment:1,text:"Initial continued"},
  ];
  reset();activateChatState("D");noteDisplayedSession("D");
  const growSession=(snapshot:Record<string,unknown>)=>incoming({type:"chat:session",session:{id:"D",title:"Growing",messages:[{role:"user",text:"Go",ts:1}],
    runtime:{busy:true,active_run_id:"run-grow",active_admission_id:"admission-grow"},run_snapshot:snapshot}});
  growSession(grown[0]);assert.equal(getChatState().streamText,"Initial");
  growSession(grown[1]);assert.equal(getChatState().streamText,"Initial continued","an equal revision with more text for the same call advances the view");
  growSession(grown[0]);assert.equal(getChatState().streamText,"Initial continued","a shorter copy of the same call never shrinks the view");
  const bounded={run_id:"run-grow",admission_id:"admission-grow",revision:10,omitted_before:36,segment:2,
    steps:Array.from({length:64},(_,i)=>({id:`bounded-${i+36}`,call_id:`bounded-${i+36}`,kind:"tool",tool:"ipython",label:"Python",status:"ok",ts:1000+i})),text:""};
  growSession(bounded);assert.equal(getChatState().turnSteps[0].omittedBefore,52,"backend omissions and the smaller frontend window share one cumulative baseline");
  growSession(bounded);assert.equal(getChatState().turnSteps[0].omittedBefore,52,"repeated real hydration does not count omissions again");
  for(let i=0;i<2;i++)incoming({type:"tool:activity",session_id:"D",source:"chat",run_id:"run-grow",admission_id:"admission-grow",event:"tool:start",tool:"ipython",call_id:`newer-${i}`,status:"running",ts:Date.now()/1000});
  assert.equal(getChatState().turnSteps[0].omittedBefore,54);
  growSession(bounded);assert.equal(getChatState().turnSteps[0].omittedBefore,54,"an older snapshot cannot recount an evicted prefix or lose new live steps");
  assert.equal(getChatState().turnSteps.filter(step=>step.callId?.startsWith("newer-")).length,2);

  // Queued messages from other agents say who sent them.
  const queue=parseInputQueueSnapshot({type:"chat:queue_snapshot",schema:"variant1.input-queue.v1",session_id:"A",revision:1,items:[
    {ticket_id:"t-peer",chat_id:"A",text:"[Peer message]",delivery:"follow_up",state:"queued",origin:{kind:"peer",peer_id:"chat:chat:branch_x",message_id:"peer_message_1",display_name:"Space Bunny"}},
    {ticket_id:"t-own",chat_id:"A",text:"mine",delivery:"follow_up",state:"queued",origin:{kind:"other"}}]})!;
  assert.deepEqual(queue.items.map(item=>item.origin?.display_name ?? null),["Space Bunny",null]);

  // A message from another agent that steers into the running turn shows in
  // the timeline where it landed; one that starts a turn is a peer card, never
  // the model's envelope text.
  const peerQueue=(revision:number,delivery:"steer"|"follow_up",items=true)=>({type:"chat:queue_snapshot",schema:"variant1.input-queue.v1",session_id:"A",revision,
    items:items?[{ticket_id:"t-peer",chat_id:"A",text:"[Peer message]\nSender: Space Bunny (chat:chat:branch_x)\n\nTake the Git track.",delivery,state:"queued",
      origin:{kind:"peer",peer_id:"chat:chat:branch_x",message_id:"peer_message_9",display_name:"Space Bunny",content:"Take the Git track."}}]:[]});
  reset();sendUserMessage("Long mission");start("mission");
  incoming({type:"token",...route("mission"),token:"Working through the feeds.",segment:1});
  incoming(peerQueue(1,"steer"));
  incoming({type:"chat:queue_progress",session_id:"A",id:"t-peer",delivery:"steer",state:"delivered",queue:peerQueue(2,"steer",false)});
  const inbound=getChatState().turnSteps.find(step=>step.peerInbound);
  assert.equal(inbound?.peerInbound?.content,"Take the Git track.","a steered peer message lands in the timeline");
  assert.equal(getChatState().turnSteps[0].kind,"text","narration before it stays in order");
  assert.equal(getChatState().messages.some(message=>message.text.startsWith("[Peer message]")),false,"the envelope never becomes a bubble");
  reset();
  incoming(peerQueue(1,"follow_up"));
  incoming({type:"chat:queue_progress",session_id:"A",id:"t-peer",delivery:"follow_up",state:"delivered",queue:peerQueue(2,"follow_up",false)});
  const card=getChatState().messages.at(-1)!;
  assert.deepEqual([card.origin?.message_id,card.peerDisplay?.content],["peer_message_9","Take the Git track."],"a delivered follow-up is a peer card");
  console.log("Chat reliability: terminal idempotence, trace outcomes/identity/previews, durable enrichment, active-prefix/optimistic-tail reconciliation, replay side-effect isolation, ordered narration, run snapshots and peer queue origins passed");
}
