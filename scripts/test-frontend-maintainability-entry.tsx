import assert from "node:assert/strict";
import {act} from "react";
import {createRoot} from "react-dom/client";
import {OverviewDestination} from "../frontend/main-deck/src/OverviewDestination";
import {selectOverviewTab} from "../frontend/main-deck/src/overview/overviewTabStore";
import * as overview from "../frontend/main-deck/src/overviewStore";
import {nextCalendarTime} from "../frontend/main-deck/src/automationSchedule";
import {runHealthCheck,setAboutContext,setAboutConnection} from "../frontend/main-deck/src/aboutStore";
import {AutomationsDestination} from "../frontend/main-deck/src/AutomationsDestination";
import * as automation from "../frontend/main-deck/src/automationStore";
import {VoiceSettings} from "../frontend/main-deck/src/VoiceSettings";
import {setGeneralConnection,setGeneralContext, ingestGeneral} from "../frontend/main-deck/src/generalStore";
import {CustomEndpointsPanel,LocalRuntimePanel} from "../frontend/main-deck/src/ProviderCenter";
import {setContext, setPlatformConnection, ingest, send as platformSend} from "../frontend/main-deck/src/store";
import {MessagingSettings} from "../frontend/main-deck/src/MessagingSettings";
import {AgentToolsSettings} from "../frontend/main-deck/src/AgentToolsSettings";
import {ingestAgentTools,setAgentToolsConnection,setAgentToolsContext} from "../frontend/main-deck/src/agentToolsStore";
import {PreviewPane} from "../frontend/main-deck/src/workbench/PreviewPane";
import {openBrowser, getPreviewState, closePreview} from "../frontend/main-deck/src/workbench/previewStore";
import {SurfaceDocumentContext} from "../frontend/main-deck/src/ui/SurfaceDocument";
import {watchPath} from "../frontend/main-deck/src/workbench/watchPath";
import {getToastState, notifyToast} from "../frontend/main-deck/src/state/toastStore";
import type {RuntimeApi} from "../frontend/main-deck/src/types";

const sent: Array<Record<string, unknown>> = [];
const notices: string[] = [];
const roots: ReturnType<typeof createRoot>[] = [];
function mount(host: HTMLElement) { const root = createRoot(host); roots.push(root); return root; }
const context = {send: (command: Record<string, unknown>) => { sent.push(command); return true; },
  notify: (message: string, surface?: string) => { notices.push(message); notifyToast(message, surface); }, isOpen: () => true};
const pause = (ms = 0) => new Promise(resolve => setTimeout(resolve, ms));
async function change(input: HTMLInputElement | HTMLSelectElement | HTMLTextAreaElement, value: string) {
  await act(async () => {
    const prototype = input.tagName === "SELECT" ? HTMLSelectElement.prototype : input.tagName === "TEXTAREA" ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    Object.getOwnPropertyDescriptor(prototype, "value")!.set!.call(input, value);
    input.dispatchEvent(new Event(input.tagName === "SELECT" ? "change" : "input", {bubbles: true}));
  });
}
function field(host: Element, label: string): HTMLInputElement {
  const node = [...host.querySelectorAll("label")].find(row => row.querySelector("span")?.textContent === label)?.querySelector("input,textarea,select");
  assert.ok(node, `missing field ${label}`); return node as HTMLInputElement;
}
function button(host: Element, text: string): HTMLButtonElement {
  const node = [...host.querySelectorAll("button")].find(row => row.textContent === text);
  assert.ok(node, `missing button ${text}`); return node;
}

async function testOverviewFreshness() {
  const host=document.createElement("div");document.body.appendChild(host);
  const root=mount(host);
  const clock=Date.now,media=window.matchMedia;
  let now=clock();
  Date.now=()=>now;
  window.matchMedia=()=>({matches:true}) as MediaQueryList;
  try {
    sent.length=0;
    overview.setOverviewContext(context);
    overview.setOverviewConnection("connected");
    overview.enterOverview("overview");overview.enterOverview("overview");
    selectOverviewTab("system");
    await act(async()=>root.render(<OverviewDestination/>));
    assert.deepEqual(sent.map(m=>m.type),["inference:telemetry","hardware:telemetry","cloud:usage","model:usage"]);
    const observe=(n:number)=>overview.ingestOverview({type:"hardware:telemetry",cpu:{utilization_pct:n},gpus:[{index:1,utilization_pct:n}]});
    const chart=()=>host.querySelector("path.is-total")!.getAttribute("d")!;
    await act(async()=>observe(18));
    assert.match(chart(),/v-45\.00/);
    now+=1000;await act(async()=>observe(57));
    assert.match(chart(),/v-142\.50/);
    assert.match(host.querySelectorAll("path.is-total")[4].getAttribute("d")!,/v-142\.50/);
    await act(async()=>{overview.ingestOverview({type:"cloud:usage",total:{calls:3}});overview.setOverviewConnection("offline");});
    const before=chart();now+=6200;
    await act(async()=>overview.ingestOverview({type:"model:usage"}));
    assert.equal(chart().split("M").length,before.split("M").length,"a gap cannot produce new bars");
    assert.ok(!host.querySelector(".overview-live-performance.is-live"));
    await act(async()=>selectOverviewTab("cloud"));
    assert.match(host.textContent!,/Offline/);assert.doesNotMatch(host.textContent!,/Provider telemetry live/);
    await act(async()=>{overview.setOverviewConnection("connected");overview.setOverviewConnection("connected");});
    assert.equal(sent.length,8);assert.match(host.textContent!,/Last update/);
    await act(async()=>overview.ingestOverview({type:"cloud:usage"}));assert.ok(host.querySelector(".overview-api-cost.is-live"));
    now+=14000;await act(async()=>observe(72));assert.ok(!host.querySelector(".overview-api-cost.is-live"));
    await act(async()=>selectOverviewTab("system"));assert.match(chart(),/v-180\.00/);
    assert.equal(chart().split("M").length,4);
  } finally {
    Date.now=clock;window.matchMedia=media;
    await act(async()=>root.unmount());host.remove();
    overview.stopOverview();overview.setOverviewConnection("offline");
  }
}

