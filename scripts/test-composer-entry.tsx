import assert from "node:assert/strict";
import {act} from "react";
import {createRoot} from "react-dom/client";
import {disposePeers,ingestPeers,setPeerConnection,setPeerContext} from "../frontend/main-deck/src/peers/peerStore";
import {setModelSetup,useModelSetup} from "../frontend/main-deck/src/state/modelSetup";
import {ChatComposer} from "../frontend/main-deck/src/chat/ChatComposer";
import {__resetChatStoreForTests} from "../frontend/main-deck/src/chatStore";
import {activateChatState,getCachedChatState,getChatState,initialChatState,retainChatDraft,setChatContext,setChatState} from "../frontend/main-deck/src/chat/stateCore";
import {addChatFiles,invalidatePendingChatAttachments} from "../frontend/main-deck/src/chat/attachments";
import {sendUserMessage,setChatDelivery,setMutationWriteEnabled,submitUserInput} from "../frontend/main-deck/src/chat/composer";
import {__resetSessionStoreForTests, noteDisplayedSession, setSessionConnection, setSessionContext} from "../frontend/main-deck/src/state/sessionStore";
import {__resetTurnStoreForTests,turnController} from "../frontend/main-deck/src/state/turnStore";
import {__resetSessionContextStoreForTests,changeSessionSettings,getContextForSession,ingestSessionContext,requestSessionContext,setSessionContextConnection,setSessionContextContext} from "../frontend/main-deck/src/sessionContextStore";
import {ingestChat} from "../frontend/main-deck/src/chat/ingest";
import {parseMessage} from "../frontend/main-deck/src/chat/messages";
import {parseChatWsMessage} from "../frontend/main-deck/src/protocol";
import {applyRuntimeSnapshot} from "../frontend/main-deck/src/chat/session";
import {setChatConnection} from "../frontend/main-deck/src/chat/connection";
import {requestChatPause} from "../frontend/main-deck/src/chat/pause";
import {resetWireStatus} from "../frontend/main-deck/src/connectionUi";
import {setContext as setPlatformContext, ingest as platformMessage} from "../frontend/main-deck/src/store";
import {adoptBrowserTab,closePreview,getPreviewState} from "../frontend/main-deck/src/workbench/previewStore";

const pause=(ms=0)=>new Promise(resolve=>setTimeout(resolve,ms));
const key=(node:Element,key:string,extra:KeyboardEventInit={})=>node.dispatchEvent(new KeyboardEvent("keydown",{key,bubbles:true,cancelable:true,...extra}));
async function input(node:HTMLInputElement|HTMLTextAreaElement,value:string) {
  await act(async()=>{Object.getOwnPropertyDescriptor(node.tagName==="TEXTAREA" ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype,"value")!.set!.call(node,value);node.dispatchEvent(new Event("input",{bubbles:true}));});
}

