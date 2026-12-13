import assert from "node:assert/strict";
import {act} from "react";
import {createRoot} from "react-dom/client";
import {ChatBrowserStatus} from "../frontend/main-deck/src/chat/ChatBrowserStatus";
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
  console.log("Chat notices: ready supersedes read error, stale revision, scoped dismissal, checkpoint ownership and resume eligibility passed");
}