async function testEditorOwnership() {
  // The initiating form lives in another document; the main document has no toast host.
  const child = document.implementation.createHTMLDocument("Detached Automations");
  const host = child.createElement("div"); child.body.appendChild(host);
  const root = mount(host);
  automation.setAutomationContext(context);
  await act(async () => { automation.openAutomationBuilder(); root.render(<AutomationsDestination/>); });
  await change(field(host, "Name"), "A"); await change(field(host, "Instruction"), "First instruction");
  await act(async()=>root.render(null));await act(async()=>root.render(<AutomationsDestination/>));
  assert.equal(field(host,"Name").value,"A");assert.equal(field(host,"Instruction").value,"First instruction");
  await change(field(host,"At"),"");
  assert.equal(button(host,"Create automation").disabled,true);
  await change(field(host,"Trigger"),"interval");
  for(const invalid of ["","0","59","63.5"]) {
    await change(field(host,"Every (seconds)"),invalid);
    assert.equal(button(host,"Create automation").disabled,true);
  }
  await change(field(host,"Trigger"),"weekdays");await change(field(host,"At"),"08:00");
  assert.match(host.textContent!,/Next local time/);
  assert.equal(nextCalendarTime({type:"weekdays",time:"08:00"},new Date(2026,11,11,10))?.getTime(),new Date(2026,11,14,8).getTime());
  await change(field(host,"Trigger"),"daily");
  sent.length = 0;
  await act(async () => { button(host, "Create automation").click(); });
  const first = sent.at(-1)!;
  assert.equal(button(host, "Saving…").disabled, true);
  await act(async () => { host.querySelector("form")!.dispatchEvent(new Event("submit", {bubbles: true, cancelable: true})); });
  assert.equal(sent.length, 1, "double submission cannot create two requests");
  await act(async () => { automation.closeAutomationBuilder(); automation.openAutomationBuilder(); });
  await change(field(host, "Name"), "B"); await change(field(host, "Instruction"), "Keep this draft");
  await act(async () => { automation.ingestAutomations({type: "automation:accepted", request_id: first.request_id}); });
  assert.equal(field(host, "Name").value, "B", "A's delayed receipt cannot close B");
  await act(async () => { button(host, "Create automation").click(); });
  const second = sent.at(-1)!;
  await act(async () => { automation.ingestAutomations({type: "automation:error", request_id: first.request_id, error: "Old failure"}); });
  assert.ok(automation.getAutomationState().pendingSave, "a stale error cannot release B's pending save");
  await act(async () => { automation.ingestAutomations({type: "automation:error", request_id: second.request_id, error: "Schedule rejected"}); });
  assert.match(host.querySelector('[role="alert"]')!.textContent!, /Schedule rejected/);
  assert.equal(field(host, "Instruction").value, "Keep this draft");
  assert.equal(document.querySelector('[role="alert"]'), null);
  assert.equal(getToastState().surface, "utility:automations");
  await act(async()=>automation.setAutomationConnection("connected"));
  await act(async()=>button(host,"Create automation").click());
  const interrupted=sent.at(-1)!;
  await act(async()=>automation.setAutomationConnection("offline"));
  assert.equal(automation.getAutomationState().pendingSave,null);assert.match(host.textContent!,/confirmation was lost/);
  await act(async()=>automation.setAutomationConnection("connected"));
  const read=sent.filter(row=>row.type==="automation:list").at(-1)!;
  assert.ok(read.request_id);assert.equal(field(host,"Instruction").value,"Keep this draft");
  await act(async()=>automation.ingestAutomations({type:"automations",request_id:"unrelated",items:[]}));
  assert.equal(button(host,"Create automation").disabled,true);
  await act(async()=>automation.ingestAutomations({type:"automations",request_id:read.request_id,items:[]}));
  assert.equal(button(host,"Create automation").disabled,false);
  assert.equal(sent.filter(row=>row.type==="automation:add").at(-1),interrupted);
  await act(async()=>button(host,"Create automation").click());
  const retried=sent.at(-1)!;
  assert.notEqual(retried.request_id,interrupted.request_id);assert.equal(retried.create_request_id,interrupted.create_request_id);
  await act(async()=>automation.setAutomationConnection("offline"));
  await change(field(host,"Instruction"),"More recent edit");
  await act(async()=>automation.setAutomationConnection("connected"));
  const readAgain=sent.filter(row=>row.type==="automation:list").at(-1)!;
  await act(async()=>automation.ingestAutomations({type:"automations",request_id:readAgain.request_id,items:[
    {id:"saved",...retried,enabled:true}]}));
  assert.equal(field(host,"Instruction").value,"More recent edit");
  assert.equal(button(host,"Save changes").disabled,false);
  const savedItem = automation.getAutomationState().editing!;
  assert.equal(savedItem.id,"saved");
  const runs=Array.from({length:200},(_,i)=>({automation_id:"saved",status:i<100?"ok":"failed",finished_at:Date.now()/1000-30-i}));
  await act(async()=>automation.ingestAutomations({type:"automations:history",count:runs.length,items:runs.slice(0,100)}));
  assert.match(host.textContent!,/100 in the past 7 days · latest 100 of 200 runs/);
  const trigger={type:"file_change",path:"fixture-folder"};
  await act(async()=>automation.openAutomationBuilder({...automation.getAutomationState().editing!,trigger}));
  await change(field(host,"Instruction"),"Preserve trigger");await act(async()=>button(host,"Save changes").click());
  await act(async()=>automation.setAutomationConnection("offline"));await act(async()=>automation.setAutomationConnection("connected"));
  const absent=sent.filter(row=>row.type==="automation:list").at(-1)!;
  await act(async()=>automation.ingestAutomations({type:"automations",items:[],request_id:absent.request_id}));
  await act(async()=>button(host,"Create automation").click());assert.deepEqual(sent.at(-1)?.trigger,trigger);
  await act(async () => automation.openAutomationBuilder(savedItem));
  await change(field(host, "Instruction"), "Recover this edit");
  await act(async () => button(host, "Save changes").click());
  const staleEdit = sent.at(-1)!;
  await act(async () => automation.ingestAutomations({type: "automation:error",
    request_id: staleEdit.request_id, error: "automation_not_found"}));
  assert.equal(field(host, "Instruction").value, "Recover this edit");
  assert.match(host.querySelector('[role="alert"]')!.textContent!, /deleted/);
  await act(async () => button(host, "Create automation").click());
  assert.equal(sent.at(-1)?.type, "automation:add");
  assert.equal(sent.at(-1)?.prompt, "Recover this edit");
  await act(async () => root.unmount());
  automation.closeAutomationBuilder();
  const noticeCount=notices.length;
  sent.length=0;
  automation.runAutomation("saved");automation.runAutomation("saved");
  const run=sent[0];
  assert.ok(run.request_id);assert.equal(sent.length,1);assert.equal(notices.length,noticeCount);
  automation.setAutomationConnection("offline");automation.setAutomationConnection("connected");
  assert.equal(sent.filter(row=>row.type==="automation:run").length,1);
  assert.equal(sent.find(row=>row.type==="automation:run:get")!.request_id,run.request_id);
  automation.ingestAutomations({type:"automation:error",request_id:run.request_id,action:"run",error:"automation_run_unknown"});
  assert.equal(automation.getAutomationState().actions.saved.phase,"unknown");
  automation.runAutomation("saved");assert.equal(sent.filter(row=>row.type==="automation:run").length,1);
  automation.checkAutomationRun("saved");
  const receipt={type:"automation:accepted",request_id:run.request_id,id:"saved",action:"run",status:"queued"};
  automation.ingestAutomations({...receipt,id:"wrong",job_id:"other"});
  assert.equal(notices.length,noticeCount);
  automation.ingestAutomations({...receipt,job_id:"abc"});assert.equal(notices.at(-1),"Automation queued");
  automation.toggleAutomation("saved",false);
  const toggle=sent.at(-1)!;assert.ok(toggle.request_id);
  automation.ingestAutomations({type:"automation:error",action:"update",request_id:toggle.request_id,error:"Could not save"});
  assert.equal(notices.at(-1),"Could not save");
  const previous=window.confirm;window.confirm=()=>true;
  try{automation.removeAutomation("saved","Saved");}finally{window.confirm=previous;}
  const remove=sent.at(-1)!;
  assert.ok(remove.request_id);assert.notEqual(remove.request_id,toggle.request_id);
  automation.ingestAutomations({type:"automation:error",request_id:remove.request_id,action:"remove",error:"automation_not_found"});
  assert.match(notices.at(-1)!,/no longer exists/);assert.deepEqual(automation.getAutomationState().actions,{});
  console.log("M08/M46: delayed saves, duplicate submit, and persistent feedback in a detached form passed");
}

