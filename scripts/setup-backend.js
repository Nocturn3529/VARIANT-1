'use strict';


const { execFileSync, spawnSync } = require('child_process');
const path = require('path');
const fs = require('fs');

const isWin = process.platform === 'win32';
const root = path.join(__dirname, '..');
const venvRel = path.join('backend', '.venv');
const venvDir = path.join(root, venvRel);
const venvPy = isWin
  ? path.join(venvDir, 'Scripts', 'python.exe')
  : path.join(venvDir, 'bin', 'python');

function run(file, args, options = {}) {
  console.log('> ' + file + ' ' + args.join(' '));
  execFileSync(file, args, {
    stdio: 'inherit',
    cwd: root,
    env: options.env || process.env,
  });
}

function supportedPython(command, args = []) {
  const check = [
    'import platform, sys',
    'arch = {"amd64":"x64","x86_64":"x64","aarch64":"arm64"}.get(platform.machine().lower(), platform.machine().lower())',
    'sys.exit(0 if sys.version_info[:2] == (3, 13) and arch == sys.argv[1] else 1)',
  ].join('\n');
  return spawnSync(command, [...args, '-c', check, process.arch], {stdio: 'ignore'}).status === 0;
}

function findPython() {
  const choices = [];
  if (process.env.VARIANT1_PYTHON) choices.push([process.env.VARIANT1_PYTHON]);
  if (isWin) choices.push(['py', '-3.13']);
  choices.push(['python3.13'], [isWin ? 'python' : 'python3']);
  const bundled = path.join(root, 'runtimes', 'python');
  if (fs.existsSync(bundled)) {
    for (const dir of fs.readdirSync(bundled).sort().reverse()) {
      choices.push([path.join(bundled, dir, isWin ? 'python.exe' : 'bin/python3.13')]);
    }
  }
  const choice = choices.find(([command, ...args]) => supportedPython(command, args));
  if (!choice) throw new Error('Set VARIANT1_PYTHON to a CPython 3.13 executable for ' + process.arch + '.');
  return choice;
}

const playwrightBrowsersDir = path.join(root, 'backend', '.playwright-browsers');
let setupPhase = 'Python environment';

try {
  if (!fs.existsSync(venvDir)) {
    const [command, ...args] = findPython();
    run(command, [...args, '-m', 'venv', venvRel]);
  }
  if (!supportedPython(venvPy)) {
    throw new Error('Move backend/.venv aside and rerun npm run setup:backend with CPython 3.13 for ' + process.arch + '.');
  }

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
  console.log('Run `npm start`.');
} catch (err) {
  console.error('\nBackend setup failed during ' + setupPhase + ':', err.message);
  if (setupPhase === 'Python environment') {
    console.error('Make sure CPython 3.13 for ' + process.arch + ' is installed.');
  }
  process.exit(1);
}