function SetupProbe(){return <i data-setup-open={useModelSetup().open}/>;}
export async function run() {
  const commands:Array<Record<string,unknown>>=[];
  let online=true;
  const context={send:(command:Record<string,unknown>)=>{commands.push(command);return online;},isOpen:()=>online,notify() {}};
  __resetChatStoreForTests();__resetSessionStoreForTests();__resetTurnStoreForTests();__resetSessionContextStoreForTests();
  setSessionContext(context);setChatContext(context);setSessionContextContext(context);setSessionConnection("connected");
  setSessionContextConnection("connected");
  setChatState({...initialChatState(),sessionId:"A",connected:true});noteDisplayedSession("A");
  const attachments=Array.from({length:3},(_,i)=>({id:String(i),name:i+".jpg",kind:"image" as const,
    mime:"image/jpeg",size:5*1024*1024,data:"A".repeat(4*Math.ceil(5*1024*1024/3))}));
  setChatState({...getChatState(),draft:"Pictures",attachments});
  assert.equal(sendUserMessage("Pictures"),false);
  assert.equal(commands.some(command=>command.type==="chat"),false);
  assert.equal(getChatState().attachments,attachments);assert.equal(getChatState().draft,"Pictures");
  assert.equal(getChatState().turnActive,false);assert.equal(getChatState().connected,true);
  const image={...attachments[0],data:"test-image"};
  setChatState({...getChatState(),attachments:[image]});
  assert.equal(sendUserMessage("Pictures"),true);
  const original=commands.at(-1)!;
  setChatState({...getChatState(),draft:"Newer text"});
  const reject={type:"chat:queue_rejected",session_id:"A",client_id:getChatState().clientId,error:"active_input_attachments_not_supported"};
  ingestChat(parseChatWsMessage({...reject,request_id:"different-send"}));
  assert.ok(getChatState().turnActive);
  applyRuntimeSnapshot("A",{busy:true,active_admission_id:"other-owner",active_run_id:"other-run"});
  ingestChat(parseChatWsMessage({...reject,request_id:original.request_id}));
  assert.deepEqual(getChatState().attachments,[image]);assert.equal(getChatState().draft,"Pictures\n\nNewer text");
  assert.equal(getChatState().turnActive,false);assert.equal(commands.at(-1)?.type,"chat:runtime:get");
  applyRuntimeSnapshot("A",{busy:true,active_admission_id:"other-owner",active_run_id:"other-run"});
  assert.equal(turnController.snapshot().admissionId,"other-owner");
  __resetChatStoreForTests();__resetTurnStoreForTests();setChatContext(context);
  setChatState({...initialChatState(),sessionId:"A",connected:true});commands.length=0;
  setChatState({...getChatState(),draft:"",attachments:[]});
  const host=document.createElement("div");host.className="app-shell";document.body.appendChild(host);const root=createRoot(host);
  try {
    await act(async()=>{root.render(<><ChatComposer/><SetupProbe/></>);await pause();});
    const textarea=host.querySelector<HTMLTextAreaElement>("#composer-input")!;
    const click=(selector:string)=>act(async()=>{host.querySelector<HTMLButtonElement>(selector)!.click();await pause();});
    const action=(name:string)=>Array.from(document.querySelectorAll<HTMLButtonElement>(".composer-tools button")).find(button=>button.querySelector("span")?.textContent===name)!;
    const choose=(name:string)=>act(async()=>{action(name).click();await pause();});
    await input(textarea,"こんにちは");
    await act(async()=>key(textarea,"Enter",{isComposing:true}));
    assert.equal(commands.filter(command=>command.type==="chat").length,0,"IME confirmation must never send a message");
    assert.equal(getChatState().draft,"こんにちは");
    await act(async()=>key(textarea,"Enter",{shiftKey:true}));
    assert.equal(commands.filter(command=>command.type==="chat").length,0,"Shift+Enter is reserved for newlines");

    await input(textarea,"/");await act(async()=>key(textarea,"ArrowDown"));await act(async()=>key(textarea,"Enter"));
    assert.deepEqual([getChatState().goal.composing,getChatState().draft],[true,""],"Enter chooses the highlighted command without sending it");
    await act(async()=>key(textarea,"Backspace"));assert.equal(getChatState().goal.composing,false,"Backspace leaves an empty goal draft");
    assert.equal(commands.filter(command=>command.type==="chat").length,0);
    await act(async()=>key(textarea,"Escape"));
    assert.equal(host.querySelector("#composer-command-menu"),null);

    // D2: @ lists only this chat's browser tabs; choosing one mentions exactly what was shown.
    await act(async()=>{adoptBrowserTab("url:7f7e95a0-5be0-48ec-9f99-9bf5c0df360b","https://example.test/docs","A",true,"run-m");adoptBrowserTab("mention-b","https://other.test/","A",true);adoptBrowserTab("mention-foreign","https://example.test/foreign","B",true);});
    await input(textarea,"Compare @exam");
    const options=()=>Array.from(host.querySelectorAll<HTMLElement>('#composer-command-menu [role="option"]')).map(node=>node.textContent);
    assert.equal(host.querySelector("#composer-command-menu")!.getAttribute("aria-label"),"Browser tabs");
    assert.deepEqual(options(),["Browserhttps://example.test/docs"],"another chat's tabs are never offered");
    await act(async()=>key(textarea,"Enter"));
    assert.equal(getChatState().draft,"Compare ","choosing a tab removes the @ query and does not send");
    assert.deepEqual(getChatState().references,[{tabId:"url:7f7e95a0-5be0-48ec-9f99-9bf5c0df360b",title:"Browser",url:"https://example.test/docs"}]);
    assert.equal(getPreviewState().tabs.find(tab=>tab.id==="url:7f7e95a0-5be0-48ec-9f99-9bf5c0df360b")?.origin,undefined,"a mentioned agent tab is kept");
    await input(textarea,"Compare @");
    assert.deepEqual(options(),["Browserhttps://other.test/"],"a mentioned tab is not offered twice");
    await act(async()=>key(textarea,"Escape"));
    await input(textarea,"Compare these");
    await act(async()=>key(textarea,"Enter"));
    const mentioned=commands.filter(command=>command.type==="chat").at(-1)!;
    assert.deepEqual(mentioned.references,[{kind:"browser_tab",tab_id:"url:7f7e95a0-5be0-48ec-9f99-9bf5c0df360b",owner_chat_id:"A",title:"Browser",url:"https://example.test/docs"}]);
    assert.deepEqual(getChatState().references,[]);
    assert.deepEqual(getChatState().messages.at(-1)!.references,[{tabId:"url:7f7e95a0-5be0-48ec-9f99-9bf5c0df360b",title:"Browser",url:"https://example.test/docs"}],"the transcript bubble keeps the mention");
    const stored=parseMessage({role:"user",text:"",references:[{tab_id:"url:7f7e95a0-5be0-48ec-9f99-9bf5c0df360b",title:"Docs",url:"https://example.test/docs"}]})!;
    assert.deepEqual([stored.text,stored.references],["",[{tabId:"url:7f7e95a0-5be0-48ec-9f99-9bf5c0df360b",title:"Docs",url:"https://example.test/docs"}]],"history keeps mention-only rows and their chips");
    const live=parseMessage({role:"user",text:"Look",attachments:[{kind:"browser_tab",name:"Docs",tab_id:"url:7f7e95a0-5be0-48ec-9f99-9bf5c0df360b",title:"Docs",url:"https://example.test/docs"},{kind:"text",name:"notes.txt"}]})!;
    assert.deepEqual([live.attachments!.map(item=>item.name),live.references!.map(item=>item.tabId)],[["notes.txt"],["url:7f7e95a0-5be0-48ec-9f99-9bf5c0df360b"]],"live tab attachments become chips, not files");
    await act(async()=>ingestChat(parseChatWsMessage({type:"done",session_id:"A",text:"Compared"})));
    await act(async()=>{for(const id of ["url:7f7e95a0-5be0-48ec-9f99-9bf5c0df360b","mention-b","mention-foreign"])closePreview(id);setChatState({...getChatState(),messages:[],turnActive:false});});
    commands.length=0;


    // The compact, expanded and setup states share one draft. Opening setup must never send it.
    await input(textarea,"Keep this draft");
    textarea.setSelectionRange(2, 5);
    assert.equal(host.querySelector(".composer-expand,.composer-mention,.composer-slash,.composer-divider"),null);
    await click("#attach-button");await choose("Expand editor");
    assert.equal(host.querySelector("#composer")!.getAttribute("data-expanded"),"true");
    assert.equal(document.activeElement,textarea);
    assert.deepEqual([textarea.selectionStart,textarea.selectionEnd],[2,5]);
    await act(async()=>key(textarea,"Escape"));
    assert.equal(host.querySelector("#composer")!.getAttribute("data-expanded"),"false");
    await act(async()=>setModelSetup({canResume:true,open:false}));
    assert.match(host.querySelector("#composer-status")!.textContent!,/Choose a model to send/);
    assert.match(host.querySelector("#send-button")!.getAttribute("aria-label")!,/setup without sending/);
    await act(async()=>key(textarea,"Enter"));
    assert.ok(host.querySelector("[data-setup-open=true]"));
    await act(async()=>setModelSetup({open:false}));
    await click("#send-button");
    assert.ok(host.querySelector("[data-setup-open=true]"));
    await act(async()=>setModelSetup({canResume:false,open:false}));
    assert.equal(getChatState().draft,"Keep this draft");
    assert.equal(commands.some(row=>row.type==="chat"),false);

    await click("#attach-button");
    assert.equal(document.activeElement,action("Attach files"));
    await act(async()=>key(document.activeElement!,"ArrowUp"));
    assert.equal(document.activeElement,action("Open Peers"));
    await act(async()=>key(document.activeElement!,"Escape"));
    assert.equal(document.activeElement,host.querySelector("#attach-button"));
    assert.equal(document.querySelector(".composer-tools"),null);
    await click("#attach-button");
    await choose("Commands");
    assert.equal(document.activeElement,action("/goal"));
    await choose("/goal");
    assert.deepEqual([getChatState().goal.composing,getChatState().draft],[true,"Keep this draft"]);
    await click('[aria-label="Leave goal mode"]');

    const bridge=window.variant1Deck;
    let finishFolder:(value:string)=>void=()=>{};
    try {
      Object.assign(window,{variant1Deck:{...bridge,pickFolder:async()=>"/workspace/notes"}});
      await click("#attach-button");await choose("Attach folder");
      const folder=getChatState().attachments[0];
      assert.deepEqual([folder.name,folder.kind,folder.path,folder.mime],["notes","path","/workspace/notes","inode/directory"]);
      await click("#attach-button");await choose("Commands");await choose("/system-status");
      const status=commands.filter(row=>row.type==="chat").at(-1)!;
      assert.deepEqual([status.text,status.attachments],["/system-status",undefined]);
      assert.equal(getChatState().draft,"Keep this draft");
      assert.deepEqual(getChatState().attachments,[folder]);
      await act(async()=>ingestChat(parseChatWsMessage({type:"done",session_id:"A",text:"System status"})));
      await input(textarea,"/workspace/review.ts");
      await click("#attach-button");await choose("Commands");await choose("/system-status");
      const failed=commands.filter(row=>row.type==="chat").at(-1)!;
      assert.notEqual(failed.request_id,status.request_id);
      await act(async()=>ingestChat(parseChatWsMessage({...reject,client_id:getChatState().clientId,request_id:failed.request_id})));
      assert.equal(getChatState().draft,"/workspace/review.ts","a failed toolbar command preserves a path draft");
      assert.deepEqual(getChatState().attachments,[folder]);
      await input(textarea,"");
      await act(async()=>key(textarea,"Backspace"));
      assert.equal(getChatState().attachments.length,0,"empty Backspace removes the last chip");
      Object.assign(window,{variant1Deck:{...bridge,pickFolder:()=>new Promise<string>(resolve=>{finishFolder=resolve;})}});
      await click("#attach-button");await choose("Attach folder");
      await act(async()=>{activateChatState("B");setChatState({...getChatState(),connected:true});noteDisplayedSession("B");});
      await act(async()=>{finishFolder("/workspace/private");await pause();});
      assert.equal(getChatState().attachments.length,0,"a late folder cannot cross chats");
      await act(async()=>{activateChatState("A");noteDisplayedSession("A");});
    } finally {Object.assign(window,{variant1Deck:bridge});}

    setPeerContext(context);
    await act(async()=>setPeerConnection("connected"));
    await input(textarea,"Ask @dismiss");
    await act(async()=>key(textarea,"Escape"));
    await act(async()=>pause(155));
    assert.equal(commands.some(row=>row.type==="peers:list"),false,"Escape also dismisses a pending peer lookup");
    await input(textarea,"Ask @be");
    await act(async()=>pause(155));
    const query=commands.filter(row=>row.type==="peers:list").at(-1)!;
    assert.deepEqual([query.chat_id,query.query],["A","be"]);
    await act(async()=>ingestPeers({type:"peers:result",chat_id:"A",request_id:query.request_id,operation:"list",ok:true,
      result:{items:[{peer_id:"self",kind:"variant_chat",chat_id:"A",display_name:"Alpha",status:"idle"},
        {peer_id:"peer-b",kind:"variant_chat",chat_id:"B",display_name:"Beta",status:"busy"}]}}));
    assert.deepEqual(options(),["BetaPeer · peer-b"],"only peers other than this chat appear");
    await act(async()=>key(textarea,"Enter"));
    assert.equal(getChatState().draft,"Ask ");
    assert.ok(host.querySelector('[aria-label="Remove mention @Beta"]'));
    await act(async()=>key(textarea,"Enter"));
    const withPeer=commands.filter(row=>row.type==="chat").at(-1)!;
    assert.deepEqual([withPeer.text,withPeer.attachments],["Ask\n\n@Beta (peer-b)",undefined]);
    assert.equal(commands.some(row=>row.type==="peers:send" || row.type==="peers:inbox"),false,"mention is visible context, no direct send or inbox read");
    await act(async()=>ingestChat(parseChatWsMessage({...reject,client_id:getChatState().clientId,request_id:withPeer.request_id})));
    assert.equal(getChatState().draft.trim(),"Ask");
    assert.ok(host.querySelector('[aria-label="Remove mention @Beta"]'),"a rejected chat restores the removable peer");
    await click('[aria-label="Remove mention @Beta"]');
    await click("#attach-button");await choose("Mention a peer or tab");
    const search=document.querySelector<HTMLInputElement>('.composer-tools input')!;
    assert.equal(document.activeElement,search);
    await input(search,"be");
    await choose("Beta");
    assert.equal(getChatState().attachments[0]?.kind,"peer");
    assert.equal(document.activeElement,textarea);
    await click('[aria-label="Remove mention @Beta"]');
    await click("#attach-button");await choose("Open Peers");
    assert.ok(document.querySelector(".peer-dialog[open]"),"the mention picker still reaches the independent peer inbox");
    await act(async()=>document.querySelector<HTMLButtonElement>('[aria-label="Close peers"]')!.click());
    await act(async()=>{disposePeers();setChatState({...getChatState(),messages:[],turnActive:false});});
    commands.length=0;

    online=false;
    await act(async()=>setChatState({...getChatState(),connected:false,draft:"Offline draft"}));
    assert.equal(textarea.disabled,false,"drafts remain editable offline");
    assert.equal(host.querySelector<HTMLButtonElement>('[aria-label="Send message"]')!.disabled,true);
    await input(textarea,"Saved while offline");await act(async()=>key(textarea,"Enter"));
    assert.equal(getChatState().draft,"Saved while offline");
    assert.equal(commands.filter(command=>command.type==="chat").length,0);
    online=true;await act(async()=>setChatState({...getChatState(),connected:true}));
    const send=()=>host.querySelector<HTMLButtonElement>('[aria-label="Send message"]')!;
    const originalReader=globalThis.FileReader;
    let finishRead:()=>void=()=>{};
    class Reader {
      result:string|null=null;onload:(()=>void)|null=null;onerror:(()=>void)|null=null;
      readAsText(){finishRead=()=>{this.result="prepared contents";this.onload?.();};}
    }
    let preparation:Promise<void>;
    try{
      Object.assign(globalThis,{FileReader:Reader});
      await act(async()=>{preparation=addChatFiles([{name:"notes.txt",type:"text/plain",size:17} as File]);await pause();});
      assert.equal(send().disabled,true);assert.match(host.querySelector('.composer-preparation')!.textContent!,/Preparing 1 attachment/);
      assert.equal(submitUserInput({source:"voice",sessionId:"A",text:"voice while preparing"}),false,"automatic voice cannot invalidate a pending file read");
      await act(async()=>key(textarea,"Enter"));assert.equal(commands.filter(command=>command.type==="chat").length,0);
      await act(async()=>{finishRead();await preparation;});assert.equal(getChatState().attachments[0]?.text,"prepared contents");assert.equal(send().disabled,false);
      await act(async()=>host.querySelector<HTMLButtonElement>('[aria-label="Remove attachment notes.txt"]')!.click());
      assert.equal(getChatState().attachments.length,0);
      await act(async()=>{preparation=addChatFiles([{name:"cancelled.txt",type:"text/plain",size:17} as File]);await pause();invalidatePendingChatAttachments();finishRead();await preparation;});
      assert.equal(getChatState().attachments.length,0);assert.equal(getChatState().attachmentsPreparing,0);
      await click("#attach-button");await choose("Attach files");
      await act(async()=>{activateChatState("B");setChatState({...getChatState(),sessionId:"B",connected:true});noteDisplayedSession("B");});
      const picker=host.querySelector<HTMLInputElement>('input[type="file"]')!;
      Object.defineProperty(picker,"files",{configurable:true,value:[{name:"belongs-to-A.txt",type:"text/plain",size:17}]});
      await act(async()=>{picker.dispatchEvent(new Event("change",{bubbles:true}));await pause();});
      assert.equal(getChatState().attachments.length,0,"a picker opened in A cannot attach into B");
    }finally{Object.assign(globalThis,{FileReader:originalReader});}
    const textDrag=new Event("dragover",{bubbles:true,cancelable:true});
    Object.defineProperty(textDrag,"dataTransfer",{value:{types:["text/plain"]}});
    await act(async()=>textarea.dispatchEvent(textDrag));assert.equal(textDrag.defaultPrevented,false,"ordinary text dragging is not file upload");
    await act(async()=>{activateChatState("A");setChatState({...getChatState(),sessionId:"A",connected:true});noteDisplayedSession("A");});

    await act(async()=>ingestSessionContext({type:"chat:context",session_id:"A",route:"local",provider:"local",model:"C:/models/A/shared.gguf",status:"ready"}));
    await act(async()=>{host.querySelector<HTMLButtonElement>('#context-meter-button')!.click();await pause();});
    assert.ok(document.querySelector('[aria-label="Context budget"]')!.textContent!.includes("Unknown"));
    assert.equal(document.querySelector('#context-meter-button')!.textContent!.includes("0%"), false, "an unknown window cannot be presented as 0% used");
    await act(async()=>ingestSessionContext({type:"chat:context",session_id:"A",route:"local",provider:"local",model:"C:/models/A/shared.gguf",status:"ready",context_limit_tokens:32768,used_tokens:16000,output_reserve_tokens:16000}));
    const budgetRows=Array.from(document.querySelectorAll('[aria-label="Context budget"] > div')).map(row=>row.textContent);
    assert.ok(budgetRows[0]!.includes("Context window"));
    assert.ok(budgetRows[1]!.includes("Reply reserve"));
    assert.ok(budgetRows[2]!.includes("768"),"headroom subtracts reply reserve instead of calling it the model window");
    const meter = host.querySelector<HTMLButtonElement>("#context-meter-button")!;
    assert.equal(meter.textContent,"48.8%", "the summary can be computed from input and window counts");
    const snapshot = {type:"chat:context",session_id:"A",route:"local",provider:"local",model:"C:/models/A/shared.gguf",
      status:"ready",context_limit_tokens:128000,measurement:"provider_reported",used_tokens:62368,captured_at:100};
    await act(async()=>ingestSessionContext(snapshot));
    assert.equal(meter.textContent,"48.7%");
    assert.match(meter.title,/Last model input/);
    const refresh = () => {
      requestSessionContext("A");
      return commands.filter(item=>item.type==="chat:context").at(-1)!.request_id;
    };
    const first = refresh(), latest = refresh();
    assert.ok(first && latest && first !== latest);
    await act(async()=>{
      ingestSessionContext({...snapshot,request_id:first,used_tokens:30,captured_at:105});
      ingestSessionContext({...snapshot,used_tokens:10,captured_at:90});
      ingestSessionContext({...snapshot,status:"empty",used_tokens:0,captured_at:null});
    });
    assert.equal(meter.textContent,"48.7%", "empty and older refreshes preserve the last reading");
    assert.match(meter.title,/Last known input/);
    await act(async()=>ingestSessionContext({...snapshot,request_id:latest,used_tokens:4354,captured_at:110}));
    assert.equal(meter.textContent,"3.4%", "the next model request can legitimately be smaller");
    assert.equal(getContextForSession("A").availableTokens,123646);
    await act(async()=>ingestSessionContext({...snapshot,used_tokens:30,captured_at:120}));
    assert.equal(meter.textContent,"<0.1%");
    await act(async()=>ingestSessionContext({...snapshot,measurement:"estimated_projection",model:"C:/models/B/shared.gguf",captured_at:null}));
    assert.match(meter.title,/Projected input/);
    await act(async()=>ingestSessionContext({...snapshot,status:"empty",captured_at:null,used_tokens:0}));
    assert.equal(meter.textContent,"Context","switching models invalidates the previous measurement");
    await act(async()=>{host.querySelector<HTMLButtonElement>('#context-meter-button')!.click();await pause();});
    await act(async()=>{host.querySelector<HTMLButtonElement>('#model-button')!.click();await pause();});
    const catalog=commands.filter(command=>command.type==="model:options").at(-1)!;
    await act(async()=>{ingestSessionContext({type:"model:options",session_id:"A",request_id:catalog.request_id,providers:[{id:"local",mode:"local",name:"Local models",models:[
      {id:"C:/models/A/shared.gguf",label:"First model",reasoning_efforts:["low","high"]},
      {id:"C:/models/B/shared.gguf",label:"Second model",reasoning_efforts:["low","high"]},
      {id:"unavailable",label:"Unavailable",selectable:false,reasoning_efforts:["low"]},
      {id:"/models/chat.gguf",label:"Lowercase model"},
      {id:"/models/Chat.gguf",label:"Uppercase model"},
    ]}]});await pause();});
    assert.equal(document.querySelectorAll('[data-model-option][aria-pressed="true"]').length,1,"same basename cannot select two distinct local models");
    const setPickerPath = async (model: string) => act(async () => {
      ingestSessionContext({type:"chat:context",session_id:"A",route:"local",provider:"local",model,status:"ready"});
    });
    await setPickerPath("/models/Chat.gguf");
    const currentOption = () => document.querySelector<HTMLButtonElement>('[data-model-option][aria-pressed="true"]')!;
    assert.equal(currentOption().dataset.modelOption, "/models/Chat.gguf");
    assert.equal(currentOption().disabled, false, "a selected GGUF can be reloaded");
    await setPickerPath("c:\\MODELS\\a\\shared.gguf");
    assert.equal(currentOption().dataset.modelOption, "C:/models/A/shared.gguf");
    await act(async()=>document.querySelector<HTMLButtonElement>('[data-filter="favorites"]')!.click());
    assert.equal(document.querySelectorAll('[data-model-option]').length,0,"a fresh favorites filter is empty");
    await act(async()=>document.querySelector<HTMLButtonElement>('[data-filter="provider:local:local"]')!.click());
    assert.equal(document.querySelectorAll('[data-model-option]').length,5,"provider filter shows all five local models");
    assert.equal(document.querySelector<HTMLButtonElement>('[aria-label="Unavailable options"]')!.disabled,true);
    await act(async()=>document.querySelectorAll<HTMLButtonElement>('[data-model-option]')[1].dispatchEvent(new MouseEvent("mouseover",{bubbles:true})));
    assert.equal(document.querySelector('.model-picker__effort-menu'),null,"hover does not activate reasoning menus");
    await act(async()=>document.querySelectorAll<HTMLButtonElement>('[data-model-option]')[1].click());
    const setting=commands.filter(command=>command.type==="mode:set").at(-1)!;
    assert.ok(setting.request_id);assert.equal(setting.id,"A");assert.equal(send().disabled,true);
    assert.equal(setMutationWriteEnabled(true,"A"),false,"an already-rendered Mutation handler cannot race a pending model change");
    await act(async()=>ingestSessionContext({type:"session:settings:ack",session_id:"B",request_id:setting.request_id,operation:"mode:set",status:"applied"}));
    assert.equal(send().disabled,true,"a different chat cannot settle the model change");
    await act(async()=>ingestSessionContext({type:"session:settings:ack",session_id:"A",request_id:setting.request_id,operation:"mode:set",status:"applied",route:{mode:"local",provider:"local",model:"C:/models/B/shared.gguf"}}));
    assert.equal(send().disabled,false);assert.equal(getContextForSession("A").model,"C:/models/B/shared.gguf");
    await act(async()=>ingestSessionContext({type:"model:options",session_id:"A",request_id:catalog.request_id,providers:[]}));
    assert.equal(getContextForSession("A").modelProviders.length,1,"a late old catalog cannot overwrite the accepted list");

    await act(async()=>changeSessionSettings("A",{type:"reasoning:effort:set",effort:"high"},"High reasoning"));
    await act(async()=>{setSessionContextConnection("offline");setSessionContextConnection("connected");});
    const check=commands.filter(command=>command.type==="session:settings:get").at(-1)!;
    assert.ok(check.request_id);assert.equal(send().disabled,true);
    await act(async()=>ingestSessionContext({type:"session:settings:snapshot",session_id:"A",request_id:check.request_id,pending:true}));
    assert.equal(send().disabled,true,"pending backend application keeps the composer gated after reconnect");
    await act(async()=>pause(1050));const settledCheck=commands.filter(command=>command.type==="session:settings:get").at(-1)!;
    assert.notEqual(settledCheck.request_id,check.request_id);
    await act(async()=>ingestSessionContext({type:"session:settings:snapshot",session_id:"A",request_id:settledCheck.request_id,pending:false,route:{mode:"local",provider:"local",model:"C:/models/B/shared.gguf",reasoning_effort:"high"}}));
    assert.equal(send().disabled,false);assert.equal(getContextForSession("A").reasoningEffort,"high");

    const missing="meituan/longcat-2.5-preview:free", free="qwen/qwen4-max:free", paid="qwen/qwen4-max", binary="tencent/hy4-flash:free";
    const savedText=host.querySelector("textarea")!.value;
    await act(async()=>ingestSessionContext({type:"chat:context",session_id:"A",route:"cloud",provider:"example",model:"x",model_configured:false}));
    assert.ok(send().disabled);assert.match(host.textContent!,/Connect example in Settings/);
    assert.equal(host.querySelector("textarea")!.value,savedText);
    await act(async()=>ingestSessionContext({type:"chat:context",session_id:"A",route:"local",provider:"local",model:"C:/models/B/shared.gguf",model_configured:false}));
    assert.equal(send().disabled,false,"a cold local engine can start on demand");
    const nousRows=[{id:missing,selectable:false,detail:"Older detail",disabled_reason:"Saved model absent from the live catalog."},
      {id:free,reasoning_efforts:["xhigh","high","low","none"],default_reasoning_effort:"high"},
      {id:paid,reasoning_efforts:["low"]},{id:binary,reasoning_toggle:true,reasoning_default_enabled:true},
      {id:"stepfun/step-3.7-flash:free",reasoning_mandatory:true,reasoning_efforts:["high","medium","low"]}];
    const openNous=async()=>{
      await act(async()=>host.querySelector<HTMLButtonElement>("#model-button")!.click());
      const request=commands.filter(item=>item.type==="model:options").at(-1)!;
      await act(async()=>ingestSessionContext({type:"model:options",session_id:"A",request_id:request.request_id,
        providers:[{id:"hermes",name:"Nous Portal",mode:"cloud",models:nousRows}]}));
      const more=document.querySelector<HTMLButtonElement>(".model-picker__more");
      if(more)await act(async()=>more.click());
    };
    const openEfforts=async(id:string)=>act(async()=>document.querySelector<HTMLButtonElement>(`[aria-label="${id} options"]`)!.click());
    const choices=()=>[...document.querySelectorAll<HTMLButtonElement>(".model-picker__effort-menu button")];
    const ack=async(command:Record<string,unknown>,route:Record<string,unknown>)=>act(async()=>ingestSessionContext({
      type:"session:settings:ack",session_id:"A",request_id:command.request_id,operation:command.type,status:"applied",route:{mode:"cloud",provider:"hermes",...route}}));
    await act(async()=>ingestSessionContext({type:"chat:context",session_id:"A",route:"cloud",provider:"hermes",model:missing,reasoning_effort:"max",status:"ready"}));
    await openNous();
    assert.equal(document.querySelector<HTMLButtonElement>(`[data-model-option="${missing}"]`)!.disabled,true);
    assert.match(host.querySelector("#model-button")!.textContent!,/Unavailable/);
    assert.match(host.textContent!,/Saved model absent from the live catalog/);
    assert.equal(send().disabled,true,"a confirmed missing saved model requires a deliberate choice");
    await openEfforts(free);
    assert.deepEqual(choices().map(b=>b.textContent),["XHigh","High","Low","None"]);
    assert.match(document.querySelector(".model-picker__effort-menu")!.textContent!,/Default High/);
    await act(async()=>choices().find(b=>b.textContent==="None")!.click());
    const selectFree=commands.filter(row=>row.type==="mode:set").at(-1)!;
    assert.deepEqual([selectFree.model,selectFree.reasoning_effort,selectFree.reasoning_enabled],[free,"none",undefined]);
    await ack(selectFree,{model:free,reasoning_effort:"none"});
    assert.equal(send().disabled,false);assert.match(host.querySelector("#model-button")!.textContent!,/None/);
    await openNous();await openEfforts(paid);
    assert.deepEqual(choices().map(b=>b.textContent),["Low"],"the priced variant has its own exact capabilities");
    await openEfforts(binary);assert.deepEqual(choices().map(b=>b.textContent),["On","Off"]);
    await act(async()=>choices().find(b=>b.textContent==="Off")!.click());
    const selectBinary=commands.filter(row=>row.type==="mode:set").at(-1)!;
    assert.deepEqual([selectBinary.model,selectBinary.reasoning_enabled,selectBinary.reasoning_effort],[binary,false,undefined]);
    await ack(selectBinary,{model:binary,reasoning_enabled:false});
    assert.match(host.querySelector("#model-button")!.textContent!,/Reasoning off/);
    await openNous();await openEfforts("stepfun/step-3.7-flash:free");
    assert.deepEqual(choices().map(b=>b.textContent),["High","Medium","Low"]);
    await act(async()=>document.querySelector<HTMLButtonElement>(`[data-model-option="${free}"]`)!.click());
    const plain=commands.filter(row=>row.type==="mode:set").at(-1)!;
    assert.deepEqual([plain.model,plain.reasoning_effort,plain.reasoning_enabled],[free,undefined,undefined],"plain selection inherits the new model default");
    await ack(plain,{model:free,reasoning_effort:"high"});
    assert.match(host.querySelector("#model-button")!.textContent!,/High/);

    setPlatformContext(context);
    await checkCatalog(host, commands, free, savedText);

    await act(async()=>{setChatDelivery("follow_up");activateChatState("B");setChatState({...getChatState(),connected:true});noteDisplayedSession("B");});
    assert.equal(getChatState().deliveryMode,"steer","delivery choice does not leak between chats");
    retainChatDraft("A","Retained voice text","A");
    assert.equal(getChatState().draft,"","retaining speech in A cannot mutate B");assert.match(getCachedChatState("A")!.draft,/Saved while offline\n\nRetained voice text/);
    await act(async()=>{activateChatState("A");setChatState({...getChatState(),connected:true,turnActive:true});noteDisplayedSession("A");turnController.begin({sessionId:"A",clientId:getChatState().clientId,admissionId:"run-A",runId:"task-A"});});
    await act(async()=>ingestChat(parseChatWsMessage({type:"chat:queue_snapshot",schema:"variant1.input-queue.v1",session_id:"A",revision:1,
      items:[{ticket_id:"ticket",chat_id:"A",text:"Run the checks",delivery:"follow_up",state:"queued",client_id:"client",source:"chat",created_at:"1",updated_at:"1"}]})));
    assert.equal(host.querySelectorAll('[data-section="queue"]').length,1);
    await click('.composer-queued [data-section="queue"]');
    assert.match(host.querySelector(".activity-overlay[open]")!.textContent!,/Run the checks/);
    await click('.activity-overlay[open] [data-queue-ticket="ticket"] button');
    const removal=commands.filter(row=>row.type==="chat:queue:remove").at(-1)!;
    assert.deepEqual([removal.ticket_id,removal.expected_revision],["ticket",1]);
    await click(".activity-overlay__close");
    await act(async()=>ingestChat(parseChatWsMessage({type:"chat:queue_result",operation:"remove",session_id:"A",request_id:removal.request_id,
      accepted:true,queue:{type:"chat:queue_snapshot",schema:"variant1.input-queue.v1",session_id:"A",revision:2,items:[]}})));
    assert.equal(host.querySelector('[data-section="queue"]'),null);
    const lastChat=()=>commands.filter(command=>command.type==="chat").at(-1)!;
    await act(async()=>setChatDelivery("steer","A"));
    await input(textarea,"ordinary enter");await act(async()=>key(textarea,"Enter"));
    assert.equal(lastChat().delivery,"steer");
    await input(textarea,"ordinary steer button");await act(async()=>host.querySelector<HTMLButtonElement>('[aria-label="Send steering message"]')!.click());
    await act(async()=>submitUserInput({source:"voice",sessionId:"A",text:"ordinary voice steer"}));
    await act(async()=>setChatDelivery("follow_up","A"));
    await input(textarea,"queue normally");await act(async()=>key(textarea,"Enter"));
    assert.equal(lastChat().delivery,"follow_up");
    assert.equal(commands.filter(command=>command.type==="cancel").length,0,"Enter, Steer, voice and Queue never invoke cancellation");
    const pauseButton=()=>host.querySelector<HTMLButtonElement>('[aria-label="Pause task"]');
    const resumeButton=()=>host.querySelector<HTMLButtonElement>('[aria-label="Resume task"]');
    const stopButton=()=>host.querySelector<HTMLButtonElement>('[aria-label="Stop response"]');
    const pauseEvent=(values:Record<string,unknown>)=>ingestChat(parseChatWsMessage({type:"chat:pause_state",session_id:"A",admission_id:"run-A",run_id:"task-A",accepted:true,...values}));
    assert.ok(pauseButton());assert.equal(stopButton(),null,"running task exposes Pause, not Stop");
    await input(textarea,"draft survives pause");const queueBefore=getChatState().pendingActiveInputs.length;
    await act(async()=>{pauseButton()!.click();pauseButton()!.click();});
    const sentPause=commands.filter(command=>command.type==="chat:pause").at(-1)!;
    assert.equal(commands.filter(command=>command.type==="chat:pause").length,1);
    assert.equal(sentPause.session_id,"A");assert.equal(sentPause.admission_id,"run-A");assert.equal(sentPause.run_id,"task-A");assert.ok(sentPause.request_id);
    assert.equal(getChatState().draft,"draft survives pause");assert.equal(getChatState().pendingActiveInputs.length,queueBefore);
    assert.equal(resumeButton(),null);assert.equal(stopButton(),null);assert.equal(pauseButton()!.disabled,true);
    await act(async()=>pauseEvent({pause_revision:1,state:"pausing",request_id:sentPause.request_id}));
    assert.match(host.textContent!,/Pausing after current step/);assert.equal(stopButton(),null);
    for(const wrong of [{session_id:"B"},{admission_id:"old"},{run_id:"old"}]) {
      await act(async()=>pauseEvent({pause_revision:99,state:"paused",...wrong}));assert.equal(resumeButton(),null);
    }
    await act(async()=>pauseEvent({pause_revision:1,state:"paused"}));assert.equal(resumeButton(),null,"equal revision cannot change state");
    for(const invalid of [{pause_revision:-1},{pause_revision:"2"},{pause_revision:NaN},{state:"unknown"}]) {
      await act(async()=>pauseEvent({pause_revision:2,state:"paused",...invalid}));assert.equal(resumeButton(),null,"malformed authority cannot claim paused");
    }
    await act(async()=>pauseEvent({pause_revision:2,state:"paused"}));assert.ok(resumeButton());assert.ok(stopButton());
    await act(async()=>setChatDelivery("steer","A"));await act(async()=>key(textarea,"Enter"));
    assert.equal(lastChat().text,"draft survives pause");assert.equal(lastChat().delivery,"steer");
    assert.equal(commands.filter(command=>command.type==="chat:resume").length,0,"sending while paused cannot resume the run");
    assert.equal(getChatState().pendingActiveInputs.length,queueBefore+1);
    assert.equal(commands.filter(command=>command.type==="cancel").length,0);
    await act(async()=>{resumeButton()!.click();resumeButton()!.click();});
    const firstResume=commands.filter(command=>command.type==="chat:resume").at(-1)!;
    assert.equal(commands.filter(command=>command.type==="chat:resume").length,1);assert.equal(resumeButton()!.disabled,true);
    assert.equal(firstResume.admission_id,sentPause.admission_id);assert.equal(firstResume.run_id,sentPause.run_id);
    await act(async()=>pauseEvent({pause_revision:2,state:"paused",accepted:false,request_id:"unrelated",error:"no"}));assert.equal(resumeButton()!.disabled,true);
    await act(async()=>pauseEvent({pause_revision:2,state:"paused",accepted:false,request_id:firstResume.request_id,error:"try again"}));assert.equal(resumeButton()!.disabled,false);
    await act(async()=>resumeButton()!.click());const secondResume=commands.filter(command=>command.type==="chat:resume").at(-1)!;
    await act(async()=>pauseEvent({pause_revision:2,state:"paused",accepted:false,request_id:firstResume.request_id}));assert.equal(resumeButton()!.disabled,true,"old rejection cannot settle a newer request");
    await act(async()=>pauseEvent({pause_revision:3,state:"running",request_id:secondResume.request_id}));assert.ok(pauseButton());assert.equal(stopButton(),null);
    await act(async()=>pauseEvent({pause_revision:2,state:"paused"}));assert.equal(resumeButton(),null,"stale paused broadcast ignored");
    await act(async()=>applyRuntimeSnapshot("A",{busy:true,active_admission_id:"run-A",active_run_id:"task-A",pause_state:"paused",pause_revision:2}));assert.equal(resumeButton(),null,"runtime snapshot cannot regress revision");
    await act(async()=>applyRuntimeSnapshot("A",{busy:true,active_admission_id:"old",active_run_id:"old",pause_state:"paused",pause_revision:99}));assert.equal(resumeButton(),null,"foreign runtime owner cannot rebind active task");
    await act(async()=>applyRuntimeSnapshot("A",{busy:true,active_admission_id:"run-A",active_run_id:"task-A",pause_state:"paused",pause_revision:4}));assert.ok(resumeButton());
    await act(async()=>applyRuntimeSnapshot("A",{busy:false,pause_state:"idle",pause_revision:99}));assert.ok(resumeButton(),"unscoped idle snapshot cannot end an acknowledged paused run");
    resetWireStatus("chat");online=false;await act(async()=>setChatConnection("offline"));assert.equal(getChatState().pause?.synced,false);assert.equal(requestChatPause("resume","A"),false);
    online=true;await act(async()=>{setChatConnection("connected");await pause(230);});
    assert.equal(commands.filter(command=>command.type==="chat:runtime:get").at(-1)!.id,"A");assert.equal(pauseButton()!.disabled,true,"reconnect waits for authority");
    await act(async()=>applyRuntimeSnapshot("A",{busy:true,active_admission_id:"run-A",active_run_id:"task-A",pause_state:"paused",pause_revision:4}));assert.equal(resumeButton()!.disabled,false);
    await act(async()=>{activateChatState("B");setChatState({...getChatState(),connected:true});noteDisplayedSession("B");});
    await act(async()=>pauseEvent({pause_revision:5,state:"running"}));assert.equal(getChatState().pause,null,"offscreen A state cannot affect B");assert.equal(getCachedChatState("A")!.pause?.state,"running");
    await act(async()=>{activateChatState("A");noteDisplayedSession("A");pauseEvent({pause_revision:6,state:"paused"});});
    assert.ok(resumeButton());assert.ok(stopButton());
    await act(async()=>setChatState({...getChatState(),runtime:{...getChatState().runtime!,activeAdmissionId:"stale-runtime-admission",activeRunId:"stale-runtime-run"}}));
    assert.equal(turnController.snapshot().admissionId,"run-A");
    assert.equal(getChatState().pause?.admissionId,"run-A");
    assert.ok(stopButton(),"acknowledged paused authority still exposes Stop with a stale runtime cache");
    await act(async()=>{host.querySelector<HTMLButtonElement>('[aria-label="Stop response"]')!.click();host.querySelector<HTMLButtonElement>('[aria-label="Stop response"]')!.click();});
    assert.equal(commands.filter(command=>command.type==="cancel").length,1);
    assert.equal(commands.filter(command=>command.type==="cancel")[0].admission_id,"run-A");
    assert.equal(commands.filter(command=>command.type==="cancel")[0].run_id,"task-A","Stop uses current turn fences, not stale runtime metadata");
    assert.equal(submitUserInput({source:"voice",text:"blocked",sessionId:"A"}),false);
    await act(async()=>ingestChat(parseChatWsMessage({type:"cancelling",session_id:"A",admission_id:"run-A",accepted:false,error:"stale_run"})));
    assert.equal(host.querySelector<HTMLButtonElement>('[aria-label="Stop response"]')!.disabled,false,"rejected cancellation permits a fresh Stop");
    await act(async()=>ingestChat(parseChatWsMessage({type:"done",session_id:"A",admission_id:"run-A",run_id:"task-A",text:"Complete"})));
    assert.equal(getChatState().pause,null);assert.equal(pauseButton(),null);assert.equal(resumeButton(),null);
    await act(async()=>pauseEvent({pause_revision:999,state:"paused"}));assert.equal(getChatState().pause,null,"late paused event cannot revive a completed run");
    await act(async()=>{turnController.begin({sessionId:"A",clientId:getChatState().clientId,admissionId:"missed-old",runId:"missed-old-run"});setChatState({...getChatState(),turnActive:true});setChatConnection("offline");});
    await act(async()=>applyRuntimeSnapshot("A",{busy:true,active_admission_id:"reattached-new",active_run_id:"reattached-run",pause_state:"paused",pause_revision:1}));
    assert.equal(getChatState().pause?.admissionId,"reattached-new","reconnect snapshot can discover a newer admission after missed lifecycle events");
    await act(async()=>resumeButton()!.click());
    assert.equal(commands.filter(command=>command.type==="chat:resume").at(-1)!.admission_id,"reattached-new");
    await act(async()=>pauseEvent({pause_revision:1000,state:"running"}));assert.equal(getChatState().pause?.state,"paused","old admission cannot overwrite reattached authority");
    console.log("Composer tools passed for expansion, resumable setup, menus, folders, peer context, command drafts and live queue actions");
    console.log("Composer: IME confirmation, newline semantics, keyboard command selection, and editable offline drafts passed");
    console.log("Composer mentions: @ lists this chat's tabs, choosing keeps the tab and strips the query, and the send carries the exact title/URL reference passed");
    console.log("Composer: attachment preparation/cancellation, picker ownership, model identity/ack/reconnect fences, per-chat delivery, retained speech and Stop deduplication passed");
    console.log("Composer steering: ordinary Enter, Steer, voice and Queue never cancel; existing scoped Stop remains separate and deduplicated");
    console.log("Composer pause: boundary-only acknowledgement, Pause/Resume/paused-only Stop, queue/draft preservation, revision/scope/request guards, same-run resume, reconnect snapshots and session isolation passed");
  } finally {
    await act(async()=>root.unmount());disposePeers();setModelSetup({canResume:false,open:false});host.remove();resetWireStatus("chat");__resetChatStoreForTests();__resetSessionStoreForTests();__resetTurnStoreForTests();__resetSessionContextStoreForTests();
  }
}

