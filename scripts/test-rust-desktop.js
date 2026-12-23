'use strict';

// Build rust/desktop with --features smoke. This exercises a real native window and
// local custom endpoint. All launcher state and provider credentials are disposable.
const assert = require('node:assert/strict');
const {execFile, execFileSync, spawn} = require('node:child_process');
const {createHash, randomUUID} = require('node:crypto');
const {once} = require('node:events');
const fs = require('node:fs/promises');
const http = require('node:http');
const path = require('node:path');
const {setTimeout: delay} = require('node:timers/promises');
const {parseArgs, promisify} = require('node:util');
const {startChatFixture, scenarios} = require('./packaged-chat-fixture');
const {createSmokeProfile} = require('./deck-smoke-launch');
const root = path.resolve(__dirname, '..');
const {values} = parseArgs({
  options: {
    bundled: {type: 'boolean'},
    abrupt: {type: 'boolean'},
    relaunch: {type: 'boolean'},
    browser: {type: 'boolean'},
    'agent-browser': {type: 'boolean'},
    'browser-input': {type: 'boolean'},
    'browser-states': {type: 'boolean'},
    'page-actions': {type: 'boolean'},
    'browser-navigation': {type: 'boolean'},
    'browser-history': {type: 'boolean'},
    'browser-selection': {type: 'boolean'},
    'managed-browser': {type: 'boolean'},
    'windows-browser': {type: 'boolean'},
    'managed-image': {type: 'boolean'},
    'managed-trace': {type: 'boolean'},
    'mcp-grant': {type: 'boolean'},
    screenshots: {type: 'boolean'},
    'tab-image': {type: 'boolean'},
    tools: {type: 'boolean'},
    capabilities: {type: 'boolean'},
    questions: {type: 'boolean'},
    manage: {type: 'boolean'},
    files: {type: 'boolean'},
    summaries: {type: 'boolean'},
    recipes: {type: 'boolean'},
    'local-models': {type: 'boolean'},
    'model-library': {type: 'boolean'},
    'model-removal': {type: 'boolean'},
    'search-settings': {type: 'boolean'},
    'external-context': {type: 'boolean'},
    'plugin-review': {type: 'boolean'},
    'existing-server': {type: 'boolean'},
    engine: {type: 'boolean'},
    accounts: {type: 'boolean'},
    ollama: {type: 'boolean'},
    hermes: {type: 'boolean'},
    lmstudio: {type: 'boolean'},
    foundry: {type: 'boolean'},
    'provider-keys': {type: 'boolean'},
    'custom-endpoints': {type: 'boolean'},
    'workspace-account': {type: 'boolean'},
    'google-account': {type: 'boolean'},
    attachments: {type: 'boolean'},
    'credential-access': {type: 'boolean'},
    'direct-commands': {type: 'boolean'},
    'reply-recovery': {type: 'boolean'},
    'reply-confirmation': {type: 'boolean'},
    changes: {type: 'boolean'},
    'linked-worktree': {type: 'boolean'},
    docking: {type: 'boolean'},
    'chat-windows': {type: 'boolean'},
    'chat-actions': {type: 'boolean'},
    'get-started': {type: 'boolean'},
    'compare-profiles': {type: 'boolean'},
    'verify-artifacts': {type: 'boolean'},
    'trial-profile': {type: 'boolean'},
    'history-pages': {type: 'boolean'},
    terminal: {type: 'boolean'},
    continuity: {type: 'boolean'},
    peers: {type: 'boolean'},
    messaging: {type: 'boolean'},
    'checkpoint-restore': {type: 'boolean'},
    automations: {type: 'boolean'},
    'worker-review': {type: 'boolean'},
    'desktop-status': {type: 'boolean'},
    turns: {type: 'boolean'},
    'spoken-replies': {type: 'boolean'},
    'voice-settings': {type: 'boolean'},
    dictation: {type: 'boolean'},
    'tool-catalog': {type: 'boolean'},
    'patch-review': {type: 'boolean'},
    'desktop-review': {type: 'boolean'},
    runtime: {type: 'boolean'},
    catalog: {type: 'boolean'},
    captures: {type: 'string'},
  },
});
const verifyArtifacts = !!values['verify-artifacts'];
if (verifyArtifacts) assert.ok(values['compare-profiles'], '--verify-artifacts requires --compare-profiles');
const replyConfirmation = !!values['reply-confirmation'];
if (replyConfirmation) {
  values['reply-recovery'] = true;
  delete values['reply-confirmation'];
}
const checkpointRestore = !!values['checkpoint-restore'];
const mcpGrant = !!values['mcp-grant'];
const voiceSettings = !!values['voice-settings'];
const spokenReplies = !!values['spoken-replies'];
const review = !!values['patch-review'];
const desktopReview = !!values['desktop-review'];
const toolCatalog = !!values['tool-catalog'];
if (toolCatalog) {
  assert.ok(!values.tools && !values.catalog && !values.browser, 'Run --tool-catalog separately');
  values.capabilities = true;
  values.relaunch = true;
}
const managedImage = !!values['managed-image'];
const managedTrace = !!values['managed-trace'];
const managedBrowser = !!values['managed-browser'] || managedImage || managedTrace;
const tabImage = !!values['tab-image'];
const windowsBrowser = !!values['windows-browser'];
const managedOnly = !!values['managed-browser'] && ['linux', 'win32'].includes(process.platform);
const browserSelection = !!values['browser-selection'] || (managedBrowser && !managedOnly);
const browserNavigation = !!values['browser-navigation'];
const pageActions = browserNavigation || !!values['page-actions'];
const browserHistory = !!values['browser-history'];
if (browserHistory) values.screenshots = true;
const browserInput = !!values['browser-input'] || pageActions || browserHistory;
const browserStates = !!values['browser-states'];
const agentBrowser = !!values['agent-browser'] || !!values.screenshots || browserInput || browserStates;
const searchSettings = !!values['search-settings'];
const externalContext = !!values['external-context'];
const pluginReview = !!values['plugin-review'];
const modelRemoval = !!values['model-removal'];
const modelLibrary = !!values['model-library'];
const historyPages = !!values['history-pages'];
const trialProfile = !!values['trial-profile'];
if (trialProfile && !values.bundled) {
  assert.ok(process.env.VARIANT1_RUST_HOST && process.env.VARIANT1_RUST_HOST_MODE === 'native-trial',
    'Use the source desktop and an explicit native-trial host with --trial-profile');
}
const nativeService =
  trialProfile || values.bundled || (!!process.env.VARIANT1_RUST_HOST && process.env.VARIANT1_RUST_HOST_MODE === 'native');
const binary =
  process.env.VARIANT1_NATIVE_BINARY ||
  path.join(
    root,
    'rust',
    'desktop',
    'target',
    'debug',
    process.platform === 'win32' ? 'variant1-desktop.exe' : 'variant1-desktop'
  );
const bundleBin = values.bundled
  ? path.resolve(path.dirname(binary), process.platform === 'darwin' ? '../Resources/bin' : 'bin')
  : null;
const suffix = process.platform === 'win32' ? '.exe' : '';
const interpreter = path.join(
  root,
  'backend',
  '.venv',
  process.platform === 'win32' ? 'Scripts/python.exe' : 'bin/python'
);

async function exists(file) {
  try {
    await fs.stat(file);
    return true;
  } catch (error) {
    if (error.code === 'ENOENT') return false;
    throw error;
  }
}

async function capabilityChecks(out) {
  const pathName = path.join(out, 'नमस्ते-Ω.txt');
  const prefix = randomUUID() + '\r\nनमस्ते 🪴\r';
  const content = prefix + '東京 e\u0301\n' + randomUUID();
  const command = 'rust-command-東京-' + randomUUID();
  const digest = (text) => JSON.stringify(createHash('sha256').update(text).digest('hex'));
  await fs.writeFile(pathName, content, {flag: 'wx', mode: 0o600});
  return [
    [
      'import hashlib',
      'first = tools.read_file(path=' + JSON.stringify(pathName) + ', offset=1, limit=2)',
      'assert type(first).__name__ == "Variant1FileReadResult"',
      'assert first.schema == "variant1.file-read-result.v2"',
      'assert (first.offset,first.end,first.total_lines,first.next_offset) == (1,2,4,3)',
      'assert first.selected_sha256 == hashlib.sha256(first.text.encode()).hexdigest() == ' + digest(prefix),
    ],
    [
      'import hashlib',
      'assert "first" not in globals()',
      'cmd = await tools.run_command.async_(argv=["/usr/bin/printf","%s",' +
        JSON.stringify(command) +
        '],timeout=10)',
      'assert cmd["exit_code"] == 0',
      'assert hashlib.sha256(cmd["stdout"].encode()).hexdigest() == ' + digest(command),
    ],
    [
      'assert "cmd" not in globals()',
      'last = tools.read_file(path=first.path, offset=first.next_offset, limit=2)',
      'assert type(last) is type(first) and last.schema == first.schema',
      'assert (last.offset,last.end,last.total_lines,last.next_offset) == (3,4,4,None)',
      'assert hashlib.sha256((first.text+last.text).encode()).hexdigest() == ' + digest(content),
    ],
  ];
}

function questionChecks() {
  const choose = [
    {
      header: 'Notebook size',
      question: 'Which notebook should I use?',
      options: [
        {label: 'Pocket', description: 'A compact layout for short notes.'},
        {label: 'Desk', description: 'Extra room for longer entries.'},
      ],
    },
    {
      header: 'Sections',
      question: 'What should I include?',
      multiSelect: true,
      options: [
        {label: 'Notes', description: 'Text entries'},
        {label: 'Sketches', description: 'Illustrations'},
      ],
    },
  ];
  const ask =
    'reply = tools.ask_user(questions=' +
    JSON.stringify(choose).replace('"multiSelect":true', '"multiSelect":True') +
    ')';
  return [
    [
      ask,
      'assert reply["interaction_id"] and reply["status"] == "answered"',
      'assert reply["answers"] == {"q1":"Pocket","q2":["Notes","Sketches"]}',
    ],
    [ask, 'assert reply["interaction_id"] and reply["status"] == "skipped" and not reply["answers"]'],
    ['assert reply["answers"]["q1"] == "Pocket"'],
  ];
}

function inputFixture() {
  return `
    <form>
      <input aria-label="Draft" value="previous">
      <input type="password" aria-label="Private" value="fixture-private-value">
      <div role="textbox" contenteditable="true" aria-label="Editor">old note</div>
      <button type="button" aria-label="Check">Check</button>
      <button type="button" disabled aria-label="Blocked">Blocked</button>
      <button type="button" aria-label="Background">Background</button>
      <input type="text" aria-label="Reverting" value="">
      <output>idle</output>
    </form>
    <script>
      const form = document.querySelector('form');
      const [draft, password, rejected] = form.querySelectorAll('input');
      const background = form.querySelector('[aria-label="Background"]');
      const check = form.querySelector('button');
      const editor = form.querySelector('div');
      const result = form.querySelector('output');
      let clicks = 0, submissions = 0, keys = 0, edits = 0, attempts = 0, wrong = 0;
      const report = () => {
        const good = draft.value === 'Δ-東京 "sample" & <test>' && editor.innerText === 'Rich Ω' &&
          edits === 1 && keys === 1 && password.value === 'fixture-private-value';
        result.textContent = [good ? 'verified' : 'unexpected', clicks, submissions, attempts, wrong].join('-');
      };
      form.onsubmit = event => { event.preventDefault(); submissions++; report(); };
      draft.onkeydown = event => {
        if (event.key === 'Enter' && event.shiftKey) {
          event.preventDefault();
          keys++;
        }
      };
      draft.oninput = () => { edits++; document.documentElement.dataset.edited = 'yes'; };
      rejected.oninput = () => {
        attempts++;
        setTimeout(() => { rejected.value = ''; report(); }, 10);
      };
      let hidden = 0;
      background.onclick = () => {
        result.textContent = 'background-' + (++hidden);
        document.documentElement.dataset.clicked = 'yes';
      };
      check.onclick = () => {
        clicks++;
        const copy = check.cloneNode(true);
        copy.onclick = () => { wrong++; report(); };
        check.replaceWith(copy);
        report();
      };
    </script>`;
}

function inputCases() {
  return [
    browserHistory ? 'observed = first_tab.observe(include_screenshot=True)' : 'observed = first_tab.observe()',
    'refs = {el.metadata["name"]: el for el in observed.elements}',
    'assert {"Draft","Editor","Check","Blocked","Reverting","Private"} <= set(refs)',
    'assert "fixture-" + "private-value" not in str([i.metadata for i in observed.elements])',
    'assert not hasattr(refs["Blocked"],"click")',
    'assert all(i.metadata["tab_id"] == first_tab.tab_id for i in observed.elements)',
    'assert all(i.metadata["owner_chat_id"] == first_tab.owner_chat_id for i in observed.elements)',
    'assert all(i.metadata["document_epoch"] > 0 for i in observed.elements)',
    ...(browserHistory ? [
      'def check_capture(blob):',
      '    assert blob.metadata["media_type"] == "image/png" and blob.metadata["scope"] == first_tab.owner_chat_id',
      '    assert blob.metadata["bytes"] > 100',
      'check_capture(res.image)',
      'check_capture(observed.image)',
      'assert observed.snapshot["screenshot_artifact_ref"].startswith("artifact://sha256/")',
      'key = "local-history-" + "fixture"',
      'sample = \'Δ-東京 "sample" & <test>\'',
      'edit = browser.fill(refs["Draft"], sample, include_screenshot=True, idempotency_key=key)',
      'assert edit.ok and edit.operation_id == edit.result["operation_id"]',
      'check_capture(edit.screenshot)',
      'again = browser.fill(refs["Draft"], sample, include_screenshot=True, idempotency_key=key)',
      'assert again["replayed"] and again["operation_id"] == edit.operation_id',
      'try:',
      '    browser.fill(refs["Draft"], "different", include_screenshot=True, idempotency_key=key)',
      'except Exception as exc:',
      '    assert "idempotency key" in str(exc)',
      'else:',
      '    raise AssertionError("Changed fill accepted with a reused key")',
      'operations = res.session.history("operations", operation_id=edit.operation_id)',
      'assert len(operations) == 1 and operations[0]["state"] == "committed"',
      'op = operations[0]',
      'assert op["target_id"] == first_tab.id and op["kind"] == "fill"',
      'assert op["scope"]["chat_id"] == first_tab.owner_chat_id and op["idempotency_key"] is None',
      'assert op["before"]["document_epoch"] == refs["Draft"].metadata["document_epoch"]',
      'events = await res.session.history.async_("events")',
      'assert sum(e["payload"]["operation_id"] == edit.operation_id for e in events) == 1',
      'assert key not in str([operations, events]) and sample not in str([operations, events])',
    ] : ['refs["Draft"].fill(\'Δ-東京 "sample" & <test>\')']),
    'await refs["Draft"].keys.async_("Shift+Enter")',
    'refs["Editor"].fill("")',
    'refs["Editor"].fill("Rich Ω")',
    'refs["Check"].click()',
    'def check_refusal(fn, *args):',
    '    try:',
    '        fn(*args)',
    '    except Exception as exc:',
    '        assert "private-" + "input" not in str(exc)',
    '    else:',
    '        raise AssertionError("unsafe browser input accepted")',
    'check_refusal(refs["Check"].click)',
    'def current_refs():',
    '    return {el.metadata["name"]: el for el in first_tab.observe().elements}',
    'check_refusal(current_refs()["Draft"].keys, "private-" + "input")',
    'check_refusal(current_refs()["Reverting"].fill, "private-" + "input")',
    'assert "verified-1-0-1-0" in first_tab.observe().text',
    'check_refusal(refs["Draft"].fill, "old reference")',
  ];
}

