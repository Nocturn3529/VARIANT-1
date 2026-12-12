import assert from "node:assert/strict";
import {runModelSetupCases} from "./test-model-setup-entry";
import {act} from "react";
import {createRoot} from "react-dom/client";
import {BackendClient, type BackendStatus} from "../frontend/main-deck/src/runtime/BackendClient";
import {DeckRuntime} from "../frontend/main-deck/src/runtime/DeckRuntime";
import {installDeckRuntime} from "../frontend/main-deck/src/runtime/runtimeBridge";
import {installDockedChatBridge} from "../frontend/main-deck/src/runtime/viewIdentity";
import {StartupCover} from "../frontend/main-deck/src/ui/StartupCover";
import {desktopSettingsCategory} from "../frontend/main-deck/src/state/appStore";
import {getToastState} from "../frontend/main-deck/src/state/toastStore";
import {SettingsPageContent} from "../frontend/main-deck/src/SettingsPageContent";
import {openDetachedChat} from "../frontend/main-deck/src/workbench/chatWindowStore";
import {ingestGeneral, openUserModelFolder} from "../frontend/main-deck/src/generalStore";
import {openPluginsFolder} from "../frontend/main-deck/src/pluginsStore";
import type {RuntimeApi} from "../frontend/main-deck/src/types";

const failure = {status: "failed", terminal: true, detail: "The backend is missing. Repair or reinstall VARIANT-1."};
const tick = () => new Promise(resolve => setImmediate(resolve));

async function testStatusReplay() {
  let resolveStatus!: (value: BackendStatus) => void, emit!: (status: BackendStatus) => void;
  let lookups = 0;
  const timers = new Set<() => void>();
  const client = new BackendClient({
    api: {
      getBackendInfo: async () => { lookups++; return null; },
      onBackendStatus: listener => { emit = listener; },
      getBackendStatus: () => new Promise(resolve => { resolveStatus = resolve; }),
    },
    scheduler: {
      setTimeout: fn => { timers.add(fn); return fn; },
      clearTimeout: token => { timers.delete(token as () => void); },
    },
  });
  client.start();
  emit(failure);
  resolveStatus({status: "ready"});
  await tick();
  assert.equal(client.getLaunchStatus().detail, failure.detail, "stale snapshots cannot erase newer failures");
  client.connect();
  await tick();
  assert.equal(lookups, 1);
  assert.equal(timers.size, 0, "a terminal failure does not poll indefinitely");
  emit({status: "ready"});
  await tick();
  assert.equal(lookups, 2, "ready resumes connection after a retry");
  assert.equal(timers.size, 1);
  emit(failure);
  assert.equal(timers.size, 0, "failure also cancels a scheduled reconnect");
  client.stop();
}

export async function run() {
  await testStatusReplay();
  await runModelSetupCases();
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  const click = async (label: string) => {
    const button = Array.from(host.querySelectorAll("button")).find(el => el.textContent === label);
    assert.ok(button, label);
    await act(async () => button.click());
  };
  const calls: string[] = [];
  let emit!: (status: BackendStatus) => void;
  const api: RuntimeApi = {
    getBackendInfo: async () => null,
    getBackendStatus: async () => failure,
    onBackendStatus: callback => { emit = callback; },
    openMonitor: async () => { calls.push("logs"); return {ok: true}; },
    retryBackend: async () => { calls.push("retry"); return {ok: true}; },
    openDeckSettings: async category => { calls.push(category); return {ok: true}; },
    openMainWindow: async () => { calls.push("main"); return {ok: true}; },
    openChatWindow: async () => ({ok: false, error: "Chat load failed"}),
  };
  window.variant1Deck = api;
  Object.defineProperty(window.HTMLCanvasElement.prototype, "getContext", {value: () => null});
  const runtime = new DeckRuntime({api});
  installDeckRuntime(runtime);
  try {
    runtime.start();
    await tick();
    await act(async () => root.render(<StartupCover/>));
    assert.match(host.textContent || "", /Repair or reinstall/);
    assert.doesNotMatch(host.textContent || "", /automatically/);
    await click("Open logs");
    await click("Retry");
    assert.deepEqual(calls, ["logs", "retry"]);
    await act(async () => emit({status: "failed", detail: "Waiting for automatic recovery."}));
    assert.match(host.textContent || "", /retry automatically/);
    await act(async () => emit(failure));
    await act(async () => root.render(null));
    await openDetachedChat("one", "Chat");
    assert.equal(getToastState().message, "Chat load failed");
    assert.equal(await openUserModelFolder(), false);
    assert.equal(await openPluginsFolder(), false);
    ingestGeneral({type: "config", voice: {stt: {provider: "local", local_available: false}}});
    for (const docked of [false, true]) {
      window.history.replaceState({}, "", "/?detached_chat=test" + (docked ? "&docked=1" : ""));
      if (docked) {
        Object.defineProperty(window, "parent", {configurable: true, value: {
          location: {origin: window.location.origin, pathname: "/frontend/main-deck/index.html"}, variant1Deck: api,
        }});
        delete window.variant1Deck;
        installDockedChatBridge();
        assert.equal(window.variant1Deck?.retryBackend, undefined, "the bridge cannot restart the backend");
      }
      await act(async () => root.render(<StartupCover/>));
      await click("Open main window");
      assert.equal(calls.at(-1), "main");
      for (const category of ["general", "local-models", "plugins", "voice", "about"] as const) {
        assert.equal(desktopSettingsCategory("settings:" + category), category);
        await act(async () => root.render(<SettingsPageContent category={category}/>));
        assert.doesNotMatch(host.textContent || "", /Start hidden in the tray|Open folder/);
        await click("Open in main window");
        assert.equal(calls.at(-1), category);
      }
    }
    assert.equal(desktopSettingsCategory("settings:invalid"), undefined);
    window.history.replaceState({}, "", "/");
    await act(async () => root.render(<SettingsPageContent category="general"/>));
    assert.match(host.textContent || "", /Start hidden in the tray/);
  } finally {
    await act(async () => root.unmount());
    runtime.stop();
    host.remove();
  }
  console.log("Deck startup, failure replay, manual recovery and detached/docked settings handoff passed");
}
