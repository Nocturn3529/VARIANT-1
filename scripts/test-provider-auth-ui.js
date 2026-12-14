"use strict";
const assert = require("node:assert/strict"), path = require("node:path"), Module = require("node:module");
const {buildSync} = require("esbuild"), {JSDOM} = require("jsdom");
const root = path.resolve(__dirname, "..");
const dom = new JSDOM('<div id="root"></div>', {url: "http://localhost"});
global.window = dom.window; global.document = dom.window.document;
Object.defineProperty(global, "navigator", {value: dom.window.navigator, configurable: true});
global.IS_REACT_ACT_ENVIRONMENT = true;
dom.window.HTMLElement.prototype.showPopover=function(){};
global.ResizeObserver=class {observe(){} disconnect(){}};
global.requestAnimationFrame=callback=>callback();
function actions(name){return document.querySelector(`[aria-label="Account actions for ${name}"]`);}
function openActions(name){
  const trigger=actions(name);assert.ok(trigger);
  React.act(()=>{trigger.focus();trigger.click();});
  const action=document.querySelector('[role="menuitem"]');
  assert.ok(action);assert.equal(document.activeElement,action);return action;
}
dom.window.HTMLDialogElement.prototype.showModal = function () {this.open = true;};
dom.window.HTMLDialogElement.prototype.close = function () {this.open = false;};
const React = require("react"), {createRoot} = require("react-dom/client");
const output = buildSync({stdin: {contents: `
  export * from "./store";
  export {ProviderAccounts, ProviderKeys, LocalRuntimePanel} from "./ProviderCenter";
  export {LocalSetup} from "./onboarding/LocalSetup";
  export {CloudSetup} from "./onboarding/CloudSetup";
  export {setModelSetup} from "./state/modelSetup";
  export * from "./localModelsStore";
  export {Overlay} from "./ui/Overlay";
`, resolveDir: path.join(root, "frontend/main-deck/src"), loader: "ts"},
  bundle: true, platform: "node", format: "cjs", jsx: "automatic", external: ["react", "react-dom"], write: false, logLevel: "silent"}).outputFiles[0].text;