function controlsFixture() {
  return `
    <select id="palette" aria-label="Palette" multiple>
      <option value="blue">Blue</option>
      <option value="red">東京</option>
      <option value="lime">Lime</option>
      <option value="locked" disabled>Locked</option>
    </select>
    <select aria-label="Locked" disabled><option>One</option></select>
    <output id="changed" hidden></output>
    <button type="button" aria-label="Visit">Visit</button>
    ${browserNavigation ? '<a href="/clicked" aria-label="Follow">Follow</a>' : ''}
    <script>
      const palette = document.querySelector('#palette'), changed = document.querySelector('#changed');
      let selections = 0, changes = 0;
      palette.oninput = () => selections++;
      palette.onchange = () => {
        changed.textContent = ['options', selections, ++changes].join('-');
        setTimeout(() => { changed.hidden = false; }, 280);
      };
      const visit = document.querySelector('[aria-label=Visit]');
      visit.onclick = () => {
        history.pushState({step: 1}, '', '#visit');
        visit.dataset.active = 'yes';
      };
      onpopstate = () => { visit.dataset.active = location.hash ? 'yes' : 'no'; };
    </script>`;
}

function controlsCases() {
  return [
    'assert first_tab.wait("#palette",timeout_ms=0).value == {"condition":"element","state":"visible"}',
    'assert first_tab.wait("#changed",state="hidden").value["state"] == "hidden"',
    'assert first_tab.wait("#changed",state="attached").value["state"] == "attached"',
    'assert first_tab.wait("#missing",state="detached").value["state"] == "detached"',
    'check_refusal(first_tab.wait, "[")',
    'check_refusal(lambda: first_tab.wait("#missing",timeout_ms=10))',
    'assert not hasattr(current_refs()["Locked"],"select")',
    'for bad in [["red","red"],["red","東京"],["blue","locked"],["absent"]]:',
    '    check_refusal(current_refs()["Palette"].select, bad)',
    'assert current_refs()["Palette"].select("東京").value == ["red"]',
    'assert (await first_tab.wait.async_("#changed")).value["state"] == "visible"',
    'assert first_tab.select(current_refs()["Palette"],["blue","Lime"]).value == ["blue","lime"]',
    'assert "options-2-2" in first_tab.observe().text',
    'assert first_tab.forward().navigated is False',
  ];
}

function keyboardFixture() {
  return `
    <form action="/submitted" method="post">
      <input aria-label="Entry" id="entry" value="A🌍C">
    </form>
    <input aria-label="Adjacent" id="adjacent">
    <form action="/forbidden">
      <input aria-label="No submit">
      <button disabled aria-label="Disabled"></button>
    </form>
    <form id="manual">
      <input aria-label="Handled" id="handled">
    </form>
    <script>
      const entry = document.querySelector('#entry');
      document.addEventListener('focusin', event => {
        document.documentElement.dataset.focused = event.target.id;
        if (event.target === entry) entry.setSelectionRange(4, 4);
      });
      entry.onkeyup = () => {
        entry.dataset.range = entry.selectionStart + '-' + entry.selectionEnd;
      };
      const manual = document.querySelector('#manual');
      let submissions = 0;
      manual.onsubmit = event => {
        event.preventDefault();
        manual.dataset.calls = String(++submissions);
      };
      manual.querySelector('input').onkeydown = event => {
        if (event.key === 'Enter') manual.requestSubmit();
      };
    </script>`;
}

function historyCases(port, nonce) {
  return [
    'prior = current_refs()',
    'prior["Visit"].click()',
    'assert first_tab.wait("[data-active=yes]").value["state"] == "visible"',
    'assert first_tab.back().navigated',
    'assert first_tab.wait("[data-active=no]").value["state"] == "visible"',
    'check_refusal(prior["Palette"].select, "red")',
    'assert first_tab.navigate(action="forward").navigated',
    'assert first_tab.wait("[data-active=yes]").value["state"] == "visible"',
    'assert first_tab.back().navigated',
    'assert first_tab.reload().navigated',
    'assert first_tab.wait("#changed",state="hidden").value["state"] == "hidden"',
    'assert "verified-1" not in first_tab.observe().text',
    'first_tab.navigate("http://127.0.0.1:' + port + '/next")',
    'assert first_tab.observe().text.strip() == "東京 next ' + nonce + '"',
    'assert first_tab.back().navigated',
    'assert first_tab.wait("#palette").value["state"] == "visible"',
    'assert "東京 one ' + nonce + '" in first_tab.observe().text',
    ...(browserNavigation ? [
      'follow = current_refs()["Follow"]',
      'assert follow.click().navigated',
      'check_refusal(follow.click)',
      'assert "東京 clicked ' + nonce + '" in first_tab.observe().text',
      'assert current_refs()["Advance"].keys("Enter").navigated',
      'assert first_tab.observe().text.strip() == "東京 keyed ' + nonce + '"',
      'def key_moves(label, key, selector):',
      '    current_refs()[label].keys(key)',
      '    assert first_tab.wait(selector, state="attached", timeout_ms=0).value["state"] == "attached", key',
      'key_moves("Entry", "Tab", "[data-focused=adjacent]")',
      'key_moves("Adjacent", "Shift+Tab", "[data-focused=entry]")',
      'key_moves("Entry", "ArrowLeft", "#entry[data-range=\'3-3\']")',
      'key_moves("Entry", "Shift+ArrowLeft", "#entry[data-range=\'1-3\']")',
      'key_moves("Entry", "ArrowRight", "#entry[data-range=\'3-3\']")',
      'key_moves("Entry", "End", "#entry[data-range=\'4-4\']")',
      'check_refusal(current_refs()["Entry"].keys, "PageUp")',
      'check_refusal(current_refs()["No submit"].keys, "Enter")',
      'key_moves("Handled", "Enter", "#manual[data-calls=\'1\']")',
      'assert current_refs()["Entry"].keys("Enter").navigated',
      'assert "東京 submitted ' + nonce + '" in first_tab.observe().text',
      'assert current_refs()["Word"].keys("Enter").navigated',
      'assert first_tab.observe().text.strip() == "東京 result?word=ok&go=1 ' + nonce + '"',
      'first_tab.navigate(action="select")',
      'assert res.session.pages()["current"].tab_id == first_tab.tab_id',
      'assert res.session.pages()["active"].tab_id == page.tab_id',
      'page.navigate(action="select")',
    ] : []),
    'assert not res.session.pages()["items"][0].shown',
    'assert res.session.pages()["active"].tab_id == page.tab_id',
  ];
}

function stateFixture() {
  return `
    <label>Box<input type="checkbox" checked></label>
    <label>One<input type="radio" name="r" checked></label>
    <label>Two<input type="radio" name="r"></label>
    <label>Readonly<input type="checkbox" disabled></label>
    <button role="tab" aria-selected="true">Active</button>
    <button role="tab" aria-selected="invalid">Unknown</button>
    <input type="password" aria-label="Code" value="private-placeholder">
    <script>
      for (let i = 0; i < 300; i++) {
        const button = document.createElement('button');
        button.textContent = 'Action ' + i;
        document.body.appendChild(button);
      }
    </script>`;
}

function stateCases() {
  return [
    'prior = first_tab.observe()',
    'assert len(prior.elements) == 307 and len(prior.snapshot["elements"]) == 307',
    'assert prior.elements[-1].metadata["name"] == "Action 299"',
    'assert len({item.metadata["backend_ref"] for item in prior.elements}) == 307',
    'for index, expected in enumerate([True, True, False, False]):',
    '    assert prior.elements[index].metadata["checked"] is expected',
    '    assert prior.snapshot["elements"][index]["checked"] is expected',
    'assert prior.elements[3].metadata["disabled"] and not hasattr(prior.elements[3], "click")',
    'assert prior.elements[4].metadata["selected"] is True',
    'assert prior.snapshot["elements"][4]["selected"] is True',
    'assert "selected" not in prior.elements[5].metadata and "selected" not in prior.snapshot["elements"][5]',
    'assert "private-" + "placeholder" not in str([prior.snapshot, prior.elements[6].metadata])',
    'prior.elements[2].click()',
    'after = first_tab.observe(max_elements=3)',
    'assert len(after.elements) == 3',
    'assert after.elements[1].metadata["checked"] is False and after.elements[2].metadata["checked"] is True',
    'assert prior.elements[1].metadata["checked"] is True',
    'assert not first_tab.observe(max_elements=0).elements',
  ];
}

function browserChecks(port, nonce) {
  const start = (path) => [
    'res = browser.navigate("http://127.0.0.1:' + port + '/' + path + '"' + (browserHistory ? ', include_screenshot=True)' : ')'),
    'first_tab = res.session.pages()["items"][0]',
    'assert first_tab.observe().text.strip()' + (browserInput || browserStates ? '.splitlines()[0]' : '') + ' == "東京 ' + path + ' ' + nonce + '"',
    'assert first_tab.owner_chat_id == session.status()["chat_id"]',
    'assert first_tab.tab_id and first_tab.storage_scope == "chat_until_quit"',
    'assert first_tab.shown and first_tab.opened_by == "agent"',
    ...(browserStates && path === 'other' ? stateCases() : []),
    ...(browserInput ? inputCases() : []),
    ...(pageActions ? controlsCases() : []),
    ...(values.screenshots && !browserHistory
      ? [
          'shot = browser.screenshot(tab_id=first_tab.tab_id)',
          'assert shot.image_width > 100 and shot.image_height > 100',
        ]
      : []),
  ];
  return [
    start('one'),
    start('other'),
    [
      ...(browserHistory ? [
        'res = browser.read(tab_id=first_tab.tab_id, include_screenshot=True)',
        'check_capture(res.image)',
        'assert res.session.history("operations", operation_id=edit.operation_id) == operations',
        'assert all(o["scope"]["chat_id"] == first_tab.owner_chat_id for o in res.session.history("operations"))',
      ] : ['res = browser.read(tab_id=first_tab.tab_id)']),
      'assert res.text.strip()' + (browserInput ? '.splitlines()[0]' : '') + ' == "東京 one ' + nonce + '"',
      ...(browserInput ? ['assert "verified-1-0-1-0" in res.text'] : []),
      'items = res.session.pages()["items"]',
      'assert len(items) == 1 and items[0].tab_id == first_tab.tab_id and not items[0].shown',
      'page = res.session.new_page("http://127.0.0.1:' + port + '/two")',
      'observed = page.observe()',
      'assert observed.text.strip() == "東京 two ' + nonce + '"',
      'assert page.mark("handoff")["applied"]',
      'items = res.session.pages()["items"]',
      'assert len(items) == 2 and all(item.owner_chat_id == first_tab.owner_chat_id for item in items)',
      'assert len({item.tab_id for item in items}) == 2',
      'temp = res.session.new_page()',
      'assert len(res.session.pages()["items"]) == 3',
      nativeService ? 'assert temp.close()["closed"]' : 'temp.close()',
      'assert page.show()["shown"]',
      ...(values.screenshots && !browserHistory
        ? [
            'first_tab.screenshot()',
            'assert not res.session.pages()["items"][0].shown',
            'assert res.session.pages()["active"].tab_id == page.tab_id',
          ]
        : []),
      'assert len(res.session.pages()["items"]) == 2',
      ...(browserInput ? [
        'hidden = next(e for e in res.elements if e.metadata["name"] == "Background")',
        ...(browserHistory ? [
          'changed = hidden.click(include_screenshot=True, idempotency_key="local-hidden")',
          'assert changed.ok',
          'check_capture(changed.screenshot)',
          'again = hidden.click(include_screenshot=True, idempotency_key="local-hidden")',
          'assert again["replayed"] and again["operation_id"] == changed.operation_id',
          'assert len(res.session.history("operations", operation_id=changed.operation_id)) == 1',
        ] : ['hidden.click()']),
        'assert res.session.pages()["active"].tab_id == page.tab_id',
        'assert not res.session.pages()["items"][0].shown',
        'assert "background-1" in first_tab.observe().text',
      ] : []),
      ...(pageActions ? historyCases(port, nonce) : []),
      ...(nativeService
        ? [
            'assert res.session.pages()["current"].tab_id == page.tab_id',
            'assert len(browser.tabs()["items"]) == 2',
            'assert browser.read(tab_id=first_tab.tab_id, max_chars=2).text == "東京"',
          ]
        : []),
    ],
  ];
}

function checkTabImage(messages, turn) {
  const images = messages.flatMap(({content}) =>
    Array.isArray(content) ? content.filter((part) => part.type === 'image_url') : []
  );
  assert.equal(images.length, values.screenshots && turn.requests === 2 ? 1 : 0,
    'Unexpected image count in this request');
  if (!images.length) return;
  const url = images[0].image_url.url;
  const prefix = 'data:image/png;base64,';
  assert.ok(url.startsWith(prefix), 'Expected a PNG capture');
  const png = Buffer.from(url.slice(prefix.length), 'base64');
  const check = `
from io import BytesIO
from PIL import Image
import sys
im = Image.open(BytesIO(sys.stdin.buffer.read()), formats=["PNG"])
assert 100 < im.width <= 3840 and 100 < im.height <= 2160
rgb = im.convert("RGB").getpixel((im.width//2, im.height//2))
channel = int(sys.argv[1])
if channel == 3:
    assert rgb[0] > 200 and rgb[1] > 145 and rgb[2] < 100, rgb
else:
    assert all(rgb[channel] > c + 50 for i,c in enumerate(rgb) if i != channel), rgb
`;
  const channel = browserHistory && turn.index === 2 ? 3 : Number(turn.index === 1);
  execFileSync(interpreter, ['-I', '-B', '-c', check, String(channel)], {
    input: png,
    env: {PATH: process.env.PATH},
    timeout: 5000,
    stdio: ['pipe', 'ignore', 'pipe'],
  });
}

async function patchChecks(out) {
  const root = path.join(out, 'Review project');
  const marker = randomUUID();
  await fs.mkdir(root, {mode: 0o700});
  const note = path.join(root, 'notes.txt');
  const tail = '\r\n' + marker + '\n<plain text> **literal**\n';
  await fs.writeFile(note, 'before' + tail, {flag: 'wx', mode: 0o600});
  await fs.writeFile(path.join(root, 'empty.txt'), '', {flag: 'wx', mode: 0o600});
  const denied = (path) => [
    'try:',
    '    tools.apply_patch(changes=[dict(path="' + path + '", content="declined")])',
    'except Exception:',
    '    pass',
    'else:',
    '    raise AssertionError("unexpected approval")',
  ];
  return {
    cells: [[
      'patch = await tools.apply_patch.async_(changes=[',
      '    dict(path="notes.txt", action="replace", find="before", replace="after", expected_matches=1),',
      '    dict(path="東京.txt", action="create", content="Hello from the fixture\\n"),',
      '    dict(path="empty.txt", action="delete"),',
      '])',
    ], denied('dismissed.txt'), denied('declined.txt')],
    private(body) {
      const wire = JSON.stringify(body);
      assert.ok(!wire.includes(marker) && !wire.includes('variant1.patch-review.v1'),
        'A private file preview reached the model endpoint');
    },
    async check() {
      assert.ok((await fs.readFile(note, 'utf8')) === 'after' + tail, 'The approved file changed unexpectedly');
      assert.equal(await fs.readFile(path.join(root, '東京.txt'), 'utf8'), 'Hello from the fixture\n');
      assert.deepEqual((await fs.readdir(root)).sort(), ['notes.txt', '東京.txt']);
    },
  };
}

function desktopDeclines(env) {
  assert.equal(env.VARIANT1_CUA_DRIVER, 'disabled');
  return ['First', 'Second', 'Return'].map((query) => [
    'try:',
    '    computer.list_windows(query="Fixture 東京 ' + query + '")',
    'except Exception:',
    '    pass',
    'else:',
    '    raise AssertionError("The desktop action was not declined")',
  ]);
}

