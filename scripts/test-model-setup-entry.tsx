import assert from "node:assert/strict";
import {act, createRef} from "react";
import {createRoot} from "react-dom/client";
import {ModelPickerControl} from "../frontend/main-deck/src/chat/ModelPicker";
import {ingestDesktop, setDesktopConnection, setDesktopContext} from "../frontend/main-deck/src/desktopStore";
import {ingestGeneral, setGeneralConnection} from "../frontend/main-deck/src/generalStore";
import {ingestLocalModels, setLocalModelsConnection, setLocalModelsContext} from "../frontend/main-deck/src/localModelsStore";
import {ModelSetup} from "../frontend/main-deck/src/onboarding/ModelSetup";
import {__resetSessionContextStoreForTests, ingestSessionContext, requestSessionContext, setSessionContextConnection,
  setSessionContextContext} from "../frontend/main-deck/src/sessionContextStore";
import {setModelSetup} from "../frontend/main-deck/src/state/modelSetup";
import {__resetSessionStoreForTests, ingestSessions, noteDisplayedSession, setSessionConnection,
  setSessionContext} from "../frontend/main-deck/src/state/sessionStore";
import {ingest, setContext, setPlatformConnection} from "../frontend/main-deck/src/store";
import type {RuntimeApi, RuntimeContext} from "../frontend/main-deck/src/types";

const preference = "variant1.model-setup.v1";
const provider = {name: "fixture", display_name: "Fixture", auth_methods: ["api_key"]};
const optional = {name: "service", display_name: "Service", configured: true, auth_style: "optional", auth_methods: ["external"]};
const config = {type: "config", mode: "local", model_ready: false, oauth_by_provider: {}, providers: [provider, optional]};
const models = {type: "models", items: [], current: "", switching: false};
const session = {type: "chat:context", session_id: "draft", model_configured: false, model: "", route: "local", provider: "local"};
const sessions = {type: "chat:sessions", active_id: "draft", items: [{id: "draft", message_count: 0}]};

