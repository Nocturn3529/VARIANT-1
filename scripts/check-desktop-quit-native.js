'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const {spawn} = require('node:child_process');
const {once} = require('node:events');

// A private Electron process with no windows, networking or shared profile.
// SIGINT/TERM sent by child.kill on Windows forcibly end the process.
module.exports = async function checkDesktopQuitNative(temp) {
  const triggers = ['menu'];
  if (process.platform !== 'win32') triggers.push('SIGINT', 'SIGTERM', 'SIGHUP', 'SIGUSR2');
  for (const trigger of triggers) {
    const profile = fs.mkdtempSync(path.join(temp, 'quit-'));
    const child = spawn(require('electron'), [__filename, profile, trigger], {
      windowsHide: true, stdio: ['ignore', 'pipe', 'inherit'],
    });
    const timer = setTimeout(() => child.kill('SIGKILL'), 15000);
    try {
      let output = '', sent = false;
      child.stdout.on('data', chunk => {
        output += chunk;
        if (trigger !== 'menu' && !sent && output.includes('fixture-ready')) {
          sent = true;
          child.kill(trigger);
        }
      });
      const [code, signal] = await once(child, 'exit');
      assert.equal(code, 0, trigger + ' interrupted shutdown (signal ' + signal + ')');
      assert.equal(fs.readFileSync(path.join(profile, 'events'), 'utf8'), 'start stop quit ', trigger);
    } finally { clearTimeout(timer); }
  }
  console.log('Native Electron awaited shutdown for ' + triggers.join(', '));
};

if (process.versions.electron) {
  const {app, Menu} = require('electron');
  const {registerQuitSignals, createBeforeQuitHandler} = require('../electron-app-boot');
  const [, , profile, trigger] = process.argv;
  app.setPath('userData', profile);
  const record = event => fs.appendFileSync(path.join(profile, 'events'), event + ' ');
  app.on('before-quit', createBeforeQuitHandler({
    setQuitting() {}, unregisterShortcuts() {}, log: console.error,
    async stopBackend() {
      record('start');
      await new Promise(resolve => setTimeout(resolve, 100));
      record('stop');
    },
    quit: () => app.quit(),
  }));
  registerQuitSignals(app, process);
  app.on('will-quit', () => record('quit'));
  app.whenReady().then(() => {
    if (trigger !== 'menu') return console.log('fixture-ready');
    if (process.platform !== 'darwin') return app.quit();
    require('../electron-app-windows').installMacCloseMenu(() => null);
    const menu = Menu.getApplicationMenu().items[0].submenu;
    assert.ok(menu.items.some(item => item.role === 'quit'));
    Menu.sendActionToFirstResponder('terminate:');
  }).catch(error => { console.error(error); app.exit(1); });
}