async function testSpeechAndEndpoints() {
  const host = document.createElement("div"); document.body.appendChild(host);
  const root = mount(host);
  setGeneralContext(context); setContext(context);
  const providers = ["openai", "elevenlabs"].map(id => ({id, name: id, kind: "cloud", auth: "api_key", available: true}));
  await act(async () => { ingestGeneral({type: "config", voice: {stt: {provider: "openai", providers}, tts: {provider: "openai", providers, voice: "saved-voice"}}}); root.render(<VoiceSettings/>); });
  let card = host.querySelector('.voice-provider-card')!;
  await change(card.querySelector('input[type="password"]')!, "dummy-key-A");
  await act(async () => button(card.querySelector('.voice-provider-credential')!, "Save").click());
  const keyRequest = sent.at(-1)!;
  await change(card.querySelector(".voice-provider-select select")!, "elevenlabs");
  const changeProvider=sent.at(-1)!;
  assert.equal(card.querySelector<HTMLSelectElement>('[aria-label="Speech input provider"]')!.value,"openai");
  await act(async()=>{
    ingestGeneral({type:"speech:accepted",request_id:changeProvider.request_id});
    ingestGeneral({type:"engine",voice:{stt:{provider:"elevenlabs",providers},tts:{provider:"openai",providers,voice:"saved-voice"}}});
  });
  card = host.querySelector('.voice-provider-card')!;
  assert.equal(card.querySelector<HTMLInputElement>('input[type="password"]')!.value, "");
  await change(card.querySelector('input[type="password"]')!, "dummy-key-B");
  const noticesBefore = notices.length;
  await act(async () => ingestGeneral({type: "speech:accepted", request_id: keyRequest.request_id}));
  assert.equal(card.querySelector<HTMLInputElement>('input[type="password"]')!.value, "dummy-key-B");
  assert.equal(notices.length, noticesBefore, "A's receipt cannot be announced as B's success");
  const voice = host.querySelector<HTMLInputElement>('input[list="active-tts-voices"]')!;
  await act(async () => voice.focus()); await change(voice, "cancelled-voice");
  sent.length = 0;
  await act(async () => voice.dispatchEvent(new KeyboardEvent("keydown", {key: "Escape", bubbles: true})));
  assert.equal(voice.value, "saved-voice"); assert.equal(sent.length, 0);
  await act(async () => voice.focus()); await change(voice, "entered-voice");
  await act(async () => voice.dispatchEvent(new KeyboardEvent("keydown", {key: "Enter", bubbles: true})));
  assert.equal(sent.length, 1); assert.equal(sent[0].value, "entered-voice");
  await act(async()=>ingestGeneral({type:"speech:rejected",request_id:sent[0].request_id,error:"Voice rejected"}));
  assert.equal(voice.value,"saved-voice");assert.equal(notices.at(-1),"Voice rejected");
  await act(async () => voice.focus()); await change(voice, "blurred-voice"); await act(async () => voice.blur());
  assert.equal(sent.length, 2); assert.equal(sent[1].value, "blurred-voice");
  const speak=host.querySelector<HTMLButtonElement>('[aria-label="Speak replies out loud"]')!;
  await act(async()=>speak.click());assert.equal(speak.getAttribute("aria-checked"),"true");
  await act(async()=>setGeneralConnection("offline"));
  assert.ok(speak.disabled && button(host,"Play sample").disabled && voice.disabled);
  await act(async()=>setGeneralConnection("connected"));
  assert.equal(speak.getAttribute("aria-checked"),"true");
  const fail={...context,send:()=>false};setGeneralContext(fail);
  await act(async()=>button(host,"Play sample").click());assert.match(notices.at(-1)!,/Could not request/);
  await act(async()=>speak.click());assert.equal(speak.getAttribute("aria-checked"),"true");
  setAboutContext(fail);setAboutConnection("connected");runHealthCheck();assert.match(notices.at(-1)!,/Could not start/);
  setGeneralContext(context);

  await act(async () => { ingest({type: "config", custom_endpoints: []}); root.render(<CustomEndpointsPanel/>); });
  const id = field(host, "Provider ID");
  for (const value of ["a", "ax", "axet", "axet-proxy", "revised-proxy"]) {
    await change(id, value); assert.equal(id.disabled, false); assert.match(host.textContent!, /Add Endpoint/);
  }
  await change(field(host, "Name"), "Dummy endpoint"); await change(field(host, "Endpoint URL"), "http://127.0.0.1:9999/v1"); await change(field(host, "Default Model"), "dummy-model");
  await act(async () => button(host, "Save").click());
  const save = sent.at(-1)!;
  await act(async () => ingest({type: "cloud:custom-endpoint:saved", request_id: save.request_id,
    endpoint: {id: "revised-proxy", name: "Dummy endpoint", base_url: "http://127.0.0.1:9999/v1", model: "dummy-model", discover_models: true, is_current: true, models: ["dummy-model"]}}));
  assert.equal(field(host, "Provider ID").disabled, true); assert.match(host.textContent!, /Edit Endpoint/);
  await act(async () => root.unmount()); host.remove();
  console.log("M26/M27/M28: provider identity, endpoint typing, and voice Escape/Enter/blur passed");
}