const compiled = new Module(__filename + ".bundle", module); compiled.filename = __filename; compiled.paths = module.paths; compiled._compile(output, __filename);
const api = compiled.exports, sent = [];
api.setContext({send: payload => {sent.push(payload); return true;}});
api.ingest({type: "config", providers: [{name: "minimax-oauth", display_name: "MiniMax", auth_methods: ["oauth"]}, {name: "minimax-oauth-cn", display_name: "MiniMax China", auth_methods: ["oauth"]}], oauth_by_provider: {"minimax-oauth-cn": {connected: true}}});
let parentClosed = 0;
const mount = createRoot(document.getElementById("root"));
React.act(() => mount.render(React.createElement(api.Overlay, {onClose: () => parentClosed++, labelledBy: "settings"}, React.createElement(api.ProviderAccounts))));
assert.match(document.body.textContent, /MiniMax China/);
assert.match([...document.querySelectorAll('.provider-account-row__title')].find(row => row.textContent.includes('MiniMax China')).textContent, /Account saved/);
React.act(() => api.beginOAuthFlow("minimax-oauth"));
const old = sent.at(-1); assert.ok(old.request_id);
React.act(() => api.ingest({type: "cloud:oauth:pending", provider: old.provider, request_id: old.request_id, verification_url: "https://example.com/verify", user_code: "OLD-CODE"}));
assert.equal(document.querySelectorAll("dialog[open]").length, 2);
React.act(() => document.querySelector(".provider-oauth-overlay").dispatchEvent(new dom.window.Event("cancel", {cancelable: true, bubbles: true})));
assert.equal(parentClosed, 0, "Escape closes OAuth without closing Settings");
assert.equal(api.getPlatformState().oauthFlow.phase, "idle", "cancel dismisses without waiting for acknowledgement");
assert.equal(sent.at(-1).request_id, old.request_id);
assert.equal(sent.at(-1).type, "cloud:oauth:cancel");
React.act(() => api.beginOAuthFlow("minimax-oauth")); const fresh = sent.at(-1);
assert.notEqual(fresh.request_id, old.request_id);
for (const event of ["pending", "error", "busy", "complete", "cancelled"]) React.act(() => api.ingest({type: `cloud:oauth:${event}`, provider: old.provider, request_id: old.request_id, cancelled: true, user_code: "OLD-CODE"}));
assert.equal(api.getPlatformState().oauthFlow.phase, "starting", "old same-provider events cannot affect a new flow");
React.act(() => api.ingest({type: "cloud:oauth:pending", provider: fresh.provider, request_id: fresh.request_id, user_code: "NEW-CODE"}));
assert.equal(api.getPlatformState().oauthFlow.userCode, "NEW-CODE");
React.act(() => api.ingest({type: "cloud:oauth:complete", provider: fresh.provider, request_id: fresh.request_id, status: {connected: true}}));
assert.equal(api.getPlatformState().config.oauth_by_provider["minimax-oauth"].connected, true);
React.act(() => api.ingest({type: "cloud:oauth:pending", provider: fresh.provider, request_id: fresh.request_id, user_code: "LATE"}));
assert.equal(api.getPlatformState().oauthFlow.phase, "complete", "settled flows cannot regress to pending");
React.act(() => {
  api.dismissOAuthFlow();
  api.setPlatformConnection("connected");
  api.ingest({type: "config", providers: [{name: "hermes", display_name: "Hermes Agent (Nous OAuth)", auth_methods: ["oauth", "external"], configured: true}, {name: "lmstudio", display_name: "LM Studio", auth_methods: ["external"], configured: true}], oauth_by_provider: {hermes: {connected: false}}});
});
assert.equal([...document.querySelectorAll('.provider-account-row:not(.provider-account-row--local) .provider-account-row__title')].every(row => row.textContent.includes('Not checked')), true, "optional authentication does not imply a connection");
React.act(() => document.querySelector('[aria-label="Check Hermes Agent (Nous OAuth) connection"]').click());
const check = sent.at(-1);
assert.equal(check.type, "cloud:provider:check");
React.act(() => api.ingest({type: "cloud:provider:checked", provider: "hermes", request_id: "stale", connection: {state: "ready"}}));
assert.equal(api.getPlatformState().config.providers[0].connection, undefined);
React.act(() => api.ingest({type: "cloud:provider:checked", provider: "hermes", request_id: check.request_id, connection: {state: "unavailable", checked_at: Date.now()/1000, detail: "Reconnect account"}}));
assert.match(document.body.textContent, /Unavailable/);
React.act(() => [...document.querySelectorAll('.provider-account-row__main')].find(row => row.textContent.includes('Hermes')).click());
assert.equal(sent.at(-1).type, "cloud:oauth:start", "external Hermes can reconnect from Settings");
assert.equal(sent.at(-1).provider, "hermes");
const confirmations = [];
dom.window.confirm = text => {confirmations.push(text); return true;};
React.act(()=>api.dismissOAuthFlow());
assert.equal(openActions("Hermes Agent (Nous OAuth)").textContent,"Sign out of Hermes Agent");
React.act(()=>document.dispatchEvent(new dom.window.KeyboardEvent("keydown",{key:"Escape",bubbles:true,cancelable:true})));
assert.equal(document.querySelector('[role="menuitem"]'),null);
assert.equal(document.activeElement,actions("Hermes Agent (Nous OAuth)"));
const hermesSignOut=openActions("Hermes Agent (Nous OAuth)");
React.act(()=>hermesSignOut.click());
assert.equal(sent.at(-1).type, "cloud:oauth:disconnect");
assert.match(confirmations[0], /also signs Hermes out/);
React.act(() => api.ingest({type: "config", providers: [{name: "xai", display_name: "xAI", auth_methods: ["oauth"]}], oauth_by_provider: {xai: {connected: false, stored: true}}}));
assert.ok(actions("xAI"), "expired stored grants can still be removed");
React.act(() => {
  api.dismissOAuthFlow();
  api.ingest({type: "config", providers: [{name: "fixture", display_name: "Fixture", auth_methods: ["api_key"]}], credentials_by_provider: {fixture: []}, credential_revision_by_provider: {fixture: 0}});
  mount.render(React.createElement(api.ProviderKeys));
});
const findButton = text => [...document.querySelectorAll("button")].find(button => button.textContent === text);
React.act(() => document.querySelector('.provider-key-row__label').click());
const oldList = sent.at(-1); assert.equal(oldList.type,"cloud:credential:list"); assert.ok(oldList.request_id);
const keyInput = document.querySelector('input[type="password"]');
React.act(() => {
  Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value").set.call(keyInput, "fixture-key-not-real");
  keyInput.dispatchEvent(new dom.window.Event("input", {bubbles: true}));
});
React.act(() => {findButton("Add key").click(); findButton("Add key")?.click();});
const add = sent.at(-1); assert.equal(add.type, "cloud:credential:add");
assert.equal(sent.filter(item => item.type === "cloud:credential:add").length, 1, "rapid submit adds once");
assert.equal(keyInput.value, "fixture-key-not-real", "secret retained until an acknowledgement");
React.act(() => api.ingest({type: "cloud:credential:accepted", provider: "fixture", request_id: "unrelated", operation: "add"}));
assert.equal(keyInput.value, "fixture-key-not-real");
React.act(() => api.ingest({type: "cloud:credential:accepted", provider: "fixture", request_id: add.request_id, operation: "add"}));
assert.equal(keyInput.value, "", "accepted secret cleared from input");
const keys = [{id: "key-one", label: "First", priority: 1, enabled: true, status: "ready"}, {id: "key-two", label: "Second", priority: 2, enabled: true, status: "ready"}];
React.act(() => api.ingest({type: "cloud:credential:items", provider: "fixture", items: keys, strategy: "priority", revision: 1}));
assert.equal(document.querySelectorAll('.provider-pool-item').length, 2);
React.act(() => api.ingest({type:"cloud:credential:items",provider:"fixture",request_id:oldList.request_id,items:[],strategy:"priority",revision:99}));
assert.equal(document.querySelectorAll('.provider-pool-item').length,2,"superseded list replies cannot replace newer state even with another revision");
assert.equal(JSON.stringify(api.getPlatformState()).includes("fixture-key-not-real"), false, "secret never enters shared state");
React.act(() => findButton("Disable").click());
const disable = sent.at(-1); assert.equal(disable.credential_id, "key-one"); assert.equal(disable.enabled, false);
React.act(() => api.ingest({type: "cloud:credential:accepted", provider: "fixture", request_id: disable.request_id, operation: "enable"}));
React.act(() => api.ingest({type: "cloud:credential:items", provider: "fixture", items: [{...keys[0], enabled: false}, keys[1]], strategy: "priority", revision: 2}));
assert.ok(findButton("Enable"));
React.act(() => api.ingest({type:"config",credentials_by_provider:{fixture:keys},credential_strategy_by_provider:{fixture:"round_robin"},credential_revision_by_provider:{fixture:1}}));
assert.ok(findButton("Enable"),"older config broadcasts cannot undo a newer credential snapshot");
assert.equal(api.getPlatformState().config.credential_strategy_by_provider.fixture,"priority");
React.act(() => api.ingest({type:"cloud:credential:items",provider:"fixture",items:keys,strategy:"priority",revision:1}));
assert.ok(findButton("Enable"),"older unsolicited snapshots are fenced");
React.act(() => api.ingest({type:"config",credentials_by_provider:{fixture:keys}}));
assert.ok(findButton("Enable"),"unversioned config cannot overwrite a versioned snapshot");
dom.window.confirm = () => true;
React.act(() => findButton("Remove").click());
const remove = sent.at(-1); assert.equal(remove.type, "cloud:credential:remove"); assert.equal(remove.credential_id, "key-one");
React.act(() => {
  api.ingest({type: "cloud:credential:accepted", provider: "fixture", request_id: remove.request_id, operation: "remove"});
  api.ingest({type: "cloud:credential:items", provider: "fixture", items: [keys[1]], strategy: "priority", revision: 3});
});
assert.equal(document.querySelectorAll('.provider-pool-item').length, 1); assert.match(document.querySelector('.provider-pool-item').textContent, /Second/);
const strategy = document.querySelector('.provider-pool-label select');
React.act(() => {strategy.value = "round_robin"; strategy.dispatchEvent(new dom.window.Event("change", {bubbles: true}));});
assert.equal(sent.at(-1).type, "cloud:credential:strategy:set"); assert.equal(sent.at(-1).strategy, "round_robin");
function checkOpenCodeGo() {
  const go = {name: "opencode-go", display_name: "OpenCode Go", auth_methods: ["api_key"], credential_env_vars: ["OPENCODE_GO_API_KEY"],
    description: "Use OpenCode Go with browser sign-in through OpenCode Console or a workspace API key."};
  const dual = {...go, auth_methods: ["oauth", "api_key"]};
  const zen = {name: "opencode-zen", display_name: "OpenCode Zen", auth_methods: ["api_key"]};
  const configure = (providers, accounts = {}) => React.act(() => api.ingest({type: "config", providers, oauth_by_provider: accounts}));
  const reply = (attempt, event, payload = {}) => React.act(() => api.ingest({
    type: `cloud:oauth:${event}`, provider: go.name, request_id: attempt.request_id, ...payload,
  }));
  const click = node => { assert.ok(node); React.act(() => node.click()); };
  const dialog = () => document.querySelector(".provider-oauth-overlay[open]");
  const goKey = () => document.querySelector('[aria-label="OpenCode Go API key"]');
  const enter = (field, value) => React.act(() => {
    Object.getOwnPropertyDescriptor(dom.window.HTMLInputElement.prototype, "value").set.call(field, value);
    field.dispatchEvent(new dom.window.Event("input", {bubbles: true}));
  });
  const checkKeyPage = () => {
    assert.ok(goKey());
    assert.doesNotMatch(document.body.textContent, /OpenCode Console|browser sign-in|OAuth|reconnect/i);
    assert.equal(dialog(), null);
  };
  const accountButton = () => document.querySelector('[aria-label="Sign in with OpenCode Console for OpenCode Go"]');
  const signOut = () => actions("OpenCode Go");
  const verify = {verification_url: "https://opencode.ai/console/device", user_code: "ABCD-1234"};

  const firstKeyCommand = sent.length;
  configure([go, zen]);
  checkKeyPage();
  configure([dual, zen], {[go.name]: {connected: true, stored: true}});
  click(goKey().closest("article").querySelector(".provider-key-row__label"));
  assert.match(goKey().closest("article").textContent, /No stored keys/);
  checkKeyPage();
  configure([dual, zen]);
  checkKeyPage();
  const search = document.querySelector('[aria-label="Search API-key providers"]');
  enter(search, "OpenCode Console");
  assert.equal(goKey(), null, "account sign-in copy is not indexed by the key search");
  enter(search, "OPENCODE_GO_API_KEY");
  assert.ok(goKey());
  enter(search, "");
  const keyField = goKey();
  enter(keyField, "fixture-go-key");
  click(keyField.form.querySelector("button"));
  const add = sent.at(-1);
  assert.equal(add.type, "cloud:credential:add");
  assert.equal(add.provider, go.name);
  assert.equal(add.key, "fixture-go-key");
  assert.ok(sent.slice(firstKeyCommand).every(command => command.type.startsWith("cloud:credential:")));
  React.act(() => {
    api.ingest({type: "cloud:credential:accepted", provider: go.name, request_id: add.request_id, operation: "add"});
    api.ingest({type: "cloud:credential:items", provider: go.name, items: [{id: "go-key", label: "Go key", enabled: true}], revision: 1});
    api.ingest({type: "config", providers: [{...dual, connection: {state: "ready", checked_at: Date.now() / 1000, detail: "Connection checked"}}, zen]});
    mount.render(React.createElement(api.ProviderAccounts));
  });
  assert.equal(signOut(), null, "a working API key does not create a browser account");
  assert.match(accountButton().textContent, /Signed out/);
  click(accountButton());
  const first = sent.at(-1);
  assert.deepEqual(first, {type: "cloud:oauth:start", provider: go.name, request_id: first.request_id, open_browser: true});
  assert.ok(first.request_id);
  assert.equal(dialog().querySelector("h3").textContent, "Sign in with OpenCode Console");
  reply(first, "pending", verify);
  assert.equal(dialog().querySelector("a").href, verify.verification_url);
  assert.equal(dialog().querySelector('[aria-label="Copy device code"]').textContent, "ABCD–1234");
  assert.match(dialog().textContent, /workspace with your Go subscription/);
  React.act(() => mount.render(React.createElement(api.ProviderKeys)));
  checkKeyPage();
  React.act(() => mount.render(React.createElement(api.ProviderAccounts)));
  assert.equal(dialog().querySelector("a").href, verify.verification_url);
  click(findButton("Cancel"));
  assert.deepEqual(sent.at(-1), {type: "cloud:oauth:cancel", provider: go.name, request_id: first.request_id});
  reply(first, "complete", {status: {connected: true}});
  assert.equal(dialog(), null);
  assert.equal(api.getPlatformState().config.oauth_by_provider[go.name], undefined);
  click(accountButton());
  const second = sent.at(-1);
  assert.notEqual(second.request_id, first.request_id);
  reply(first, "error", {error: "Stale error"});
  assert.equal(api.getPlatformState().oauthFlow.phase, "starting");
  reply(second, "pending", verify);
  const error = "This workspace has no Go coding models. Choose the workspace with your OpenCode Go subscription.";
  reply(second, "error", {error});
  assert.equal(dialog().querySelector('[role="alert"] p').textContent, error);
  assert.equal(dialog().querySelector('[aria-label="Copy device code"]'), null);
  click(findButton("Close"));

  click(accountButton());
  reply(sent.at(-1), "complete", {status: {connected: true, stored: true}});
  assert.match(dialog().querySelector('[role="status"]').textContent, /OpenCode Console is connected/);
  click(findButton("Done"));
  assert.ok(signOut());
  dom.window.confirm = text => { assert.match(text, /OpenCode Console/); return true; };
  const item=openActions("OpenCode Go");assert.equal(item.textContent,"Sign out of OpenCode Console");click(item);
  assert.deepEqual(sent.at(-1), {type: "cloud:oauth:disconnect", provider: go.name});
  React.act(() => api.ingest({type: "cloud:oauth:disconnected", provider: go.name, status: {connected: false, stored: false}}));
  assert.equal(signOut(), null);
  assert.match(accountButton().textContent, /Signed out/);
  assert.equal(api.getPlatformState().config.credentials_by_provider[go.name][0].id, "go-key");

  click(accountButton());
  const interrupted = sent.at(-1);
  reply(interrupted, "pending", verify);
  React.act(() => api.setPlatformConnection("offline"));
  assert.match(dialog().querySelector('[role="alert"]').textContent, /Sign-in was interrupted/);
  assert.equal(dialog().querySelector("a"), null);
  const beforeCancel = sent.length;
  click(findButton("Cancel sign-in"));
  assert.equal(dialog(), null);
  assert.equal(sent.length, beforeCancel);
  React.act(() => api.setPlatformConnection("connected"));
  assert.deepEqual(sent.at(-1), {type: "cloud:oauth:cancel", provider: go.name, request_id: interrupted.request_id});
  React.act(() => { api.setPlatformConnection("offline"); api.setPlatformConnection("connected"); });
  assert.equal(sent.length, beforeCancel + 1, "a delivered cancellation is not sent again");
}