async function checkCatalog(host: Element, commands: Array<Record<string,unknown>>, active: string, draft: string) {
  const button = (selector: string) => document.querySelector<HTMLButtonElement>(selector)!;
  const click = (selector: string) => act(async () => {
    const node = button(selector);
    assert.ok(node, "Expected " + selector);
    node.click();
  });
  const search = () => document.querySelector<HTMLInputElement>('[aria-label="Search models"]')!;
  const rows = () => [...document.querySelectorAll<HTMLButtonElement>('[data-model-option]')];
  const close = () => act(async () => { key(search(), "Escape"); });
  const id = "kimi-k3.1-pro";
  const go = {mode:"cloud",provider:"opencode-go",model:id};
  const defaults = {mode:"cloud",provider:"hermes",model:active};
  const goButton = '[data-provider="opencode-go"][data-model-option="kimi-k3.1-pro"]';
  const respondWithCatalog = async (route = defaults, guarded = false) => {
    const request = commands.filter(cmd => cmd.type === "model:options").at(-1)!;
    await act(async () => ingestSessionContext({type:"model:options",session_id:"A",request_id:request.request_id,
      default:route,default_source:route === defaults ? "fallback" : "configured",
      local_default_guard:guarded,
      local_model:route.mode === "local" ? route.model : "/loaded.gguf",providers:[
        {id:"hermes",name:"Nous Portal",mode:"cloud",models:[{id:active,reasoning_efforts:["low","high"]},
          ...Array.from({length:350},(_,i)=>({id:"model-"+i}))]},
        {id:"openrouter",name:"OpenRouter",mode:"cloud",models:[{id,reasoning_toggle:true},
          ...Array.from({length:350},(_,i)=>({id:"route-"+i}))]},
        {id:"opencode-go",name:"OpenCode Go",mode:"cloud",models:[
          {id,label:"Kimi K3.1 Pro",reasoning_efforts:["low","high","max"],default_reasoning_effort:"max"},
          {id:"managed",reasoning_supported:true},{id:"mandatory",reasoning_mandatory:true,reasoning_efforts:["off","high"]},
          {id:"no-reasoning",reasoning_supported:false,reasoning_efforts:["low"]},{id:"disable",selectable:false}]},
        {id:"local",name:"Local",mode:"local",models:["/loaded.gguf","/other.gguf"]},
      ]}));
  };
  const open = async () => {
    await click("#model-button");
    await respondWithCatalog();
  };
  await open();
  assert.ok(rows().length > 5 && rows().length <= 40,"bound initial DOM across 709 choices");
  assert.equal(rows()[0].dataset.modelOption,active);
  assert.match(button(".model-picker__default").textContent!,/Nous Portal.*Auto/);
  await click(".model-picker__more");
  assert.equal(rows().length,80);
  await input(search(),"Go Kimi 3.1");
  assert.equal(rows().length,1);
  assert.equal(rows()[0],button(goButton));
  assert.equal(rows()[0].title,id,"the full ID is available for truncated rows");
  await click(".model-picker__favorite");
  await click(".model-picker__options-trigger");
  assert.deepEqual([...document.querySelectorAll(".model-picker__effort-menu button")].map(node=>node.textContent),["Low","High","Max"]);
  await close();
  await open();
  await click('[data-filter="favorites"]');
  assert.equal(rows().length,1,"same ID on OpenRouter does not inherit this star");
  assert.equal(rows()[0].dataset.provider,"opencode-go");
  await click('[data-filter="recent"]');
  assert.equal(rows()[0].dataset.modelOption,active,"confirmed switches are recent");
  assert.equal(rows().some(row=>row.dataset.provider==="opencode-go"),false,"a favorite is not an applied switch");
  await click('[data-filter="provider:cloud:opencode-go"]');
  assert.equal(rows().length,5);
  assert.equal(button(".model-picker__managed").textContent,"Managed");
  assert.equal(button('[data-model-option="no-reasoning"]').parentElement!.querySelector(".model-picker__options-trigger"),null);
  assert.equal(button('[data-model-option="disable"]').disabled,true);
  await click('[aria-label="mandatory options"]');
  assert.equal(button(".model-picker__effort-menu").textContent!.includes("Off"),false);
  await click(".model-picker__default button");
  await close();
  await open();
  assert.equal(button(".model-picker__default").dataset.editing,"false","Escape abandons editing the global setting");
  await click(".model-picker__default button");
  await click('[data-filter="provider:local:local"]');
  assert.equal(button('[data-model-option="/other.gguf"]').disabled,true);
  assert.equal(button('[data-model-option="/loaded.gguf"]').disabled,false);
  await click('[data-filter="all"]');
  await input(search(),"opencode kimi");
  await act(async () => {key(search(),"Enter");});
  const lastDefault = () => commands.filter(cmd=>cmd.type==="mode:set" && cmd.scope==="default").at(-1)!;
  const save = lastDefault();
  assert.deepEqual([save.provider,save.model,save.id,save.mode],[go.provider,id,undefined,"cloud"]);
  assert.ok(save.request_id);
  assert.ok(button(goButton).disabled);
  await act(async()=>platformMessage({type:"mode:ack",status:"applied",request_id:"wrong",route:go}));
  assert.ok(button(goButton).disabled);
  await act(async()=>platformMessage({type:"mode:ack",status:"rejected",request_id:save.request_id,error:"Provider disconnected"}));
  assert.match(button(".model-picker__error").textContent!,/Provider disconnected/);
  await click(goButton);
  const retry = lastDefault();
  assert.notEqual(retry.request_id,save.request_id);
  await act(async()=>platformMessage({type:"mode:ack",status:"applied",request_id:retry.request_id,route:go}));
  assert.match(button(".model-picker__default").textContent!,/OpenCode Go.*Kimi K3.1 Pro/);
  assert.equal(getContextForSession("A").model,active);
  assert.equal(getContextForSession("A").settingsPending,null);
  assert.equal(host.querySelector("textarea")!.value,draft);
  await input(search(),"route 349");
  await act(async () => {key(search(),"ArrowDown");});
  assert.equal(document.activeElement, rows()[0]);
  assert.equal(rows()[0].dataset.modelOption,"route-349","search can reach the last unmounted choice");
  await click(".model-picker__default button");
  await click('[data-filter="provider:local:local"]');
  await click('[data-model-option="/loaded.gguf"]');
  const local = lastDefault();
  assert.equal(local.mode,"local");
  assert.equal(local.expected_local_model,undefined);
  assert.equal(local.model,undefined,"a default never requests loading a different local file");
  await act(async()=>setSessionContextConnection("offline"));
  await act(async()=>setSessionContextConnection("connected"));
  assert.ok(commands.some(cmd=>cmd.type==="config:get"));
  const optionsCount = () => commands.filter(cmd=>cmd.type==="model:options").length;
  const beforeCheck = optionsCount();
  await act(async()=>platformMessage({type:"config",mode:"local",cloud_model:id}));
  assert.equal(optionsCount(), beforeCheck+1);
  assert.equal(getContextForSession("A").newChatModel?.model,"","a mode alone cannot verify a filename");
  const localRoute = {mode:"local",provider:"local",model:"/other.gguf"};
  await respondWithCatalog(localRoute,true);
  assert.equal(getContextForSession("A").newChatModel?.model,"/other.gguf");
  await click(".model-picker__default button");
  await click('[data-filter="provider:local:local"]');
  await click('[data-model-option="/other.gguf"]');
  assert.equal(lastDefault().expected_local_model,"/other.gguf");
  assert.equal(lastDefault().model,undefined);
  const changed = {...localRoute,model:"/loaded.gguf"};
  await act(async()=>platformMessage({type:"mode:ack",status:"applied",request_id:lastDefault().request_id,route:changed}));
  assert.equal(getContextForSession("A").newChatModel?.model,"/other.gguf","a different file is not confirmation");
  assert.equal(optionsCount(), beforeCheck+2);
  await respondWithCatalog(changed,true);
  assert.equal(getContextForSession("A").newChatModel?.model,"/loaded.gguf");
  await click('[data-model-option="/loaded.gguf"]');
  const staleSave=lastDefault();
  assert.equal(staleSave.expected_local_model,"/loaded.gguf");
  await act(async()=>platformMessage({type:"mode:ack",status:"rejected",request_id:staleSave.request_id,code:"local_model_changed",error:"Refresh model list"}));
  assert.equal(optionsCount(), beforeCheck+3);
  assert.equal(lastDefault(),staleSave,"reloading must not retry the save");
  await respondWithCatalog(changed,true);
  await click('[data-model-option="/loaded.gguf"]');
  await act(async()=>platformMessage({type:"mode:ack",status:"applied",request_id:lastDefault().request_id,route:changed}));
  assert.equal(button(".model-picker__default").dataset.editing,"false");
  assert.equal(getContextForSession("A").model,active,"reconciling a lost ack keeps the existing chat pinned");
  await input(search(),"Go kimi");
  await click(".model-picker__options-trigger");
  await click(".model-picker__effort-menu button");
  const switchToGo = commands.filter(cmd=>cmd.type==="mode:set").at(-1)!;
  assert.deepEqual([switchToGo.scope,switchToGo.id,switchToGo.provider,switchToGo.model,switchToGo.reasoning_effort],
    ["session","A","opencode-go",id,"low"]);
  await act(async()=>ingestSessionContext({type:"session:settings:ack",session_id:"A",operation:"mode:set",
    request_id:switchToGo.request_id,status:"applied",route:{...go,reasoning_effort:"low"}}));
  assert.match(button("#model-button").textContent!,/Low/);
  await open();
  await click(".model-picker__options-trigger");
  await click(".model-picker__effort-menu button:last-child");
  const level = commands.filter(cmd=>cmd.type==="reasoning:effort:set").at(-1)!;
  assert.deepEqual([level.id,level.effort],["A","max"]);
  await act(async()=>ingestSessionContext({type:"session:settings:ack",session_id:"A",operation:level.type,
    request_id:level.request_id,status:"applied",route:{...go,reasoning_effort:"max"}}));
  assert.match(button("#model-button").textContent!,/Max/);
  await open();
  await close();
  console.log("Large model catalog, exact stars and recent switches, keyboard search, model-specific reasoning and independently acknowledged defaults passed");
}
