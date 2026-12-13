'use strict';
const assert = require('node:assert/strict');
const fs = require('node:fs');
const http = require('node:http');
const path = require('node:path');

module.exports = async function testNativePopouts({client, browser, waitFor, websocketFrames, rendererErrors, root}) {
  const panelEvidence = require('./native-test-artifacts')('panels');
  const panelUrl = id => 'variant1://app/frontend/main-deck/popout.html?surface=' + encodeURIComponent(id);
  const pageFixture = http.createServer((_request, response) => {
    response.writeHead(200, {'Content-Type': 'text/html'});
    response.end('<!doctype html><title>Native transfer fixture</title><p>Retained browser document</p>');
  });
  await new Promise(resolve => pageFixture.listen(0, '127.0.0.1', resolve));
  const fixtureUrl = `http://127.0.0.1:${pageFixture.address().port}/`;
  const pause = ms => new Promise(resolve => setTimeout(resolve, ms));
  async function childFor(id) {
    const child = await browser.page(panelUrl(id));
    child.on('Runtime.exceptionThrown', params => rendererErrors.push(params.exceptionDetails?.exception?.description || params.exceptionDetails?.text));
    await child.call('Runtime.enable');
    await waitFor(child, `document.querySelector('.native-window-chrome')`, `${id} native content`);
    return child;
  }
  async function click(child, label) {
    await child.evaluate(`(() => { const button = document.querySelector('[aria-label=' + ${JSON.stringify(JSON.stringify(label))} + ']'); if (!button) throw new Error('Missing ${label}'); button.click(); return true; })()`);
  }
  async function dock(child, label, parentSelector) {
    try { await child.evaluate(`(() => {
      const button = document.querySelector('.native-window-chrome button[aria-label^="Dock "]');
      if (!button) throw new Error('Native dock control is missing');
      setTimeout(() => button.click(), 0); return true;
    })()`); }
    catch (error) { if (!/CDP target closed/.test(error.message)) throw error; }
    try { await waitFor(client, parentSelector, `docked ${label}`); }
    catch (error) {
      const state = await client.evaluate(`({text:document.body.innerText.slice(-1800),
        hidden:localStorage.getItem('variant1.workbench.hidden.v1'),
        layout:localStorage.getItem('variant1.workbench.layout.v1')})`);
      throw new Error(error.message + '\nDock state: ' + JSON.stringify(state));
    }
  }
  try {
    await client.evaluate(`document.querySelector('.footer-cache').click(); true`);
    await waitFor(client, `document.querySelector('.session-runtime')?.getAttribute('data-placement') === 'top'`, 'footer runtime opens above its trigger');
    assert.ok(await client.evaluate(`document.querySelector('.session-runtime').innerText.includes('Python kernel')`));
    await client.evaluate(`document.querySelector('.session-runtime__manage').click(); true`);
    await waitFor(client, `document.querySelector('dialog[open] .python-kernels__header .kernel-glyph')`, 'kernel inventory');
    await click(client, 'Close kernel manager');
    await click(client, 'Overview');
    await waitFor(client, `document.querySelector('.overview-page[data-tab="inference"]')`, 'inference is the initial Overview page');
    await click(client, 'Pop out overview');
    const overview = await childFor('utility:overview');
    await waitFor(overview, `document.querySelector('.overview-page[data-tab="inference"] #overview-refresh')`, 'inference controls in the detached Overview');
    assert.equal(await client.evaluate(`document.querySelectorAll('.overview-scroll').length`), 0, 'Overview is moved, not duplicated');
    assert.equal(await overview.evaluate(`typeof window.variant1Deck`), 'undefined', 'child does not receive the privileged Deck bridge');
    assert.equal(await overview.evaluate(`document.querySelectorAll('script').length`), 0, 'child cannot bootstrap another backend socket');
    await click(client, 'Overview');
    assert.equal((await browser.pages(panelUrl('utility:overview'))).length, 1);
    await click(overview, 'Keep window on top');
    await waitFor(overview, `document.querySelector('[aria-label="Keep window on top"]').getAttribute('aria-pressed') === 'true'`, 'native pin state');
    const readPin = () => client.evaluate(`window.variant1Deck.controlNativeWindow('utility:overview', 'bounds')`);
    assert.equal((await readPin()).pinned, true, 'Overview control reflects the native window');
    await click(overview, 'Keep window on top');
    await waitFor(overview, `document.querySelector('[aria-label="Keep window on top"]').getAttribute('aria-pressed') === 'false'`, 'native unpin state');
    assert.equal((await readPin()).pinned, false);
    await client.evaluate(`window.variant1Deck.toggleMaximize(); true`);
    await pause(150);
    const owner = await client.evaluate(`({left: screenX, top: screenY, right: screenX + outerWidth, width: outerWidth})`);
    await overview.evaluate(`window.moveTo(${owner.right - 70}, ${owner.top + 30}); true`);
    await waitFor(overview, `screenX + outerWidth > ${owner.right} || screenX < ${owner.left}`, 'window outside the Deck bounds');
    const shot = await overview.call('Page.captureScreenshot', {format: 'png'});
    fs.writeFileSync(path.join(panelEvidence, 'native-overview-popout.png'), Buffer.from(shot.data, 'base64'));
    await overview.evaluate(`[...document.querySelectorAll('.utility-tabs button')].find(button => button.textContent === 'Cloud').click(); true`);
    await waitFor(overview, `document.querySelector('.utility-tabs [aria-pressed="true"]')?.textContent === 'Cloud'`, 'detached tab selection');
    const before = websocketFrames.filter(frame => frame.includes('>') && frame.includes('hardware:telemetry')).length;
    await pause(1350);
    assert.ok(websocketFrames.filter(frame => frame.includes('>') && frame.includes('hardware:telemetry')).length > before,
      'Overview must continue polling while Chat is the main surface');
    await dock(overview, 'Dock Overview panel', `document.querySelector('dialog[open] .overview-scroll')`);
    assert.equal(await client.evaluate(`document.querySelector('.overview-scroll .utility-tabs [aria-pressed="true"]').textContent`), 'Cloud');
    await click(client, 'Close overview');
    console.log('native Overview: runtime summary, one window, pin, outside bounds, selected tab and live telemetry survived the round trip');

    await client.evaluate(`document.querySelector('.history-utility-button').click(); true`);
    await waitFor(client, `document.querySelector('[aria-label="Pop out automations"]')`, 'automation popout action');
    await click(client, 'Pop out automations');
    const automations = await childFor('utility:automations');
    await waitFor(automations, `document.querySelector('.automations-create')`, 'native automations');
    await automations.evaluate(`document.querySelector('.automations-create').click(); true`);
    await client.evaluate(`window.variant1Deck.minimize(); true`);
    await automations.evaluate(`document.querySelector('.automation-builder').dispatchEvent(new Event('submit', {bubbles: true, cancelable: true})); true`);
    await waitFor(automations, `document.querySelector('.automation-builder [role="alert"]')?.textContent.includes('Add both')`, 'visible validation in detached form');
    const automationShot = await automations.call('Page.captureScreenshot', {format: 'png'});
    fs.writeFileSync(path.join(panelEvidence, 'frontend-maintainability-automation.png'), Buffer.from(automationShot.data, 'base64'));
    await dock(automations, 'Dock Automations panel', `document.querySelector('dialog[open] .automation-builder [role="alert"]')`);
    await waitFor(client, `document.visibilityState === 'visible'`, 'Dock restores the minimized main window');
    await click(client, 'Close automations');
    console.log('native Automations: visible validation with main minimized, preserved form, and docking restore passed');

    assert.equal(await client.evaluate(`[...document.querySelectorAll('button')].filter(button=>button.getAttribute('aria-label')==='Detach Agent sessions panel').length`),0,'history remains docked');

    // This isolated profile starts without a project. Select the repository
    // through the real correlated backend contract before testing file rows.
    const projectResult = await client.evaluate(`(async () => {
      const info = await window.variant1Deck.getBackendInfo();
      const chatId = document.querySelector('.history-item__select[aria-current="true"]').closest('[data-session-id]').dataset.sessionId;
      return new Promise((resolve, reject) => {
        const socket = new WebSocket('ws://127.0.0.1:' + info.port + '/ws?token=' + encodeURIComponent(info.token));
        const requestId = crypto.randomUUID();
        const timer = setTimeout(() => {socket.close(); reject(new Error('Project selection timeout'));}, 15000);
        socket.onopen = () => socket.send(JSON.stringify({type:'chat:project:set',chat_id:chatId,root:${JSON.stringify(root)},request_id:requestId}));
        socket.onmessage = event => {
          const message = JSON.parse(event.data);
          if (message.type !== 'chat:project:result' || message.request_id !== requestId) return;
          clearTimeout(timer); socket.close(); resolve(message);
        };
        socket.onerror = () => {clearTimeout(timer); socket.close(); reject(new Error('Project selection connection failed'));};
      });
    })()`);
    assert.equal(projectResult.ok, true, JSON.stringify(projectResult.error));
    // Empty first-run panes are hidden until requested. Open Files deliberately
    // before exercising its native ownership, rather than assuming old defaults.
    if (!await client.evaluate(`!!document.querySelector('.workbench-group[data-group-id="group-files"]')`)) {
      const key = {modifiers: process.platform === 'darwin' ? 4 : 2, key: 'j', code: 'KeyJ', windowsVirtualKeyCode: 74};
      await client.call('Input.dispatchKeyEvent', {type: 'rawKeyDown', ...key});
      await client.call('Input.dispatchKeyEvent', {type: 'keyUp', ...key});
    }
    await waitFor(client, `document.querySelector('.workbench-files')`, 'requested project Files pane');
    const filesId = await client.evaluate(`document.querySelector('.workbench-files').closest('[data-group-id]').dataset.groupId`);
    const filesTitle = 'Files';
    const filesOwner = await client.evaluate(`document.querySelector('.workbench-files').closest('[data-group-id]').querySelector('.workbench-owner')?.textContent`);
    assert.ok(filesOwner && filesOwner.endsWith(' · '+path.basename(root)), 'the Files tab names its chat before its project');
    await click(client, `Detach ${filesTitle} panel`);
    const files = await childFor(`pane:${filesId}`);
    assert.equal(await files.evaluate(`document.querySelector('.native-window-identity button')?.textContent`),filesOwner);
    await waitFor(files, `document.querySelectorAll('.workbench-file-row').length > 0`, 'native file tree');
    await files.evaluate(`document.querySelector('.workbench-file-row').dispatchEvent(new MouseEvent('contextmenu', {bubbles: true, clientX: 100, clientY: 100})); true`);
    await waitFor(files, `document.querySelector('[role="menu"]')`, 'native file menu');
    await files.evaluate(`document.querySelector('[role="menu"]').dispatchEvent(new KeyboardEvent('keydown', {key: 'Escape', bubbles: true})); true`);
    await click(files, 'Keep window on top');
    const placement = await files.evaluate(`({left: screenX, top: screenY, width: outerWidth, height: outerHeight})`);
    await click(client, 'Edit layout');
    await waitFor(client, `document.querySelector('.workbench-editbar select')`, 'layout editor loaded');
    await client.evaluate(`[...document.querySelectorAll('.workbench-editbar button')].find(button => button.textContent === 'Save as').click(); true`);
    await waitFor(client, `document.querySelector('[aria-label="Layout name"]')`, 'layout name editor');
    await client.evaluate(`document.querySelector('[aria-label="Layout name"]').focus(); true`);
    await client.call('Input.insertText', {text: 'Native design QA'});
    await client.evaluate(`document.querySelector('.workbench-preset-form').requestSubmit(); true`);
    await waitFor(client, `!document.querySelector('.workbench-preset-form')`, 'native layout saved');
    const savedLayout = await client.evaluate(`Object.entries(JSON.parse(localStorage.getItem('variant1.workbench.presets.v1'))).find(([, preset]) => preset.name === 'Native design QA')`);
    assert.ok(savedLayout?.[1]?.windows?.length > 0, 'layout persists its native placements');
    assert.equal(savedLayout[1].windows.find(window => window.id === `pane:${filesId}`).pinned, true);
    await dock(files, `Dock ${filesTitle} panel`, `document.querySelector('.workbench-files')`);
    await client.evaluate(`(() => { const select = document.querySelector('[aria-label="Layout preset"]'); select.value = 'user-native-design-qa'; select.dispatchEvent(new Event('change', {bubbles: true})); return true; })()`);
    await client.evaluate(`[...document.querySelectorAll('.workbench-editbar button')].find(b=>b.textContent==='Apply layout').click(); true`);
    const restoredFiles = await childFor(`pane:${filesId}`);
    await waitFor(restoredFiles, `document.querySelector('[aria-label="Keep window on top"]').getAttribute('aria-pressed') === 'true'`, 'saved pin state');
    const restoredPlacement = await restoredFiles.evaluate(`({left: screenX, top: screenY, width: outerWidth, height: outerHeight})`);
    for (const key of Object.keys(placement)) assert.ok(Math.abs(placement[key] - restoredPlacement[key]) < 4, `restored ${key}: expected ${JSON.stringify(placement)}, got ${JSON.stringify(restoredPlacement)}; saved ${JSON.stringify(savedLayout[1].windows)}`);
    await click(client, 'Panels and windows');
    await waitFor(client, `document.querySelector('.command-palette')`, 'native window switcher');
    await client.evaluate(`[...document.querySelectorAll('.command-palette [role="option"]')].find(button => button.textContent.includes('Dock resource panels')).click(); true`);
    try {
      await waitFor(client, `document.querySelector('.workbench-tab[data-pane-tab^="owned:files:"] [role="tab"]') && !document.querySelector('.command-palette')`, 'Dock all from window switcher');
      await client.evaluate(`document.querySelector('.workbench-tab[data-pane-tab^="owned:files:"] [role="tab"]').click(); true`);
      await waitFor(client, `document.querySelector('.workbench-files')`, 'Files selected after restoring a stacked preset');
    }
    catch (error) {
      throw new Error(error.message + '\n' + await client.evaluate(`JSON.stringify({text:document.body.innerText.slice(-1400),hidden:localStorage.getItem('variant1.workbench.hidden.v1'),layout:localStorage.getItem('variant1.workbench.layout.v1')})`));
    }
    await client.evaluate(`[...document.querySelectorAll('.workbench-editbar button')].find(button => button.textContent === 'Done').click(); true`);
    console.log('native design: procedural canvas, saved position/pin, window switcher, and Dock all passed');

    // An unsaved editor is adopted as the same DOM node; no project file is written.
    await waitFor(client, `[...document.querySelectorAll('.workbench-file-row')].some(row => row.querySelector('.workbench-file-row__name')?.textContent === 'package.json')`, 'project file rows hydrated after docking');
    await client.evaluate(`[...document.querySelectorAll('.workbench-file-row')].find(row => row.querySelector('.workbench-file-row__name')?.textContent === 'package.json').dispatchEvent(new MouseEvent('dblclick', {bubbles: true})); true`);
    await waitFor(client, `document.querySelector('.workbench-file-preview')`, 'file preview');
    await client.evaluate(`[...document.querySelectorAll('.workbench-file-preview button')].find(button => button.textContent === 'Edit').click(); true`);
    await waitFor(client, `document.querySelector('textarea[aria-label="Edit package.json"]')`, 'file editor');
    await client.evaluate(`window.__popoutEditor = document.querySelector('textarea[aria-label="Edit package.json"]'); window.__popoutEditor.focus(); window.__popoutEditor.select(); true`);
    await client.call('Input.insertText', {text: 'UNSAVED_NATIVE_POPOUT_CHECK'});
    const editorId = await client.evaluate(`window.__popoutEditor.closest('[data-group-id]').dataset.groupId`);
    await client.evaluate(`Promise.all([...document.querySelectorAll('.workbench-browser .workbench-browser__guest')].map((guest, i) => guest.loadURL(${JSON.stringify(fixtureUrl)} + '#native-current-' + i)))`);
    const guestIds=await client.evaluate(`[...document.querySelectorAll('.workbench-browser .workbench-browser__guest')].map(guest=>guest.getWebContentsId())`);
    assert.ok(guestIds.length>0,"native browser transfer check needs a real guest");
    await client.evaluate(`Promise.all([...document.querySelectorAll('.workbench-browser .workbench-browser__guest')].map(guest=>guest.executeJavaScript('window.__nativeMoveMarker=41')))`);
    const guestUrls = await client.evaluate(`[...document.querySelectorAll('.workbench-browser .workbench-browser__guest')].map(guest => guest.getURL())`);
    await client.evaluate(`document.querySelector('[data-group-id="${editorId}"] .workbench-tabs__detach').click(); true`);
    const editor = await childFor(`pane:${editorId}`);
    assert.equal(await editor.evaluate(`document.querySelector('textarea').value`), 'UNSAVED_NATIVE_POPOUT_CHECK');
    await waitFor(editor, `(() => { try { return [...document.querySelectorAll('.workbench-browser .workbench-browser__guest')].every(guest => !!guest.getURL()); } catch { return false; } })()`, 'reattached native browser guests');
    const movedGuests = await editor.evaluate(`[...document.querySelectorAll('.workbench-browser .workbench-browser__guest')].map(guest => guest.getURL())`);
    assert.deepEqual(movedGuests, guestUrls, 'browser guests retain their current URLs when the preview group moves');
    assert.deepEqual(await editor.evaluate(`[...document.querySelectorAll('.workbench-browser .workbench-browser__guest')].map(guest=>guest.getWebContentsId())`),guestIds);
    assert.deepEqual(await editor.evaluate(`Promise.all([...document.querySelectorAll('.workbench-browser .workbench-browser__guest')].map(guest=>guest.executeJavaScript('window.__nativeMoveMarker')))`),guestIds.map(()=>41));
    await dock(editor, 'Dock package.json panel', `document.querySelector('textarea[aria-label="Edit package.json"]')`);
    assert.equal(await client.evaluate(`document.querySelector('textarea[aria-label="Edit package.json"]') === window.__popoutEditor`), true);
    assert.equal(await client.evaluate(`window.__popoutEditor.value`), 'UNSAVED_NATIVE_POPOUT_CHECK');
    await waitFor(client, `(() => { try { return [...document.querySelectorAll('.workbench-browser .workbench-browser__guest')].every(guest => guest.getURL().includes('#native-current-')); } catch { return false; } })()`, 'current browser URLs after docking');
    await client.evaluate(`[...document.querySelectorAll('.workbench-file-preview button')].find(button => button.textContent === 'Cancel').click(); true`);
    console.log('native panes: file menu, unsaved editor identity, and current browser URLs passed');

    await client.evaluate(`document.querySelector('.workbench-tab[data-pane-tab^="preview:url:"] [role="tab"]').click(); true`);
    await waitFor(client, `Array.from(document.querySelectorAll('.workbench-browser .workbench-browser__guest')).some(guest => guest.dataset.browserReady === 'true' && guest.getBoundingClientRect().width > 0)`, 'ready capture guest');
    await client.evaluate(`[...document.querySelectorAll('[aria-label="Expand browser"]')].find(button=>button.getClientRects().length > 0).click(); true`);
    await waitFor(client, `document.querySelector('.workbench-browser.is-expanded')`, 'full browser viewport before capture');
    await client.evaluate(`window.variant1Deck.controlNativeWindow('deck', 'focus')`);
    await waitFor(client, `(() => {
      const guest = document.querySelector('.workbench-browser.is-expanded:popover-open .workbench-browser__guest');
      const applied = guest?.getBrowserPresentation();
      const rect = guest?.getBoundingClientRect();
      return document.visibilityState === 'visible' && applied?.visible && rect?.width > 0
        && applied.viewport?.width === Math.round(rect.width) && applied.viewport?.height === Math.round(rect.height);
    })()`, 'expanded native viewport applied before capture');
    await client.evaluate(`[...document.querySelectorAll('[aria-label="Capture screenshot"]')].find(button => button.getClientRects().length > 0).click(); true`);
    try { await waitFor(client, `Array.from(document.querySelectorAll('.workbench-file-preview__media img')).some(image => image.src.startsWith('data:image/png;base64,') && image.naturalWidth > 0)`, 'production native browser capture'); }
    catch (error) {
      const state = await client.evaluate(`({captureErrors:[...document.querySelectorAll('.workbench-browser__capture-error')].map(row=>row.textContent),images:[...document.querySelectorAll('img')].map(image=>({src:image.src.slice(0,50),width:image.naturalWidth})),text:document.body.innerText.slice(-1000)})`);
      throw new Error(error.message + '\nCapture state: ' + JSON.stringify(state));
    }
    console.log('native browser: production preload, trusted capture IPC, and decoded PNG passed');
    await client.evaluate(`document.querySelector('[aria-label="Restore browser pane"]')?.click(); true`);

    if (!await client.evaluate(`document.querySelector('.workbench-terminal-rail [data-terminal-id]') !== null`)) {
      await click(client,'New terminal');
      await waitFor(client, `document.querySelector('.workbench-terminal-rail [data-terminal-id][aria-pressed="true"]')`, 'first terminal in the acknowledged new chat', 60000);
    }
    const originalTerminal = await client.evaluate(`document.querySelector('.workbench-terminal-rail [data-terminal-id][aria-pressed="true"]').dataset.terminalId`);
    const beforeNew = await client.evaluate(`document.querySelectorAll('.workbench-terminal-rail [data-terminal-id]').length`);
    await waitFor(client, `!document.querySelector('[aria-label="New terminal"]').disabled`, 'terminal creation enabled');
    await click(client, 'New terminal');
    try { await waitFor(client, `document.querySelectorAll('.workbench-terminal-rail [data-terminal-id]').length === ${beforeNew + 1}
      && !document.querySelector('[aria-label="New terminal"]').disabled
      && document.querySelector('.workbench-terminal-rail [data-terminal-id][aria-pressed="true"]:not([data-terminal-id="${originalTerminal}"])')`, 'second deliberate terminal selected and acknowledged', 60000); }
    catch (error) { throw new Error(error.message + '\n' + await client.evaluate(`document.querySelector('.workbench-terminal-pane').innerText`) + '\n' + websocketFrames.filter(frame => /terminal:|execution:/.test(frame)).slice(-12).join('\n')); }
    const secondTerminal = await client.evaluate(`document.querySelector('.workbench-terminal-rail [data-terminal-id][aria-pressed="true"]').dataset.terminalId`);
    const opensBeforeSwitch = websocketFrames.filter(frame => frame.includes('>') && frame.includes('"type":"terminal:open"')).length;
    for (const id of [originalTerminal, secondTerminal, originalTerminal]) {
      await client.evaluate(`document.querySelector('[data-terminal-id="${id}"]').click(); true`);
      await waitFor(client, `document.querySelector('[data-terminal-id="${id}"]').getAttribute('aria-pressed') === 'true' && document.querySelectorAll('.xterm').length === 1`, 'one selected terminal emulator');
      await pause(150);
    }
    await client.evaluate(`document.querySelector('[title="Refresh terminals"]').click(); true`);
    await pause(350);
    const liveTerminals = await client.evaluate(`[...document.querySelectorAll('[data-terminal-id]')].map(button => ({id:button.dataset.terminalId,state:button.dataset.terminalState}))`);
    assert.ok([originalTerminal,secondTerminal].every(id => liveTerminals.some(item => item.id === id && item.state === 'running')), 'switching the emulator preserves both live backend PTYs');
    assert.equal(websocketFrames.filter(frame => frame.includes('>') && frame.includes('"type":"terminal:open"')).length,opensBeforeSwitch,'numbered selection must never create a terminal');
    console.log('native terminal selection: two live PTY identities retained, one emulator, zero implicit opens');

    const terminalCount = await client.evaluate(`document.querySelectorAll('.workbench-terminal-rail [aria-pressed]').length`);
    const terminalId = await client.evaluate(`document.querySelector('.workbench-terminal-pane').closest('[data-group-id]').dataset.groupId`);
    await click(client, 'Detach Terminal panel');
    const terminal = await childFor(`pane:${terminalId}`);
    await waitFor(terminal, `document.querySelector('.xterm-helper-textarea')`, 'native xterm');
    assert.equal(await terminal.evaluate(`document.querySelectorAll('.workbench-terminal-rail [aria-pressed]').length`), terminalCount);
    await terminal.evaluate(`document.querySelector('.xterm-helper-textarea').focus(); true`);
    await terminal.call('Input.insertText', {text: 'echo VARIANT1_NATIVE_WINDOW_CHECK'});
    await terminal.call('Input.dispatchKeyEvent', {type: 'keyDown', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13});
    await terminal.call('Input.dispatchKeyEvent', {type: 'keyUp', key: 'Enter', code: 'Enter', windowsVirtualKeyCode: 13});
    await pause(500);
    assert.ok(websocketFrames.some(frame => frame.includes('>') && frame.includes('VARIANT1_NATIVE_WINDOW_CHECK')), 'native terminal input must use the existing backend connection');
    await dock(terminal, 'Dock Terminal panel', `document.querySelector('.workbench-terminal-pane')`);
    assert.equal(await client.evaluate(`Number(document.body.dataset.deckLiveSockets)`), 1);
    assert.equal(await client.evaluate(`Number(document.body.dataset.deckMaxConcurrentSockets)`), 1);
    console.log('native terminal: existing PTY and single backend connection passed');

    const mainSize = await client.evaluate(`({width: outerWidth, height: outerHeight})`);
    await client.evaluate(`window.resizeTo(800, 680); true`);
    await client.call('Emulation.setDeviceMetricsOverride', {width:800,height:680,deviceScaleFactor:1,mobile:false});
    await waitFor(client, `innerWidth <= 830`, 'compact main window');
    await waitFor(client, `document.querySelector('[aria-label="Show agent sessions"]')`, 'compact layout applied');
    await click(client, 'Show agent sessions');
    await waitFor(client, `document.querySelector('.workbench-side-overlay .history-panel')`, 'compact Chats drawer');
    assert.ok(await client.evaluate(`!!document.querySelector('.workbench-side-overlay #history-search-input')`));
    assert.equal(await client.evaluate(`document.querySelector('.workbench-side-overlay [aria-label="Detach Agent sessions panel"]') !== null`), false, 'Chats remains docked in compact mode too');
    await click(client, 'Close Agent sessions panel');
    await client.evaluate(`window.resizeTo(${mainSize.width}, ${mainSize.height}); true`);
    await client.call('Emulation.setDeviceMetricsOverride', {width:1440,height:900,deviceScaleFactor:1,mobile:false});
    await waitFor(client, `innerWidth > 830 && document.querySelector('.history-panel')`, 'restored main window');
    console.log('native compact layout: docked Chats drawer opens, closes, and returns to the wide layout');

    await click(client, 'Log monitor');
    const monitor = await browser.page('variant1://app/frontend/monitor.html');
    await waitFor(monitor, `document.readyState === 'complete' && document.querySelector('#mon-pin') && typeof window.variant1Monitor?.controlWindow === 'function'`, 'initialized monitor window controls');
    await click(monitor, 'Keep Log monitor on top');
    await waitFor(monitor, `document.querySelector('#mon-pin').getAttribute('aria-pressed') === 'false'`, 'monitor unpin');
    await click(monitor, 'Maximize or restore Log monitor');
    assert.equal(await monitor.evaluate(`typeof window.variant1Monitor.getLogHistory`), 'function');
    console.log('native Log monitor: independent window, pin, maximize, and existing log bridge passed');
  } finally {
    pageFixture.closeAllConnections();
    await new Promise(resolve => pageFixture.close(resolve));
  }
};