function checkGoogleAccounts() {
  const providers = [
    {name: "gemini", display_name: "Google Gemini", auth_methods: ["api_key"]},
    {name: "anthropic", display_name: "Anthropic", auth_methods: ["api_key"]},
    {name: "gemini-oauth", display_name: "Gemini API (Google Cloud)", auth_methods: ["oauth"]},
    {name: "google-antigravity", display_name: "Google AI subscription", auth_methods: ["oauth"]},
  ];
  const configure = accounts => React.act(() => api.ingest({type: "config", providers, oauth_by_provider: accounts}));
  React.act(() => {
    api.dismissOAuthFlow();
    mount.render(React.createElement(api.ProviderAccounts));
  });
  configure({});
  const list = document.querySelector(".provider-account-list").textContent;
  assert.match(list, /Google AI subscription/);
  assert.ok(document.querySelector('[aria-label="Connect or reconnect Google AI subscription"]'));
  assert.equal(actions("Google AI subscription"), null);
  assert.doesNotMatch(list, /Gemini|Retired Google connection|Claude/);
  assert.equal(findButton("Remove saved Gemini project connection"), undefined);
  configure({"google-antigravity": {stored: true}, "gemini-oauth": {stored: true}});
  const guidance = document.querySelector(".provider-account-guidance");
  assert.match(guidance.textContent, /Max, Ultra and Team/);
  assert.match(guidance.textContent, /Google AI Pro and Ultra/);
  dom.window.confirm = () => false;
  const before = sent.length;
  React.act(() => findButton("Remove saved Gemini project connection").click());
  assert.equal(sent.length, before);
  dom.window.confirm = () => true;
  const accountAction=openActions("Google AI subscription");React.act(()=>accountAction.click());
  assert.deepEqual(sent.at(-1), {type: "cloud:oauth:disconnect", provider: "google-antigravity"});
  React.act(() => api.ingest({type: "cloud:oauth:disconnected", provider: "google-antigravity", status: {stored: false, connected: false}}));
  assert.equal(actions("Google AI subscription"), null);
  for (const [provider, label] of [["gemini-oauth", "Gemini project"]]) {
    const button = () => findButton(`Remove saved ${label} connection`);
    React.act(() => button().click());
    assert.deepEqual(sent.at(-1), {type: "cloud:oauth:disconnect", provider});
    React.act(() => api.ingest({type: "cloud:oauth:disconnected", provider, status: {stored: false, connected: false}}));
    assert.ok(!button());
  }
  React.act(() => mount.render(React.createElement(api.ProviderKeys)));
  assert.ok(document.querySelector('[aria-label="Anthropic API key"]'));
  assert.ok(document.querySelector('[aria-label="Google Gemini API key"]'));
  assert.equal(document.querySelector(".provider-account-guidance"), null);
}

