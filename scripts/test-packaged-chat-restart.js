'use strict';

// Set VARIANT1_E2E_EXECUTABLE to the current packaged desktop executable.
// npm run test:packaged:restart -- --wayland
// npm run test:packaged:restart -- --wayland --upgrade-from /path/to/previous/variant1
const assert = require('node:assert/strict');
const fs = require('node:fs');
const {setTimeout: delay} = require('node:timers/promises');
const {parseArgs} = require('node:util');
const {createSmokeProfile, launchDeck} = require('./deck-smoke-launch');
const {connectSmokeBrowser} = require('./native-smoke-cdp');
const {startChatFixture} = require('./packaged-chat-fixture');
const {seedChats, verifyChats} = require('./packaged-chat-scenario');
const {captureOwnership, verifyStopped} = require('./packaged-process-ownership');

const deckUrl = 'variant1://app/frontend/main-deck/index.html?view=chat';

async function waitForDeck(client) {
  await client.call('Emulation.setDeviceMetricsOverride', {
    width: 1440, height: 900, deviceScaleFactor: 1, mobile: false,
  });
  const deadline = Date.now() + 90000;
  while (Date.now() < deadline) {
    if (await client.evaluate(`document.body?.dataset.backendState === 'connected'
        && !!document.querySelector('.history-item__select[aria-current="true"]')`)) return;
    await delay(100);
  }
  throw new Error('Packaged Deck did not connect and open its first chat');
}

async function closeDeck(run, browser, client, owners) {
  try {
    if (client && !client.closed) {
      await client.evaluate('setTimeout(() => window.variant1Deck.close(), 0); true')
        .catch(error => { if (!/CDP target closed/.test(error.message)) throw error; });
    } else if (browser && !browser.closed) {
      await browser.call('Browser.close').catch(() => {});
    }
  } finally {
    browser?.close();
    const result = await run.waitForExit(30000);
    if (!result) {
      run.child.kill('SIGKILL');
      await run.waitForExit(5000);
      throw new Error('Packaged desktop did not quit normally: ' + run.output().slice(-1000));
    }
    if (result.error) throw result.error;
    assert.equal(result.code, 0, 'Abnormal packaged desktop exit: ' + (result.signal || result.code));
    if (owners) await verifyStopped(owners);
  }
}

async function visit(isolated, executable, extraArgs, exercise) {
  const run = launchDeck(isolated, executable, extraArgs);
  let browser, client, owners, failure;
  try {
    browser = await connectSmokeBrowser(isolated.profile, run.child);
    client = await browser.page(deckUrl, 90000);
    await waitForDeck(client);
    owners = await captureOwnership({child: run.child, profile: isolated.profile, browser});
    await exercise(client);
  } catch (error) {
    failure = error;
    console.error('Packaged launch failed:', executable, error, '\n' + run.output().slice(-2500));
  }
  try {
    await closeDeck(run, browser, client, owners);
  } catch (cleanupError) {
    if (failure) throw new AggregateError([failure, cleanupError], 'Test and cleanup both failed');
    throw cleanupError;
  }
  if (failure) throw failure;
  return owners;
}

async function roundTrip(first, current, extraArgs, upgrade) {
  // Keep developer overrides for storage, providers and credentials out of both launches.
  const baseEnv = Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith('VARIANT1_')));
  const isolated = createSmokeProfile(baseEnv);
  let fixture;
  try {
    const managed = upgrade ? require('./packaged-browser-scenario').createManagedBrowserScenario() : null;
    fixture = await startChatFixture(isolated.dataDir, {completionFor: managed?.completionFor});
    let chats;
    console.log('Opening the first package and creating two chats.');
    const before = await visit(isolated, first, extraArgs, async client => {
      chats = await seedChats(client);
      if (managed) await managed.verify(client, isolated.dataDir);
    });
    console.log('First package quit. Reopening the same profile and checking both chats.');
    const after = await visit(isolated, current, extraArgs, async client => {
      await verifyChats(client, chats);
      if (managed) await managed.verify(client, isolated.dataDir);
    });
    assert.notEqual(after.instanceId, before.instanceId, 'A full restart must create a fresh backend instance');
    console.log(upgrade ? 'Packaged preview upgrade passed.' : 'Packaged two-chat restart passed.',
      'Desktop and backend exited on both launches. Both saved chats, messages and routes reopened.');
  } finally {
    try { await fixture?.close(); }
    finally { await isolated.remove(); }
  }
}

async function main() {
  const {values} = parseArgs({options: {
    'upgrade-from': {type: 'string'}, wayland: {type: 'boolean'},
  }});
  const current = process.env.VARIANT1_E2E_EXECUTABLE;
  if (!current) throw new Error('Set VARIANT1_E2E_EXECUTABLE to the packaged desktop executable.');
  const executable = fs.realpathSync(current);
  const previous = values['upgrade-from'] && fs.realpathSync(values['upgrade-from']);
  if (previous === executable) throw new Error('Choose a different previous preview for --upgrade-from.');
  const args = values.wayland ? ['--ozone-platform=wayland'] : [];
  // Each scenario starts with clean storage; only its own two launches share state.
  if (previous) await roundTrip(previous, executable, args, true);
  else await roundTrip(executable, executable, args, false);
}

main().catch(error => { console.error(error); process.exitCode = 1; });