async function testInterruptedForms() {
  const host=document.createElement("div");document.body.appendChild(host);
  const root=mount(host);
  setGeneralContext(context);setAgentToolsContext(context);setContext(context);
  const click=(node:Element,label:string)=>act(async()=>button(node,label).click());
  const provider={id:"openai",name:"Fixture speech",kind:"cloud",auth:"api_key",configured:true,config:{model:"old"}};
  const speech=(model:string)=>ingestGeneral({type:"config",voice:{stt:{provider:"openai",providers:[{...provider,config:{model}}]}}});
  await act(async()=>{speech("old");root.render(<VoiceSettings/>);});
  const card=host.querySelector(".voice-provider-card")!;
  const secret=card.querySelector<HTMLInputElement>('input[type="password"]')!;
  await change(secret,"fixture-speech");
  await change(field(card,"Model"),"new");
  await click(card.querySelector(".voice-provider-credential")!,"Save");
  await click(card,"Save provider settings");
  let before=sent.length;
  await act(async()=>setGeneralConnection("offline"));
  assert.match(card.textContent!,/confirmation was lost/);assert.equal(secret.value,"fixture-speech");
  await act(async()=>setGeneralConnection("connected"));
  await act(async()=>speech("new"));
  assert.equal(button(card,"Save provider settings").disabled,false);
  assert.equal(button(card,"Save").disabled,false);assert.match(card.textContent!,/submitted key could not be verified/);
  assert.equal(sent.slice(before).some(row=>row.type!=="config:get"),false);

  const beforeDisabled=sent.length;
  await act(async()=>{
    ingestAgentTools({type:"tools",web_search:{provider:"disabled",providers:[
      {id:"variant1",name:"VARIANT-1 Search",auth:"none",available:true,active:false}]}});
    root.render(<AgentToolsSettings/>);
  });
  assert.match(host.textContent!,/Web search is off/);
  assert.doesNotMatch(host.textContent!,/Active search provider/);
  assert.equal(button(host,"Use for search").disabled,false);
  assert.equal(sent.length,beforeDisabled);
  const search=()=>ingestAgentTools({type:"tools",web_search:{provider:"tavily",providers:[
    {id:"tavily",name:"Tavily",auth:"api_key",configured:true}]}});
  await act(async()=>{search();root.render(<AgentToolsSettings/>);});
  const webKey=host.querySelector<HTMLInputElement>('input[type="password"]')!;
  await change(webKey,"fixture-search");await click(host,"Save");
  before=sent.length;
  await act(async()=>setAgentToolsConnection("offline"));
  await act(async()=>setAgentToolsConnection("connected"));await act(async()=>search());
  assert.equal(button(host,"Save").disabled,false);assert.equal(webKey.value,"fixture-search");
  assert.match(host.textContent!,/submitted key could not be verified/);
  assert.deepEqual(sent.slice(before).map(row=>row.type),["tools:get"]);
  const schedule=setTimeout;let timeout:()=>void=()=>{throw new Error("missing save timeout");};
  try {
    globalThis.setTimeout=((callback:()=>void,delay:number,...args:unknown[])=>{
      if(delay===20_000)timeout=callback;
      return schedule(callback,delay,...args);
    }) as typeof setTimeout;
    await click(host,"Save");before=sent.length;
    await act(async()=>timeout());await act(async()=>search());
  } finally {globalThis.setTimeout=schedule;}
  assert.equal(webKey.value,"fixture-search");assert.equal(button(host,"Save").disabled,false);
  assert.deepEqual(sent.slice(before).map(row=>row.type),["tools:get"],"a missing receipt on an open socket only refreshes");

  const base="http://127.0.0.1:9888";
  const engine=(managed:boolean)=>ingestAgentTools({type:"tools",searxng_review:true,
    web_search:{provider:"searxng",providers:[{id:"searxng",name:"SearXNG",active:true,available:true,auth:"endpoint"}],
      searxng:{base_url:base,ready:true,managed,running:managed,owned:managed,
        docker_available:true,runtime:managed?"podman.exe":"docker"}}});
  before=sent.length;
  await act(async()=>engine(false));
  assert.match(host.textContent!,/Reachable · External endpoint/);
  assert.equal(button(host,"Stop").disabled,true);
  await act(async()=>ingestAgentTools({type:"searxng:status",ready:true,running:true,managed:true,owned:true,runtime:"podman.exe"}));
  assert.match(host.textContent!,/Reachable · External endpoint/);
  assert.equal(button(host,"Stop").disabled,true,"unsolicited status cannot authorize a stop");
  await act(async()=>engine(true));
  assert.match(host.textContent!,/Running · Managed by VARIANT-1 · Podman/);
  assert.equal(button(host,"Stop").disabled,false);
  assert.equal(sent.length,before);
  await click(host,"Stop");
  const request=sent[before];
  assert.ok(request.request_id);
  assert.deepEqual(sent.slice(before),[{type:"searxng:status",review:"stop",expected_base_url:base,
    request_id:request.request_id}]);
  const stopReview={type:"searxng:status",operation:"review",action:"stop",ok:true,base_url:base,ready:true,
    managed:true,running:true,owned:true,docker_available:true,runtime:"podman",container_name:"search",
    docker_image:"local/search:dev",review_id:"e".repeat(64),expires_in_ms:120000,allowed_actions:["stop"]};
  await act(async()=>ingestAgentTools({...stopReview,request_id:"wrong"}));
  assert.doesNotMatch(document.body.textContent!,/Stop SearXNG\?/);
  await act(async()=>ingestAgentTools({...stopReview,request_id:request.request_id}));
  assert.match(document.body.textContent!,/Stop SearXNG\?/);
  await click(document.body,"Cancel");
  assert.equal(sent.length,before+2);
  assert.deepEqual(sent[before+1],{type:"searxng:stop",approved:false,review_id:stopReview.review_id,
    request_id:sent[before+1].request_id,expected_base_url:base});
  assert.ok(sent[before+1].request_id && sent[before+1].request_id!==request.request_id);

  await act(async()=>{ingest({type:"config",custom_endpoints:[]});root.render(<CustomEndpointsPanel/>);});
  await change(field(host,"Name"),"Example");await change(field(host,"Endpoint URL"),"https://example.test/v1");
  await change(field(host,"Default Model"),"sample");await change(field(host,"API Key"),"fixture-endpoint");
  await click(host,"Save");before=sent.length;
  await act(async()=>setPlatformConnection("offline"));await act(async()=>setPlatformConnection("connected"));
  await act(async()=>ingest({type:"cloud:custom-endpoints",items:[
    {id:"custom-example",name:"Example",base_url:"https://example.test/v1",model:"sample",discover_models:true,is_current:true}]}));
  assert.match(host.textContent!,/matching endpoint settings/);assert.equal(field(host,"API Key").value,"fixture-endpoint");
  assert.equal(button(host,"Save").disabled,false);assert.deepEqual(sent.slice(before).map(row=>row.type),["cloud:custom-endpoints:list"]);

  const adapter={id:"example",display_name:"Example",
    config:{enabled:true,allow_all:true,allowed_users:["removed-elsewhere"],allowed_conversations:["old-room"],prefix:"stale"},
    values:{},runtime_available:true,configured_fields:[],
    fields:["one","two"].map(key=>({key,label:key,secret:true}))};
  await act(async()=>{ingest({type:"messaging:gateway",enabled:true,adapters:[adapter],pairing:{pending:[],approved:[]}});root.render(<MessagingSettings/>);});
  const acceptAnyone=host.querySelector<HTMLButtonElement>('button[role="switch"][aria-label="Accept anyone"]')!;
  assert.equal(acceptAnyone.getAttribute("aria-checked"),"true");
  before=sent.length;
  await act(async()=>acceptAnyone.click());
  assert.deepEqual(sent.slice(before),[{type:"messaging:set",adapter:adapter.id,config:{allow_all:false}}],
    "a stale window must not restore a revoked sender or replace unrelated settings");
  const sender={platform:"example",user_id:"fixture-user",user_name:"Test user",request_id:"pair-1"};
  const pending={type:"messaging:gateway",enabled:true,adapters:[adapter],pairing_deny_supported:true,config_error:"",
    pairing:{pending:[sender],approved:[]}};
  const deny=()=>[...host.querySelectorAll("button")].find(node=>node.textContent==="Deny");
  await act(async()=>{setPlatformConnection("offline");setPlatformConnection("connected");ingest(pending);});
  assert.equal(deny(),undefined,"a broadcast alone does not authorize a decision on a new connection");
  await act(async()=>{platformSend({type:"messaging:get"});ingest({...pending,pairing_deny_supported:false});});
  assert.equal(deny(),undefined);
  await act(async()=>ingest({...pending,config_error:undefined}));
  assert.equal(deny(),undefined);
  window.history.replaceState(null,"","/?detached_chat=detached");
  await act(async()=>{platformSend({type:"messaging:get"});ingest(pending);});
  assert.equal(deny(),undefined);
  window.history.replaceState(null,"","/");
  await act(async()=>{platformSend({type:"messaging:get"});ingest({...pending,config_error:"missing"});});
  assert.equal(deny(),undefined);
  await act(async()=>ingest(pending));
  before=sent.length;
  await click(host,"Deny");
  assert.deepEqual(sent.slice(before),[{type:"messaging:pairing:deny",platform:"example",user_id:"fixture-user",request_id:"pair-1"}]);
  assert.match(host.textContent!,/fixture-user/);
  assert.equal(button(host,"Approve").disabled,true);
  await act(async()=>{setPlatformConnection("offline");setPlatformConnection("connected");});
  assert.equal(sent.length,before+1,"a lost pairing receipt never repeats a decision");
  assert.equal(deny(),undefined);
  await act(async()=>{platformSend({type:"messaging:get"});ingest({...pending,pairing:{pending:[{...sender,request_id:"pair-2"}],approved:[]}});});
  await click(host,"Approve");
  assert.deepEqual(sent.at(-1),{type:"messaging:pairing:approve",platform:"example",user_id:"fixture-user",request_id:"pair-2"});
  await act(async()=>ingest({...pending,pairing:{pending:[],approved:[sender]}}));
  await click(host,"Revoke");
  assert.deepEqual(sent.at(-1),{type:"messaging:pairing:revoke",platform:"example",user_id:"fixture-user"});
  const review = {...pending,pairing_guard_required:true,pairing_guard:"e".repeat(64)};
  await act(async()=>{platformSend({type:"messaging:get"});ingest({...review,client_request_id:"old"});});
  assert.equal(deny(),undefined);
  await act(async()=>{platformSend({type:"messaging:get"});ingest({...review,client_request_id:sent.at(-1)!.client_request_id});});
  const reviewedAt = sent.at(-1)!.client_request_id;
  await click(host,"Deny");
  const decision = sent.at(-1)!;
  assert.notEqual(decision.client_request_id,reviewedAt);
  assert.match(String(decision.client_request_id),/^[0-9a-f-]{36}$/);
  assert.deepEqual(decision,{type:"messaging:pairing:deny",platform:"example",user_id:"fixture-user",request_id:"pair-1",
    client_request_id:decision.client_request_id,confirmed:true,expected_pairing_guard:review.pairing_guard});
  await act(async()=>ingest({...review,pairing_guard:undefined}));
  assert.equal(deny(),undefined);
  await act(async()=>ingest({...pending,pairing:{pending:[],approved:[]}}));
  assert.doesNotMatch(host.textContent!,/fixture-user/);
  await change(field(host,"one"),"fixture-one");await change(field(host,"two"),"fixture-two");
  await act(async()=>setPlatformConnection("offline"));before=sent.length;
  await click(host,"Save changes");assert.equal(sent.length,before);assert.match(host.textContent!,/Reconnect to save/);
  assert.equal(field(host,"one").value,"fixture-one");
  await act(async()=>setPlatformConnection("connected"));await click(host,"Save changes");
  const [first,second]=sent.slice(before).filter(row=>row.type==="messaging:credential:set");
  const reply=(cmd:Record<string,unknown>,accepted:boolean,error:string,field=cmd.field)=>ingest({
    type:"messaging:write_result",operation:cmd.type,request_id:cmd.request_id,adapter:cmd.adapter,field,accepted,error});
  await act(async()=>reply(first,true,"","two"));assert.equal(field(host,"one").value,"fixture-one");
  await act(async()=>{reply(first,true,"Adapter restart failed");reply(second,false,"Credential write failed");});
  assert.equal(field(host,"one").value,"");assert.equal(field(host,"two").value,"fixture-two");
  assert.match(host.textContent!,/Adapter restart failed/);assert.match(host.textContent!,/Credential write failed/);
  await click(host,"Save changes");const retry=sent.at(-1)!;
  await change(field(host,"two"),"newer entry");await act(async()=>reply(retry,true,""));
  assert.equal(field(host,"two").value,"newer entry");
  await act(async()=>root.unmount());host.remove();
}