function notebookProbe(cells) {
  const turns = [
    ...scenarios,
    {
      model: scenarios[0].model,
      message: 'Check the amber notebook again.',
      answer: 'The amber notebook has two entries.',
    },
  ].map((scenario, index) => ({
    ...scenario,
    id: 'native_' + index,
    index,
    requests: 0,
    result: null,
  }));
  let failure;
  const userText = ({content}) => Array.isArray(content)
    ? content.map((part) => part.text || '').join(' ')
    : content || '';
  const completionFor = (body) => {
    const user = body.messages.findLastIndex(
      (row) => row.role === 'user' && turns.some((t) => userText(row).includes(t.message))
    );
    if (user < 0) return;
    const prompt = userText(body.messages[user]);
    const turn = turns.find((item) => prompt.includes(item.message));
    if (!turn) return;
    try {
      assert.equal(body.model, turn.model);
      const results = body.messages.slice(user + 1).filter((row) => row.role === 'tool');
      turn.requests++;
      if (desktopReview) {
        assert.doesNotMatch(JSON.stringify(body), /variant1\.desktop-review\.v1|desktop_[a-f0-9]{48}/);
      }
      if (agentBrowser && nativeService) checkTabImage(body.messages, turn);
      if (browserInput) {
        const wire = JSON.stringify(body);
        assert.ok(!wire.includes('fixture-private-value') && !wire.includes('private-input'),
          'Browser value or rejected input escaped its guest');
      }
      if (turn.requests === 1) {
        assert.equal(results.length, 0);
        assert.ok(body.tools.some((tool) => tool.function?.name === 'ipython'));
        const code = [
          'import os',
          ...(values.bundled
            ? [
                'import sys',
                'from pathlib import Path',
                'assert sys.frozen and Path(sys.executable).stem == "variant1-worker"',
                'assert not any(".venv" in p or Path(p).name == "backend" for p in sys.path)',
                'assert not any(k.upper().startswith("VARIANT1_RUST_") or k.upper() == "VARIANT1_SECRETSTORE_KEY" for k in os.environ)',
              ]
            : []),
          'if "native_notebook" not in globals(): native_notebook = []',
          'native_notebook.append(' + turn.index + ')',
          ...(cells?.[turn.index] || []),
          nativeService
            ? 'print("native-notebook", len(native_notebook), os.getpid())'
            : 'print("native-notebook", len(native_notebook), os.getpid(), session.status()["chat_id"])',
        ].join('\n');
        return {
          content: null,
          tool_calls: [
            {
              id: turn.id,
              type: 'function',
              function: {
                name: 'ipython',
                arguments: JSON.stringify(
                  cells
                    ? {category: values.questions ? 'operate' : agentBrowser || browserSelection || desktopReview ? 'explore' : 'build', code}
                    : {code}
                ),
              },
            },
          ],
        };
      }
      assert.equal(turn.requests, 2, 'Duplicate tool turn');
      assert.equal(results.length, 1);
      assert.equal(results[0].tool_call_id, turn.id);
      if (!nativeService) {
        const markers = [...results[0].content.matchAll(/^native-notebook (\d+) (\d+) (\S+)$/gm)];
        assert.equal(markers.length, 1, 'Expected one receipt from the worker cell');
        const [, count, pid, chat] = markers[0];
        assert.equal(Number(count), turn.index === 2 ? 2 : 1);
        turn.result = {chat, pid: Number(pid), id: results[0].tool_call_id};
        return {content: turn.answer};
      }
      const result = JSON.parse(results[0].content);
      assert.equal(result.status, 'ok', 'Expected a successful kernel reply for ' + turn.id);
      const marker = /^native-notebook (\d+) (\d+)$/.exec(result.text.trim());
      assert.ok(marker, 'Expected exactly one notebook marker');
      assert.equal(Number(marker[1]), turn.index === 2 ? 2 : 1);
      assert.ok(result.execution_id && result.chat_id && Number.isSafeInteger(result.kernel_generation));
      turn.result = {
        chat: result.chat_id,
        generation: result.kernel_generation,
        pid: Number(marker[2]),
        id: result.execution_id,
      };
    } catch (error) {
      failure ||= error;
    }
    return {content: turn.answer};
  };
  return {
    completionFor,
    check(owners, inventory, steps) {
      if (failure) throw failure;
      assert.ok(
        turns.every((t) => t.result && t.requests === 2),
        'Expected three tool replies'
      );
      const [first, second, last] = turns.map((t) => t.result);
      assert.deepEqual([first.chat, second.chat, last.chat], [...owners, owners[0]]);
      assert.equal(first.pid, last.pid);
      if (nativeService) assert.equal(first.generation, last.generation);
      assert.notEqual(first.pid, second.pid);
      assert.equal(new Set(turns.map((t) => t.result.id)).size, 3);
      if (inventory)
        assert.deepEqual(
          inventory,
          [first, second].map((receipt) => [receipt.pid, receipt.generation])
        );
      if (steps)
        assert.deepEqual(
          steps,
          turns.map((t) => t.result.id)
        );
      return [first.pid, second.pid];
    },
  };
}

function credentialProbe() {
  const methods = [];
  let secret;
  async function check(dir) {
    for (const entry of await fs.readdir(dir, {withFileTypes: true})) {
      const name = path.join(dir, entry.name);
      if (entry.isDirectory()) await check(name);
      else if (entry.isFile()) {
        const bytes = await fs.readFile(name);
        assert.ok(!bytes.includes(secret) && !bytes.includes('discard-me'), 'MCP input reached disk');
      }
    }
  }
  return {
    async respond(req, res) {
      const chunks = [];
      for await (const chunk of req) chunks.push(chunk);
      const value = req.headers['x-test'];
      if (req.method !== 'POST' || !/^[0-9a-f]{32}$/.test(value) || (secret && value !== secret)) {
        methods.push('invalid');
        return res.writeHead(403).end();
      }
      secret = value;
      const message = JSON.parse(Buffer.concat(chunks).toString());
      methods.push(message.method);
      if (message.method === 'notifications/initialized') return res.writeHead(202).end();
      if (message.method !== 'initialize') return res.writeHead(400).end();
      const result = {protocolVersion: '2025-06-18', capabilities: {}, serverInfo: {name: 'fixture', version: '1'}};
      res.writeHead(200, {'Content-Type': 'application/json'});
      res.end(JSON.stringify({jsonrpc: '2.0', id: message.id, result}));
    },
    async verify(home) {
      assert.deepEqual(methods, ['initialize', 'notifications/initialized']);
      assert.ok(secret);
      await check(home);
    },
  };
}

async function browserSelectionFixture(out, env, seed) {
  await promisify(execFile)(interpreter, ['-I', '-B', '-c', `
import sys,json,sqlite3
from pathlib import Path
out=Path(sys.argv[1]).resolve(strict=True)
assert out.parent.name=="VariantData" and out.parent.parent.name.startswith("variant1-e2e-")
assert not (out.parent / "backend.json").exists()
store=out.parent/"data/browser/browser-fabric.sqlite3"
seed=sys.argv[2]=="seed"
if seed:
    store.parent.mkdir(parents=True,exist_ok=True)
    assert not store.exists()
else:
    assert store.is_file()
with sqlite3.connect(store) as db:
    if seed:
        db.execute("CREATE TABLE browser_preference(owner_id TEXT PRIMARY KEY, selection_json TEXT NOT NULL, state_json TEXT NOT NULL DEFAULT '{}', revision INTEGER NOT NULL, updated_at REAL NOT NULL)")
        db.execute("INSERT INTO browser_preference(owner_id,selection_json,revision,updated_at) VALUES(?,?,?,?)",("@default",json.dumps({"mode":"managed"}),5,0))
    else:
        first,second=json.loads((out/"owners.json").read_text())
        rows={o:(json.loads(raw),rev) for o,raw,rev in db.execute("SELECT owner_id,selection_json,revision FROM browser_preference")}
        expected={"@default":({"mode":"managed"},5),first:({"mode":"embedded"},1)}
        if sys.argv[3]=="managed":
            expected[second]=({"mode":"managed","headed":False,"record_sessions":False},1)
        assert first!=second and rows==expected
db.close()
`, out, seed ? 'seed' : 'check', managedBrowser ? 'managed' : 'built-in'], {env, cwd: root, timeout: 5000, windowsHide: true});
  if (!seed) return;
  const check = ['assert len(browser.tabs()["items"]) == 0'];
  const cancel = [
    'try:',
    '    browser.tabs()',
    'except Exception:',
    '    pass',
    'else:',
    '    raise AssertionError("cancelled selection dispatched")',
  ];
  const preview = [
    "page = browser.new_page(url='http://127.0.0.1:" + env.VARIANT1_NATIVE_MANAGED_IMAGE + "/two')",
    "assert 'Fixture' in [e.metadata['name'] for e in page.observe().elements]",
    'page.mark("handoff")',
  ];
  const trace = [
    "page = browser.new_page(url='http://127.0.0.1:" + env.VARIANT1_NATIVE_MANAGED_TRACE + "/two')",
    "owner = page.session",
    "assert not owner.history('traces')",
    "recording = owner.start_trace('disposable fixture')",
    "assert recording.state == 'recording' and recording.get('artifact') is None",
    "assert 'Fixture' in [e.metadata['name'] for e in page.observe().elements]",
    "finished = recording.stop()",
    "assert finished.state == 'discarded' and finished.get('artifact') is None",
    "assert not owner.history('traces')",
  ];
  return [check, managedTrace ? trace : managedImage ? preview : cancel, check];
}

function pluginFixture(out, env, phase) {
  execFileSync(interpreter, ['-I', '-B', '-c', `
from contextlib import closing
import hashlib, sqlite3, sys
from pathlib import Path
out = Path(sys.argv[1]).resolve(strict=True)
profile = out.parent
assert profile.name == 'VariantData' and profile.parent.name.startswith('variant1-e2e-')
assert (out/'fixture').read_text() == 'local' and not (profile/'backend.json').exists()
initial = sys.argv[2] == 'seed'
if initial:
    sys.path.insert(0, str(Path.cwd()/'backend'))
    from tests.test_rust_host_extensions import skill
    from extensions.packages_v2 import create_extension_package_service
    service = create_extension_package_service(str(profile/'data'))
    service.install(skill(profile/'source'), activate=False)
    skill(profile/'config/plugins/Demo 2', '2.0.0')
catalog = profile/'data/extensions/extensions.sqlite3'
assert catalog.resolve(strict=True).is_relative_to(profile)
with closing(sqlite3.connect(catalog.as_uri()+'?mode=ro', uri=True)) as db:
    state = {k: db.execute(f'SELECT * FROM extension_{k}_v2 ORDER BY rowid').fetchall()
             for k in ('package', 'activation', 'event', 'pin', 'dev_mount', 'contribution')}
    assert len(state['package']) == 1 and not state['activation'] and not state['pin'] and not state['dev_mount']
fingerprint = hashlib.sha256(repr(state).encode('utf-8')).hexdigest()
baseline = out/'plugin-records'
if initial:
    with baseline.open('x') as f:
        f.write(fingerprint)
else:
    assert baseline.read_text() == fingerprint
`, out, phase], {env, cwd: root, timeout: 15000, windowsHide: true});
}

function workerFixture(out, env, category) {
  execFileSync(interpreter, ['-I', '-B', '-c', `
import json, re, sys
from pathlib import Path
out = Path(sys.argv[1]).resolve(strict=True)
assert out.parent.name == 'VariantData' and out.parent.parent.name.startswith('variant1-e2e-')
assert (out/'fixture').read_text() == 'local' and not (out.parent/'backend.json').exists()
task = (out/'worker-task').read_text()
assert re.fullmatch('[a-f0-9]{12}', task)
sys.path.insert(0, str(Path.cwd()/'backend'))
from tests.test_rust_host_worker_review import legacy_category
from session_runtime import SessionRuntimeRepository
category = sys.argv[2]
if category == 'verify':
    saved = json.loads((out/'python-worker').read_text())
    repo = SessionRuntimeRepository(str(out.parent/'data/astb/astb.sqlite3'))
    assert repo.get_runtime('worker:automation:' + task).to_dict() == saved
else:
    row = legacy_category(out.parent, task, category)
    assert row['mount_revision'] == {'build': 1, 'explore': 2}[category]
    if category == 'explore':
        (out/'python-worker').write_text(json.dumps(row))
`, out, category], {env, cwd: root, timeout: 15000, windowsHide: true});
}

async function externalContextFixture(out, env, seed) {
  await promisify(execFile)(interpreter, ['-I', '-B', '-c', `
from contextlib import closing
import json, sqlite3, sys
from pathlib import Path
out=Path(sys.argv[1]).resolve(strict=True)
profile=out.parent
assert out.name=="native-smoke" and profile.name=="VariantData" and profile.parent.name.startswith("variant1-e2e-")
assert (out/"fixture").read_text()=="local" and not (profile/"backend.json").exists()
seed=sys.argv[2]=="seed"
if seed:
    sys.path.insert(0,str(Path("backend").resolve(strict=True)))
    from tests.test_rust_host import running, native_session
    with running(profile,mode="native") as host:
        with host.ws() as ws:
            (out/"setup-chat").write_text(native_session(ws))
        host.shutdown()
    assert not (profile/"backend.json").exists()
owner=(out/"setup-chat").read_text()
def store(name):
    path=(profile/"data"/name).resolve(strict=True)
    assert path.is_relative_to(profile)
    mode="rw" if seed else "ro"
    return closing(sqlite3.connect(path.as_uri()+"?mode="+mode,uri=True))
with store("conversations/conversations.sqlite3") as db, db:
    [(cid,head)]=db.execute("SELECT conversation_id,head_node_id FROM conversation_branch WHERE runtime_chat_id=?",(owner,))
    notes=[("m0","user","Cobalt entry Δ — local note"),("m1","assistant","Saved fixture response")]
    if seed:
        assert not head and db.execute("SELECT count(*) FROM conversation_node").fetchone()==(0,)
        for i,(node,role,text) in enumerate(notes):
            db.execute("INSERT INTO conversation_node(node_id,conversation_id,role,content_json,created_at,content_text) VALUES(?,?,?,?,?,?)",
                       (node,cid,role,json.dumps(text),i+1,text))
            db.execute("INSERT INTO conversation_node_fts(node_id,conversation_id,role,content,preview) VALUES(?,?,?,?,?)",(node,cid,role,text,text))
        db.execute("INSERT INTO conversation_edge(edge_id,conversation_id,from_node_id,to_node_id,kind,created_at) VALUES('e1',?,'m0','m1','continuation',2)",(cid,))
        assert db.execute("UPDATE conversation_branch SET head_node_id='m1' WHERE runtime_chat_id=?",(owner,)).rowcount==1
    else:
        assert head=="m1" and list(db.execute("SELECT node_id,role,content_text FROM conversation_node ORDER BY created_at"))==notes
if not seed:
    with store("session-context.sqlite3") as db:
        view=(out/"saved-view").read_text()
        assert list(db.execute("SELECT view_id,chat_id,source_chat_id,child_id FROM context_view"))==[(view,owner,owner,"")]
        assert db.execute("SELECT sum(count) FROM context_view_span WHERE view_id=?",(view,)).fetchone()==(2,)
`, out, seed ? 'seed' : 'verify'], {env, cwd: root, timeout: 30000, windowsHide: true});
}

