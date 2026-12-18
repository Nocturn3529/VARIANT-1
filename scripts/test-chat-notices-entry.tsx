import assert from "node:assert/strict";
import {act} from "react";
import {createRoot} from "react-dom/client";
import {ChatBrowserStatus} from "../frontend/main-deck/src/chat/ChatBrowserStatus";
import {ChatHandoffStatus} from "../frontend/main-deck/src/chat/ChatHandoffStatus";
import {ingestChat, setChatConnection} from "../frontend/main-deck/src/chatStore";
import {parseChatWsMessage} from "../frontend/main-deck/src/protocol/chatEvents";
import {ChatRecoveryStatus} from "../frontend/main-deck/src/chat/ChatRecoveryStatus";
import * as browser from "../frontend/main-deck/src/browserSettingsStore";
import {__resetChatStoreForTests} from "../frontend/main-deck/src/chatStore";
import {initialChatState,setChatState,patchChatState,setChatContext,getChatState} from "../frontend/main-deck/src/chat/stateCore";
import {resumeOrphanedTask} from "../frontend/main-deck/src/chat/composer";

export async function run() {
  __resetChatStoreForTests();browser.__resetBrowserSettingsForTests();
  const sent:Array<Record<string,unknown>>=[];
  const context={send:(value:Record<string,unknown>)=>{sent.push(value);return true;},isOpen:()=>true,notify(){}};
  setChatContext(context);browser.setBrowserSettingsContext(context);browser.setBrowserSettingsConnection("connected");
  setChatState({...initialChatState(),sessionId:"A",connected:true});
  const host=document.createElement("div"),root=createRoot(host);document.body.appendChild(host);
  const snapshot=(revision:number,state="connecting",request_id?:string)=>browser.ingestBrowserSettings({type:"browser:state",chat_id:"A",revision,state,request_id,selection:{mode:"embedded"},actions:[]});
  const button=(name:string)=>host.querySelector<HTMLButtonElement>(`[aria-label="${name}"]`)!;
  try {
    await act(async()=>root.render(<><ChatBrowserStatus/><ChatRecoveryStatus/></>));
    const schedule = globalThis.setTimeout;
    const timers = new Map<number, () => void>();
    try {
      globalThis.setTimeout = ((callback:()=>void, delay:number, ...args:unknown[]) => {
        if (delay === 2500 || delay === 15000) { timers.set(delay,callback); return -delay; }
        return schedule(callback,delay,...args);
      }) as typeof setTimeout;
      await act(async()=>snapshot(1,"connecting",String(sent.at(-1)?.request_id)));
      assert.equal(host.textContent, "", "routine startup stays quiet");
      await act(async()=>timers.get(2500)!());
      assert.ok(host.textContent?.includes("Connecting browser"));
      assert.ok(button("Check connection"));
      const before = sent.length;
      await act(async()=>timers.get(15000)!());
      assert.equal(sent.length, before+1);
      assert.equal(sent.at(-1)?.type,"browser:state:get");
      timers.clear();
      await act(async()=>snapshot(2,"connecting",String(sent.at(-1)?.request_id)));
      assert.equal(timers.size,0,"unchanged readiness does not start a polling loop");
    } finally { globalThis.setTimeout = schedule; }
    await act(async()=>button("Dismiss browser notice").click());assert.equal(host.textContent,"");
    await act(async()=>snapshot(3,"connection_failed"));assert.ok(host.textContent?.includes("Browser connection failed"),"new failure resurfaces after dismissal");
    await act(async()=>browser.refreshBrowserChat("A"));
    await act(async()=>browser.ingestBrowserSettings({type:"browser:state",chat_id:"A",request_id:sent.at(-1)?.request_id,error:{message:"old read failed"}}));
    assert.ok(host.textContent?.includes("old read failed"));
    await act(async()=>snapshot(4,"ready"));assert.equal(host.textContent,"","new ready snapshot clears stale read error and banner");
    await act(async()=>snapshot(2,"connecting"));assert.equal(host.textContent,"","old state cannot revive banner");
    await act(async()=>browser.refreshBrowserChat("A"));
    await act(async()=>browser.ingestBrowserSettings({type:"browser:state",chat_id:"A",request_id:sent.at(-1)?.request_id,error:{message:"No reply"}}));
    assert.match(host.textContent!,/Couldn't check browser/);
    assert.doesNotMatch(host.textContent!,/Browser ready/);
    await act(async()=>snapshot(5,"idle"));
    assert.equal(host.textContent,"","empty host inventory stays quiet");
    await act(async()=>snapshot(6,"login_required"));
    assert.ok(host.textContent?.includes("Browser sign-in needed"),"actionable prompts skip the startup delay");
    await act(async()=>browser.refreshBrowserChat("A"));
    const olderRead = sent.at(-1)?.request_id;
    await act(async()=>snapshot(7,"ready"));
    await act(async()=>browser.ingestBrowserSettings({type:"browser:state",chat_id:"A",request_id:olderRead,error:{message:"Stale error"}}));
    assert.equal(host.textContent,"","late read errors cannot revive a resolved warning");
    await act(async()=>patchChatState({orphanedTask:{task_id:"legacy",goal:"unscoped"}}));
    assert.equal(host.textContent,"");assert.equal(resumeOrphanedTask(),false,"unscoped checkpoint cannot resume current chat");
    await act(async()=>patchChatState({orphanedTask:{task_id:"old",session_id:"B",goal:"other chat"}}));assert.equal(host.textContent,"");
    await act(async()=>patchChatState({orphanedTask:{task_id:"owned",session_id:"A",goal:"Recover work",updated_at:1}}));assert.ok(host.textContent?.includes("Recover work"));
    await act(async()=>button("Dismiss recovery notice").click());assert.equal(host.textContent,"");
    await act(async()=>patchChatState({orphanedTask:{task_id:"new",session_id:"A",goal:"New checkpoint",updated_at:2}}));assert.ok(host.textContent?.includes("New checkpoint"));
    await act(async()=>patchChatState({turnActive:true}));assert.equal(host.textContent,"");
    await act(async()=>patchChatState({turnActive:false,connected:false}));
    assert.ok(Array.from(host.querySelectorAll<HTMLButtonElement>("button")).find(b=>b.textContent==="Resume task")?.disabled);
    assert.equal(getChatState().orphanedTask?.task_id,"new","dismiss is local visibility, not checkpoint deletion");
  } finally {
    await act(async()=>root.unmount());host.remove();browser.__resetBrowserSettingsForTests();
  }
  await handoff();
  console.log("Chat notices: ready supersedes read error, stale revision, scoped dismissal, checkpoint ownership and resume eligibility passed");
}

async function handoff() {
  __resetChatStoreForTests();
  const sent: Record<string,unknown>[] = [], notices: string[] = [];
  setChatContext({send: row => {sent.push(row);return true;}, isOpen:()=>true,notify:(msg:string)=>notices.push(msg)});
  setChatState({...initialChatState(),sessionId:"A",connected:true});
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  const nonce = "a9".repeat(16);
  const queue = {type:"chat:queue_snapshot", schema:"variant1.input-queue.v1", session_id:"A", revision:1, items:[]};
  const release = "astb.catalog.previous.v0";
  const normal = {chat_id:"A",version:3,catalog_release_id:release,input_queue:queue,kernel:{state:"absent",generation:0,pid:null},
    busy:false, configuration_pending:false, active_admission_id:"", active_run_id:""};
  const flagged = {...normal,native_handoff_required:true};
  const proof = {required:true,recoverable:true,clear_nonce:nonce,catalog_release_id:release,runtime_version:3,reason:""};
  const current = {...flagged,native_handoff:proof};
  const deliver = (message:Record<string,unknown>) => act(async()=>ingestChat(parseChatWsMessage(message)));
  const snapshot = (runtime:unknown, request_id?:unknown, id="A")=>deliver({type:"chat:runtime",id,runtime,request_id});
  const actions = () => sent.filter(row=>row.action==="recover_native_handoff");
  const read = () => sent.filter(row=>row.type==="chat:runtime:get").at(-1)!;
  const button = (name:string) => {
    const hit=Array.from(document.querySelectorAll<HTMLButtonElement>("button")).find(el=>el.textContent===name);
    assert.ok(hit && !hit.disabled,name);return hit;
  };
  const click = (name:string) => act(async()=>button(name).click());
  const review = async () => {
    await snapshot(flagged);
    await click("Review recovery");
    assert.equal(read().id,"A");
    assert.ok(typeof read().request_id==="string" && read().request_id);
    return read().request_id;
  };
  const dialog = () => document.querySelector("dialog[open]");
  try {
    await act(async()=>root.render(<ChatHandoffStatus/>));
    await snapshot(normal);
    assert.equal(host.textContent,"");assert.equal(read(),undefined,"ordinary chats need no extra reads");
    const request = await review();
    await snapshot(current,"unrelated");
    await snapshot({...current,chat_id:"B"},request,"B");
    assert.equal(dialog(),null);
    await snapshot(current,request);
    assert.ok(dialog()?.textContent?.includes("drafts"));
    assert.ok(dialog()?.textContent?.includes("Mutation writes"));
    assert.equal(document.activeElement?.textContent,"Cancel");
    assert.ok(!JSON.stringify(getChatState()).includes(nonce));
    assert.ok(!document.body.textContent?.includes(nonce));
    await click("Cancel");
    assert.equal(actions().length,0);
    for (const runtime of [
      {...current,chat_id:"B"},{...current,configuration_pending:true},
      {...current,kernel:{state:"idle",generation:2,pid:123}},
      {...current,native_handoff:{...proof,clear_nonce:""}}, {...current,version:4},
      {...current,native_handoff:{...proof,recoverable:false,reason:"witness_mismatch"}},
    ]) {
      await snapshot(runtime,await review());
      assert.equal(dialog(),null);
    }
    await snapshot(current,await review());
    await snapshot({...current,native_handoff:{...proof,clear_nonce:"b8".repeat(16)}});
    assert.equal(dialog(),null,"a different clearance revokes the review");
    await snapshot(current,await review());
    await act(async()=>patchChatState({sessionId:"B"}));
    assert.equal(dialog(),null);
    await act(async()=>patchChatState({sessionId:"A"}));
    await snapshot(current,await review());
    await act(async()=>setChatConnection("disconnected"));
    assert.equal(dialog(),null);
    await act(async()=>patchChatState({connected:true}));
    assert.equal(actions().length,0);
    await snapshot(current,await review());
    const approve=button("Recover tools");
    await act(async()=>{approve.click();approve.click();});
    assert.equal(actions().length,1);
    const cmd=actions()[0];
    assert.notEqual(cmd.request_id,read().request_id);
    assert.deepEqual(cmd,{id:"A",type:"chat:runtime:action",request_id:cmd.request_id,action:"recover_native_handoff",
      confirm:true, expected_native_clear_nonce:nonce, expected_release_id:release,expected_runtime_version:3});
    const result={type:"chat:runtime:action:rejected",id:"A",action:cmd.action,request_id:cmd.request_id,error:"private"};
    await deliver({...result,request_id:"stale"});
    assert.match(host.textContent!,/Applying/);
    await deliver(result);
    assert.ok(!notices.join(" ").includes("private"));
    assert.match(notices.at(-1)!,/wasn’t confirmed/);
    await snapshot(current,await review());
    await click("Recover tools");
    const action = actions()[1];
    await deliver({...result,type:"chat:runtime:action:done",request_id:action.request_id,
      outcome:{native_clear_acknowledged:true,mutation_state_discarded:true,catalog_release_id:"new",mount_revision:4,kernel_generation:3}});
    assert.match(notices.at(-1)!,/Python tools are ready/);
    await snapshot(normal,read().request_id);
    assert.equal(host.textContent,"");assert.equal(actions().length,2);
    await snapshot(current,await review());
    const expired=button("Recover tools");
    const clock=Date.now;
    try {
      const now=clock();
      Date.now=()=>now+31000;
      await act(async()=>expired.click());
    } finally { Date.now=clock; }
    assert.equal(actions().length,2,"expired review must not send");
    assert.equal(dialog(),null);
    const origin=window.location.href;
    try {
      window.history.replaceState(null,"","?detached_chat=A");
      await snapshot(flagged);
      assert.match(host.textContent!,/main window/);
      assert.equal(host.querySelector("button"),null);
    } finally { window.history.replaceState(null,"",origin); }
    await snapshot(normal);
    await snapshot(current,await review());
    await click("Recover tools");
    const lost=actions()[2];
    const count=notices.length;
    await act(async()=>setChatConnection("disconnected"));
    await act(async()=>patchChatState({connected:true}));
    await deliver({...result,request_id:lost.request_id});
    await snapshot(flagged);
    assert.equal(notices.length,count,"ignore receipts from previous connections");
    assert.equal(actions().length,3,"reconnection cannot resend decisions");
    const ticket = {ticket_id:"parked-1",chat_id:"A",text:"private draft",delivery:"follow_up",state:"parked",
      source:"user",client_id:"client"} as const;
    let revision = 1;
    const parked = () => ({...queue,revision:++revision,items:[ticket]});
    const disabled = () => assert.ok(host.querySelector<HTMLButtonElement>("button")?.disabled);
    for (const state of ["queued","resume_queued","selected","preparing"]) {
      await snapshot({...flagged,input_queue:{...parked(),items:[ticket,{...ticket,ticket_id:"other",state}]}});
      disabled();
    }
    const input_queue=parked();
    const empty={...flagged,input_queue,catalog_release_id:""};
    const verified={...empty,native_handoff:{...proof,catalog_release_id:""}};
    await snapshot(empty);
    const stable=getChatState().inputQueue;
    for (const busy of [
      {synced:false}, {refreshRequestId:"reading"},
      {action:{operation:"continue" as const,requestId:"acting",revision,ticket}},
      {continuation:{ticket,requestId:"acting",groupId:"pending",baseRevision:revision,started:false,finished:false}},
    ]) {
      await act(async()=>patchChatState({inputQueue:{...stable,...busy}}));
      disabled();
    }
    await act(async()=>patchChatState({inputQueue:stable}));
    await click("Review setup");
    await snapshot({...verified,input_queue:{...input_queue,items:[{...ticket,state:"queued"}]}},read().request_id);
    assert.equal(dialog(),null,"a conflicting runtime snapshot cannot approve a parked queue");
    await click("Review setup");
    await snapshot(verified,read().request_id);
    assert.match(dialog()!.textContent!,/Set up Python tools/);
    assert.match(dialog()!.textContent!,/Parked messages/);
    assert.doesNotMatch(dialog()!.textContent!,/private draft|retires|clears the selected/);
    assert.equal(document.activeElement?.textContent,"Cancel");
    const changed=parked();
    await deliver(changed);
    assert.equal(dialog(),null,"a new queue revision cancels consent");
    assert.equal(actions().length,3);
    await click("Review setup");
    await snapshot({...verified,input_queue:changed},read().request_id);
    await click("Set up tools");
    assert.equal(actions().length,4);
    const setup=actions()[3];
    assert.deepEqual(setup,{id:"A",type:"chat:runtime:action",request_id:setup.request_id,action:"recover_native_handoff",
      confirm:true,expected_native_clear_nonce:nonce,expected_release_id:"",expected_runtime_version:3});
    await deliver({...result,type:"chat:runtime:action:done",request_id:setup.request_id,
      outcome:{native_clear_acknowledged:true,mutation_state_discarded:true,catalog_release_id:"current",mount_revision:1,kernel_generation:1}});
    await snapshot({...normal,catalog_release_id:"current",input_queue:changed},read().request_id);
    assert.equal(host.textContent,"");
    assert.deepEqual(getChatState().inputQueue.snapshot?.items.map(i=>i.ticket_id),[ticket.ticket_id]);
    assert.ok(!sent.some(row=>row.type==="chat"||row.type==="chat:queue:continue"||row.type==="chat:queue:remove"));
    assert.equal(actions().length,4);
  } finally {
    await act(async()=>root.unmount());host.remove();__resetChatStoreForTests();
  }
  console.log("Native handoff: scoped discovery, witness validation, one-shot confirmation and receipt checks passed");
}