async function testTransportAndWatchers() {
  automation.setAutomationContext(context);
  for (const connect of [automation.setAutomationConnection]) {
    connect("offline"); sent.length = 0; connect("connected");
    const count = sent.length; assert.ok(count > 0);
    await pause(220); sent.length = 0;
    connect("offline"); connect("connected"); connect("connected");
    assert.equal(sent.length, count, "a short disconnect refreshes exactly once while the badge remains online");
  }
  let resolve!: (value: {ok: boolean; id: string}) => void;
  let listener!: (event: {id: string}) => void;
  const stopped: string[] = []; let callbacks = 0; let subscriptions = 0;
  const api = {watchWorkbenchPath: () => new Promise(r => { resolve = r; }),
    onWorkbenchPathChanged: callback => { listener = callback; subscriptions++; return () => { subscriptions--; }; },
    stopWorkbenchWatch: async id => { stopped.push(id); return {ok: true}; }} as RuntimeApi;
  const dispose = watchPath(api, "virtual", () => callbacks++, {delay: 1});
  dispose(); dispose(); resolve({ok: true, id: "late"}); await pause();
  listener({id: "late"}); await pause(5);
  assert.deepEqual(stopped, ["late"]); assert.equal(callbacks, 0); assert.equal(subscriptions, 0);
  const active = watchPath(api, "virtual", () => callbacks++, {delay: 1});
  resolve({ok: true, id: "active"}); await pause();
  listener({id: "another"}); await pause(5); assert.equal(callbacks, 0);
  listener({id: "active"}); listener({id: "active"}); await pause(5); assert.equal(callbacks, 1);
  listener({id: "active"}); active(); await pause(5); assert.equal(callbacks, 1);
  assert.deepEqual(stopped, ["late", "active"]);
  console.log("M09/M20: fast reconnect hydration and deferred watcher disposal passed");
}

