'use strict';

const fs = require('node:fs');
const path = require('node:path');
const {createHash} = require('node:crypto');
const {execFileSync, spawn} = require('node:child_process');
const {build} = require('../package.json');

async function macDevelopmentExecutable(electron) {
  const source = path.resolve(path.dirname(electron), '../..');
  const plist = 'Contents/Info.plist';
  const icon = path.resolve(__dirname, '..', build.mac.icon);
  const entitlements = path.resolve(__dirname, '..', build.mac.entitlements);
  const key = createHash('sha256');
  for (const file of [__filename, electron, path.join(source, plist), icon, entitlements]) key.update(fs.readFileSync(file));
  key.update(require('@electron/osx-sign/package.json').version);
  key.update(build.appId + build.productName);
  const directory = path.resolve(__dirname, '../node_modules/.cache/variant1-desktop', key.digest('hex').slice(0, 20));
  const bundle = path.join(directory, build.productName + '.app');
  const binary = path.relative(source, electron);
  const executable = path.join(bundle, binary);
  if (fs.existsSync(executable)) return executable;

  fs.mkdirSync(directory, {recursive: true});
  const staging = fs.mkdtempSync(path.join(directory, '.prepare-'));
  const candidate = path.join(staging, path.basename(bundle));
  try {
    fs.cpSync(source, candidate, {recursive: true, verbatimSymlinks: true, mode: fs.constants.COPYFILE_FICLONE});
    for (const [field, value] of Object.entries({
      CFBundleName: build.productName, CFBundleDisplayName: build.productName,
      CFBundleIdentifier: build.appId + '.dev', CFBundleIconFile: 'variant1.icns',
    })) {
      execFileSync('/usr/bin/plutil', ['-replace', field, '-string', value, path.join(candidate, plist)]);
    }
    fs.copyFileSync(icon, path.join(candidate, 'Contents/Resources/variant1.icns'));
    await require('@electron/osx-sign').signAsync({
      app: candidate,
      platform: 'darwin',
      identity: '-',
      identityValidation: false,
      preAutoEntitlements: false,
      preEmbedProvisioningProfile: false,
      optionsForFile: () => ({entitlements, timestamp: 'none'}),
    });
    try {
      fs.renameSync(candidate, bundle);
    } catch (error) {
      if (!['EEXIST', 'ENOTEMPTY'].includes(error.code) || !fs.existsSync(executable)) throw error;
    }
  } finally {
    fs.rmSync(staging, {recursive: true, force: true});
  }
  return executable;
}

const root = path.resolve(__dirname, '..');
const usage = 'Use npm start -- [--native] [--release] [--check] [--profile-dir PATH | --trial-profile COPY]. Use npm start -- --compare-profiles to compare stopped profiles. Use npm start -- --electron for the legacy desktop. Use cargo native --help for offline checks, copies and packaging.';
const launchOptions = new Set([
  'native', 'electron', 'check', 'release', 'compare-profiles', 'trial-profile', 'trail-profile', 'profile-dir',
  'check-profile', 'copy-profile', 'check-electron-profile', 'copy-electron-profile',
  'check-development-profile', 'copy-development-profile', 'verify-upgrade', 'verify-model-key',
  'verify-copy', 'verify-history', 'verify-artifacts', 'check-installation', 'verify-installation', 'desktop-sha256',
  'stage', 'archive-macos', 'managed-browser', 'desktop-driver',
  'stage-installation', 'managed-browser-from', 'desktop-driver-from',
]);

function launchOption(name) {
  return launchOptions.has(name.toLowerCase().replaceAll('_', '-'));
}

function launchPlan(argv, env) {
  const mode = argv[0];
  const build = mode === '--start' || mode === '--dev';
  const args = build ? argv.slice(1) : argv;
  if (build && Object.keys(env).some(key => /^npm_config_/i.test(key) && launchOption(key.slice(11)))) {
    throw new Error(usage);
  }
  if (args[0] === '--electron' || (!build && args[0] === '.')) {
    const legacy = args[0] === '--electron' ? args.slice(1) : args;
    if (legacy.some(arg => /^-/.test(arg) && launchOption(arg.split('=', 1)[0].replace(/^--?/, '')))) {
      throw new Error(usage);
    }
    if (!build) return {kind: 'electron', build, args: legacy};
    return {kind: 'electron', build, args: ['.', ...(mode === '--dev' ? ['--enable-logging'] : []), ...legacy]};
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
  let executable;
  if (plan.kind === 'native') {
    executable = process.platform === 'win32' ? 'cargo.exe' : 'cargo';
  } else {
    if (plan.build) execFileSync(process.execPath, [path.join(__dirname, 'build-deck.js')], {cwd: root, stdio: 'inherit'});
    const electron = require('electron');
    executable = process.platform === 'darwin' ? await macDevelopmentExecutable(electron) : electron;
  }
  const child = spawn(executable, plan.args, {
    cwd: plan.build || plan.kind === 'native' ? root : process.cwd(),
    env: plan.kind === 'native' ? cargoEnvironment(executable) : process.env,
    stdio: 'inherit',
  });
  const signals = process.platform === 'win32' ? ['SIGINT', 'SIGBREAK'] : ['SIGINT', 'SIGTERM', 'SIGUSR2', 'SIGHUP'];
  for (const signal of signals) {
    process.on(signal, () => {
      if (process.platform !== 'win32' && child.exitCode === null && child.signalCode === null) child.kill(signal);
    });
  }
  child.on('error', error => {
    console.error(plan.kind === 'native' && error.code === 'ENOENT'
      ? 'Cargo is unavailable. Follow docs/SETUP.md to set up Rust, or run npm start -- --electron for the legacy desktop.'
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

module.exports = {launchPlan, macDevelopmentExecutable};