function historyFixture(out, env, verify) {
  execFileSync(interpreter, ['-I', '-B', '-c', `
import json,sqlite3,sys
from contextlib import closing
from pathlib import Path
out=Path(sys.argv[1]).resolve(strict=True)
assert out.parent.name=="VariantData" and out.parent.parent.name.startswith("variant1-e2e-")
assert (out/"fixture").read_text()=="local" and not (out.parent/"backend.json").exists()
path=(out.parent/"data"/"conversations"/"conversations.sqlite3").resolve(strict=True)
assert path.is_relative_to(out.parent)
sid=(out/"setup-chat").read_text()
def line(i):
    return "prefix " * 900 + "cobaltquokka 大阪" if i==10 else f"Line {i}"
with closing(sqlite3.connect(path.as_uri()+"?mode=rw",uri=True)) as db,db:
    [(cid,head)]=db.execute("SELECT conversation_id,head_node_id FROM conversation_branch WHERE runtime_chat_id=?",(sid,))
    if sys.argv[2]=="seed":
        assert not head and db.execute("SELECT count(*) FROM conversation_node").fetchone()==(0,)
        rows=[(f"m{i}",cid,"assistant" if i%2 else "user",json.dumps(line(i)),i+1,line(i)) for i in range(1201)]
        db.executemany("INSERT INTO conversation_node(node_id,conversation_id,role,content_json,created_at,content_text) VALUES(?,?,?,?,?,?)", rows)
        db.executemany("INSERT INTO conversation_node_fts(node_id,conversation_id,role,content,preview) VALUES(?,?,?,?,?)",
                       ((node,cid,role,text,text) for node,cid,role,_,_,text in rows))
        db.executemany("INSERT INTO conversation_edge(edge_id,conversation_id,from_node_id,to_node_id,kind,created_at) VALUES(?,?,?,?,'continuation',?)",
                       ((f"e{i}",cid,f"m{i-1}",f"m{i}",i+1) for i in range(1,1201)))
        assert db.execute("UPDATE conversation_branch SET head_node_id='m1200' WHERE runtime_chat_id=?",(sid,)).rowcount==1
    else:
        assert head=="m1200" and db.execute("SELECT count(*) FROM conversation_node").fetchone()==(1201,)
        assert [(json.loads(body),text) for body,text in db.execute("SELECT content_json,content_text FROM conversation_node ORDER BY created_at")]==[(line(i),line(i)) for i in range(1201)]
        assert list(db.execute("SELECT node_id FROM conversation_node_fts WHERE conversation_node_fts MATCH 'cobaltquokka'"))==[("m10",)]
`, out, verify ? 'verify' : 'seed'], {env, cwd: root, timeout: 8000, windowsHide: true});
}

function replyFixture(out, env, phase) {
  execFileSync(interpreter, ['-I', '-B', '-c', `
import json,sqlite3,sys
from contextlib import closing
from pathlib import Path
out=Path(sys.argv[1]).resolve(strict=True)
assert out.parent.name=="VariantData" and out.parent.parent.name.startswith("variant1-e2e-")
assert (out/"fixture").read_text()=="local"
phase=sys.argv[2]
confirmation=sys.argv[3]=="confirmation"
assert (out.parent/"backend.json").exists()==(phase=="settlement")
def store(file):
    path=(out.parent/"data"/file).resolve(strict=True)
    assert path.is_relative_to(out.parent)
    return closing(sqlite3.connect(path.as_uri()+"?mode=rw",uri=True))
with store("astb/astb.sqlite3") as ledger, store("conversations/conversations.sqlite3") as transcript:
    if phase=="settlement":
        ledger.execute("CREATE TRIGGER fixture_loss BEFORE INSERT ON astb_run_settlement BEGIN SELECT RAISE(ABORT,'fixture'); END")
    elif phase=="prepare":
        if confirmation:
            transcript.execute("""CREATE TRIGGER fixture_confirmation BEFORE UPDATE OF state_json ON conversation_session_state
                WHEN json_extract(OLD.state_json,'$.last_run_receipt.settled')=0
                 AND json_extract(NEW.state_json,'$.last_run_receipt.settled')=1
                BEGIN SELECT RAISE(ABORT,'fixture'); END""")
        transcript.execute("CREATE TRIGGER fixture_loss BEFORE INSERT ON conversation_node WHEN NEW.role='assistant' AND NEW.content_text LIKE '%indigo%' BEGIN SELECT RAISE(ABORT,'fixture'); END")
    else:
        owners=json.loads((out/"owners.json").read_text())
        assert len(set(owners))==2
        receipt=out/"recovery-runs.json"
        if phase=="restart":
            transcript.execute("DROP TRIGGER fixture_loss")
            if confirmation:
                transcript.execute("DROP TRIGGER fixture_confirmation")
            else:
                ledger.execute("DROP TRIGGER fixture_loss")
            rows=dict(ledger.execute("SELECT chat_id,run_id FROM native_reply_checkpoint"))
            assert set(rows)==set(owners) and len(set(rows.values()))==2
            if confirmation:
                for table in ("astb_run_settlement","astb_budget_charge"):
                    assert ledger.execute("SELECT count(*) FROM "+table+" WHERE run_id=?",(rows[owners[0]],)).fetchone()==(1,)
            receipt.write_text(json.dumps(rows))
        else:
            assert phase=="verified"
            assert ledger.execute("SELECT count(*) FROM native_reply_checkpoint").fetchone()==(0,)
            for run in json.loads(receipt.read_text()).values():
                for table in ("astb_run_settlement","astb_budget_charge"):
                    assert ledger.execute("SELECT count(*) FROM "+table+" WHERE run_id=?",(run,)).fetchone()==(1,)
`, out, phase, replyConfirmation ? 'confirmation' : 'settlement'], {env, cwd: root, timeout: 8000, windowsHide: true});
}

async function checkpointFixture(out, env) {
  await promisify(execFile)(interpreter, ['-I', '-B', '-c', `
import json,sys
from pathlib import Path
out=Path(sys.argv[1]).resolve(strict=True)
profile=out.parent
assert out.name=="native-smoke" and profile.name=="VariantData" and profile.parent.name.startswith("variant1-e2e-")
assert not (profile / "backend.json").exists()
sys.path.insert(0,str(Path("backend").resolve(strict=True)))
from tests.test_rust_host import frame, running, submit
from tests.test_rust_host_catalog_controls import catalog, control
config=profile/"config/llm_config.json"
document=json.loads(config.read_bytes())
assert document["cloud"]["provider"]=="custom-restart-test"
document["action_surface"]["kernel"]["checkpoint"].update(enabled=True,restore_on_boot=True)
config.write_text(json.dumps(document))
for mode in ("adapter","native"):
    with running(profile,mode=mode) as host:
        with host.ws() as ws:
            frame(ws,"hello")
            ws.send('{"type":"chat:sessions"}')
            owner=frame(ws,"chat:sessions")["active_id"]
            ws.send(json.dumps({"type":"chat:session:get","id":owner}))
            assert frame(ws,"chat:session")["session"]["id"]==owner
            if mode=="adapter":
                assert owner
                (out/"checkpoint-owner").write_text(owner)
            else:
                assert owner==(out/"checkpoint-owner").read_text()
                state=catalog(ws)
                assert state["rebase_required"]
                control(ws,owner,state,"rebase",ok=True,expected_rebase_reason=state["rebase_hint"]["reason"])
            submit(ws,owner,mode,"Save a variable." if mode=="adapter" else "Read the saved variable.")
            run=frame(ws,"start",ticket_id=mode)["run_id"]
            result=frame(ws,"done",run_id=run,durable=True)
            frame(ws,"run:settled",run_id=run)
            assert result["status"]==("ok" if mode=="adapter" else "error")
            assert (out/"checkpoint-marker").read_text()=="x"
            if mode=="adapter":
                ws.send(json.dumps({"type":"kernel:release","request_id":"release","chat_id":owner,"generation":1}))
                closed=frame(ws,"kernel:release:result",request_id="release",chat_id=owner)
                assert closed["ok"],closed.get("error")
            else:
                assert "checkpoint" in result["text"].lower()
        host.shutdown()
`, out], {env, cwd: root, timeout: 70000, windowsHide: true});
}

function checkpointTool(out, calls, body) {
  const index = calls.length;
  calls.push(body.model);
  assert.ok(index < 3, 'Unexpected turn during checkpoint review');
  if (index === 1) return {content: 'Saved the variable.'};
  const marker = JSON.stringify(path.join(out, 'checkpoint-marker'));
  const code = index === 0
    ? "with open(" + marker + ", 'a') as f: f.write('x')\ndel f\nnumber = {'saved': 41}\nprint(number['saved'])"
    : "open(" + marker + ", 'a').write('!')";
  return {content: null, tool_calls: [{id: 'checkpoint_' + index, type: 'function',
    function: {name: 'ipython', arguments: JSON.stringify({category: 'build', code})}}]};
}

async function unsignedPolicyFixture(out, env) {
  await promisify(execFile)(interpreter, ['-I', '-B', '-c', `
import json,secrets,sys,time
from pathlib import Path
out=Path(sys.argv[1]).resolve(strict=True)
assert out.parent.name=="VariantData" and out.parent.parent.name.startswith("variant1-e2e-")
assert not (out.parent / "backend.json").exists()
first,second=json.loads((out / "owners.json").read_text())
assert first and second and first!=second
sys.path.insert(0,str(Path("backend").resolve(strict=True)))
from artifacts import ContentAddressedArtifactStore
store=ContentAddressedArtifactStore(str((out.parent / "data/astb/artifacts").resolve(strict=True)))
store.put_json({"schema":"variant1.kernel-continuity-policy.v1","runtime_chat_id":first,
    "revision":999,"mode":"override","checkpoint_enabled":True,"restore_on_boot":True,
    "configured_by":{"kind":"user"},"policy_id":secrets.token_hex(16),"recorded_at":time.time()},
    kind="kernel_continuity_policy",scope=first)
`, out], {env, cwd: root, timeout: 10000, windowsHide: true});
}

async function catalogFixture(out, env, before) {
  const {stdout} = await promisify(execFile)(interpreter, ['-I', '-B', '-c', `
import json,sqlite3,sys
from pathlib import Path
from hashlib import sha256
out=Path(sys.argv[1]).resolve(strict=True)
assert out.parent.name=="VariantData" and out.parent.parent.name.startswith("variant1-e2e-")
assert not (out.parent / "backend.json").exists()
first,second=json.loads((out / "owners.json").read_text())
assert first and second and first!=second
live=json.loads((out / "live-reset.json").read_text())
db=sqlite3.connect((out.parent/"data/astb/kernel-mounts.sqlite3").resolve(strict=True))
def mounts(owner):
    return db.execute("SELECT catalog_release_id,mount_revision,category_id,reason FROM mounts WHERE chat_id=? ORDER BY mount_revision",(owner,)).fetchall()
before=json.loads(sys.argv[2])
with db:
    a,b=mounts(first),mounts(second)
    if before is None:
        release,revision,category,_=a[-1]
        assert category==b[-1][2]=="build"
        assert sum(row[3]=="explicit_reset" for row in a)==int(live)
        assert all(row[3]!="explicit_reset" for row in b)
        source,=db.execute("SELECT source FROM catalog_layouts WHERE release_id=?",(release,)).fetchone()
        layout=json.loads(source)
        layout["bindings"][0]["binding"]["schema_revision"]="desktop-fixture-previous"
        body=json.dumps(layout,separators=(",",":"),sort_keys=True,ensure_ascii=False).encode()
        prior="astb.catalog."+sha256(body).hexdigest()[:24]+".v0"
        db.execute("INSERT INTO catalog_layouts(release_id,source) VALUES(?,?)",(prior,body))
        assert db.execute("UPDATE mounts SET catalog_release_id=? WHERE chat_id=? AND catalog_release_id=?",(prior,first,release)).rowcount
        print(json.dumps([release,revision,b]))
    else:
        release,revision,original=before
        assert [list(row) for row in b]==original
        assert a[-2:]==[(release,revision+1,"","explicit_structural_rebase"),(release,revision+2,"","explicit_reset")]
        print(json.dumps(live))
db.close()
`, out, JSON.stringify(before)], {env, cwd: root, timeout: 5000, windowsHide: true});
  return JSON.parse(stdout);
}

async function checkHost(record, env, workers, terminalPid) {
  assert.equal(record.host_runtime === 'rust', !!env.VARIANT1_RUST_HOST);
  const {stdout} = await promisify(execFile)(
    interpreter,
    [
      '-I',
      '-B',
      '-c',
      `
import json,os,sys,psutil
host=psutil.Process(int(sys.argv[1]))
ui_pid=int(sys.argv[2])
assert host.create_time()==float(sys.argv[3])
rust=os.environ.get("VARIANT1_RUST_HOST")
frozen=sys.argv[4]
windows_source=os.name=="nt" and not frozen
venv=os.path.abspath("backend/.venv/Scripts/python.exe")
server=os.path.realpath("backend/server.py")
launchers=[]
def check_redirect(owner,launcher,child):
    assert windows_source and launcher.ppid()==owner.pid and child.ppid()==launcher.pid
    assert os.path.samefile(launcher.exe(),venv) and not os.path.samefile(child.exe(),venv)
    assert os.path.basename(child.exe()).lower()=="python.exe"
    assert 0<owner.create_time()<=launcher.create_time()<=child.create_time()
    assert owner.is_running() and launcher.is_running() and child.is_running()
    launchers.append(launcher)
if host.ppid()!=ui_pid:
    assert windows_source and not rust
    launcher=psutil.Process(host.ppid())
    check_redirect(psutil.Process(ui_pid),launcher,host)
    for process in (launcher,host):
        args=process.cmdline()
        assert len(args)>=4 and args[-2]=="--port-file" and os.path.samefile(args[-3],server)
        assert os.path.samefile(args[-1],os.path.join(os.environ["VARIANT1_NATIVE_DATA_DIR"],"backend.json"))
elif rust:
    assert os.path.samefile(host.exe(),rust)
elif windows_source:
    assert os.path.samefile(host.exe(),venv)
def is_adapter(child):
    try:
        args=child.cmdline()
    except psutil.NoSuchProcess:
        return False
    if len(args)<2 or args[-1]!="--host-adapter":
        return False
    return os.path.samefile(args[-2],server) if windows_source else os.path.realpath(args[-2])==server
services=[child for child in host.children() if is_adapter(child)]
assert len(services)==int(bool(rust) and os.environ.get("VARIANT1_RUST_HOST_MODE") not in ("native", "native-trial"))
if services and windows_source:
    launcher=services[0]
    assert os.path.samefile(launcher.exe(),venv)
    delegated=[child for child in launcher.children() if is_adapter(child)]
    if delegated:
        assert len(delegated)==1
        check_redirect(host,launcher,delegated[0])
        services=delegated
descendants={p.pid:p for p in host.children(recursive=True)}
if sys.argv[5]:
    terminal=descendants[int(sys.argv[5])]
    assert os.path.samefile(terminal.exe(),'/bin/cat')
    assert os.path.samefile(terminal.cwd(),os.path.join(os.environ['VARIANT1_NATIVE_DATA_DIR'],'native-smoke','Console 東京'))
for pid in sys.argv[6:]:
    worker=descendants[int(pid)]
    if frozen:
        assert os.path.samefile(worker.exe(),frozen)
    else:
        assert any(arg.endswith("worker_main.py") for arg in worker.cmdline())
def identities(group):
    return [[p.pid,p.create_time()] for p in group]
print(json.dumps(dict(adapters=identities(services),launchers=identities(launchers))))
`,
      String(record.pid),
      String(record.ui_pid),
      String(record.process_started_at),
      bundleBin ? path.join(bundleBin, 'variant1-worker' + suffix) : '',
      String(terminalPid ?? ''),
      ...workers.map(String),
    ],
    {env, cwd: root, timeout: 5000, windowsHide: true}
  );
  return JSON.parse(stdout);
}

