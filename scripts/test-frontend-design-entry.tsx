import assert from "node:assert/strict";
import {JSDOM} from "jsdom";
import {ChatMessageList} from "../frontend/main-deck/src/chat/ChatMessageList";
import {ConfirmDialog} from "../frontend/main-deck/src/ui/ConfirmDialog";
import {SurfaceDocumentContext} from "../frontend/main-deck/src/ui/SurfaceDocument";
import {inferRuntimeStageIndex, LocalRuntimePanel} from "../frontend/main-deck/src/ProviderCenter";
import {ingest as ingestPlatform} from "../frontend/main-deck/src/store";
import {act,lazy} from "react";
import {LazySurface} from "../frontend/main-deck/src/ui/LazySurface";
import {ToastHost} from "../frontend/main-deck/src/ui/ToastHost";
import {notifyToast} from "../frontend/main-deck/src/state/toastStore";
import {SettingsOverlay} from "../frontend/main-deck/src/SettingsOverlay";
import {createRoot} from "react-dom/client";
import {TurnActivity} from "../frontend/main-deck/src/chat/TurnActivity";
import {RunResults} from "../frontend/main-deck/src/chat/RunResults";
import {traceRows, traceSummary} from "../frontend/main-deck/src/chat/traceModel";
import {ChatGarden, mascotForChat, WelcomeGarden} from "../frontend/main-deck/src/motion/WelcomeGarden";
import {kernelSamples, kernelSeed, MUTATION_INK} from "../frontend/main-deck/src/motion/kernelField";
import {AppearanceBindings, getAppearance, setAppearance} from "../frontend/main-deck/src/state/appearanceStore";
import {AppearanceSettings} from "../frontend/main-deck/src/ui/AppearanceSettings";
import {ActionPalette, filterPaletteActions} from "../frontend/main-deck/src/ui/ActionPalette";
import {openPalette, closePalette} from "../frontend/main-deck/src/state/paletteStore";
import {__resetWorkbenchForTests, getWorkbenchState, hidePane, PANE} from "../frontend/main-deck/src/workbench/workbenchStore";
import {parseNativePlacements} from "../frontend/main-deck/src/workbench/nativeWindowStore";
import {ChatComposer} from "../frontend/main-deck/src/chat/ChatComposer";
import {initialChatState, setChatContext, setChatState, getChatState} from "../frontend/main-deck/src/chat/stateCore";
import {__resetTurnStoreForTests, turnController} from "../frontend/main-deck/src/state/turnStore";
import {__resetSessionStoreForTests, ingestSessions, noteDisplayedSession, setSessionContext} from "../frontend/main-deck/src/state/sessionStore";
import type {ChatTurnStep} from "../frontend/main-deck/src/chat/types";
import {parseTurnSteps} from "../frontend/main-deck/src/chat/messages";
import {pushTurnStep, settleRunningThinking} from "../frontend/main-deck/src/chat/turn";
import {activityPresentation} from "../frontend/main-deck/src/chat/activityPresentation";
import {traceActionLabel} from "../frontend/main-deck/src/chat/traceLabels";
import {HistoryRail} from "../frontend/main-deck/src/shell/HistoryRail";

const pause = (ms = 0) => new Promise(resolve => setTimeout(resolve, ms));
function key(node: Element, value: string) { node.dispatchEvent(new KeyboardEvent("keydown", {key: value, bubbles: true, cancelable: true})); }
async function change(input: HTMLInputElement, value: string) {
  await act(async () => { Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, value); input.dispatchEvent(new Event("input", {bubbles: true})); });
}

