'use strict';

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {execFileSync, spawn} = require('node:child_process');
const {setTimeout: delay} = require('node:timers/promises');

const root = path.resolve(__dirname, '..');

function createSmokeProfile(baseEnv = process.env) {
  const directory = fs.mkdtempSync(path.join(os.tmpdir(), 'variant1-e2e-'));
  const profile = path.join(directory, 'Chromium');
  const dataDir = path.join(directory, 'VariantData');
  const env = {...baseEnv};
  delete env.ELECTRON_RUN_AS_NODE;
  env.VARIANT1_E2E_SMOKE = '1';
  env.VARIANT1_E2E_DATA_DIR = dataDir;
  env.APPDATA = path.join(directory, 'Roaming');
  env.LOCALAPPDATA = path.join(directory, 'Local');
  fs.mkdirSync(env.APPDATA);
  fs.mkdirSync(env.LOCALAPPDATA);

  async function remove() {
    // This closure owns the directory returned by mkdtemp, across both launches.
    for (let attempt = 0; ; attempt++) {
      try {
        await fs.promises.rm(directory, {recursive: true, force: true, maxRetries: 4, retryDelay: 100});
        return;
      } catch (error) {
        if (attempt === 11) throw error;
        await delay(250);
      }
    }
  }
  return {profile, dataDir, env, remove};
}

function launchDeck({profile, env}, executable, extraArgs = []) {
  if (process.platform === 'darwin' && executable) {
    const bundle = path.resolve(path.dirname(executable), '../..');
    if (path.extname(bundle) === '.app') {
      execFileSync('/usr/bin/codesign', ['--verify', '--deep', '--strict', bundle], {stdio: 'inherit'});
    }
  }
  // Chromium can leave its debugging endpoint behind after the previous run.
  fs.rmSync(path.join(profile, 'DevToolsActivePort'), {force: true});
  const args = [
    '--disable-backgrounding-occluded-windows', '--remote-debugging-port=0',
    '--remote-debugging-address=127.0.0.1', '--user-data-dir=' + profile, ...extraArgs,
  ];
  if (!executable) args.push(root);
  const child = spawn(executable || require('electron'), args, {
    cwd: root, env, stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true,
  });
  let output = '';
  const append = chunk => { output = (output + chunk.toString()).slice(-12000); };
  child.stdout.on('data', append);
  child.stderr.on('data', append);
  const exited = new Promise(resolve => {
    child.once('exit', (code, signal) => resolve({code, signal}));
    child.once('error', error => resolve({error}));
  });
  async function waitForExit(ms) {
    let timer;
    try {
      return await Promise.race([exited, new Promise(resolve => { timer = setTimeout(() => resolve(null), ms); })]);
    } finally {
      clearTimeout(timer);
    }
  }
  return {child, waitForExit, output: () => output};
}

module.exports = {createSmokeProfile, launchDeck};