async function testBrowserNavigation() {
  const host = document.createElement("div"); document.body.appendChild(host);
  const child = document.implementation.createHTMLDocument("native browser host");
  const guests: Array<HTMLElement & {url: string; loads: string[]; loadURL: (url: string) => Promise<void>}> = [];
  for (const owner of [document, child]) {
    const create = owner.createElement.bind(owner);
    owner.createElement = ((tag: string, options?: ElementCreationOptions) => {
      const node = create(tag, options);
      if (tag === "webview") {
        const guest = node as typeof guests[number];
        guest.url = ""; guest.loads = [];
        Object.assign(guest, {getURL: () => guest.url || guest.getAttribute("src"), getTitle: () => "Page", canGoBack: () => false, canGoForward: () => false,
          loadURL: async (url: string) => { guest.loads.push(url); guest.url = url; guest.dispatchEvent(new Event("did-navigate")); }});
        guests.push(guest);
      }
      return node;
    }) as typeof owner.createElement;
  }
  const root = mount(host);
  const id = openBrowser("https://first.test/", {newTab: true});
  await act(async () => root.render(<SurfaceDocumentContext.Provider value={document}><PreviewPane tabId={id} api={null}/></SurfaceDocumentContext.Provider>));
  const guest = guests.at(-1)!; assert.equal(guest.getAttribute("src"), "https://first.test/");
  let attached = false;
  Object.assign(guest, {getWebContentsId: () => { if (!attached) throw new Error("Guest is not attached"); return 1; }});
  await act(async () => { assert.equal(openBrowser("https://second.test/"), id); });
  assert.equal(guest.loads.length, 0, "a request waits for a guest that is still attaching");
  await act(async () => { attached = true; guest.dispatchEvent(new Event("did-attach")); guest.dispatchEvent(new Event("dom-ready")); });
  assert.deepEqual(guest.loads, ["https://second.test/"]); assert.equal(guests.length, 1);
  await act(async () => { guest.url = "https://observed.test/"; guest.dispatchEvent(new Event("did-navigate")); });
  assert.equal(getPreviewState().pages[id].url, "https://observed.test/"); assert.equal(guest.loads.length, 1);
  await act(async () => {
    document.dispatchEvent(new CustomEvent("variant1:surface-will-move", {detail: {mount: host}}));
    child.body.appendChild(host);
    root.render(<SurfaceDocumentContext.Provider value={child}><PreviewPane tabId={id} api={null}/></SurfaceDocumentContext.Provider>);
  });
  assert.equal(guests.at(-1)!.getAttribute("src"), "https://observed.test/", "transfer uses the observed page, not an old navigation request");
  await act(async () => root.unmount()); closePreview(id); host.remove();
  console.log("M19: same-tab intent navigates the existing guest; observed navigation and popout transfer remain independent");
}

