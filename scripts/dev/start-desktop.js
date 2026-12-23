'use strict';

const fs = require('node:fs');
const path = require('node:path');
const {spawn} = require('node:child_process');

const root = path.resolve(__dirname, '..', '..');
const usage = 'Use npm start -- [--native] [--release] [--check] [--profile-dir PATH | --trial-profile COPY]. Use npm start -- --compare-profiles to compare stopped profiles. Use cargo native --help for offline checks, copies and packaging.';
const retired = new Set(['electron', 'python', 'adapter', 'legacy']);
const retirement = 'Electron and the Python service have been retired. ' + usage;
const launchOptions = new Set([
  'native', 'check', 'release', 'compare-profiles', 'trial-profile', 'trail-profile', 'profile-dir',
  'check-profile', 'copy-profile', 'check-electron-profile', 'copy-electron-profile',
  'check-development-profile', 'copy-development-profile', 'verify-upgrade', 'verify-model-key',
  'verify-copy', 'verify-history', 'verify-artifacts', 'check-installation', 'verify-installation', 'desktop-sha256',
  'stage', 'archive-macos', 'managed-browser', 'desktop-driver',
  'stage-installation', 'managed-browser-from', 'desktop-driver-from',
]);

function optionName(name) {
  return name.toLowerCase().replaceAll('_', '-');
}

function launchPlan(argv, env) {
  const mode = argv[0];
  const npm = mode === '--start' || mode === '--dev';
  const args = npm ? argv.slice(1) : argv;
  if (npm) {
    for (const key of Object.keys(env)) {
      if (!/^npm_config_/i.test(key)) continue;
      const name = optionName(key.slice(11));
      if (retired.has(name)) throw new Error(retirement);
      if (launchOptions.has(name)) throw new Error(usage);
    }
  }
  if (args[0] === '.' || args.some(arg => /^-/.test(arg) &&
      retired.has(optionName(arg.split('=', 1)[0].replace(/^--?/, ''))))) {
    throw new Error(retirement);
  }
  const native = args[0] === '--native' ? args.slice(1) : args;
  const flags = new Set();
  for (let i = 0; i < native.length; i++) {
    const flag = native[i];
    if (flag === '--profile-dir' || flag === '--trial-profile') {
      if (flags.has('profile') || !native[++i] || !path.isAbsolute(native[i])) throw new Error(usage);
      flags.add('profile');
    } else if (['--release', '--check', '--compare-profiles'].includes(flag) && !flags.has(flag)) {
      flags.add(flag);
    } else {
      throw new Error(usage);
    }
  }
  if (flags.has('--compare-profiles') && (flags.has('profile') || flags.has('--check'))) throw new Error(usage);
  const hostMode = env.VARIANT1_RUST_HOST_MODE;
  if (hostMode && hostMode !== 'native' && !(hostMode === 'native-trial' && native.includes('--trial-profile'))) {
    throw new Error('Unset VARIANT1_RUST_HOST_MODE. Use --trial-profile for a trial copy. ' + usage);
  }
  return {kind: 'native', args: ['native', ...native]};
}

function cargoEnvironment(executable) {
  const env = process.env;
  const cargo = path.join(root, 'runtimes', 'rust', 'cargo');
  const rustup = path.join(root, 'runtimes', 'rust', 'rustup');
  const bin = path.join(cargo, 'bin');
  if (env.CARGO_HOME || env.RUSTUP_HOME || !fs.existsSync(path.join(bin, executable)) ||
      !fs.existsSync(path.join(rustup, 'settings.toml'))) return env;
  const search = env.PATH || '';
  if (search.split(path.delimiter).some(dir => dir && fs.existsSync(path.join(dir, executable)))) return env;
  return {...env, CARGO_HOME: cargo, RUSTUP_HOME: rustup, PATH: [bin, search].filter(Boolean).join(path.delimiter)};
}

async function start() {
  const plan = launchPlan(process.argv.slice(2), process.env);
  const executable = process.platform === 'win32' ? 'cargo.exe' : 'cargo';
  const child = spawn(executable, plan.args, {
    cwd: root,
    env: cargoEnvironment(executable),
    stdio: 'inherit',
  });
  const signals = process.platform === 'win32' ? ['SIGINT', 'SIGBREAK'] : ['SIGINT', 'SIGTERM', 'SIGUSR2', 'SIGHUP'];
  for (const signal of signals) {
    process.on(signal, () => {
      if (process.platform !== 'win32' && child.exitCode === null && child.signalCode === null) child.kill(signal);
    });
  }
  child.on('error', error => {
    console.error(error.code === 'ENOENT'
      ? 'Cargo is unavailable. Follow docs/SETUP.md to set up Rust.'
      : error.message);
    process.exitCode = 1;
  });
  child.on('close', code => { process.exitCode = code !== null && code >= 0 ? code : 1; });
}

if (require.main === module) {
  start().catch(error => {
    console.error(error.message);
    process.exitCode = 1;
  });
}

module.exports = {launchPlan};
