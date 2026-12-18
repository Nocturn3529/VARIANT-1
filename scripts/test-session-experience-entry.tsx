import assert from "node:assert/strict";
import {EventEmitter} from "node:events";
import {readFileSync} from "node:fs";
import path from "node:path";
import {runInNewContext} from "node:vm";
import {act} from "react";
import {createRoot} from "react-dom/client";
import {DeckApp} from "../frontend/main-deck/src/DeckApp";
import {getAppState} from "../frontend/main-deck/src/state/appStore";
import type {RuntimeApi} from "../frontend/main-deck/src/types";
import {KernelManager} from "../frontend/main-deck/src/runtime/KernelManager";
import {version} from "../package.json";
import {initialChatState, setChatState, setChatContext} from "../frontend/main-deck/src/chat/stateCore";
import {ingest as ingestPlatform} from "../frontend/main-deck/src/store";
import {noteDisplayedSession} from "../frontend/main-deck/src/state/sessionStore";
import {applyRuntimeSnapshot} from "../frontend/main-deck/src/chat/session";
import {getContextForSession, ingestSessionContext, requestSessionContext, setSessionContextConnection} from "../frontend/main-deck/src/sessionContextStore";
import {setKernelInventoryContext, setKernelInventoryConnection, ingestKernelInventory,
  getKernelInventory, kernelCommand, refreshKernelInventory, releaseKernel} from "../frontend/main-deck/src/kernelInventoryStore";