function checkLocalEngineRequests() {
  const ids = new Set();
  const job = {id: "install-one", runtime_id: "llamacpp", status: "running", progress: 40};
  const update = (jobs, installed = false) => React.act(() => api.ingest({type: "inference:platform",
    local_runtime: {supported: true, installed, managed_installed: installed, update_available: installed},
    install_jobs: jobs}));
  const click = text => {
    const button = [...document.querySelectorAll("button")].find(b => b.textContent.trim() === text);
    assert.ok(button && !button.disabled, text);
    React.act(() => button.click());
  };
  const request = (text, expected) => {
    const before = sent.length;
    click(text);
    assert.equal(sent.length, before + 1);
    const {request_id, ...body} = sent.at(-1);
    assert.deepEqual(body, expected);
    assert.equal(typeof request_id, "string");
    assert.match(request_id, /^[a-zA-Z0-9_-]{1,128}$/);
    assert.ok(!ids.has(request_id));
    ids.add(request_id);
  };
  const start = {type: "inference:install", runtime_id: "llamacpp", target_id: "managed-binary:llamacpp",
    operation: "install", backend: "auto"};
  const cancel = {type: "inference:install:cancel", id: job.id};
  update([]);
  React.act(() => mount.render(React.createElement(api.LocalRuntimePanel)));
  request("Install the local engine", start);
  update([job]);
  request("Cancel", cancel);
  update([], true);
  request("Update the local engine", {...start, operation: "update"});
  update([]);
  api.setLocalModelsContext({send: payload => {sent.push(payload); return true;}});
  api.setLocalModelsConnection("connected");
  api.setModelSetup({open: true});
  React.act(() => mount.render(React.createElement(api.LocalSetup)));
  const get = sent.findLast(value => value.type === "local-models:get");
  React.act(() => api.ingestLocalModels({type: "local-models:result", operation: "get", request_id: get.request_id,
    ok: true, result: {revision: 1, installed: [{id: "one", name: "Demo.gguf", path: "Demo.gguf"}],
      jobs: [], supported_actions: []}}));
  React.act(() => document.querySelector('input[name="setup-model"]').click());
  click("Use installed model");
  request("Install llama.cpp", start);
  update([job]);
  request("Cancel installation", cancel);
  React.act(() => api.setLocalModelsConnection("offline"));
}