export async function runModelSetupCases() {
  const host = document.createElement("div");
  document.body.append(host);
  const root = createRoot(host);
  const sent: Record<string, unknown>[] = [];
  const previous = window.variant1Deck;
  let permissions = true;
  const api: RuntimeApi = {
    modelSetupOwner: true,
    desktopPermissionOnboarding: {
      pending: () => permissions,
      claim: () => { permissions = false; return true; },
      release: () => { permissions = true; },
    },
  };
  const runtime: RuntimeContext = {api, isOpen: () => true, send: event => { sent.push(event); return true; }, notify: () => {}};
  const last = (type: string) => {
    const command = sent.findLast(item => item.type === type);
    assert.ok(command, "Expected " + type);
    return command;
  };
  const open = () => !!host.querySelector("dialog.model-setup[open]");
  const button = (text: string) => {
    const target = [...(host.querySelector("dialog[open]") || host).querySelectorAll("button")].find(el => el.textContent?.startsWith(text));
    assert.ok(target, "Expected " + text + " in " + host.textContent);
    return target;
  };
  const click = async (label: string) => {
    const target = button(label);
    assert.equal(target.disabled, false, label);
    await act(async () => target.click());
  };
  const emit = async (...messages: Record<string, unknown>[]) => act(async () => {
    for (const message of messages) {
      ingest(message);
      ingestDesktop(message);
      ingestGeneral(message);
      ingestSessions(message);
      ingestSessionContext(message);
      ingestLocalModels(message);
    }
  });
  const local = async (operation: string, result: Record<string, unknown>) => emit({
    type: "local-models:result", operation, request_id: last("local-models:" + operation).request_id, ok: true, result,
  });
  const launch = async () => {
    await act(async () => root.render(null));
    setModelSetup({canResume: false, open: false});
    await act(async () => root.render(<>
      <textarea id="composer-input" defaultValue="Keep this draft"/>
      <ModelPickerControl sessionId="draft" open={false} disabled={false} buttonRef={createRef()} onToggle={() => {}}
        onClose={() => {}} onChoose={() => {}} onChooseReasoning={() => {}}/>
      <ModelSetup/>
    </>));
  };
  const draft = () => assert.equal(host.querySelector("textarea")?.value, "Keep this draft");
  const confirmSession = async (route: {provider: string; model: string; mode: string}) => {
    const applied = last("mode:set");
    assert.deepEqual(applied, {type: "mode:set", scope: "session", id: "draft", ...route, request_id: applied.request_id});
    await emit({type: "session:settings:ack", operation: "mode:set", request_id: applied.request_id,
      status: "applied", session_id: "draft", route});
    assert.equal(open(), true, "wait for actual readiness");
    await emit({...session, ...route, route: route.mode, model_configured: true});
    assert.equal(open(), false);
    assert.equal(window.localStorage.getItem(preference), "done");
    draft();
  };

  try {
    window.variant1Deck = api;
    setContext(runtime);
    setPlatformConnection("connected");
    setSessionContext(runtime);
    setSessionConnection("connected");
    setSessionContextContext(runtime);
    setSessionContextConnection("connected");
    setLocalModelsContext(runtime);
    setLocalModelsConnection("connected");
    setDesktopContext(runtime);
    setDesktopConnection("connected");
    setGeneralConnection("connected");
    requestSessionContext("draft");
    noteDisplayedSession("draft");
    await launch();
    await emit(sessions, {...config, type: "hello"}, models, session);
    assert.equal(open(), false);
    await emit({...config, providers: undefined});
    assert.equal(open(), false, "partial config is insufficient");
    await emit(config);
    assert.equal(open(), false, "wait for macOS onboarding");
    const desktop = {type: "desktop:status", platform: "darwin", ok: true, can_request_permissions: true,
      driver: {available: true, state: "running"}, permissions: {accessibility: false, screen_recording: false}};
    await emit({...desktop, request_id: last("desktop:status").request_id});
    assert.equal(open(), false, "do not overlap the permission request");
    await emit({...desktop, request_id: last("desktop:permissions:request").request_id, permission_request: {started: true}});
    assert.equal(open(), true);
    assert.equal(host.querySelectorAll(".welcome-garden").length, 1);
    await click("Set up later");
    assert.equal(open(), false);
    assert.equal(window.localStorage.getItem(preference), "later");
    await launch();
    assert.equal(open(), false);
    await click("Continue setup");
    await click("With a cloud provider");
    await click("Fixture");
    assert.equal(button("Check connection").disabled, true);
    await act(async () => host.querySelector<HTMLButtonElement>("[aria-label='Close model setup']")!.click());
    assert.equal(open(), false);
    draft();
    await click("Continue setup");
    assert.ok(host.querySelector("input[type=password]"), "resume on the account step");
    const input = host.querySelector<HTMLInputElement>("input[type=password]")!;
    await act(async () => {
      Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!.call(input, "test-value");
      input.dispatchEvent(new Event("input", {bubbles: true}));
    });
    await click("Add key");
    const credential = last("cloud:credential:add");
    assert.equal(credential.provider, "fixture");
    await emit({type: "cloud:credential:accepted", provider: "fixture", operation: "add", request_id: credential.request_id},
      {...config, providers: [{...provider, api_key_configured: true}]});
    assert.equal(input.value, "");
    assert.doesNotMatch(JSON.stringify(window.localStorage), /test-value/);
    await click("Check connection");
    await emit({type: "cloud:provider:checked", request_id: last("cloud:provider:check").request_id,
      provider: "fixture", connection: {state: "unavailable", checked_at: Date.now()/1000 - 1, detail: "No access"}});
    assert.match(host.textContent || "", /No access/);
    assert.equal(sent.some(item => item.type === "model:options"), false);
    await click("Check connection");
    await emit({type: "cloud:provider:checked", request_id: last("cloud:provider:check").request_id,
      provider: "fixture", connection: {state: "ready", checked_at: Date.now()/1000, detail: "Access checked"}});
    await emit({type: "model:options", request_id: last("model:options").request_id, session_id: "draft",
      providers: [{id: "fixture", mode: "cloud", models: [{id: "restricted", selectable: false}, "selected"]}]});
    assert.equal(host.querySelector<HTMLInputElement>("input[type=radio]")?.disabled, true);
    await click("Continue");
    assert.equal(sent.some(item => item.type === "mode:set"), false);
    await click("Use this model");
    const route = {mode: "cloud", provider: "fixture", model: "selected"};
    const command = last("mode:set");
    assert.deepEqual(command, {type: "mode:set", scope: "default", ...route, request_id: command.request_id});
    await emit({type: "mode:ack", request_id: "stale", status: "applied", route});
    assert.equal(last("mode:set"), command);
    await emit({type: "mode:ack", request_id: command.request_id, status: "rejected", error: "Save failed"});
    assert.match(host.textContent || "", /Save failed/);
    await click("Use this model");
    await emit({type: "mode:ack", request_id: last("mode:set").request_id, status: "applied", route});
    await confirmSession(route);

    await emit(config, session);
    await launch();
    assert.equal(open(), false, "completion persists");
    window.localStorage.removeItem(preference);

    // A disconnected default update is reconciled before retrying the draft.
    const account = {name: "account", display_name: "Subscription", auth_methods: ["oauth"]};
    const accountConfig = {...config, providers: [account]};
    await emit(accountConfig);
    await launch();
    await click("With a cloud provider");
    await click("Subscription");
    await click("Sign in with Subscription");
    const oauth = last("cloud:oauth:start");
    assert.equal(oauth.open_browser, true);
    await emit({type: "cloud:oauth:complete", provider: "account", request_id: oauth.request_id, status: {connected: true}});
    await click("Done");
    await click("Check connection");
    await emit({type: "cloud:provider:checked", request_id: last("cloud:provider:check").request_id,
      provider: "account", connection: {state: "ready", checked_at: Date.now()/1000, detail: "Access checked"}});
    await emit({type: "model:options", request_id: last("model:options").request_id, session_id: "draft",
      providers: [{id: "account", mode: "cloud", models: ["preferred"]}]});
    await click("Continue");
    await click("Use this model");
    const interrupted = last("mode:set");
    assert.equal(interrupted.scope, "default");
    await act(async () => { setPlatformConnection("offline"); setSessionContextConnection("offline"); });
    await act(async () => { setPlatformConnection("connected"); setSessionContextConnection("connected"); });
    assert.equal(sent.at(-1)?.type, "config:get");
    await emit({...accountConfig, mode: "cloud", provider: "account", cloud_model: "preferred", model_ready: true});
    assert.equal(last("mode:set"), interrupted, "do not retry writes on reconnect");
    assert.match(host.textContent || "", /Default saved/);
    await click("Use this model");
    await confirmSession({mode: "cloud", provider: "account", model: "preferred"});
    await emit(config, session);
    window.localStorage.removeItem(preference);
    api.modelSetupOwner = false;
    await launch();
    assert.equal(open(), false, "secondary windows cannot open setup");
    api.modelSetupOwner = true;
    for (const existing of [
      {...config, mode: "cloud"},
      {...config, providers: [{...provider, api_key_configured: true}]},
      {...models, current: "cold.gguf"},
      {...session, route: "cloud", model: "pinned"},
      {...sessions, items: [{id: "draft", message_count: 2}]},
    ]) {
      await emit(config, models, session, sessions, existing);
      await launch();
      assert.equal(open(), false, "skip existing profiles " + JSON.stringify(existing));
      await emit(config, models, session, sessions);
      assert.equal(open(), false, "clearing an existing profile later must not open setup");
    }
    await emit(config, sessions, session, {...models, switching: true});
    await launch();
    assert.equal(open(), false);
    await emit(models);
    assert.equal(open(), true);
    await click("On this");
    const inventory = {revision: 1, hardware: {ram_total_mb: 16384}, installed: [], supported_actions: ["search", "files", "download", "cancel"], jobs: []};
    await local("get", inventory);
    await emit({type: "inference:platform", local_runtime: {installed: false, supported: true}});
    assert.equal(sent.some(item => item.type === "local-models:search"), false, "query only with consent");
    await click("Browse");
    const repo = "publisher/model";
    await local("search", {items: [{repo}]});
    await click(repo);
    const source = {repo, revision: "commit", paths: ["first.gguf", "second.gguf"]};
    await local("files", {repo, revision: source.revision, variants: [
      {label: "Large", paths: ["large.gguf"], complete: true, bytes: 10 * 1024 ** 3},
      {label: "Partial", paths: ["broken"], complete: false, bytes: 100},
      {label: "Multipart", paths: source.paths, complete: true, bytes: 1024 ** 3},
    ]});
    assert.equal(host.querySelector<HTMLInputElement>("input[type=radio]:disabled")?.disabled, true);
    assert.equal(host.querySelector(".setup-catalog strong")?.textContent, "Multipart");
    assert.match(host.querySelector(".setup-file-info")?.textContent || "", /1.0 GB total download.*16 GB memory/);
    await click("Review download");
    await click("Install llama.cpp");
    assert.equal(last("inference:install").runtime_id, "llamacpp");
    await emit({type: "inference:install:job", runtime_id: "llamacpp", id: "engine", status: "running", progress: 25});
    assert.equal(host.querySelector("progress")?.value, 25);
    await emit({type: "inference:install:job", runtime_id: "llamacpp", id: "engine", status: "done"},
      {type: "inference:platform", local_runtime: {installed: true, supported: true}});
    assert.equal(sent.some(item => item.type === "local-models:download"), false);
    await click("Download 1.0 GB");
    const download = last("local-models:download");
    assert.deepEqual(download, {type: "local-models:download", request_id: download.request_id, ...source});
    await local("download", {});
    const job = {id: "download", repo, request_id: download.request_id, status: "running", phase: "Fetching", done_bytes: 500, total_bytes: 1000};
    await local("get", {...inventory, jobs: [job]});
    assert.equal(host.querySelector("progress")?.value, 500);
    await click("Cancel download");
    assert.equal(last("local-models:cancel").job_id, "download");
    await local("cancel", {});
    await local("get", {...inventory, jobs: [{...job, status: "cancelled"}]});
    await click("Download 1.0 GB");
    await local("download", {});
    const installed = {id: "local", name: "first.gguf", path: "/models/first.gguf", source};
    await local("get", {...inventory, installed: [installed], jobs: [{...job, request_id: last("local-models:download").request_id, status: "done"}]});
    await click("Continue");
    await emit({...config, mode:"cloud"});
    await click("Use this model");
    const localSave = last("mode:set");
    assert.equal(localSave.scope, "default");
    assert.equal(localSave.expected_local_model, installed.path);
    assert.equal(localSave.model, undefined);
    await emit({type:"mode:ack", request_id:localSave.request_id, status:"applied",
      route:{mode:"local", provider:"local", model:"/models/other.gguf"}});
    assert.equal(last("mode:set"), localSave, "the chat must stay unchanged after a mismatched default receipt");
    assert.match(host.textContent || "", /default model was not confirmed/);
    await emit(config);
    await click("Use this model");
    await confirmSession({mode: "local", provider: "local", model: installed.path});
    assert.equal(sent.some(item => item.type === "chat" || item.type === "chat:send"), false);
  } finally {
    await act(async () => root.unmount());
    host.remove();
    window.variant1Deck = previous;
    window.localStorage.removeItem(preference);
    setModelSetup({canResume: false, open: false});
    setGeneralConnection("offline");
    setPlatformConnection("offline");
    setLocalModelsConnection("offline");
    setDesktopConnection("offline");
    __resetSessionStoreForTests();
    __resetSessionContextStoreForTests();
  }
  console.log("First-run model setup, cloud and local confirmation, pause, and draft recovery passed");
}