export async function run() {
  const host = document.createElement("div"); document.body.append(host);
  const root = createRoot(host);
  const commands: Record<string, unknown>[] = [];
  const context = {send: (command: Record<string, unknown>) => {commands.push(command); return true;}, notify() {}};
  setChatContext(context);
  // Model readiness is scoped to this chat's route; the empty chat no longer renders a setup guide.
  await act(async () => {
    setChatState({...initialChatState(), sessionId: "A", connected: true}); noteDisplayedSession("A");
    ingestPlatform({type: "hello", model_ready: false});
  });
  const button = (text: string) => [...host.querySelectorAll<HTMLButtonElement>("button")].find(item => item.textContent === text)!;
  const configured = () => getContextForSession("A").modelConfigured;
  assert.notEqual(configured(), true, "an unready model cannot be advertised as ready");
  await act(async () => ingestPlatform({type: "engine", model_ready: true}));
  assert.notEqual(configured(), true, "global readiness must not advertise another chat's route");
  await act(async () => {
    requestSessionContext("A");
    setSessionContextConnection("connected");
    ingestSessionContext({type: "chat:context", session_id: "A", route: "cloud", provider: "xai", model: "grok-4.7", model_configured: true});
  });
  assert.equal(configured(), true);
  await act(async () => ingestSessionContext({type: "chat:context", session_id: "A", route: "cloud", provider: "xai", model: "grok-4.7"}));
  assert.equal(configured(), true, "usage-only projections preserve matching configuration observations");
  await act(async () => ingestSessionContext({type: "chat:context", session_id: "A", route: "cloud", provider: "openai", model: "gpt-4o"}));
  assert.notEqual(configured(), true, "configuration observations cannot transfer to another model route");
  await act(async () => {
    applyRuntimeSnapshot("A", {action_surface: "trusted-local.v1", mutation_enabled: false,
      mutation_toggle_available: true, kernel: {state: "ready", generation: 1}});
    root.render(<DeckApp api={null}/>);
  });
  const footer = host.querySelector<HTMLElement>(".section-footer")!;
  const mutation = footer.querySelector<HTMLButtonElement>("button.footer-mutation[aria-pressed=false]")!;
  assert.ok(mutation && !mutation.disabled);
  assert.equal(host.querySelector("#composer .footer-mutation"), null);
  assert.equal(footer.querySelector(".footer-version")?.textContent, `v${version}`);
  const cache = () => footer.querySelector<HTMLElement>(".footer-cache")!;
  const usage = {type:"chat:context", session_id:"A", status:"ready", measurement:"provider_reported"};
  await act(async () => ingestSessionContext({...usage, cached_input_tokens:240, cached_input_tokens_reported:true}));
  assert.equal(cache().dataset.cache, "warm");
  assert.match(cache().title, /240/);
  setKernelInventoryContext(context);
  await act(async () => {setKernelInventoryConnection("connected"); cache().click();});
  const popup = () => document.querySelector<HTMLElement>('.session-runtime[role="dialog"]');
  assert.equal(cache().getAttribute("aria-expanded"), "true");
  assert.match(popup()?.textContent || "", /Tokens reused on last request240/);
  const sample = {generation:1, state:"ready", busy:true, current_cell:{label:"Reading file"}, queued_cells:2};
  await act(async () => ingestKernelInventory({type:"kernel:inventory:result", request_id:getKernelInventory().requestId,
    items:[{...sample, chat_id:"A"}, {...sample, chat_id:"B", current_cell:{label:"Another chat cell"}}]}));
  assert.match(popup()?.textContent || "", /Python kernelRunning.*Running cellReading file.*Queued cells2/);
  assert.doesNotMatch(popup()?.textContent || "", /Another chat cell/);
  await act(async () => setKernelInventoryConnection("offline"));
  assert.match(popup()?.textContent || "", /Python kernelOffline/);
  assert.doesNotMatch(popup()?.textContent || "", /Reading file/);
  await act(async () => document.dispatchEvent(new KeyboardEvent("keydown", {key:"Escape", bubbles:true})));
  assert.equal(popup(), null);
  assert.equal(document.activeElement, cache());
  await act(async () => ingestSessionContext({...usage, session_id:"B", cached_input_tokens:0, cached_input_tokens_reported:true}));
  assert.equal(cache().dataset.cache, "warm");
  await act(async () => ingestSessionContext({...usage, cached_input_tokens:0, cached_input_tokens_reported:true}));
  assert.equal(cache().dataset.cache, "cold");
  await act(async () => ingestSessionContext({...usage, cached_input_tokens:0, cached_input_tokens_reported:false}));
  assert.equal(cache().dataset.cache, "unknown");
  await act(async () => cache().click());
  assert.match(popup()?.textContent || "", /Prompt cacheUnreported/);
  assert.doesNotMatch(popup()?.textContent || "", /Tokens reused/);
  await act(async () => { document.body.dispatchEvent(new MouseEvent("pointerdown", {bubbles:true})); });
  assert.equal(popup(), null);
  await act(async () => ingestSessionContext({...usage, cached_input_tokens:0, measurement:"estimated_projection"}));
  assert.equal(cache().dataset.cache, "unknown");
  assert.equal(host.querySelectorAll(".window-actions button").length, 3);
  await act(async () => root.render(<DeckApp api={{nativeWindowControls:true}}/>));
  assert.equal(host.querySelector(".window-actions"), null);
  assert.ok(host.querySelector(".titlebar[data-native-controls]"));

  setKernelInventoryContext(context);
  await act(async () => {setKernelInventoryConnection("connected"); root.render(<KernelManager/>);});
  const requestId = getKernelInventory().requestId;
  const row = {chat_id: "A", title: "Sample chat", generation: 1, state: "ready", busy: false,
    age_s: 120, idle_s: 30, resources: {process: {}, tree: {}, measurement_source: "unavailable"}};
  await act(async () => ingestKernelInventory({type: "kernel:inventory:result", request_id: "stale", items: [row]}));
  assert.equal(getKernelInventory().items.length, 2, "a stale reply preserves the last observed inventory");
  await act(async () => ingestKernelInventory({type: "kernel:inventory:result", request_id: requestId, items: [row]}));
  assert.match(host.textContent || "", /Unknown/);
  const memoryMetric = () => {
    const metric = [...host.querySelectorAll(".python-kernels__strip .deck-metric")].find(item => item.querySelector(".deck-metric__label")?.textContent === "Memory")!;
    return [metric.querySelector(".deck-metric__value")!.textContent, metric.querySelector(".deck-metric__detail")!.textContent];
  };
  assert.equal(memoryMetric()[0], "Unknown", "unmeasured kernels do not total zero bytes");
  const beforeRestart = getKernelInventory().items[0];
  await act(async () => {assert.ok(kernelCommand(beforeRestart, "restart"));});
  const restart = commands.find(command => command.type === "kernel:restart")!;
  assert.equal(restart.generation, 1);
  assert.equal(releaseKernel("A", 1), false, "restart already in progress");
  const reply = {type: "kernel:accepted", schema: "variant1.kernel-command.v1", operation: "restart",
    request_id: restart.request_id, chat_id: "A", result: {operation: "restart", runtime_chat_id: "A", status: "busy"}};
  await act(async () => ingestKernelInventory({...reply, chat_id: "B"}));
  assert.equal(getKernelInventory().actions.A.requestId, restart.request_id);
  await act(async () => ingestKernelInventory(reply));
  assert.match(getKernelInventory().error, /not confirmed/);
  const cell = {execution_id: "cell-A", run_id: "run-A"};
  await act(async () => ingestKernelInventory({type: "kernel:inventory:result", request_id: getKernelInventory().requestId,
    items: [{...row, state: "busy", busy: true, current_cell: cell}]}));
  assert.equal(kernelCommand(beforeRestart, "restart"), false);
  const activeCell = getKernelInventory().items[0];
  await act(async () => button("Interrupt").click());
  const interrupt = commands.find(command => command.type === "kernel:interrupt")!;
  assert.equal(interrupt.generation, 1);
  assert.equal(interrupt.execution_id, "cell-A");
  const interrupted = {...reply, request_id: interrupt.request_id, operation: "interrupt", result: {
    runtime_chat_id: "A", operation: "interrupt", status: "requested", kernel_generation: 1, execution_ids: ["cell-A"]}};
  await act(async () => ingestKernelInventory(interrupted));
  assert.equal(getKernelInventory().error, "");
  await act(async () => ingestKernelInventory({type: "kernel:inventory:result", request_id: getKernelInventory().requestId,
    items: [{...row, state: "busy", busy: true, current_cell: {...cell, execution_id: "cell-B"}}]}));
  assert.equal(kernelCommand(activeCell, "interrupt"), false, "the previous cell no longer owns this command");
  await act(async () => button("Interrupt").click());
  const secondInterrupt = commands.filter(command => command.type === "kernel:interrupt").at(-1)!;
  assert.equal(secondInterrupt.execution_id, "cell-B");
  await act(async () => ingestKernelInventory({...interrupted, request_id: secondInterrupt.request_id}));
  assert.match(getKernelInventory().error, /not confirmed/);
  await act(async () => ingestKernelInventory({type: "kernel:inventory:result", request_id: getKernelInventory().requestId, items: [row]}));
  assert.equal(releaseKernel("A", 2), false, "a confirmation for another generation cannot dispatch");
  await act(async () => button("Release session").click());
  assert.match(host.textContent || "", /background Python work/);
  await act(async () => button("Close kernel").click());
  const release = commands.find(command => command.type === "kernel:release")!;
  assert.equal(release.generation, 1);
  assert.equal(getKernelInventory().items.length, 1, "dispatch does not pretend release completed");
  await act(async () => ingestKernelInventory({type: "kernel:release:result", request_id: release.request_id,
    chat_id: "A", ok: false, error: "Stop the active run before closing this kernel."}));
  const refreshId = getKernelInventory().requestId;
  await act(async () => ingestKernelInventory({type: "kernel:inventory:result", request_id: refreshId, items: [{...row, generation: 2, busy: true}]}));
  assert.match(host.textContent || "", /Stop the active run/, "authoritative refresh must preserve a failed close explanation");
  assert.ok(button("Release session").disabled, "active runs cannot be released");
  assert.equal(host.querySelector(".python-kernel__now .deck-status")?.textContent, "Idle", "a chat between cells has an idle kernel even with a run admitted");
  await act(async () => {
    setKernelInventoryConnection("offline");
    ingestKernelInventory({type: "kernel:inventory:result", request_id: refreshId, items: []});
  });
  assert.equal(getKernelInventory().items.length, 1, "late replies cannot overwrite offline observations");

  // A history read lost to a disconnect must not refuse later reads, and an
  // open row reads its cells again once the backend is back.
  const historyReads = () => commands.filter(command => command.type === "kernel:history");
  await act(async () => setKernelInventoryConnection("connected"));
  await act(async () => host.querySelector<HTMLButtonElement>(".python-kernel__toggle")!.click());
  assert.equal(historyReads().length, 1, "opening a row reads its cells");
  const lost = historyReads()[0];
  await act(async () => setKernelInventoryConnection("offline"));
  assert.equal(getKernelInventory().history.A?.requestId, "", "a disconnect releases the pending history read");
  await act(async () => setKernelInventoryConnection("connected"));
  assert.equal(historyReads().length, 2, "an open row reads its cells again after a reconnect");
  const reread = historyReads()[1];
  assert.notEqual(reread.request_id, lost.request_id);
  await act(async () => ingestKernelInventory({type: "kernel:history", request_id: lost.request_id, chat_id: "A",
    items: [{sequence: 1, execution_id: "lost", status: "completed", label: "lost_cell()"}]}));
  assert.doesNotMatch(host.textContent || "", /lost_cell/, "a reply to the lost read is ignored");
  await act(async () => ingestKernelInventory({type: "kernel:history", request_id: reread.request_id, chat_id: "A",
    items: [{sequence: 2, execution_id: "x2", status: "completed", duration_ms: 40, label: "df.describe()"}]}));
  assert.match(host.textContent || "", /df\.describe\(\)/);

  // A cell that finishes while a history read is in flight gets exactly one
  // catch-up read once that reply lands.
  const observe = async (items: Record<string, unknown>[]) => {
    if (!getKernelInventory().requestId) await act(async () => {refreshKernelInventory();});
    const id = getKernelInventory().requestId;
    await act(async () => ingestKernelInventory({type: "kernel:inventory:result", request_id: id, items}));
  };
  const finished = (executionId: string) => ({...row, generation: 2, last_cell: {execution_id: executionId, status: "completed", duration_ms: 12}});
  await observe([finished("c3")]);
  assert.equal(historyReads().length, 3, "a finished cell rereads the open row");
  const inFlight = historyReads()[2];
  await observe([finished("c4")]);
  assert.equal(historyReads().length, 3, "a read in flight is not duplicated");
  await act(async () => ingestKernelInventory({type: "kernel:history", request_id: inFlight.request_id, chat_id: "A",
    items: [{sequence: 3, execution_id: "c3", status: "completed", label: "third_cell()"}]}));
  assert.equal(historyReads().length, 4, "the reply catches up on the cell that finished meanwhile");
  await act(async () => ingestKernelInventory({type: "kernel:history", request_id: historyReads()[3].request_id, chat_id: "A",
    items: [{sequence: 3, execution_id: "c3", status: "completed", label: "third_cell()"}, {sequence: 4, execution_id: "c4", status: "completed", label: "fourth_cell()"}]}));
  assert.equal(historyReads().length, 4, "exactly one catch-up read");
  assert.match(host.textContent || "", /fourth_cell\(\)/);

  // Memory sums measured kernels and marks the total partial when some are not.
  await observe([finished("c4"), {...row, chat_id: "B", title: "Measured chat", resources: {process: {rss_bytes: 128 * 1024 * 1024},
    tree: {rss_bytes: 256 * 1024 * 1024, processes: 2, complete: true}, measurement_source: "psutil"}}]);
  assert.deepEqual(memoryMetric(), ["≥ 256 MiB", "1 unmeasured"]);
  const ipc = new EventEmitter();
  let api: RuntimeApi = {};
  runInNewContext(readFileSync(path.join(__dirname, "../deck-preload.js"), "utf8"), {
    process: {platform: "win32"},
    require: () => ({ipcRenderer: ipc, contextBridge: {
      exposeInMainWorld: (_name: string, bridge: RuntimeApi) => { api = {onNavigate:bridge.onNavigate}; },
    }}),
  });
  await act(async () => root.render(<DeckApp api={api}/>));
  assert.equal(ipc.listenerCount("deck:navigate"), 1);
  await act(async () => root.render(null));
  assert.equal(ipc.listenerCount("deck:navigate"), 0);
  await act(async () => root.render(<DeckApp api={api}/>));
  assert.equal(ipc.listenerCount("deck:navigate"), 1, "remount has one preload navigation listener");
  await act(async () => { ipc.emit("deck:navigate", {}, "settings"); });
  assert.equal(getAppState().view, "settings", "the mounted Deck receives navigation");
  await act(async () => root.unmount()); host.remove();
  assert.equal(ipc.listenerCount("deck:navigate"), 0);
  console.log("Session experience: authoritative readiness, no auto-send, per-chat prompt cache and Mutation in the footer, correlated inventory, generation-fenced release, kernel history across reconnects and catch-up, and partial memory totals passed");
}