function checkLmStudioReview() {
  const address = "http://127.0.0.1:1234/v1";
  const provider = {name: "lmstudio", display_name: "LM Studio", origin: {kind: "builtin"}, custom: false,
    auth_methods: ["external"], auth_style: "optional", api_style: "openai", configured: true, base_url: address,
    base_url_editable: false, models_url: "", credential_count: 1, api_key_configured: true};
  const key = {id: "fixture", enabled: true, base_url: ""};
  function update(revision, changes = {}, keys = [key]) {
    React.act(() => api.ingest({type: "config", mode: "cloud", model_ready: false, providers: [{...provider, ...changes}],
      credentials_by_provider: {lmstudio: keys}, credential_revision_by_provider: {lmstudio: revision}}));
  }
  const dialog = () => document.querySelector("dialog.deck-confirm-dialog[open]");
  const click = button => React.act(() => { assert.ok(button && !button.disabled); button.click(); });
  const requests = () => sent.filter(value => value.type === "cloud:provider:check" && value.provider === "lmstudio");
  const ids = new Set();
  function receive(expected) {
    const request = requests().at(-1);
    assert.match(request.request_id, /^[a-zA-Z0-9_.:-]{1,128}$/);
    assert.ok(!ids.has(request.request_id));
    ids.add(request.request_id);
    assert.deepEqual(request, {type: "cloud:provider:check", provider: "lmstudio", request_id: request.request_id,
      check_desktop: true, ...expected});
    React.act(() => api.ingest({type: "cloud:provider:checked", provider: "lmstudio", request_id: request.request_id,
      connection: {state: "unavailable", checked_at: 100 + ids.size, detail: "Fixture only"}}));
  }

  React.act(() => { api.setPlatformConnection("offline"); api.setPlatformConnection("connected"); });
  let revision = 0;
  for (const view of [api.ProviderAccounts, api.CloudSetup]) {
    const count = requests().length;
    update(revision);
    React.act(() => mount.render(React.createElement(view)));
    if (view === api.CloudSetup) click(document.querySelector("button.setup-row"));
    const check = () => click(document.querySelector(view === api.ProviderAccounts
      ? '[aria-label="Check LM Studio connection"]' : "button.setup-primary"));
    assert.equal(api.checkProviderConnection("lmstudio"), false);
    check();
    assert.ok(dialog().textContent.includes(address));
    assert.match(dialog().textContent, /Use saved key/);
    assert.equal(document.activeElement, dialog().querySelector("[data-confirm-cancel]"));
    click(document.activeElement);
    assert.equal(dialog(), null);
    check();
    update(++revision);
    assert.equal(dialog(), null);
    check();
    React.act(() => { api.setPlatformConnection("offline"); api.setPlatformConnection("connected"); });
    assert.equal(dialog(), null);
    update(undefined);
    check();
    assert.equal(dialog(), null);
    for (const changes of [{base_url: address + "/"}, {origin: {kind: "plugin"}}, {models_url: "https://example.invalid"},
        {credential_count: 2}, {api_key_configured: false}]) {
      update(revision, changes);
      check();
      assert.equal(dialog(), null);
    }
    update(revision, {}, [{...key, enabled: false}]);
    check();
    assert.equal(dialog(), null);
    update(revision, {}, [{...key, base_url: "http://127.0.0.1:1235/v1"}]);
    check();
    assert.equal(dialog(), null);
    update(revision);
    check();
    const now = Date.now;
    try {
      Date.now = () => now() + 121_000;
      click(dialog().querySelector(".deck-button--danger"));
    } finally {
      Date.now = now;
    }
    assert.equal(dialog(), null);
    window.history.replaceState({}, "", "?detached_chat=fixture");
    check();
    assert.equal(dialog(), null);
    window.history.replaceState({}, "", "/");
    check();
    assert.equal(requests().length, count);
    click(dialog().querySelector(".deck-button--danger"));
    assert.equal(requests().length, count + 1);
    assert.equal(dialog(), null);
    receive({use_saved_key: true, expected_revision: revision});
    update(++revision, {api_key_configured: false, credential_count: 0}, []);
    check();
    assert.equal(dialog(), null);
    assert.equal(requests().length, count + 2);
    receive({});
    revision++;
  }
  React.act(() => mount.render(React.createElement(api.ProviderAccounts)));
  update(revision);
  click(document.querySelector('[aria-label="Check LM Studio connection"]'));
  click(dialog().querySelector(".deck-button--danger"));
  const pending = requests().at(-1);
  update(++revision);
  React.act(() => api.ingest({type: "cloud:provider:checked", provider: "lmstudio", request_id: pending.request_id,
    connection: {state: "ready", checked_at: Date.now()/1000, detail: "Stale check"}}));
  assert.equal(api.getPlatformState().config.providers[0].connection, undefined);
}

try {
  checkOpenCodeGo();
  checkGoogleAccounts();
  checkLocalEngineRequests();
  checkLmStudioReview();
  console.log("LM Studio review in Settings and onboarding, local engine request IDs, provider sign-in, Antigravity and retired Google accounts, API keys, cancellation, retries and credential pools passed.");
} finally {
  React.act(() => {api.setPlatformConnection("offline"); mount.unmount();});
  dom.window.close();
}