export async function run() {
  try {
    await testOverviewFreshness();
    await testEditorOwnership();
    await testInterruptedForms();
    await testSpeechAndEndpoints();
    await testTransportAndWatchers();
    await testBrowserNavigation();
    const host=document.createElement('div');document.body.appendChild(host);const root=mount(host);
    const custom={installed:true,managed_installed:false,install_source:'custom',custom_active:true,configured_binary:'C:/custom/llama-server.exe',running_binary:'C:/custom/llama-server.exe',active_binary:'C:/custom/llama-server.exe'};
    await act(async()=>{ingest({type:'inference:platform',targets:[],install_jobs:[],local_runtime:custom});root.render(<LocalRuntimePanel/>);});
    assert.equal(host.querySelector('.platform-badge')?.textContent,'Custom');assert.ok(!host.textContent?.includes('Packaged llama.cpp'));
    assert.ok([...host.querySelectorAll('em')].some(node=>node.textContent==='Running'));
    await act(async()=>ingest({type:'inference:platform',targets:[],install_jobs:[],local_runtime:{...custom,managed_installed:true,pending_restart:true,configured_binary:'C:/managed/llama-server.exe'}}));
    assert.equal(host.querySelector('.platform-badge')?.textContent,'Restart pending');
    assert.match(host.textContent!,/Next binary/);assert.ok(host.textContent?.includes('C:/custom/llama-server.exe') && host.textContent.includes('C:/managed/llama-server.exe'));
    await act(async()=>ingest({type:'inference:platform',targets:[],install_jobs:[],local_runtime:{...custom,running_binary:''}}));
    assert.ok([...host.querySelectorAll('em')].some(node=>node.textContent==='Selected'));
    assert.ok(![...host.querySelectorAll('em')].some(node=>node.textContent==='Running'),'configured executable alone is not labeled running');
    // C4: the engine is installed in-app; only this platform's backends are offered.
    const fresh={supported:true,tag:'b10679',recommended_backend:'metal',available_backends:['metal'],installed:false,managed_installed:false,install_source:'none'};
    await act(async()=>ingest({type:'inference:platform',targets:[],install_jobs:[],local_runtime:fresh}));
    assert.equal(host.querySelector('.platform-badge')?.textContent,'Not installed');assert.match(host.textContent!,/doesn't include a local engine/);
    assert.equal(host.querySelector('select'),null,'a single backend needs no choice');assert.ok([...host.querySelectorAll('button')].some(node=>node.textContent==='Install the local engine'));
    await act(async()=>ingest({type:'inference:platform',targets:[],install_jobs:[],local_runtime:{...fresh,recommended_backend:'cuda',available_backends:['cuda','vulkan','cpu']}}));
    assert.deepEqual([...host.querySelectorAll('option')].map(node=>node.textContent),['Auto (NVIDIA CUDA)','NVIDIA CUDA','Vulkan','CPU']);
    await act(async()=>ingest({type:'inference:platform',targets:[],install_jobs:[],local_runtime:{...fresh,available_backends:undefined}}));
    assert.equal(host.querySelector('select'), null, 'no compute choices are invented when the runtime omits the list');
    await act(async()=>ingest({type:'inference:platform',targets:[],install_jobs:[],local_runtime:{...fresh,installed:true,install_source:'bundled',bundled_active:true}}));
    assert.equal(host.querySelector('.platform-badge')?.textContent,'Checkout build');assert.ok(!/Bundled|Packaged|Replace with managed/.test(host.textContent!));
    await act(async()=>ingest({type:'inference:platform',targets:[],install_jobs:[],local_runtime:{...fresh,supported:false,available_backends:[]}}));
    assert.equal(host.querySelector('.platform-badge')?.textContent,'Unavailable');assert.equal(host.querySelector('.provider-runtime__actions'),null);
    await act(async()=>root.unmount());host.remove();
    console.log("frontend maintainability UI/lifecycle acceptance: all tests passed");
  } finally { await act(async () => roots.forEach(root => root.unmount())); }
}