function turnChecks(out, calls) {
  const amber = scenarios[0].model;
  const orders = [...scenarios.map(s => s.message), 'Hold the first answer.', 'Prioritize amber.', 'Follow with indigo.',
    'Hold until stopped.', 'Continue this note.', 'Check the notes.'];
  const entries = [];
  let error;
  return {
    async reply(body) {
      const index = calls.length;
      calls.push(body.model);
      try {
        const user = body.messages.findLast(row => row.role === 'user');
        assert.ok(index < orders.length && JSON.stringify(user?.content || '').includes(orders[index]),
          'Unexpected instruction or delivery order at call ' + (index + 1));
        entries.push(orders[index]);
        if (index === 2 || index === 5) {
          const flag = index === 2 ? 'paused' : 'cancelled';
          await fs.writeFile(path.join(out, 'waiting-' + flag), 'waiting', {flag: 'wx'});
          const limit = Date.now() + 25000;
          while (!(await exists(path.join(out, 'release-' + flag)))) {
            if (Date.now() >= limit) throw new Error('No release for ' + flag);
            await delay(20);
          }
        }
        if (index < 2) return {content: scenarios[index].answer};
        return {content: ['Ready to prioritize.', 'Amber first.', 'Indigo next.', 'Stopped.', 'Continued once.', 'All checked.'][index-2]};
      } catch (err) {
        error = err;
        throw err;
      }
    },
    verify() {
      if (error) throw error;
      assert.deepEqual(entries, orders);
      assert.deepEqual(calls, orders.map((_, index) => index === 1 ? scenarios[1].model : amber));
    },
  };
}

async function checkTrialConflict(home, env) {
  const appData = process.platform === 'darwin' ? path.join(home, 'Library/Application Support')
    : process.platform === 'win32' ? env.APPDATA : env.XDG_CONFIG_HOME;
  const native = process.platform === 'darwin' ? path.join(appData, 'VARIANT-1 Native')
    : process.platform === 'win32' ? path.join(env.LOCALAPPDATA, 'VARIANT-1 Native')
    : path.join(home, '.local/share/variant1-native');
  const checkout = path.join(home, 'Trial workspace', 'checkout');
  const profiles = [
    native, path.join(native, 'nested'), appData, path.join(appData, 'VARIANT-1'), path.join(appData, 'variant1'),
  ];
  const roots = bundleBin ? [] : [path.dirname(checkout), checkout, path.join(checkout, 'nested')];
  const dirs = [...profiles, ...roots];
  for (const dir of dirs) await fs.mkdir(dir, {recursive: true});
  const cases = dirs.map((dir) => [
    bundleBin ? ['--trial-profile', dir] : [],
    dir,
    'Choose a trial copy separate from the ' + (roots.includes(dir) ? 'checkout' : 'regular app profiles'),
  ]);
  if (bundleBin) {
    const selected = await fs.mkdtemp(path.join(home, 'Trial copy 東京 '));
    const ambient = await fs.mkdtemp(path.join(home, 'Different profile '));
    dirs.push(selected, ambient);
    cases.push(
      [['--trial-profile', selected], ambient, 'Trial profile conflicts with VARIANT1_NATIVE_DATA_DIR'],
      [['--trail-profile', selected], selected, 'Use --trial-profile'],
      [['--Trial-profile', selected], selected, 'Use --trial-profile']
    );
  }
  const snapshot = async () => Promise.all(dirs.map(async (dir) => {
    const {ino, mtimeNs, ctimeNs} = await fs.stat(dir, {bigint: true});
    return {ino, mtimeNs, ctimeNs, files: await fs.readdir(dir)};
  }));
  const before = await snapshot();
  for (const [args, dataDir, message] of cases) {
    await assert.rejects(
      promisify(execFile)(binary, args, {
        cwd: bundleBin ? home : checkout,
        env: {...env, VARIANT1_NATIVE_DATA_DIR: dataDir},
        timeout: 10000,
        windowsHide: true,
      }),
      (err) => err.code === 1 && err.stderr.includes(message),
      `Expected ${message} for ${path.relative(home, dataDir)}`
    );
    assert.deepEqual(await snapshot(), before, 'Rejected trial launch touched a profile or checkout');
  }
}

async function comparisonInventory(home) {
  const entries = [];
  async function visit(name) {
    const file = path.join(home, name);
    const stat = await fs.lstat(file, {bigint: true});
    assert.ok(stat.isDirectory() || (stat.isFile() && stat.nlink === 1n));
    const digest = stat.isFile() ? createHash('sha256').update(await fs.readFile(file)).digest('hex') : null;
    entries.push([name, stat.dev, stat.ino, stat.mode, stat.mtimeNs, stat.ctimeNs, stat.size, digest]);
    if (stat.isDirectory()) {
      for (const child of (await fs.readdir(file)).sort()) await visit(path.join(name, child));
    }
  }
  for (const directory of ['Original', 'Trial 東京']) {
    await visit(directory);
    assert.ok(await exists(path.join(home, directory, 'data', 'conversations', 'conversations.sqlite3')));
  }
  return entries;
}

async function compareProfiles() {
  assert.ok(Object.keys(values).every(k => ['compare-profiles', 'verify-artifacts', 'bundled', 'captures'].includes(k)),
    'Run --compare-profiles separately, optionally with --verify-artifacts, --bundled and --captures');
  const host = bundleBin ? path.join(bundleBin, 'variant1-host' + suffix) : process.env.VARIANT1_RUST_HOST;
  assert.ok(host && path.isAbsolute(host) && (await exists(host)), 'Set an absolute path to the native inspection host');
  const profile = createSmokeProfile({});
  try {
    const home = await fs.realpath(path.dirname(profile.dataDir));
    const output = path.join(home, 'comparison');
    const env = {
      HOME: home,
      USERPROFILE: home,
      APPDATA: profile.env.APPDATA,
      LOCALAPPDATA: profile.env.LOCALAPPDATA,
      XDG_CONFIG_HOME: path.join(home, 'config'),
      XDG_DATA_HOME: path.join(home, 'data'),
      XDG_CACHE_HOME: path.join(home, 'cache'),
    };
    for (const key of ['PATH', 'PATHEXT', 'SYSTEMROOT', 'WINDIR', 'TEMP', 'TMP', 'TMPDIR', 'LANG', 'LC_ALL',
      'DISPLAY', 'WAYLAND_DISPLAY', 'XAUTHORITY', 'XDG_RUNTIME_DIR', 'DBUS_SESSION_BUS_ADDRESS']) {
      if (process.env[key]) env[key] = process.env[key];
    }
    execFileSync(interpreter, ['-I', '-B', '-c', `
import shutil, sys
from pathlib import Path
home = Path(sys.argv[1]).resolve(strict=True)
assert home.name.startswith("variant1-e2e-") and not (home / "VariantData").exists()
sys.path.insert(0, str(Path("backend").resolve(strict=True)))
from chat_sessions import build_chat_sessions
original = home / "Original"
trial = home / "Trial 東京"
assert not original.exists() and not trial.exists()
store = build_chat_sessions(data_dir=str(original / "data"))
chat = store.create_session("Sample chat")
store.append_messages(chat, [{"role":"user","text":"First note"},{"role":"assistant","text":"Saved note"}])
shutil.copytree(original, trial)
copy = build_chat_sessions(data_dir=str(trial / "data"))
copy.append_messages(chat, [{"role":"user","text":"Extra note"},{"role":"assistant","text":"Saved an extra note"}])
if sys.argv[2] == '1':
    from tests.desktop_profile_fixture import add_transfer_records
    add_transfer_records(original, trial, chat)
`, home, verifyArtifacts ? '1' : '0'], {cwd: root, env, timeout: 15000, windowsHide: true});
    await fs.mkdir(output, {mode: 0o700});
    await fs.writeFile(path.join(output, 'fixture'), verifyArtifacts ? 'stopped+artifacts' : 'stopped',
      {mode: 0o600, flag: 'wx'});
    const before = await comparisonInventory(home);
    env.VARIANT1_NATIVE_SMOKE = env.VARIANT1_COMPARE_SMOKE = '1';
    env.VARIANT1_NATIVE_DATA_DIR = path.join(home, 'VariantData');
    if (!bundleBin) env.VARIANT1_RUST_HOST = host;
    try {
      await promisify(execFile)(binary, ['--compare-profiles'], {env, cwd: home, timeout: 80000, maxBuffer: 65536});
    } catch (error) {
      const step = error.stderr?.match(/comparison stalled at (Start|Original|OriginalPath|Trial|TrialPath|Verify|Form|Compare|Result|Report|ScrollFiles|Files|ScrollJobs|Jobs|Finish|Done)\b/)?.[1];
      throw new Error(step ? 'Comparison stalled at ' + step : 'The comparison window did not finish cleanly');
    }
    assert.deepEqual(await comparisonInventory(home), before);
    assert.ok(!(await exists(env.VARIANT1_NATIVE_DATA_DIR)), 'The regular profile must stay unopened');
    const checked = await fs.readFile(path.join(output, 'checked'), 'utf8');
    const names = ['comparison-form.png', 'comparison-report.png'];
    let details = {};
    if (verifyArtifacts) {
      details = JSON.parse(checked);
      assert.deepEqual(details, {
        verifyArtifacts: true, originalFiles: 1, trialFiles: 2, originalBytes: 13, trialBytes: 13,
        retainedGrants: 1, extraGrants: 1, resumedAutomations: 1,
      });
      names.push('comparison-files.png', 'comparison-jobs.png');
    } else {
      assert.equal(checked, 'compared');
    }
    if (values.captures) await fs.mkdir(values.captures, {recursive: true});
    for (const name of names) {
      const bytes = await fs.readFile(path.join(output, name));
      assert.equal(bytes.subarray(0, 8).toString('hex'), '89504e470d0a1a0a');
      assert.ok(bytes.readUInt32BE(16) >= 440 && bytes.readUInt32BE(20) >= 360 && bytes.length > 4096);
      if (values.captures) await fs.writeFile(path.join(values.captures, name), bytes, {flag: 'wx'});
    }
    console.log(JSON.stringify({
      host: 'rust', service: 'offline', bundled: !!values.bundled, compareProfiles: true, profilesUnchanged: true,
      extendedBranches: 1, retainedTurns: 1, extraTurns: 1, chats: 0, turns: 0, workers: 0, webPages: 0,
      ...details, captures: names.length, relaunched: false, exit: 'quit',
    }));
  } finally {
    await profile.remove();
  }
}

