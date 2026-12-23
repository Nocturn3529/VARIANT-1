'use strict';

const childProcess = require('node:child_process');
const path = require('path');
const fs = require('fs');
const {findPython, supportedPython} = require('./setup-python');

const isWin = process.platform === 'win32';
const root = path.join(__dirname, '..');
const venvRel = path.join('backend', '.venv');
const venvDir = path.join(root, venvRel);
const venvPy = isWin
  ? path.join(venvDir, 'Scripts', 'python.exe')
  : path.join(venvDir, 'bin', 'python');

function run(file, args, options = {}) {
  console.log('> ' + file + ' ' + args.join(' '));
  childProcess.execFileSync(file, args, {
    stdio: 'inherit',
    cwd: root,
    env: options.env || process.env,
  });
}

const playwrightBrowsersDir = path.join(root, 'backend', '.playwright-browsers');
let setupPhase;

function installFullDependencies() {
  try {
    run(venvPy, ['-m', 'pip', 'install', '--upgrade', 'pip']);
  } catch (e) {
    console.warn('pip self-upgrade skipped (continuing): ' + e.message);
  }

  const platformLocks = {
    'win32-x64': 'requirements.lock',
    'linux-x64': 'requirements-linux-x86_64.lock',
    'darwin-arm64': 'requirements-macos-arm64.lock',
  };
  const lockName = platformLocks[process.platform + '-' + process.arch];
  const lockFile = lockName ? path.join('backend', lockName) : '';
  const reqFile = path.join('backend', 'requirements.txt');
  let depsFile;
  if (lockFile && fs.existsSync(path.join(root, lockFile))) {
    depsFile = lockFile;
  } else if (fs.existsSync(path.join(root, reqFile))) {
    console.log('No pinned lock for ' + process.platform + '-' + process.arch +
      '; using requirements.txt.');
    depsFile = reqFile;
  } else {
    throw new Error('missing backend/requirements.txt');
  }
  console.log('installing from ' + depsFile);
  setupPhase = 'Python dependencies';
  run(venvPy, ['-m', 'pip', 'install', '-r', depsFile]);
}

function setup(args, env = process.env) {
  setupPhase = 'option selection';
  const native = args.length === 1 && args[0] === '--native';
  if ((args.length && !native) || Object.keys(env).some(key => /^npm_config_native$/i.test(key))) {
    throw new Error('Use npm run setup:backend -- --native for the Rust worker or npm run setup:backend for the full environment.');
  }
  setupPhase = 'Python environment';
  if (!fs.existsSync(venvDir)) {
    const [command, ...args] = findPython(root);
    run(command, [...args, '-m', 'venv', venvRel]);
  }
  if (!supportedPython(venvPy)) {
    const command = native ? 'npm run setup:backend -- --native' : 'npm run setup:backend';
    throw new Error('Move backend/.venv aside and rerun ' + command + ' with CPython 3.13 for ' + process.arch + '.');
  }

  if (native) {
    setupPhase = 'native worker dependencies';
    run(venvPy, ['-I', '-m', 'pip', 'install', '-r', path.join('backend', 'requirements-native-source.txt')]);
    run(venvPy, ['-I', '-m', 'pip', 'check']);
  } else {
    installFullDependencies();
  }

  setupPhase = native ? 'native worker verification' : 'Python data runtime verification';
  run(venvPy, ['-I', '-B', path.join('scripts', 'verify-backend-data.py')]);
  if (native) {
    console.log('Worker ready. Fetch both Cargo workspaces as described in docs/SETUP.md, then run `npm start -- --check`.');
    return;
  }

  try {
    fs.mkdirSync(playwrightBrowsersDir, {recursive: true});
    run(venvPy, ['-m', 'playwright', 'install', 'chromium'], {
      env: {
        ...process.env,
        PLAYWRIGHT_BROWSERS_PATH: playwrightBrowsersDir,
      },
    });
  } catch (e) {
    console.warn('Playwright Chromium install skipped (' + e.message +
      '). Development browser automation stays unavailable until you rerun ' +
      '`npm run setup:backend`; packaged VARIANT-1 provisions it on first use.');
  }

  setupPhase = 'pinned desktop driver download/install';
  run(process.execPath, [path.join('scripts', 'install-cua-driver.js')]);

  console.log('\nBackend ready. Speech model weights are user-supplied under models/speech/.');
  console.log('Prepare both Cargo workspaces as described in docs/SETUP.md, then run `npm start -- --check` and `npm start`.');
}

if (require.main === module) {
  try {
    setup(process.argv.slice(2));
  } catch (err) {
    console.error('\nBackend setup failed during ' + setupPhase + ':', err.message);
    if (setupPhase === 'Python environment') {
      console.error('Make sure CPython 3.13 for ' + process.arch + ' is installed.');
    }
    process.exitCode = 1;
  }
}

module.exports = {setup};