export async function run() {
  setChatState({...initialChatState(), connected: true});
  const host = document.createElement("div"); document.body.appendChild(host);
  const root = createRoot(host);
  const cells: ChatTurnStep[] = [1, 2].map((generation, index) => ({id: `design-cell-${index}`, callId: `design-call-${index}`, kind: "tool", tool: "ipython", label: "Python cell", status: "ok", ts: 100,
    argsPreview: JSON.stringify({code: index ? "summary = sum(samples)" : "# Load measurements\nsamples = [12, 18]"}),
    resultPreview: JSON.stringify({execution_count: 41 + index, kernel_generation: generation})}));
  try {
    assert.deepEqual(traceRows(cells).map(row => row.step.id), cells.map(cell => cell.id));
    assert.deepEqual(traceRows(cells).map(row => row.boundary), ["Kernel 01", "Kernel 01 → 02"]);
    assert.equal(traceSummary(cells).cells, 2);
    await act(async () => root.render(<TurnActivity steps={cells} live={false} streamText="" turnStartedAt={100}/>));
    const summary = host.querySelector<HTMLButtonElement>('.execution-trace__summary')!;
    assert.match(summary.getAttribute("aria-label")!, /Ran Python 2 times/);
    assert.equal(summary.getAttribute("aria-expanded"), "false");
    assert.equal(host.querySelectorAll(".trace-entry").length, 0);
    await act(async () => summary.click());
    assert.deepEqual([...host.querySelectorAll<HTMLElement>("[data-trace-id]")].map(row => row.dataset.traceId), cells.map(cell => cell.id));
    await act(async () => host.querySelector<HTMLButtonElement>('[aria-label="Ran Python, Complete, Python cell 41"]')!.click());
    assert.match(host.textContent!, /Load measurements/);
    await act(async () => summary.click());
    await act(async () => root.render(<TurnActivity steps={[cells[0], {...cells[1], status: "error", resultPreview: "NameError: samples"}]} live={false} streamText="" turnStartedAt={100}/>));
    assert.equal(summary.getAttribute("aria-expanded"), "true", "a newly failed cell reopens a collapsed run");
    assert.match(host.querySelector('.trace-entry.is-error')!.textContent!, /NameError/);

    assert.equal(host.querySelector('.execution-trace__owner'), null, 'main agent has no name or empty badge');
    const thought: ChatTurnStep = {id: 'visible-thought', kind: 'thinking', label: 'Thinking', detail: 'Check the browser connection before opening the page.', status: 'running', ts: Date.now()};
    await act(async () => root.render(<TurnActivity key="thought-test" steps={[thought]} live={true} streamText="" turnStartedAt={Date.now()}/>));
    assert.ok(host.querySelector('.turn-timeline > .trace-entry--thought'), 'a thought is its own block in the timeline');
    assert.equal(host.querySelector('.execution-trace__summary'), null, 'a thought is not folded into a tool run');
    assert.equal(host.querySelector('.trace-entry--thought button')!.getAttribute('aria-expanded'), 'true', 'live supplied thought is visible');
    await act(async () => host.querySelector<HTMLButtonElement>('.trace-entry--thought button')!.click());
    assert.match(host.querySelector('.trace-entry__headline')!.textContent!, /Check the browser/, 'collapsed thought still has a readable preview');
    await act(async () => root.render(<TurnActivity key="markdown-thought" steps={[{...thought,id:"markdown-thought",detail:"**Inspecting files**\n\nChecking `settings.json`."}]} live={true} streamText="" turnStartedAt={Date.now()}/>));
    assert.equal(host.querySelector('.trace-thought-content strong')?.textContent,"Inspecting files","thought headings render Markdown instead of literal asterisks");
    assert.equal(host.querySelector('.trace-thought-content code')?.textContent,"settings.json");
    const thoughtBody=host.querySelector('.trace-thought-content');
    await act(async () => root.render(<TurnActivity key="markdown-thought" steps={[{...thought,id:"markdown-thought",detail:"**Inspecting files**\n\nChecking `settings.json` and imports."}]} live={true} streamText="" turnStartedAt={Date.now()}/>));
    await act(async () => {await pause(30);});
    assert.match(host.querySelector('.trace-thought-content')!.textContent!,/and imports/);
    assert.equal(host.querySelector('.trace-thought-content'),thoughtBody,"live updates preserve the preview DOM");
    await act(async () => root.render(<TurnActivity key="markdown-thought" steps={[{...thought,id:"markdown-thought",status:"done",detail:"**Inspecting files**\n\nChecked imports."}]} live={true} streamText="" turnStartedAt={Date.now()}/>));
    assert.equal(host.querySelector('.trace-thought-content'),thoughtBody,"completion keeps the preview in place");
    await act(async () => host.querySelector<HTMLButtonElement>('.trace-entry__disclosure')!.click());
    assert.equal(host.querySelector('.trace-entry__headline')?.textContent,"Inspecting files","folded preview strips formatting markers");
    await act(async () => root.render(<TurnActivity key="child-test" steps={cells} live={false} streamText="" turnStartedAt={100} ownerLabel="Check measurements"/>));
    assert.equal(host.querySelector('.execution-trace__owner')!.textContent, 'Check measurements', 'subagent attribution remains');
    const reasoning = {...thought, id:"reasoning", summarySource:"provider_reasoning", summaryState:"done",
      status:"done", segment:1, detail:"**Inspecting files**\n\nRead the configuration."} as const;
    const echo = {...reasoning, id:"summary", summarySource:"provider_summary"} as const;
    const different = {...echo, id:"distinct", detail:"**Inspecting files**\n\nCheck the imports."};
    const paired = [reasoning, echo, cells[0], {...reasoning,id:"again",segment:2}, {...echo,id:"again-summary",segment:2}, different];
    assert.deepEqual(traceRows(paired).map(row=>row.step.id), ["reasoning", cells[0].id, "again", "distinct"]);
    assert.match(traceSummary(paired).label, /3 thoughts/);
    for (const other of [{...echo,segment:2}, {...echo,summaryState:"discarded" as const}, {...reasoning,id:"repeat"}, different]) {
      assert.equal(traceRows([reasoning, other]).length, 2, "keep independent events and discarded attempts");
    }
    assert.equal(traceRows([reasoning, cells[0], echo]).length, 3, "a tool call separates thought events");
    for (const marker of ["[Preview truncated: 18000 characters total]", "[Summary truncated]", "[Thought truncated]"]) {
      const detail = "Same visible prefix\n" + marker;
      assert.equal(traceRows([{...reasoning,detail},{...echo,detail}]).length,2,"matching previews may have different endings");
    }
    await act(async () => root.render(<TurnActivity key="stored" steps={paired} live={false} streamText="" turnStartedAt={100}/>));
    assert.deepEqual([...host.querySelectorAll(".trace-entry--thought .trace-entry__headline")].map(node=>node.textContent),
      ["Inspecting files", "Read the configuration.", "Check the imports."], "a shared heading does not obscure distinct thoughts");
    const savedThought = 'Supplied thought summary. '.repeat(40);
    assert.equal(parseTurnSteps([{...thought, detail: savedThought}])![0].detail, savedThought, 'reload preserves thought text beyond 400 characters');
    assert.equal(activityPresentation({...cells[0], argsPreview: '{"code":"print(\\"hello\\")\\nnext'}).input, 'print("hello")\nnext');
    assert.equal(activityPresentation({...cells[0], argsPreview: '{"code":"value\\u12'}).input, 'value', 'incomplete escape is not fabricated');
    assert.equal(activityPresentation({...cells[0], tool: 'search', argsPreview: '{"code":"raw'}).input, '{"code":"raw', 'only Python inputs unwrap code previews');
    const browserCell = {...cells[0], id: 'live-browser-cell', callId: 'live-browser-call', status: 'running' as const, argsPreview: JSON.stringify({code: "page = browser.navigate('https://example.com')"})};
    assert.equal(traceActionLabel(browserCell, true), 'Opening browser page');
    const measured = {...cells[0], cellAction:"Read process logs", argsPreview: JSON.stringify({code:"tools.read_file('other.txt')"})};
    assert.equal(traceActionLabel(measured, false), "Read process logs");
    assert.equal(traceActionLabel({...measured,cellAction:"Read file"}, false), "Read file", "a cell receipt does not identify a source-code filename");
    assert.equal(traceSummary([measured, {...measured,id:"more-logs"}]).label, "Read process logs (2 cells)");
    await act(async () => root.render(<RunResults steps={[]}/>));
    assert.equal(host.querySelector(".message-results"), null, "ordinary replies have no tool report");
    await act(async () => root.render(<RunResults steps={[
      {...measured, callId:"confirmed", omittedBefore:2},
      {...measured, id:"skipped", callId:"skipped", status:"skipped", rawStatus:"skipped", cellAction:undefined},
      {...measured, id:"unobserved", callId:"pending", rawStatus:"running", cellAction:undefined, resultPreview:"partial output"},
    ]}/>));
    assert.equal(host.querySelector(".message-results summary")?.textContent,"2 retained tool results · 1 skipped");
    await act(async () => root.render(<TurnActivity steps={[{...measured, omittedBefore:2}]} live={false} streamText="" turnStartedAt={0}/>));
    assert.ok(host.querySelector(".trace-entry"), "the retained activity stays visible");
    assert.doesNotMatch(host.textContent || "", /View earlier evidence/);
    assert.equal(traceActionLabel({...browserCell, status: 'ok'}, false), 'Opened browser page');
    assert.equal(traceActionLabel({...browserCell, status: 'error'}, false), 'Browser navigation failed');
    assert.equal(traceActionLabel({...browserCell, argsPreview: JSON.stringify({code: 'print("browser.navigate()")'})}, true), 'Running Python');
    const read={...cells[0],tool:"read_file",argsPreview:JSON.stringify({path:"docs/ARCHITECTURE.md"})};
    const command={...cells[1],tool:"run_command",argsPreview:JSON.stringify({command:"git status"})};
    assert.equal(traceSummary([read,command,{...command,id:"other-command"}]).label,"Read ARCHITECTURE.md, ran 2 commands");
    assert.equal(traceActionLabel({...command,tool:"execute_code",argsPreview:'{"argv":["ls","src"]}'},false),"Ran ls src");
    assert.equal(traceActionLabel({...read,tool:"harness.inspect",argsPreview:'{"query":"project files"}'},false),"Explored project files");
    await act(async () => root.render(<TurnActivity key="live-cell-test" steps={[browserCell]} live={true} streamText="" turnStartedAt={Date.now()}/>));
    assert.match(host.querySelector('.trace-entry__name')!.textContent!, /Opening browser page/);
    assert.ok(host.querySelector('.trace-entry.is-running .trace-progress'), 'only running row shows the progress animation');
    assert.equal(host.querySelector('.trace-entry__body'), null, 'code starts collapsed');
    await act(async () => host.querySelector<HTMLButtonElement>('.trace-entry__disclosure')!.click());
    assert.match(host.querySelector('.trace-entry__body code')!.textContent!, /browser.navigate/);
    await act(async () => setChatState({...getChatState(), pause: {state: 'paused', admissionId: 'test', runId: 'test', revision: 1, synced: true}}));
    assert.equal(host.querySelector('.trace-progress'), null, 'paused run stops animated activity');
    assert.match(host.querySelector('.turn-timeline__status')!.textContent!, /Paused/);
    await act(async () => setChatState({...getChatState(), pause: null, connected: false}));
    assert.equal(host.querySelector('.trace-progress'), null, 'disconnected run does not pretend to be live');
    assert.match(host.querySelector('.turn-timeline__status')!.textContent!, /Reconnecting/);
    await act(async () => setChatState({...getChatState(), connected: true}));
    await act(async () => root.render(<TurnActivity key="live-cell-test" steps={[{...browserCell, status: 'ok'}]} live={true} streamText="" turnStartedAt={Date.now()}/>));
    assert.equal(host.querySelector('.trace-entry .trace-progress'), null, 'completed row stops animating');
    assert.ok(host.querySelector('.execution-trace__waiting'), 'between calls remains visibly working');
    await act(async () => root.render(<TurnActivity key="live-cell-test" steps={[{...browserCell, status: 'ok'}]} live={false} streamText="" turnStartedAt={Date.now()}/>));
    assert.equal(host.querySelector('.trace-progress'), null, 'settled run has no stale animation');

    await act(async () => {setChatState({...initialChatState(),sessionId:"scope-a",connected:true});root.render(<TurnActivity key="scope-check" steps={cells} live={false} streamText="" turnStartedAt={100} scope="same-run"/>);});
    await act(async () => host.querySelector<HTMLButtonElement>('.execution-trace__summary')!.click());
    await act(async () => host.querySelector<HTMLButtonElement>('.trace-entry__disclosure')!.click());
    assert.ok(host.querySelector('.trace-entry__body'));
    await act(async () => setChatState({...initialChatState(),sessionId:"scope-b",connected:true}));
    assert.equal(host.querySelector('.execution-trace__summary')!.getAttribute('aria-expanded'),'false','another chat does not borrow run disclosure state');
    await act(async () => host.querySelector<HTMLButtonElement>('.execution-trace__summary')!.click());
    assert.equal(host.querySelector('.trace-entry__body'),null,'same call IDs in another chat do not borrow row disclosure state');
    const stopped:ChatTurnStep={id:"status-only",kind:"tool",tool:"custom_call",label:"Custom action",status:"cancelled",durationMs:1200,ts:100};
    await act(async()=>root.render(<TurnActivity key="status-only" steps={[stopped]} live={false} streamText="" turnStartedAt={100}/>));
    assert.equal(host.querySelector('.execution-trace__summary'),null,'a single call is a row, not a run');
    const statusRow=host.querySelector('.trace-entry__disclosure')!;
    assert.equal(statusRow.tagName,'DIV');assert.equal(statusRow.getAttribute('tabindex'),'0');
    assert.match(statusRow.getAttribute('aria-label')!,/Stopped.*1\.2s/);

    // A turn reads in order: thought, narration, a run of cells, a message to another agent.
    const narration: ChatTurnStep = {id: "narration-1", kind: "text", label: "Narration", detail: "Let me check the **peers** first.", status: "done", ts: 101, segment: 1};
    const peerSend: ChatTurnStep = {id: "peer-1", kind: "step", label: "Message to LongCat", status: "done", ts: 104,
      peerMessage: {message_id: "peer_message_1", state: "queued", content: "Take the Git track.", target_display_name: "LongCat"} as ChatTurnStep["peerMessage"]};
    await act(async () => root.render(<TurnActivity key="ordered" steps={[{...thought, status: "done", ts: 100}, narration, ...cells, peerSend]} live={false} streamText="" turnStartedAt={100}/>));
    assert.deepEqual([...host.querySelector(".turn-timeline")!.children].map(node => node.classList[0]),
      ["trace-entry", "turn-narration", "tool-run", "peer-send-trace"], "thought, narration, tool run and agent message keep their order");
    assert.equal(host.querySelector(".turn-narration strong")?.textContent, "peers", "narration renders as text");
    assert.match(host.querySelector(".peer-send-trace summary")!.textContent!, /Sent a message to LongCat.*Queued/);
    assert.equal(host.querySelectorAll(".tool-run .execution-trace__summary").length, 1, "consecutive cells share one run");
    assert.equal(host.querySelector(".tool-run code.trace-entry__headline"), null, "a folded run shows its summary, not each cell");
    await act(async () => host.querySelector<HTMLButtonElement>(".tool-run .execution-trace__summary")!.click());
    assert.equal(host.querySelector(".tool-run code.trace-entry__headline")!.textContent, "Load measurements", "a cell names its first line");
    await act(async () => root.render(<TurnActivity key="ordered-live" steps={[...cells, {...cells[1], id: "cell-3", callId: "call-3", status: "running"}]} live={true} streamText="" turnStartedAt={Date.now()}/>));
    assert.equal(host.querySelector(".tool-run .execution-trace__summary")!.getAttribute("aria-expanded"), "false", "a live run stays folded");
    assert.match(host.querySelector(".execution-trace__summary")!.textContent!, /Running Python/);
    assert.equal(host.querySelectorAll(".trace-progress").length, 1, "only the current action animates in a folded group");
    await act(async () => host.querySelector<HTMLButtonElement>(".execution-trace__summary")!.click());
    assert.equal(host.querySelectorAll(".trace-progress").length, 1, "opening the group moves its live cue to the actual call");
    assert.ok(host.querySelector('[data-trace-id="cell-3"] .trace-progress'));
    await act(async () => root.render(<TurnActivity key="growing-group" steps={[read]} scope="growing" live streamText="" turnStartedAt={100}/>));
    await act(async () => host.querySelector<HTMLButtonElement>(".trace-entry__disclosure")!.click());
    await act(async () => root.render(<TurnActivity key="growing-group" steps={[read,command]} scope="growing" live streamText="" turnStartedAt={100}/>));
    assert.equal(host.querySelector(".execution-trace__summary")?.getAttribute("aria-expanded"),"true","adding a call keeps an explicitly opened single result visible");
    assert.match(host.querySelector(".trace-entry__body")!.textContent!,/ARCHITECTURE.md/);
    const failed={...read,id:"early-failure",status:"error" as const};
    const renderFailure=(scope:string)=>act(async()=>root.render(<TurnActivity key={scope} steps={[failed]} scope={scope} live={!scope} streamText="" turnStartedAt={100}/>));
    await renderFailure("");
    await act(async()=>host.querySelector<HTMLButtonElement>(".trace-entry__disclosure")!.click());
    await renderFailure("late-run-id");
    assert.equal(host.querySelector(".trace-entry__disclosure")?.getAttribute("aria-expanded"),"false","a late run ID keeps an explicit fold on a failed row");
    await renderFailure("different-run-id");
    assert.equal(host.querySelector(".trace-entry__disclosure")?.getAttribute("aria-expanded"),"true","another run reusing the call ID starts with its own disclosure");
    await act(async()=>root.render(<TurnActivity key="blank" steps={[{...thought,detail:" "}]} live streamText="" turnStartedAt={Date.now()}/>));
    assert.equal(host.querySelector(".trace-entry--thought"),null);
    assert.equal(host.querySelectorAll(".execution-trace__waiting .trace-progress").length,1,"empty summaries leave one honest live status");
    const draws = Array.from({length: 1000}, (_, i) => mascotForChat(`chat-${i}`));
    assert.ok(draws.filter(species => species === "sprout").length > 750);
    for (const guest of ["moth", "snail"]) {
      const visits = draws.filter(species => species === guest).length;
      assert.ok(visits > 70 && visits < 130, `${guest} makes occasional visits`);
    }
    const id = "chat-" + draws.indexOf("moth");
    await act(async () => root.render(<><AppearanceBindings/><AppearanceSettings/><WelcomeGarden/><ChatGarden sessionId={id}/></>));
    const scene = host.querySelector<HTMLSelectElement>('[aria-label="New chat canvas"]')!;
    assert.equal(scene.value, "meadow");
    for (const name of ["cells", "fireflies", "mascot", "logo", "meadow"]) {
      await act(async () => { scene.value = name; scene.dispatchEvent(new Event("change", {bubbles: true})); });
      assert.equal(JSON.parse(window.localStorage.getItem("variant1.appearance.v1")!).scene, name);
      assert.equal(host.querySelector(".welcome-garden .garden-mascot")?.getAttribute("data-mascot"), "sprout");
      const visitor = host.querySelector(".chat-garden .garden-mascot");
      if (name === "logo") assert.equal(visitor, null);
      else assert.equal(visitor?.getAttribute("data-mascot"), "moth", "a scene change keeps the same visitor");
    }
    await act(async () => {
      window.localStorage.setItem("variant1.appearance.v1", JSON.stringify({scene: "unknown", density: "compact"}));
      window.dispatchEvent(new window.StorageEvent("storage", {key: "variant1.appearance.v1"}));
    });
    assert.equal(scene.value, "meadow", "an unknown scene from another window falls back safely");
    assert.equal(getAppearance().density, "compact");
    await act(async () => setAppearance({density: "comfortable"}));
    await act(async () => [...host.querySelectorAll('button')].find(button => button.textContent === 'Compact')!.click());
    assert.equal(getAppearance().density, "compact"); assert.equal(document.documentElement.dataset.density, "compact");
    await act(async () => setAppearance({density: "comfortable", motion: "reduced"}));
    assert.equal(document.documentElement.dataset.motion, "reduced");
    assert.equal(JSON.parse(window.localStorage.getItem("variant1.appearance.v1")!).motion, "reduced");

    __resetWorkbenchForTests(); __resetSessionStoreForTests(); __resetTurnStoreForTests(); hidePane(PANE.files);
    const commands: Array<Record<string, unknown>> = [];
    const context = {send: (command: Record<string, unknown>) => { commands.push(command); return true; }, notify() {}, isOpen: () => true};
    setSessionContext(context); setChatContext(context);
    setChatState({...initialChatState(), sessionId: "design-chat", connected: true}); noteDisplayedSession("design-chat");
    ingestSessions({type: "chat:sessions", items: [{id: "notebook", title: "Notebook calculations"}], active_id: "design-chat"});
    await act(async () => { root.render(<ActionPalette/>); openPalette(); });
    await change(host.querySelector<HTMLInputElement>('[role="combobox"]')!, "Focus Files");
    assert.equal(host.querySelectorAll('[role="option"]').length, 1);
    await act(async () => { key(host.querySelector('[role="combobox"]')!, "Enter"); await pause(20); });
    assert.equal(getWorkbenchState().hidden["owned:files:design-chat"], false);
    await act(async () => openPalette());
    await change(host.querySelector<HTMLInputElement>('[role="combobox"]')!, "Notebook");
    await act(async () => { key(host.querySelector('[role="combobox"]')!, "Enter"); await pause(20); });
    assert.ok(commands.some(command => command.type === "chat:session:switch" && command.id === "notebook"));
    assert.equal(filterPaletteActions([], "anything").length, 0);
    await act(async () => { openPalette("windows"); });
    assert.match(host.textContent!, /No detached windows/);
    await act(async () => closePalette());

    __resetSessionStoreForTests(); __resetTurnStoreForTests(); commands.length = 0;
    setChatState({...initialChatState(), sessionId: "design-chat", connected: true, draft: "Do this next", turnActive: true});
    const failure=new Error("Fixture chunk missing");
    const MissingSettings=lazy(async()=>{throw failure;});
    const show=(open:boolean)=>root.render(<><ChatComposer/>{open && <LazySurface label="Settings" onDismiss={()=>show(false)}><MissingSettings/></LazySurface>}</>);
    await act(async()=>show(false));
    const input=host.querySelector<HTMLTextAreaElement>("#composer-input")!;
    const previousError=console.error;
    console.error=(...args)=>{if(!args.some(arg=>arg===failure || String(arg).includes("Fixture chunk missing")))previousError(...args);};
    try {await act(async()=>show(true));}finally{console.error=previousError;}
    assert.match(host.querySelector("dialog[open] [role=alert]")!.textContent!,/Could not open Settings/);
    await act(async()=>host.querySelector<HTMLButtonElement>('[aria-label="Close settings"]')!.click());
    assert.equal(host.querySelector("dialog[open]"),null);
    assert.equal(host.querySelector("#composer-input"),input);assert.equal(input.value,"Do this next");
    await act(async()=>root.render(null));
    const settings=(category:"general"|"providers",confirm=false)=>root.render(<>
      <SettingsOverlay category={category} onClose={()=>{}}/>
      {confirm && <ConfirmDialog title="Remove item" message="Continue?" danger onConfirm={()=>{}} onCancel={()=>{}}/>}
      <ToastHost/>
    </>);
    await act(async()=>settings("general"));
    const main=host.querySelector<HTMLElement>(".settings-overlay__main")!;
    main.scrollTop=415;
    const select=host.querySelector<HTMLSelectElement>('[aria-label="Settings page"]')!;
    select.focus();
    await act(async()=>settings("providers"));
    assert.equal(main.scrollTop,0);assert.equal(document.activeElement,select);
    await act(async()=>notifyToast("Settings saved"));
    assert.equal(host.querySelector("dialog[open] .toast.visible")?.textContent,"Settings saved");
    await act(async()=>settings("providers",true));
    const nested=document.querySelector(".deck-confirm-dialog")!;
    assert.ok(nested.contains(document.activeElement));
    assert.equal(nested.querySelector(".toast.visible")?.textContent,"Settings saved");
    await act(async()=>root.render(null));
    pushTurnStep({kind: 'thinking', label: 'Thinking', key: 'thinking', detail: 'First ', appendDetail: true, status: 'running'});
    pushTurnStep({kind: 'thinking', label: 'Thinking', key: 'thinking', detail: 'summary.', appendDetail: true, status: 'running'});
    settleRunningThinking();
    pushTurnStep({kind: 'tool', label: 'Python', key: 'cell-between', status: 'done'});
    pushTurnStep({kind: 'thinking', label: 'Thinking', key: 'thinking', detail: 'Next summary.', appendDetail: true, status: 'running'});
    assert.deepEqual(getChatState().turnSteps.map(step => step.kind), ['thinking', 'tool', 'thinking'], 'thoughts stay beside their own cells');
    assert.equal(getChatState().turnSteps[0].detail, 'First summary.');
    pushTurnStep({id: 'summary-test', kind: 'thinking', label: 'Thought', key: 'summary-test', detail: 'Public summary.', status: 'done'});
    pushTurnStep({id: 'summary-test', kind: 'thinking', label: 'Thought', key: 'summary-test', detail: 'Public summary.', status: 'done'});
    assert.equal(getChatState().turnSteps.filter(step => step.id === 'summary-test').length, 1, 'completed summary snapshots are idempotent');
    setChatContext(context); turnController.begin({clientId: getChatState().clientId, sessionId: "design-chat", source: "chat"});
    await act(async () => root.render(<ChatComposer/>));
    await act(async () => [...host.querySelectorAll('button')].find(button => button.textContent === 'Queue next message')!.click());
    await act(async () => key(host.querySelector('#composer-input')!, "Enter"));
    assert.ok(commands.some(command => command.type === "chat" && command.delivery === "follow_up" && command.text === "Do this next"));
    assert.match(host.querySelector('.composer-input-queue')!.textContent!, /Do this next/);

    const points = kernelSamples(kernelSeed("chat:3"), 0);
    assert.deepEqual(points, kernelSamples(kernelSeed("chat:3"), 0));
    assert.notDeepEqual(points, kernelSamples(kernelSeed("chat:4"), 0));
    assert.ok(points.every(point => Number.isFinite(point.x) && Math.abs(point.x) < 1 && Math.abs(point.y) < 1));
    assert.ok(points.filter(point => point.accent).length / points.length < .03);
    assert.equal(MUTATION_INK, "#39ff14");
    const placement = {id: "pane:files", title: "Files", left: -1200, top: 40, width: 400, height: 600, pinned: true};
    assert.deepEqual(parseNativePlacements([placement, placement, {...placement, id: "utility:settings"}, {...placement, width: NaN}]), [placement]);
    await act(async()=>{__resetSessionStoreForTests();ingestSessions({type:"chat:sessions",items:[{id:"menu-session",title:"Menu boundary test"}],active_id:"menu-session"});});
    const bounds=HTMLElement.prototype.getBoundingClientRect;
    const originalHeight=window.innerHeight,originalWidth=window.innerWidth;
    try {
      Object.defineProperty(window,"innerWidth",{configurable:true,value:1024});Object.defineProperty(window,"innerHeight",{configurable:true,value:768});
      HTMLElement.prototype.getBoundingClientRect=function(){
        if(this.id==="runtime-session-menu"){
          // The intro animation temporarily shrinks the painted bounds.
          Object.defineProperties(this, {offsetWidth:{value:180,configurable:true},offsetHeight:{value:304,configurable:true}});
          return {left:0,top:0,right:177,bottom:299,width:177,height:299,x:0,y:0,toJSON(){}};
        }
        if(this.classList.contains("history-item__menu"))return {left:980,top:720,right:1010,bottom:744,width:30,height:24,x:980,y:720,toJSON(){}};
        return bounds.call(this);
      };
      await act(async()=>root.render(<HistoryRail/>));
      const trigger=host.querySelector<HTMLButtonElement>('[aria-label="Actions for Menu boundary test"]')!;
      await act(async()=>trigger.click());
      const menu=document.querySelector<HTMLElement>('#runtime-session-menu')!;
      assert.equal(menu.style.top,"456px","menu clamps using its full measured 304px height, not the old 132px guess");
      assert.equal(menu.style.left,"830px");
      Object.defineProperty(window,"innerHeight",{configurable:true,value:400});Object.defineProperty(window,"innerWidth",{configurable:true,value:300});
      await act(async()=>window.dispatchEvent(new Event("resize")));
      assert.equal(menu.style.top,"88px");assert.equal(menu.style.left,"112px","open menu follows viewport resize");
      await act(async()=>{key(menu,"Escape");await pause(10);});
      assert.equal(document.querySelector('#runtime-session-menu'),null);assert.equal(document.activeElement,trigger,"Escape restores the session trigger");
    } finally {
      HTMLElement.prototype.getBoundingClientRect=bounds;
      Object.defineProperty(window,"innerHeight",{configurable:true,value:originalHeight});Object.defineProperty(window,"innerWidth",{configurable:true,value:originalWidth});
    }
    let allowSend = true;
    const deleteCommands: Array<Record<string, unknown>> = [];
    await act(async () => {
      setAppearance({density: "comfortable", motion: "system"});
      __resetSessionStoreForTests(); __resetTurnStoreForTests();
      setSessionContext({send: command => { deleteCommands.push(command); return allowSend; }, notify() {}, isOpen: () => allowSend});
      ingestSessions({type: "chat:sessions", items: [{id: "busy-chat", title: "Busy chat"}, {id: "idle-chat", title: "Idle chat"}], active_id: "idle-chat"});
      turnController.begin({clientId: getChatState().clientId, sessionId: "busy-chat", source: "chat"});
      root.render(<HistoryRail/>);
    });
    const openDeleteDialogFor = async (title: string) => {
      const trigger = host.querySelector<HTMLButtonElement>(`[aria-label="Actions for ${title}"]`)!;
      await act(async () => trigger.click());
      const deleteMenuItem = [...document.querySelectorAll<HTMLButtonElement>("#runtime-session-menu button")].find(b => b.textContent?.includes("Delete"))!;
      await act(async () => deleteMenuItem.click());
    };
    const confirmDeleteBtn = () => [...document.querySelectorAll<HTMLButtonElement>("dialog.deck-confirm-dialog button")].find(b => b.textContent === "Delete")!;
    await openDeleteDialogFor("Busy chat");
    await act(async () => { confirmDeleteBtn().click(); await pause(10); });
    assert.match(document.querySelector("dialog.deck-confirm-dialog")?.textContent || "", /Wait for VARIANT-1 to finish/, "busy chat deletion fails inline");
    assert.doesNotMatch(document.querySelector("dialog.deck-confirm-dialog")?.textContent || "", /Deleted/, "busy chat deletion never shows Deleted");
    await act(async () => [...document.querySelectorAll<HTMLButtonElement>("dialog.deck-confirm-dialog button")].find(b => b.textContent === "Cancel")!.click());

    allowSend = false;
    await openDeleteDialogFor("Idle chat");
    const deletionNotice = document.querySelector("dialog.deck-confirm-dialog")?.textContent || "";
    assert.match(deletionNotice, /Remove "Idle chat" from chat history/);
    assert.match(deletionNotice, /Deleting the original chat also removes its branches from history/);
    assert.match(deletionNotice, /Stored messages and some execution records stay on this device/);
    await act(async () => { confirmDeleteBtn().click(); await pause(10); });
    assert.match(document.querySelector("dialog.deck-confirm-dialog")?.textContent || "", /Could not send|Backend offline/, "offline chat deletion reports error inline");
    assert.doesNotMatch(document.querySelector("dialog.deck-confirm-dialog")?.textContent || "", /Deleted/, "offline chat deletion never shows Deleted");

    allowSend = true;
    const dialog = () => document.querySelector("dialog.deck-confirm-dialog")!;
    const latestDelete = () => deleteCommands.filter(row=>row.type==="chat:session:delete").at(-1)!;
    const reply = (event: Record<string, unknown>) => act(async()=>ingestSessions(event));
    await act(async()=>confirmDeleteBtn().click());
    const firstDelete = latestDelete().request_id;
    assert.ok(firstDelete);
    await reply({type:"chat:session:error",session_id:"busy-chat",error:"Unrelated kernel error"});
    await reply({type:"chat:session:error",operation:"chat:session:delete",session_id:"busy-chat",request_id:firstDelete,error:"Foreign delete error"});
    await reply({type:"chat:session:error",operation:"chat:session:delete",session_id:"idle-chat",request_id:"stale",error:"Old delete error"});
    assert.match(dialog().textContent || "", /Deleting/);
    await reply({type:"chat:session:error",operation:"chat:session:delete",session_id:"idle-chat",request_id:firstDelete,error:"Delete was rejected"});
    assert.match(dialog().querySelector("[role=alert]")?.textContent || "", /Delete was rejected/);
    assert.equal(confirmDeleteBtn().disabled,false);
    await act(async()=>confirmDeleteBtn().click());
    const nextDelete=latestDelete().request_id;
    assert.notEqual(firstDelete,nextDelete);
    await reply({type:"chat:session:deleted",session_id:"idle-chat"});
    await reply({type:"chat:session:deleted",session_id:"idle-chat",request_id:firstDelete});
    await reply({type:"chat:sessions",items:[]});
    assert.match(dialog().textContent || "",/Deleting/);
    await reply({type:"chat:session:deleted",session_id:"idle-chat",request_id:nextDelete});
    await reply({type:"chat:session:deleted",session_id:"idle-chat"});
    assert.equal(dialog().querySelector("[role=status]")?.textContent,"Deleted");
    await act(async () => root.render(null));

    // Two-document ConfirmDialog keyboard safety (primary + secondary JSDOM realm).
    async function verifyConfirmDialogInDocument(targetDoc: Document, targetWin: Window, label: string) {
      const mountEl = targetDoc.createElement("div");
      targetDoc.body.appendChild(mountEl);
      const localRoot = createRoot(mountEl);
      let confirmCount = 0;
      let cancelCount = 0;
      const renderDialog = (version: number) => act(async () => {
        localRoot.render(
          <SurfaceDocumentContext.Provider value={targetDoc}>
            <ConfirmDialog
              key={version}
              title="Discard changes"
              message="Discard local edits?"
              confirmLabel="Discard"
              danger
              onConfirm={() => { confirmCount += 1; }}
              onCancel={() => { cancelCount += 1; }}
            />
          </SurfaceDocumentContext.Provider>,
        );
        await pause(10);
      });
      try {
        await renderDialog(1);
        const confirmDlg = targetDoc.querySelector<HTMLDialogElement>("dialog.deck-confirm-dialog[open]");
        assert.ok(confirmDlg, `${label}: dialog opens`);
        const closeBtn = confirmDlg.querySelector<HTMLButtonElement>('[aria-label="Close"]')!;
        const cancelBtn = [...confirmDlg.querySelectorAll<HTMLButtonElement>("button")].find(b => b.textContent === "Cancel")!;
        assert.equal(targetDoc.activeElement, cancelBtn, `${label}: destructive dialog focuses Cancel initially`);
        for (const buttonEl of [closeBtn, cancelBtn]) {
          buttonEl.focus();
          for (const keyName of ["Enter", " "]) {
            await act(async () => {
              buttonEl.dispatchEvent(new (targetWin as unknown as {KeyboardEvent: typeof KeyboardEvent}).KeyboardEvent("keydown", {key: keyName, bubbles: true, cancelable: true}));
              await pause(5);
            });
          }
        }
        assert.equal(confirmCount, 0, `${label}: Enter/Space on Close or Cancel must not confirm`);
        await act(async () => { closeBtn.click(); await pause(5); });
        assert.equal(cancelCount, 1, `${label}: Close dismisses`);
        assert.equal(confirmCount, 0, `${label}: Close never confirms`);

        await renderDialog(2);
        const cancelBtn2 = [...targetDoc.querySelectorAll<HTMLButtonElement>("dialog.deck-confirm-dialog button")].find(b => b.textContent === "Cancel")!;
        await act(async () => { cancelBtn2.click(); await pause(5); });
        assert.equal(cancelCount, 2, `${label}: Cancel dismisses`);
        assert.equal(confirmCount, 0, `${label}: Cancel never confirms`);

        await renderDialog(3);
        const confirmBtn3 = [...targetDoc.querySelectorAll<HTMLButtonElement>("dialog.deck-confirm-dialog button")].find(b => b.textContent === "Discard")!;
        await act(async () => { confirmBtn3.click(); await pause(5); });
        assert.equal(confirmCount, 1, `${label}: Confirm invokes action once`);
      } finally {
        await act(async () => localRoot.unmount());
        mountEl.remove();
      }
    }
    await verifyConfirmDialogInDocument(document, window, "primary");
    const secondaryDom = new JSDOM("<!doctype html><html><body></body></html>", {url: "https://variant1.test/", pretendToBeVisual: true});
    secondaryDom.window.HTMLDialogElement.prototype.showModal = function () { this.open = true; };
    secondaryDom.window.HTMLDialogElement.prototype.close = function () { this.open = false; };
    try {
      await verifyConfirmDialogInDocument(secondaryDom.window.document, secondaryDom.window as unknown as Window, "secondary");
    } finally {
      secondaryDom.window.close();
    }

    // Backend-authoritative LocalRuntimePanel stage inference and indeterminate failure state.
    assert.equal(inferRuntimeStageIndex({id: "j1", runtime_id: "llamacpp", status: "running", progress: 78, step: "Downloading llama.cpp", done_bytes: 780, total_bytes: 1000}), 1);
    assert.equal(inferRuntimeStageIndex({id: "j2", runtime_id: "llamacpp", status: "running", progress: 87, step: "Downloading llama.cpp (2/2)", done_bytes: 900, total_bytes: 1000}), 1);
    assert.equal(inferRuntimeStageIndex({id: "j3", runtime_id: "llamacpp", status: "running", progress: 85, step: "Unpacking runtime"}), 2);
    assert.equal(inferRuntimeStageIndex({id: "j4", runtime_id: "llamacpp", status: "running", progress: 96, step: "Verifying llama-server"}), 3);
    assert.equal(inferRuntimeStageIndex({id: "j5", runtime_id: "llamacpp", status: "error", progress: 78, step: "Failed", error: "HTTP 503"}), null);
    await act(async () => {
      ingestPlatform({
        type: "inference:platform",
        local_runtime: {supported: true, installed: false, available_backends: ["cuda", "cpu"]},
        install_jobs: [{id: "job-dl", runtime_id: "llamacpp", status: "running", progress: 78, step: "Downloading llama.cpp", done_bytes: 78_000_000, total_bytes: 100_000_000}],
      });
      root.render(<LocalRuntimePanel/>);
    });
    const stageItems = [...host.querySelectorAll<HTMLLIElement>(".provider-runtime__stage")];
    assert.equal(stageItems[1]?.dataset.stageState, "running", "Downloading llama.cpp at 78% keeps Download running");
    assert.equal(stageItems[2]?.dataset.stageState, "pending", "Downloading llama.cpp at 78% keeps Extract pending");
    await act(async () => {
      ingestPlatform({
        type: "inference:platform",
        local_runtime: {supported: true, installed: false, available_backends: ["cuda", "cpu"]},
        install_jobs: [{id: "job-err", runtime_id: "llamacpp", status: "error", progress: 78, step: "Failed", error: "HTTP 503"}],
      });
    });
    assert.equal(host.querySelector(".provider-runtime__stages--failed")?.getAttribute("data-stage-known"), "false", "failed job with lost stage renders indeterminate state");
    assert.match(host.querySelector(".provider-runtime__stages--failed")?.textContent || "", /Unknown/);

    // ChatMessageList animates only newly submitted messages by stable localId and expires cleanly.
    __resetSessionStoreForTests(); __resetTurnStoreForTests();
    const baseSaved = [
      {role: "user" as const, text: "Existing prompt", ts: 100},
      {role: "assistant" as const, text: "Existing reply", ts: 101},
    ];
    await act(async () => {
      setChatState({...initialChatState(), sessionId: "fresh-chat", connected: true, messages: baseSaved});
      root.render(<ChatMessageList/>);
    });
    assert.equal(host.querySelectorAll(".message--user.is-fresh").length, 0, "initial saved history is not marked fresh");
    await act(async () => {
      setChatState({
        ...getChatState(),
        messages: [
          {role: "user", text: "Older loaded prompt", ts: 50},
          {role: "assistant", text: "Older loaded reply", ts: 51},
          ...baseSaved,
        ],
      });
    });
    assert.equal(host.querySelectorAll(".message--user.is-fresh").length, 0, "loading older saved exchanges never marks old or existing messages fresh");
    await act(async () => {
      setChatState({
        ...getChatState(),
        messages: [
          ...getChatState().messages,
          {role: "user", text: "Newly submitted prompt", ts: 200, localId: "u-fresh-1"},
        ],
      });
    });
    const freshNodes = [...host.querySelectorAll(".message--user.is-fresh")];
    assert.equal(freshNodes.length, 1, "only the newly submitted message gets is-fresh");
    assert.match(freshNodes[0].textContent || "", /Newly submitted prompt/);
    await act(async () => { await pause(320); });
    assert.equal(host.querySelectorAll(".message--user.is-fresh").length, 0, "is-fresh expires after presentation");
    await act(async () => {
      setChatState({...getChatState(), messages: [...getChatState().messages]});
      host.querySelector("#messages-scroll")?.dispatchEvent(new Event("scroll"));
    });
    assert.equal(host.querySelectorAll(".message--user.is-fresh").length, 0, "refresh/scroll remount does not re-trigger is-fresh");

    // The renderer can receive a token before Chromium delivers a pending scroll event.
    const viewport=host.querySelector<HTMLElement>("#messages-scroll")!;
    let contentHeight=1800;
    Object.defineProperties(viewport,{clientHeight:{value:500},scrollHeight:{get:()=>contentHeight}});
    await act(async()=>setChatState({...getChatState(),streaming:true,turnActive:true,streamText:"First"}));
    assert.equal(viewport.scrollTop,1300);
    viewport.scrollTop-=4;
    contentHeight+=20;
    await act(async()=>setChatState({...getChatState(),streamText:"First update"}));
    assert.equal(viewport.scrollTop,1296,"a token cannot reclaim the first four pixels of a scroll");
    viewport.scrollTop=1320;
    await act(async()=>{viewport.dispatchEvent(new Event("scroll"));});
    contentHeight+=20;
    await act(async()=>setChatState({...getChatState(),streamText:"First update and more"}));
    assert.equal(viewport.scrollTop,1340,"returning to the end resumes follow");

    console.log("design behavior: ordered/folded traces, failure disclosure, density/motion, palette navigation, queued delivery, seeded geometry, placement validation, correlated delete, two-doc confirm, runtime stages, and fresh-message tracking passed");
  } finally {
    await act(async () => { root.unmount(); closePalette(); __resetTurnStoreForTests(); setAppearance({density: "comfortable", motion: "system"}); });
    host.remove();
  }
}