async function main() {
  if (windowsBrowser) {
    assert.ok(process.platform === 'win32' && nativeService, 'Requires the native Windows desktop');
    assert.ok(Object.keys(values).every(key =>
      ['windows-browser', 'abrupt', 'relaunch', 'bundled', 'captures'].includes(key)),
      'Run --windows-browser separately');
    values.relaunch = true;
  }
  const linkedWorktree = !!values['linked-worktree'];
  assert.ok(!linkedWorktree || (process.platform === 'win32' && values.changes),
    'Use --linked-worktree with --changes on Windows');
  if (values.bundled) assert.ok(process.env.VARIANT1_NATIVE_BINARY, 'Set the absolute bundled desktop path');
  assert.ok(
    path.isAbsolute(binary) && (await exists(binary)),
    'Build the native desktop with --features smoke first'
  );
  if (values['compare-profiles']) return compareProfiles();
  if (values.capabilities) assert.ok(await exists('/usr/bin/printf'), 'Command probe requires /usr/bin/printf');
  assert.ok(
    [values.capabilities, values.questions, agentBrowser, review].filter(Boolean).length <= 1,
    'Use one tool scenario at a time'
  );
  assert.ok(!(values.browser && agentBrowser), 'Use one browser scenario at a time');
  if (review) assert.ok(!values.tools && !values.catalog, 'Run --patch-review separately from catalog and basic tools');
  if (values['worker-review']) {
    assert.ok(nativeService && Object.keys(values).every(k =>
      ['worker-review', 'relaunch', 'abrupt', 'captures', 'bundled'].includes(k)),
      'Run --worker-review separately against the native service');
    values.relaunch = values.automations = true;
  }
  if (values.manage || values.automations)
    assert.ok(
      !review && !values.tools && !values.capabilities && !values.questions && !agentBrowser,
      'Run chat or automation management without tools'
    );
  assert.ok(!(values.automations && values.manage), 'Use one management scenario at a time');
  if (browserStates) assert.ok(!browserInput && !values.screenshots, 'Use --browser-states as a separate browser check');
  if (values.tools || values.capabilities || values.screenshots || browserInput || browserStates || review)
    assert.ok(nativeService, 'The structured tool fixture requires the native Rust host');
  if (values['desktop-status']) assert.ok(nativeService, 'Desktop status requires the native Rust service');
  if (values.turns) assert.ok(nativeService && !values.runtime, 'Use the native host and run --turns separately');
  if (values.runtime || values.turns) {
    assert.ok(!review && !values.tools && !values.capabilities && !values.questions && !agentBrowser &&
      !values.manage && !values.catalog && !values.automations && !values.browser, 'Run --runtime or --turns separately');
  }
  const helpers = ['ollama', 'hermes', 'lmstudio'];
  const helper = helpers.find((name) => values[name]);
  const existingServer = !!values['existing-server'];
  const windowsChanges = process.platform === 'win32' && values.changes;
  const fileImages = values.files ? ['files.png', 'conflict.png'] : [];
  if (windowsChanges) fileImages.push('staged.png');
  if (process.platform === 'win32' && values.attachments) fileImages.push('paste-draft.png');
  const setup = managedOnly || !!values['get-started'] || trialProfile || historyPages || modelLibrary || modelRemoval || searchSettings || pluginReview || externalContext;
  const scenario = ['external-context', 'plugin-review', 'model-removal', 'search-settings', 'model-library', 'history-pages', 'trial-profile', 'get-started', 'recipes', 'local-models', 'existing-server', 'engine', 'summaries', 'accounts', 'foundry', 'provider-keys', 'custom-endpoints', 'workspace-account', 'google-account', 'attachments', 'tab-image', 'credential-access', 'direct-commands', 'reply-recovery', ...helpers, 'docking', 'chat-windows', 'chat-actions', 'changes', 'terminal', 'continuity', 'peers', 'messaging', 'checkpoint-restore', 'files', 'desktop-review', 'mcp-grant', 'dictation', 'voice-settings', 'spoken-replies', 'managed-browser', 'managed-image', 'managed-trace', 'browser-selection']
    .find((name) => values[name]);
  if (scenario) {
    if (values['google-account']) assert.ok(!bundleBin && ['darwin', 'linux'].includes(process.platform), 'Google fixture requires a Unix source build');
    else if (values.files || windowsChanges) assert.ok(['darwin', 'linux', 'win32'].includes(process.platform), 'Unsupported project files platform');
    else if (values.changes || values.terminal) assert.ok(['darwin', 'linux'].includes(process.platform), 'Requires macOS or Linux');
    else if (!setup && !existingServer && !values['chat-windows'] && !values['chat-actions'] && !voiceSettings && !values.engine && !values.recipes && !values['local-models'] && !values.summaries && !values.accounts && !values.foundry && !values['provider-keys'] && !values['custom-endpoints'] && !values['workspace-account'] && !values.attachments && !values['credential-access'] && !values['direct-commands'] && !values['reply-recovery'] && !helper && !values.continuity && !values.peers && !values.messaging && !checkpointRestore && !mcpGrant && !desktopReview) assert.equal(process.platform, 'darwin', 'Requires the macOS desktop');
    assert.ok(nativeService && !Object.keys(values).some((key) =>
      ![scenario, 'abrupt', 'relaunch', 'bundled', 'captures', 'linked-worktree'].includes(key)), 'Run --' + scenario + ' separately');
    values.relaunch = true;
  }
  if (tabImage) values.browser = true;
  const profile = createSmokeProfile({});
  const home = path.dirname(profile.dataDir);
  const out = path.join(profile.dataDir, 'native-smoke');
  const env = {
    HOME: home,
    USERPROFILE: home,
    APPDATA: profile.env.APPDATA,
    LOCALAPPDATA: profile.env.LOCALAPPDATA,
    XDG_CONFIG_HOME: path.join(home, 'config'),
    XDG_DATA_HOME: path.join(home, 'data'),
    XDG_CACHE_HOME: path.join(home, 'cache'),
    VARIANT1_NATIVE_SMOKE: '1',
    VARIANT1_NATIVE_DATA_DIR: profile.dataDir,
    VARIANT1_CUA_DRIVER: 'disabled',
    PYTHONDONTWRITEBYTECODE: '1',
  };
  for (const key of [
    'PATH',
    'PATHEXT',
    'SYSTEMROOT',
    'COMSPEC',
    'WINDIR',
    'TEMP',
    'TMP',
    'TMPDIR',
    'LANG',
    'LC_ALL',
    'DISPLAY',
    'WAYLAND_DISPLAY',
    'XAUTHORITY',
    'XDG_RUNTIME_DIR',
    'DBUS_SESSION_BUS_ADDRESS',
    'VARIANT1_RUST_HOST',
    'VARIANT1_RUST_HOST_SERVICES',
    'VARIANT1_RUST_KERNEL_SUPERVISOR',
    'VARIANT1_RUST_EXECUTION_HOSTS',
  ]) {
    if (process.env[key]) env[key] = process.env[key];
  }
  if (bundleBin) {
    env.VARIANT1_RUST_HOST = path.join(bundleBin, 'variant1-host' + suffix);
    env.VARIANT1_RUST_HOST_MODE = 'native';
    env.VARIANT1_SECRETSTORE_KEY = path.join(home, 'secretstore.key');
  } else if (env.VARIANT1_RUST_HOST && process.env.VARIANT1_RUST_HOST_MODE) {
    env.VARIANT1_RUST_HOST_MODE = process.env.VARIANT1_RUST_HOST_MODE;
  }
  let provider, child, exit;
  const calls = [];
  const turns = values.turns ? turnChecks(out, calls) : null;
  const automationModels = [];
  const pages = [];
  const nonce = randomUUID();
  const spoken = [];
  const connector = mcpGrant ? credentialProbe() : null;
  let serverSettings;
  let serverLookups = 0;
  const panel = windowsBrowser && require('./test-native-windows-browser')(home, pages);
  const probe = http.createServer(async (request, response) => {
    if (panel) return panel.serve(request, response);
    if (existingServer) {
      assert.equal(++serverLookups, 1);
      assert.equal(request.method, 'GET');
      assert.equal(request.url, '/v1/models');
      assert.equal(request.socket.remoteAddress, '127.0.0.1');
      for (const header of ['authorization', 'proxy-authorization', 'cookie', 'x-api-key'])
        assert.equal(request.headers[header], undefined);
      assert.ok(await exists(path.join(out, 'server-consent')), 'A local service was contacted before confirmation');
      const body = JSON.stringify({object: 'list', data: [{object: 'model', id: 'team/model-id'}]});
      response.writeHead(200, {'Content-Type':'application/json', 'Content-Length': Buffer.byteLength(body), Connection:'keep-alive'});
      return response.end(body);
    }
    if (connector && request.url === '/mcp') return connector.respond(request, response);
    if (voiceSettings) assert.fail('Changing voice settings must not contact the speech provider');
    if (spokenReplies && request.method === 'POST' && request.url === '/v1/audio/speech') {
      const chunks = [];
      for await (const chunk of request) chunks.push(chunk);
      spoken.push(JSON.parse(Buffer.concat(chunks).toString()).input);
      const pcm = Buffer.alloc(364);
      pcm.write('RIFF');
      pcm.writeUInt32LE(pcm.length - 8, 4);
      pcm.write('WAVEfmt ', 8);
      pcm.writeUInt32LE(16, 16);
      pcm.writeUInt16LE(1, 20);
      pcm.writeUInt16LE(1, 22);
      pcm.writeUInt32LE(8000, 24);
      pcm.writeUInt32LE(16000, 28);
      pcm.writeUInt16LE(2, 32);
      pcm.writeUInt16LE(16, 34);
      pcm.write('data', 36);
      pcm.writeUInt32LE(pcm.length - 44, 40);
      response.writeHead(200, {'Content-Type': 'audio/wav'});
      return response.end(pcm);
    }
    const next = (pageActions && request.url === '/next') ||
      (browserNavigation && ['/clicked', '/keyed', '/submitted', '/result?word=ok&go=1'].includes(request.url));
    if (!next && !['/one', '/two', '/other'].includes(request.url)) return response.writeHead(404).end();
    if (request.url === '/result?word=ok&go=1') assert.equal(request.method, 'GET');
    if (request.url === '/submitted') assert.equal(request.method, 'POST');
    const first = request.url === '/one';
    const cookie = request.headers.cookie === 'fixture=first';
    pages.push([request.url, cookie]);
    const title = first ? 'first' : cookie ? 'shared' : 'isolated';
    if (first) response.setHeader('Set-Cookie', 'fixture=first; Path=/; SameSite=Lax');
    response.writeHead(200, {'Content-Type': 'text/html; charset=utf-8', 'Cache-Control': 'no-store'});
    const color = first ? '#ee3333' : request.url === '/other' ? '#22cc33' : '#3355ee';
    const changes = browserHistory
      ? 'html:not([data-edited]) {background:#3355ee} html[data-clicked] {background:#f4c425}'
      : '';
    const style = values.screenshots || tabImage || managedImage ? '<style>html {background:' + color + '}' + changes + '</style>' : '';
    const form = managedImage || managedTrace ? '<button>Fixture</button>' : browserNavigation && request.url === '/clicked'
      ? '<button aria-label="Advance" onkeydown="if(event.key===\'Enter\')location.assign(\'/keyed\')">Advance</button>'
      : browserStates && request.url === '/other' ? stateFixture()
      : browserNavigation && request.url === '/keyed' ? keyboardFixture()
      : browserNavigation && request.url === '/submitted'
      ? '<form action="/result"><input name="word" value="ok" aria-label="Word"><button name="go" value="1">Go</button></form>'
      : browserInput && !next && request.url !== '/two' ? inputFixture() + (pageActions ? controlsFixture() : '') : '';
    response.end(`<!doctype html><title>${title}</title>${style}<p>東京 ${request.url.slice(1)} ${nonce}</p>${form}`);
  });
  try {
    if (panel) {
      await fs.mkdir(panel.output);
      probe.listen(0, '127.0.0.1');
      await once(probe, 'listening');
      env.VARIANT1_NATIVE_WINDOWS_BROWSER = String(probe.address().port);
    }
    if (trialProfile) await checkTrialConflict(home, env);
    if (existingServer) {
      probe.keepAliveTimeout = 30000;
      probe.listen(0, '127.0.0.1');
      await once(probe, 'listening');
      env.VARIANT1_NATIVE_SERVER = String(probe.address().port);
    }
    if (spokenReplies || voiceSettings) {
      probe.listen(0, '127.0.0.1');
      await once(probe, 'listening');
      if (spokenReplies) env.VARIANT1_NATIVE_SPEECH = '1';
      if (voiceSettings) env.VARIANT1_NATIVE_VOICE_SETTINGS = '1';
    }
    if (managedImage || managedTrace) {
      probe.listen(0, '127.0.0.1');
      await once(probe, 'listening');
      env[managedTrace ? 'VARIANT1_NATIVE_MANAGED_TRACE' : 'VARIANT1_NATIVE_MANAGED_IMAGE'] = String(probe.address().port);
    }
    if (values.browser || values.docking || agentBrowser) {
      assert.equal(process.platform, 'darwin', 'Native WebKit smoke requires macOS');
      probe.listen(0, '127.0.0.1');
      await once(probe, 'listening');
      env.VARIANT1_NATIVE_WEB_PROBE = String(probe.address().port);
      if (browserNavigation) env.VARIANT1_NATIVE_NAVIGATION = '1';
      if (tabImage) env.VARIANT1_NATIVE_TAB_IMAGE = '1';
    }
    await fs.mkdir(out, {recursive: true});
    if (windowsChanges) {
      await fs.mkdir(path.join(home, 'AppData', 'Local'), {recursive: true});
    }
    const checkChanges = values.changes || values.docking ? await require('./test-native-changes-fixture')(out, linkedWorktree) : null;
    if (values.summaries) env.VARIANT1_NATIVE_SUMMARIES = '1';
    if (values.recipes) env.VARIANT1_NATIVE_RECIPES = '1';
    if (values.dictation) env.VARIANT1_NATIVE_DICTATION = '1';
    if (values.engine) env.VARIANT1_NATIVE_ENGINE = '1';
    if (values['local-models']) env.VARIANT1_NATIVE_LOCAL_MODELS = '1';
    if (helper) env.VARIANT1_NATIVE_HELPER = helper;
    if (values.foundry) env.VARIANT1_NATIVE_FOUNDRY = '1';
    if (values['credential-access']) env.VARIANT1_NATIVE_ACCESS = '1';
    if (values['direct-commands']) env.VARIANT1_NATIVE_COMMANDS = '1';
    if (values.attachments) {
      env.VARIANT1_NATIVE_ATTACHMENTS = '1';
      const write = (name, bytes) => fs.writeFile(path.join(out, name), bytes, {flag: 'wx', mode: 0o600});
      await write('Notes 東京.txt', 'Inline-only document 東京 ' + 'a'.repeat(15500) + ' END-OF-FILE-742');
      await write('Pixel.png', Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=', 'base64'));
      await write('Remove me.txt', 'MUST-NOT-ARRIVE');
      await write('Followup.md', 'ONLY-FOLLOWUP-993');
    }
    if (values['google-account']) {
      env.VARIANT1_NATIVE_GOOGLE_ACCOUNT = '1';
      const folder = await fs.mkdtemp(path.join(out, 'client-'));
      await fs.chmod(folder, 0o700);
      const file = path.join(await fs.realpath(folder), 'synthetic.json');
      await fs.writeFile(file, JSON.stringify({
        client_id: '1234-ui.apps.googleusercontent.com',
        client_secret: 'only-for-local-ui-fixtures',
      }), {flag: 'wx', mode: 0o600});
      env.VARIANT1_RUST_GOOGLE_OAUTH_CLIENT = file;
    }
    if (values['workspace-account']) env.VARIANT1_NATIVE_WORKSPACE_ACCOUNT = '1';
    if (values['custom-endpoints']) env.VARIANT1_NATIVE_CUSTOM_ENDPOINTS = '1';
    if (values['provider-keys']) env.VARIANT1_NATIVE_KEYS = '1';
    if (voiceSettings && !bundleBin) {
      env.VARIANT1_RUST_SERVICE_CREDENTIALS = path.join(profile.dataDir, 'private', 'secretstore.key');
      env.VARIANT1_RUST_PROVISION_CREDENTIALS = '1';
    }
    if (values.accounts) env.VARIANT1_NATIVE_ACCOUNTS = '1';
    if (values.accounts || values['provider-keys'] || values['workspace-account'] || values['google-account']) {
      if (!bundleBin) {
        env.VARIANT1_RUST_MODEL_CREDENTIALS = path.join(profile.dataDir, 'private', 'secretstore.key');
        env.VARIANT1_RUST_PROVISION_CREDENTIALS = '1';
      }
    }
    if (values.changes) env.VARIANT1_NATIVE_CHANGES = '1';
    if (searchSettings) env.VARIANT1_NATIVE_SEARCH_CHOICES = '1';
    if (externalContext) env.VARIANT1_NATIVE_EXTERNAL_CONTEXT = '1';
    if (pluginReview) env.VARIANT1_NATIVE_PLUGIN_REVIEW = '1';
    if (modelRemoval) env.VARIANT1_NATIVE_REMOVAL = '1';
    if (modelLibrary) env.VARIANT1_NATIVE_HUB = '1';
    if (historyPages) env.VARIANT1_NATIVE_HISTORY = '1';
    if (managedOnly) env.VARIANT1_NATIVE_MANAGED_ONLY = '1';
    if (setup) env.VARIANT1_NATIVE_SETUP = '1';
    if (values['chat-windows']) env.VARIANT1_NATIVE_WINDOWS = '1';
    if (values['chat-actions']) env.VARIANT1_NATIVE_CHAT_ACTIONS = '1';
    if (values.docking) env.VARIANT1_NATIVE_DOCK = '1';
    if (values.terminal) {
      env.VARIANT1_NATIVE_TERMINAL = '1';
      await fs.mkdir(path.join(out, 'Console 東京'));
    }
    if (values.peers) env.VARIANT1_NATIVE_PEERS = '1';
    if (values.messaging) env.VARIANT1_NATIVE_MESSAGING = '1';
    if (values.continuity) env.VARIANT1_NATIVE_CONTINUITY = '1';
    if (checkpointRestore) env.VARIANT1_NATIVE_CHECKPOINT_RESTORE = '1';
    if (values.files) {
      const project = path.join(out, 'Field notes');
      await fs.mkdir(project);
      await fs.writeFile(path.join(project, 'Notes 東京.md'), '# Field notes\r\n\r\n', {flag: 'wx', mode: 0o640});
      env.VARIANT1_NATIVE_FILES = '1';
    }
    if (mcpGrant) {
      probe.listen(0, '127.0.0.1');
      await once(probe, 'listening');
      await fs.writeFile(path.join(out, 'mcp-port'), String(probe.address().port), {flag: 'wx', mode: 0o600});
    }
    if (values.automations) env.VARIANT1_NATIVE_AUTOMATIONS = '1';
    if (values['worker-review']) env.VARIANT1_NATIVE_WORKER_REVIEW = 'create';
    if (values['desktop-status']) env.VARIANT1_NATIVE_DESKTOP_STATUS = '1';
    if (turns) env.VARIANT1_NATIVE_TURNS = '1';
    if (toolCatalog) env.VARIANT1_NATIVE_TOOL_CATALOG = '1';
    if (values.runtime) env.VARIANT1_NATIVE_RUNTIME = '1';
    if (values.manage) {
      const folder = path.join(out, 'Violet project');
      await fs.mkdir(folder);
      env.VARIANT1_NATIVE_MANAGE = await fs.realpath(folder);
    }
    const patches = review ? await patchChecks(out) : null;
    let cells = null;
    let probeName = '1';
    if (desktopReview) {
      cells = desktopDeclines(env);
      probeName = 'desktop-review';
    } else if (patches) {
      cells = patches.cells;
      probeName = 'patch-review';
    } else if (values.capabilities) {
      cells = await capabilityChecks(out);
      probeName = 'capabilities';
    } else if (values.questions) {
      cells = questionChecks();
      probeName = 'questions';
    } else if (agentBrowser) {
      cells = browserChecks(probe.address().port, nonce);
      probeName = 'agent-browser';
    } else if (browserSelection) {
      cells = await browserSelectionFixture(out, env, true);
      probeName = managedImage || managedTrace ? 'managed-browser' : scenario;
    }
    const tools = values.tools || cells ? notebookProbe(cells) : null;
    if (tools) env.VARIANT1_NATIVE_TOOL_PROBE = probeName;
    await fs.writeFile(path.join(out, 'fixture'), 'local', {flag: 'wx', mode: 0o600});
    const preservedModel = new Map();
    if (modelRemoval) {
      const paths = ['GGUF/Granite-Q4-00001-of-00002.gguf', 'GGUF/Granite-Q4-00002-of-00002.gguf', 'mmproj-f16.gguf'];
      const source = {repo: 'fixture/owned', revision: 'a'.repeat(40), paths, projector: paths[2]};
      const identity = JSON.stringify([source.repo, source.revision, paths]).replaceAll(',', ', ');
      const id = createHash('sha256').update(identity).digest('hex').slice(0, 24);
      const folder = path.join(profile.dataDir, 'models', 'user', 'huggingface', id);
      await fs.mkdir(path.join(folder, 'GGUF'), {recursive: true});
      for (const name of paths) preservedModel.set(path.join(folder, name), 'GGUFdata');
      preservedModel.set(path.join(folder, 'variant1-download.json'), JSON.stringify(source));
      for (const [file, contents] of preservedModel) await fs.writeFile(file, contents, {flag: 'wx'});
    }
    provider = setup || existingServer ? undefined : await startChatFixture(profile.dataDir, {
      streamPrelude: values.summaries ? async (body, emit) => {
        const color = body.model === scenarios[0].model ? 'amber' : 'indigo';
        const marker = path.join(out, 'summary-' + color);
        emit({reasoning: 'omitted-field', reasoning_details: [
          {type: 'reasoning.encrypted', data: 'omitted-marker'},
          {type: 'reasoning.text', text: 'omitted-value'},
          {type: 'reasoning.summary', summary: 'Public outline for ' + color},
        ]});
        const until = Date.now() + 8000;
        while (!(await exists(marker)) && Date.now() < until) await delay(25);
        emit({reasoning_details: [{type: 'reasoning.summary', summary: ' · 範囲'}]});
      } : undefined,
      usageFor: values.runtime ? () => {
        const prompt = [62368, 4354, 14709][calls.length - 1];
        return {prompt_tokens: prompt, completion_tokens: 12, total_tokens: prompt + 12};
      } : turns ? () => ({prompt_tokens: 310, completion_tokens: 12, total_tokens: 322}) : undefined,
      completionFor(body) {
        if (checkpointRestore) return checkpointTool(out, calls, body);
        patches?.private(body);
        if (values['chat-windows']) {
          const index = calls.length;
          assert.equal(body.model, scenarios[index]?.model, 'Unexpected request from a detached chat');
          assert.ok(!JSON.stringify(body).includes('NEVER-SEND'));
          calls.push(body.model);
          if (index === 0) return new Promise(resolve => setTimeout(resolve, 400));
          return;
        }
        if (values.attachments) {
          const index = calls.length;
          calls.push(body.model);
          const content = body.messages.findLast(row => row.role === 'user')?.content;
          const payload = JSON.stringify(body);
          assert.ok(!payload.includes(out) && !payload.includes('MUST-NOT-ARRIVE') && !payload.includes('Remove me.txt'));
          if (index === 0) {
            assert.ok(Array.isArray(content) && content.length === 2);
            assert.ok(content[0].text.includes('Inline-only document 東京') && content[0].text.includes('END-OF-FILE-742'));
            assert.ok(content[1].image_url.url.startsWith('data:image/'));
            return;
          }
          assert.ok(!payload.includes('END-OF-FILE-742') && !payload.includes('data:image/') && !payload.includes('Inline-only document'));
          if (index === 1) {
            assert.ok(!payload.includes('ONLY-FOLLOWUP-993'));
            return;
          }
          assert.equal(index, 2, 'Unexpected attachment replay');
          assert.ok(typeof content === 'string' && content.includes('ONLY-FOLLOWUP-993'));
          return {content: 'Only the follow-up file arrived.'};
        }
        if (values['reply-recovery']) {
          const index = calls.length;
          calls.push(body.model);
          assert.equal(body.model, scenarios[index]?.model, 'Unexpected request during reply recovery');
          if (index === 0 && !replyConfirmation) replyFixture(out, env, 'settlement');
          return;
        }
        if (values['direct-commands']) {
          calls.push(body.model);
          assert.ok(!JSON.stringify(body).includes('discard-me'), 'A local command reached the chat provider fixture');
          return;
        }
        if (turns) return turns.reply(body);
        if (tools) return tools.completionFor(body);
        const message = body.messages.findLast((row) => row.role === 'user');
        if (values.automations && JSON.stringify(message?.content || '').includes('Summarize the notes and list any open questions.')) {
          automationModels.push(body.model);
          return {content: 'Amber notes only. No open questions.'};
        }
        if (values.runtime && JSON.stringify(message?.content).includes('Count the notes again.')) {
          calls.push(body.model);
          return {content: 'One amber note.'};
        }
        if (values.runtime || scenarios.some((s) => JSON.stringify(message?.content).includes(s.message))) calls.push(body.model);
      },
    });
    if (voiceSettings || spokenReplies) {
      const file = path.join(profile.dataDir, 'config', 'llm_config.json');
      const config = JSON.parse(await fs.readFile(file, 'utf8'));
      config.voice = {tts_provider: 'kokoro', auto_tts: false,
        tts: {kokoro: {base_url: 'http://127.0.0.1:' + probe.address().port + '/v1'}}};
      await fs.writeFile(file, JSON.stringify(config), {mode: 0o600});
    }
    const messagingFile = path.join(profile.dataDir, 'config', 'messaging.json');
    const messagingFixture = values.messaging && JSON.stringify({
      enabled: false,
      adapters: {telegram: {enabled: false, allow_all: false, allowed_users: ['7'], allowed_conversations: ['-723']}},
      pairing: {
        pending: [{platform: 'telegram', user_id: '0042', user_name: 'Fixture 東京', conversation_id: '-723', request_id: 'fixture-1'}],
        approved: [{platform: 'telegram', user_id: '7', user_name: 'Approved', conversation_id: '-723'}],
      },
    });
    if (messagingFixture) await fs.writeFile(messagingFile, messagingFixture, {flag: 'wx', mode: 0o600});
    const settingsFile = path.join(profile.dataDir, 'config', 'llm_config.json');
    if (existingServer) {
      const model = 'team/model-id';
      const runtime = {endpoint: 'http://127.0.0.1:' + probe.address().port, model, context_size: 8192, api_key_env: ''};
      const config = JSON.parse(await fs.readFile(path.join(root, 'config', 'llm_config.default.json'), 'utf8'));
      config.mode = 'local';
      config.local = {};
      config.inference = {runtime: 'mlx', runtimes: {mlx: runtime}};
      config.action_surface.support_matrix.push({profile: 'trusted-local.v1', provider: 'local', model,
        adapter: 'mlx.openai_chat_completions', status: 'developer'});
      serverSettings = JSON.stringify(config);
      await fs.mkdir(path.dirname(settingsFile), {recursive: true});
      await fs.writeFile(settingsFile, serverSettings, {mode: 0o600, flag: 'wx'});
    }
    const helperSettings = helper || values.foundry || values['provider-keys'] || values['custom-endpoints'] || values['workspace-account'] || values['google-account'] || values['credential-access'] ? await fs.readFile(settingsFile) : null;
    const checkInference = values['local-models'] || values.recipes
      ? await require('./test-native-inference-fixture')(profile.dataDir, !!values.recipes) : null;
    if (values.runtime) {
      const file = path.join(profile.dataDir, 'config', 'llm_config.json');
      const config = JSON.parse(await fs.readFile(file, 'utf8'));
      config.cloud.context_windows = {[scenarios[0].model]: 1048576, [scenarios[1].model]: 32768};
      await fs.writeFile(file, JSON.stringify(config), {mode: 0o600});
    }
    if (values.catalog) {
      const file = path.join(profile.dataDir, 'config', 'llm_config.json');
      const config = JSON.parse(await fs.readFile(file, 'utf8'));
      const original = config.cloud.custom_endpoints[0];
      const second = {...original, id: 'custom-studio', name: 'Studio', models: [...original.models]};
      original.models.push(...Array.from({length: 397}, (_, i) => 'restart-sample-' + String(i).padStart(3, '0')));
      config.cloud.custom_endpoints.push(second);
      const rule = config.action_surface.support_matrix.find((r) => r.provider === original.id);
      assert.ok(rule);
      config.action_surface.support_matrix.push({...rule, provider: second.id});
      await fs.writeFile(file, JSON.stringify(config), {mode: 0o600});
      env.VARIANT1_NATIVE_CATALOG = '1';
    }
    async function run(restore, preparing = false) {
      const abrupt = values.abrupt && !restore && !preparing;
      if (restore) {
        await fs.rm(path.join(out, 'ready'));
        await fs.rm(path.join(out, 'close'), {force: true});
        env.VARIANT1_NATIVE_RESTORE = '1';
      }
      const launchArgs = bundleBin && trialProfile ? ['--trial-profile', profile.dataDir] : [];
      child = spawn(binary, launchArgs, {
        cwd: bundleBin ? home : root,
        env: bundleBin
          ? {
              ...env,
              VARIANT1_RUST_HOST: path.join(home, 'missing-host'),
              VARIANT1_RUST_HOST_MODE: 'adapter',
              VARIANT1_RUST_PACKAGED: '0',
            }
          : env,
        stdio: ['ignore', 'ignore', 'pipe'],
      });
      let step = '';
      let frames = '';
      const diagnostics = panel
        ? require('node:readline').createInterface({input: child.stderr, crlfDelay: Infinity})
        : child.stderr;
      diagnostics.on(panel ? 'line' : 'data', (chunk) => {
        const text = chunk.toString();
        const latest = text
          .match(/Native smoke step \d+(?: (?:MCP|continuity|recipe) \d+)?/g)
          ?.at(-1);
        if (latest) step = latest;
        if (panel) {
          for (const entry of text.match(/Native smoke step 14 Windows browser \d{1,3}/g) ?? []) {
            step = entry;
            process.stderr.write(entry + '\n');
          }
        }
        const sample = text.match(/^Native smoke frames logic=\d{1,5} ui=\d{1,5} focused=[01?] minimized=[01?] occluded=[01?]$/gm)?.at(-1);
        if (sample) frames = sample;
      });
      exit = once(child, 'exit');
      const ready = path.join(out, 'ready');
      const recordFile = path.join(profile.dataDir, 'backend.json');
      const deadline = Date.now() + 80000;
      while (!(await exists(ready))) {
        assert.ok(
          child.exitCode === null && !child.signalCode && Date.now() < deadline,
          'Native smoke stopped before completion. ' + [step, frames].filter(Boolean).join(' ')
        );
        await delay(80);
      }
      const record = JSON.parse(await fs.readFile(recordFile, 'utf8'));
      assert.equal(record.ui_pid, child.pid);
      assert.ok(Number.isSafeInteger(record.pid) && record.pid > 1 && record.pid !== child.pid);
      const readFixture = async (name) => JSON.parse(await fs.readFile(path.join(out, name + '.json'), 'utf8'));
      const initial = tools
        ? tools.check(
            await readFixture('owners'),
            values.capabilities && (await readFixture('workers')),
            values.capabilities && restore && (await readFixture('steps'))
          )
        : [];
      const workers = restore ? [] : checkpointRestore ? [await readFixture('checkpoint-worker')] : initial;
      if (checkpointRestore) {
        assert.deepEqual(calls, Array(3).fill('restart-default'));
        assert.equal(await fs.readFile(path.join(out, 'checkpoint-marker'), 'utf8'), 'x');
        assert.equal(await fs.readFile(ready, 'utf8'), restore ? 'reopened' : 'reviewed');
      }
      const terminalPid = values.terminal && !restore ? Number(await fs.readFile(path.join(out, 'terminal-pid'), 'utf8')) : null;
      if (terminalPid !== null) assert.ok(Number.isSafeInteger(terminalPid) && terminalPid > 1);
      const {adapters, launchers} = await checkHost(record, env, workers, terminalPid);
      const response = await fetch('http://127.0.0.1:' + record.port + '/health', {
        redirect: 'error',
        signal: AbortSignal.timeout(3000),
      });
      assert.equal(response.status, 200);
      const health = await response.json();
      assert.equal(health.instance_id, record.instance_id);
      assert.equal(health.host_runtime === 'rust', !!env.VARIANT1_RUST_HOST);
      if (env.VARIANT1_RUST_HOST) {
        assert.equal(health.service_runtime, nativeService ? 'native' : 'adapter');
        if (trialProfile) {
          assert.equal(health.work.trial_profile, true);
          assert.equal(health.work.scheduler_running, false);
          assert.equal(health.work.ready, false);
        } else {
          assert.notEqual(health.work?.trial_profile, true);
        }
      }
      await patches?.check();
      await checkChanges?.();
      if (checkInference) await checkInference();
      if (messagingFixture) {
        assert.equal(await fs.readFile(messagingFile, 'utf8'), messagingFixture);
        assert.ok(!(await exists(path.join(profile.dataDir, 'messaging.sqlite3'))));
      }
      if (helperSettings) assert.ok(helperSettings.equals(await fs.readFile(settingsFile)), 'Desktop helper check changed the saved provider settings');
      if (values['credential-access'] || setup || existingServer) {
        for (const name of ['secretstore.key', 'secretstore.issued', 'credential-access'])
          assert.ok(!(await exists(path.join(profile.dataDir, 'private', name))), 'Unexpected change to profile credential storage');
      }
      if (voiceSettings) {
        const {voice} = JSON.parse(await fs.readFile(settingsFile, 'utf8'));
        assert.equal(voice.speed, 1.25);
        assert.equal(voice.auto_tts, false);
      }
      if (values.engine) {
        const config = JSON.parse(await fs.readFile(path.join(profile.dataDir, 'config', 'llm_config.json'), 'utf8'));
        assert.equal(config.local.binary, 'bin/llama-server');
        assert.ok(!(await exists(path.join(profile.dataDir, 'runtime', 'llamacpp'))));
      }
      if (values.files) {
        const project = path.join(out, 'Field notes');
        assert.deepEqual(await fs.readdir(project), ['Notes 東京.md']);
        const file = path.join(project, 'Notes 東京.md');
        const stat = await fs.lstat(file);
        assert.ok(stat.isFile() && stat.nlink === 1);
        assert.equal(await fs.readFile(file, 'utf8'),
          '# Field notes\r\n\r\nIndigo notebook\r\n\r\nCheck the latest release.');
      }
      if (values.summaries) {
        for (const name of ['amber', 'indigo']) assert.ok(await exists(path.join(out, 'summary-' + name)), 'Missing live summary for ' + name);
      }
      if (setup) {
        const defaults = await fs.readFile(path.join(root, 'config', 'llm_config.default.json'));
        assert.ok(defaults.equals(await fs.readFile(settingsFile)), 'Setup changed the host’s initial model settings');
        assert.deepEqual(workers, []);
        if (managedOnly) {
          assert.deepEqual(pages, []);
          assert.ok(!(await exists(path.join(profile.dataDir, 'data', 'browser', 'browser-fabric.sqlite3'))),
            'Review wrote a browser selection');
        }
        if (modelLibrary) {
          const models = path.join(profile.dataDir, 'models');
          if (await exists(models)) {
            const entries = await fs.readdir(models, {recursive: true, withFileTypes: true});
            assert.ok(entries.every(entry => entry.isDirectory()), 'Synthetic library check created model files');
          }
        }
        if (searchSettings) {
          const config = path.join(profile.dataDir, 'config', 'tools.json');
          if (await exists(config)) {
            const saved = JSON.parse(await fs.readFile(config, 'utf8'));
            assert.equal(saved.web_search.provider, 'variant1');
          }
        }
        for (const [file, contents] of preservedModel) assert.equal(await fs.readFile(file, 'utf8'), contents);
        assert.equal(await fs.readFile(ready, 'utf8'), managedOnly ? 'browser approval absent' : externalContext ? (restore ? 'view reopened' : 'view inspected') : pluginReview ? 'plugin reviews declined' : modelRemoval ? 'removal declined' : searchSettings ? 'search choices verified' : modelLibrary ? 'library verified' : historyPages ? (restore ? 'history verified' : 'empty') : 'no provider configured');
      }
      if (existingServer) {
        assert.equal(await fs.readFile(ready, 'utf8'), 'server disconnected');
        assert.equal(serverLookups, 1);
        assert.equal(await fs.readFile(settingsFile, 'utf8'), serverSettings);
        assert.deepEqual(workers, []);
      }
      if (preparing || setup || existingServer) assert.deepEqual(calls, []);
      else if (turns) turns.verify();
      else if (!tools && !checkpointRestore)
        assert.deepEqual(
          calls,
          values.attachments ? [scenarios[0].model, scenarios[1].model, scenarios[0].model] :
            values.runtime ? [scenarios[0].model, scenarios[0].model, scenarios[1].model] : scenarios.map((row) => row.model),
          'Expected only the requested prompts on each model route'
        );
      if (values.automations)
        assert.deepEqual(automationModels, restore ? [scenarios[0].model] : [],
          'The paused schedule should run only once on explicit request with its saved model');
      if (panel) await panel.verify(restore);
      if (managedTrace) assert.deepEqual(pages, [['/two', false]], 'The trace must stay on this one disposable page');
      if (managedImage) assert.deepEqual(pages, [['/two', false]], 'Managed preview must not navigate or reload a tab');
      if (values.browser || values.docking || agentBrowser) {
        const expected = agentBrowser
          ? [
              ['/one', false],
              ['/other', false],
              ['/two', true],
            ]
          : [
              ['/one', false],
              ['/two', true],
              ['/other', false],
            ];
        if (pageActions) {
          expected.push(['/one', true], ['/next', true]);
          const historyNeededNetwork = pages[expected.length]?.[0] === '/one';
          if (historyNeededNetwork) expected.push(['/one', true]);
          if (browserNavigation) expected.push(['/clicked', true], ['/keyed', true], ['/submitted', true], ['/result?word=ok&go=1', true]);
        }
        if (restore) expected.push(['/two', false]);
        assert.deepEqual(pages, expected);
      }
      if (restore && env.VARIANT1_NATIVE_WORKER_REVIEW === 'review') {
        const file = path.join(out, 'category-review.png');
        assert.ok((await fs.stat(file)).size > 4000);
        if (values.captures) await fs.copyFile(file, path.join(values.captures, 'category-review.png'));
      }
      if (!preparing && (historyPages ? restore : !restore || toolCatalog || values.continuity || values['reply-recovery']))
        for (const name of managedOnly ? ['managed-settings.png', 'managed-review.png'] : externalContext ? ['context-capture.png', 'context-read.png', 'context-search.png', 'context-entry.png'] : pluginReview ? ['plugins.png', 'plugin-enable.png', 'plugin-folder.png', 'plugin-install.png'] : modelRemoval ? ['managed-model.png', 'removal-review.png'] : searchSettings ? ['search-choices.png', 'search-provider.png', 'search-disable.png', 'search-saved.png'] : modelLibrary ? ['hub-search.png', 'hub-files.png', 'hub-review.png', 'hub-cancel.png'] : historyPages ? ['earlier.png', 'match.png', 'oldest.png', 'history-window.png'] : existingServer ? ['existing-server.png', 'server-connect.png', 'server-disconnect.png'] : checkpointRestore ? ['checkpoint.png', 'checkpoint-review.png', 'checkpoint-result.png', 'python-close-review.png'] : setup ? ['setup-welcome.png', 'get-started.png', 'empty-picker.png', 'diagnostics.png'] : restore ? (values['reply-recovery'] ? ['add-reply.png', 'save-reply.png'] : [toolCatalog ? 'tool-catalog.png' : 'recovery.png']) : [
          'welcome.png',
          'models.png',
          'conversation.png',
          ...(values.questions ? ['questions.png'] : []),
          ...(review ? ['review.png'] : []),
          ...(desktopReview ? ['desktop-review.png'] : []),
          ...(spokenReplies ? ['speech.png'] : []),
          ...(voiceSettings ? ['voice.png', 'voice-review.png'] : []),
          ...(voiceSettings ? ['speech-keys.png', 'service-keys.png'] : []),
          ...(voiceSettings && !bundleBin ? ['speech-key-review.png', 'service-key-review.png'] : []),
          ...(values['chat-windows'] ? ['chat-window.png', 'window-owner.png'] : []),
          ...(values['chat-actions'] ? ['agents.png', 'empty-queue.png'] : []),
          ...(panel ? ['browser-tabs.png', 'download-progress.png', 'download-finished.png'] : []),
          ...(values.dictation ? ['dictation-review.png', 'dictation-transcript.png'] : []),
          ...(mcpGrant ? ['mcp-review.png'] : []),
          ...(values.summaries ? ['summary.png'] : []),
          ...(values.recipes ? ['recipes.png', 'recipe-review.png'] : []),
          ...(values.engine ? ['engine.png', 'engine-review.png'] : []),
          ...(values['local-models'] ? ['local-models.png', 'load-model.png', 'startup-review.png'] : []),
          ...(values.accounts ? ['accounts.png', 'device.png', 'codex-device.png'] : []),
          ...(values.accounts && !bundleBin ? ['personal-review.png', 'personal-disconnect.png'] : []),
          ...(helper ? ['helper-listed.png', 'helper-unavailable.png'] : []),
          ...(values.lmstudio ? ['helper-review.png'] : []),
          ...(values.attachments ? ['attachments.png', 'attachment-only.png'] : []),
          ...(tabImage ? ['tab-image.png', 'tab-draft.png'] : []),
          ...(values['google-account'] ? ['google-review.png', 'google-disconnect.png'] : []),
          ...(values['workspace-account'] ? ['workspace-review.png', 'workspace-device.png'] : []),
          ...(values['custom-endpoints'] ? ['endpoint-review.png', 'endpoint-key.png'] : []),
          ...(values['provider-keys'] ? ['key-review.png', 'provider-keys.png'] : []),
          ...(values.foundry ? ['foundry-destination.png', 'foundry-key.png'] : []),
          ...(values['credential-access'] ? ['access-review.png', 'access-saved.png'] : []),
          ...(values.docking ? ['panels.png', 'drop-guide.png', 'panels-moved.png'] : []),
          ...(values.changes ? ['changes.png', 'diff.png'] : []),
          ...(values.terminal ? ['terminal.png', 'process.png'] : []),
          ...fileImages,
          ...(values.peers ? ['peers.png', 'peer-history.png'] : []),
          ...(values.messaging ? ['messaging.png', 'pairing-review.png', 'policy-review.png', 'sender-rules.png'] : []),
          ...(values.continuity ? ['continuity.png'] : []),
          ...(browserSelection ? ['browser-settings.png', 'browser-choice.png'] : []),
          ...(managedBrowser ? ['managed-review.png'] : []),
          ...(managedTrace ? ['trace-armed.png', 'trace-review.png'] : []),
          ...(managedImage ? ['managed-tabs.png', 'managed-image.png'] : []),
          ...(values.manage ? ['manage.png', 'search.png'] : []),
          ...(values.automations ? ['schedule.png', 'automations.png'] : []),
          ...(values['desktop-status'] ? ['desktop-status.png'] : []),
          ...(values.runtime ? ['runtime.png'] : []),
          ...(turns ? ['queue.png', 'goal.png'] : []),
          ...(values.catalog ? ['favorites.png', 'default.png'] : []),
        ]) {
          const capture = path.join(out, name);
          assert.ok((await fs.stat(capture)).size > 4000, 'Empty native screenshot');
          let verified;
          if (name === 'tab-image.png' || name === 'managed-image.png') {
            verified = await fs.readFile(capture);
            const sample = JSON.parse(await fs.readFile(capture + '.json', 'utf8'));
            require('./test-native-preview')(verified, sample);
          }
          if (values.captures) {
            await fs.mkdir(values.captures, {recursive: true});
            const destination = path.join(values.captures, name);
            if (verified) await fs.writeFile(destination, verified);
            else await fs.copyFile(capture, destination);
          }
        }
      if (spokenReplies) assert.deepEqual(spoken, scenarios.map((s) => s.answer));
      if (abrupt) assert.ok(child.kill('SIGKILL'));
      else await fs.writeFile(path.join(out, 'close'), 'quit');
      const [code, signal] = await Promise.race([exit, delay(18000, [], {ref: false})]);
      if (abrupt && process.platform !== 'win32') assert.equal(signal, 'SIGKILL');
      else if (!abrupt) assert.equal(code, 0);
      const processes = [record.pid, ...launchers.map(([pid]) => pid), ...adapters.map(([pid]) => pid)];
      const stopped = (pid) => {
        try {
          process.kill(pid, 0);
          return false;
        } catch (error) {
          if (error.code === 'ESRCH') return true;
          throw error;
        }
      };
      const stop = Date.now() + 16000;
      while (Date.now() < stop) {
        if (processes.every(stopped) && !(await exists(recordFile))) break;
        await delay(90);
      }
      assert.ok(!(await exists(recordFile)), 'Desktop host port record survived');
      assert.ok(processes.every(stopped), 'Desktop host, launcher or adapter survived');
      if (terminalPid !== null) assert.throws(() => process.kill(terminalPid, 0), {code: 'ESRCH'});
      for (const pid of workers) assert.throws(() => process.kill(pid, 0), {code: 'ESRCH'});
      if (browserSelection) await browserSelectionFixture(out, env, false);
      if (connector) await connector.verify(profile.dataDir);
      return {health, adapters, workers};
    }
    if (values['reply-recovery']) {
      if (replyConfirmation) env.VARIANT1_NATIVE_CONFIRMATION = '1';
      env.VARIANT1_NATIVE_REPLY_RECOVERY = 'prepare';
      await run(false, true);
      await fs.rm(path.join(out, 'ready'));
      await fs.rm(path.join(out, 'close'));
      replyFixture(out, env, 'prepare');
      env.VARIANT1_NATIVE_REPLY_RECOVERY = '1';
    }
    if (checkpointRestore) await checkpointFixture(out, env);
    if (externalContext) await externalContextFixture(out, env, true);
    if (pluginReview) pluginFixture(out, env, 'seed');
    const {health, adapters, workers} = await run(false);
    if (externalContext) await externalContextFixture(out, env, false);
    if (pluginReview) pluginFixture(out, env, 'verify');
    if (historyPages) historyFixture(out, env, false);
    if (values['reply-recovery']) replyFixture(out, env, 'restart');
    if (values.continuity) await unsignedPolicyFixture(out, env);
    const before = toolCatalog && await catalogFixture(out, env, null);
    if (values['worker-review']) {
      workerFixture(out, env, 'build');
      env.VARIANT1_NATIVE_WORKER_REVIEW = 'pin';
      await run(true);
      workerFixture(out, env, 'explore');
      env.VARIANT1_NATIVE_WORKER_REVIEW = 'review';
      await run(true);
      workerFixture(out, env, 'verify');
      env.VARIANT1_NATIVE_WORKER_REVIEW = 'verify';
    }
    if (values.relaunch) await run(true);
    if (externalContext) await externalContextFixture(out, env, false);
    if (pluginReview) pluginFixture(out, env, 'verify');
    if (historyPages) historyFixture(out, env, true);
    if (existingServer) assert.equal(serverLookups, 1);
    if (values['reply-recovery']) replyFixture(out, env, 'verified');
    const liveReset = toolCatalog && await catalogFixture(out, env, before);
    console.log(
      JSON.stringify({
        host: health.host_runtime || 'python',
        bundled: !!values.bundled,
        service: health.service_runtime,
        adapters: adapters.length,
        chats: setup || existingServer || checkpointRestore ? 1 : 2,
        existingServer,
        ...(managedOnly ? {managedOnly: true} : {}),
        getStarted: setup && !managedOnly && !historyPages && !modelLibrary && !modelRemoval && !searchSettings && !pluginReview && !externalContext,
        ...(externalContext ? {externalContext: true} : {}),
        ...(pluginReview ? {pluginReview: true} : {}),
        ...(modelRemoval ? {modelRemoval: true} : {}),
        ...(searchSettings ? {searchSettings: true} : {}),
        ...(modelLibrary ? {modelLibrary: true} : {}),
        historyPages,
        trialProfile,
        turns: checkpointRestore ? 2 : tools ? 3 : calls.length,
        workers: workers.length,
        webPages: pages.length,
        capabilities: !!values.capabilities,
        questions: !!values.questions,
        agentBrowser,
        browserInput,
        browserStates,
        browserHistory,
        pageActions,
        browserNavigation,
        browserSelection,
        managedBrowser,
        ...(panel ? {windowsBrowser: panel.details()} : {}),
        managedImage,
        managedTrace,
        screenshots: !!values.screenshots,
        tabImage,
        manage: !!values.manage,
        automations: !!values.automations,
        workerReview: !!values['worker-review'],
        desktopStatus: !!values['desktop-status'],
        runtime: !!values.runtime,
        controls: !!turns,
        patchReview: review,
        desktopReview,
        toolCatalog,
        liveReset,
        spokenReplies,
        voiceSettings,
        dictation: !!values.dictation,
        mcpGrant,
        files: !!values.files,
        filesReadOnly: false,
        summaries: !!values.summaries,
        recipes: !!values.recipes,
        engine: !!values.engine,
        localModels: !!values['local-models'],
        accounts: !!values.accounts,
        ollama: !!values.ollama,
        hermes: !!values.hermes,
        lmstudio: !!values.lmstudio,
        foundry: !!values.foundry,
        providerKeys: !!values['provider-keys'],
        customEndpoints: !!values['custom-endpoints'],
        attachments: !!values.attachments,
        workspaceAccount: !!values['workspace-account'],
        googleAccount: !!values['google-account'],
        credentialAccess: !!values['credential-access'],
        directCommands: !!values['direct-commands'],
        replyRecovery: !!values['reply-recovery'],
        replyConfirmation,
        changes: !!values.changes,
        ...(checkChanges?.reference ? {gitReference: checkChanges.reference} : {}),
        docking: !!values.docking,
        chatWindows: !!values['chat-windows'],
        chatActions: !!values['chat-actions'],
        terminal: !!values.terminal,
        continuity: !!values.continuity,
        peers: !!values.peers,
        messaging: !!values.messaging,
        checkpointRestore,
        automationRuns: automationModels.length,
        catalog: !!values.catalog,
        relaunched: !!values.relaunch,
        captures: modelRemoval || managedOnly ? 2 : setup ? 4 : (voiceSettings ? (bundleBin ? 2 : 4) : 0) +
          Number(!!values['local-models']) + Number(checkpointRestore) + (panel ? 3 : 0) +
          3 + fileImages.length + Number(!!values['worker-review']) + (values['chat-windows'] || values['chat-actions'] ? 2 : 0) + (values.attachments || tabImage ? 2 : 0) + (values['reply-recovery'] ? 2 : 0) + (values.docking ? 3 : 0) + Number(!!values.lmstudio) + Number(!!values.summaries) + 2 * Number(!!values.messaging) + Number(review) + Number(desktopReview) + Number(!!values.questions) + (values.accounts ? (bundleBin ? 3 : 5) : helper || values.foundry || values['provider-keys'] || values['custom-endpoints'] || values['workspace-account'] || values['google-account'] || values['credential-access'] || values.engine || values.recipes || values['local-models'] || values.changes || values.continuity || values.peers || values.messaging || values.terminal ? 2 : 0) + (values.manage || values.automations ? 2 : 0) +
          (values.catalog ? 2 : 0) + Number(!!values['desktop-status']) + Number(!!values.runtime) + Number(toolCatalog) + Number(spokenReplies) + 2 * Number(voiceSettings || !!values.dictation) + Number(mcpGrant) + Number(managedBrowser) + 2 * Number(managedImage || managedTrace) + (browserSelection || turns ? 2 : 0),
        exit: values.abrupt ? 'abrupt' : 'quit',
      })
    );
  } finally {
    if (probe.listening) {
      probe.close();
      probe.closeAllConnections();
    }
    if (child?.pid && child.exitCode === null && !child.signalCode) {
      child.kill('SIGTERM');
      await Promise.race([exit, delay(12000, null, {ref: false})]);
      if (child.exitCode === null && !child.signalCode) child.kill('SIGKILL');
    }
    try {
      await provider?.close();
    } finally {
      await profile.remove();
    }
  }
}

main().catch((error) => {
  console.error(error);
  process.exitCode = 1;
});
