'use strict';

const crypto = require('crypto');
const fs = require('fs');
const path = require('path');
const child = require('node:child_process');
const {downloadPinnedAsset} = require('./download-pinned-asset');

const {PREFIX, assetsFor, versionAt} = require('./cua-pins');
const VERSION = versionAt(__dirname);
const TAG = PREFIX + VERSION;
const BASE = 'https://github.com/trycua/cua/releases/download/' + TAG + '/';
const APP_NAME = 'CuaDriver.app';
const BUNDLE_ID = 'com.trycua.driver';
const TEAM_IDS = ['4YEC26S9KF', 'YCK386LBJ7'];

const ASSETS = assetsFor(VERSION, require('./cua-driver-sha256.json'));

function assetFor(platform, arch) {
  return ASSETS[platform + '-' + arch] || null;
}

function binaryName(platform) {
  return platform === 'win32' ? 'cua-driver.exe' : 'cua-driver';
}

function driverEntry(platform) {
  if (platform === 'darwin') return path.join(APP_NAME, 'Contents', 'MacOS', 'cua-driver');
  return binaryName(platform);
}

function sha256(file) {
  const hash = crypto.createHash('sha256');
  const fd = fs.openSync(file, 'r');
  try {
    const chunk = Buffer.allocUnsafe(256 * 1024);
    let bytes;
    while ((bytes = fs.readSync(fd, chunk))) hash.update(chunk.subarray(0, bytes));
  } finally {
    fs.closeSync(fd);
  }
  return hash.digest('hex');
}

function findBinary(directory, name, wantDirectory = false) {
  const entries = fs.readdirSync(directory, {withFileTypes: true});
  for (const entry of entries) {
    const full = path.join(directory, entry.name);
    if (entry.name === name && (wantDirectory ? entry.isDirectory() : entry.isFile())) return full;
    if (entry.isDirectory() && !entry.name.endsWith('.app')) {
      const nested = findBinary(full, name, wantDirectory);
      if (nested) return nested;
    }
  }
  return '';
}

function tarCommand() {
  if (process.platform === 'win32') {
    const systemTar = path.join(process.env.SystemRoot || 'C:\\Windows', 'System32', 'tar.exe');
    if (fs.existsSync(systemTar)) return systemTar;
  }
  return 'tar';
}

function verifyMacApp(app) {
  const codesign = '/usr/bin/codesign';
  child.execFileSync(codesign, ['--verify', '--deep', '--strict', app], {stdio: 'pipe', timeout: 30000});
  const shown = child.spawnSync(codesign, ['-dv', app], {encoding: 'utf8', timeout: 15000});
  const fields = {};
  for (const line of String(shown.stderr || '').split(/\r?\n/)) {
    const at = line.indexOf('=');
    if (at > 0 && !(line.slice(0, at) in fields)) fields[line.slice(0, at)] = line.slice(at + 1).trim();
  }
  if (shown.status !== 0 || fields.Identifier !== BUNDLE_ID || !TEAM_IDS.includes(fields.TeamIdentifier)) {
    throw new Error('CuaDriver.app is not signed by trycua (' + (fields.Identifier || '?') + ', team ' +
      (fields.TeamIdentifier || '?') + ')');
  }
}

function entry(file) {
  return fs.lstatSync(file, {throwIfNoEntry: false});
}

// Keep one archive per target outside the packaged directory. Neither the cache
// nor VERSION is a trust anchor. Hash the private copy that tar will actually read.
function copyPinned(sources, archive, digest) {
  for (const source of sources) {
    if (!entry(source)?.isFile()) continue;
    fs.copyFileSync(source, archive, fs.constants.COPYFILE_FICLONE);
    if (sha256(archive) === digest) return source;
    fs.unlinkSync(archive);
  }
}

async function extractPinned(asset, cache, directory, work) {
  const archive = path.join(work, asset.name);
  const source = copyPinned([cache, path.join(directory, asset.name)], archive, asset.sha256);
  if (!source) {
    console.log('downloading cua-driver ' + VERSION + ' (' + asset.name + ')');
    await downloadPinnedAsset(BASE + asset.name, archive, {
      onRetry: ({attempt, attempts, delayMs, error}) => console.warn(
        `cua-driver download attempt ${attempt}/${attempts} failed (${error.code || error.message}); retrying in ${delayMs}ms`,
      ),
    });
    if (sha256(archive) !== asset.sha256) throw new Error('cua-driver checksum mismatch');
  }
  const extracted = path.join(work, 'extract');
  fs.mkdirSync(extracted);
  child.execFileSync(tarCommand(), ['-xf', archive, '-C', extracted], {stdio: 'inherit'});
  if (source !== cache) fs.renameSync(archive, cache);
  return extracted;
}

// Compare the complete signed bundle, including resource names and link targets.
// Never follow a link while walking the installed copy.
function fingerprint(file) {
  const info = fs.lstatSync(file);
  if (info.isSymbolicLink()) return ['link', fs.readlinkSync(file)];
  if (info.isDirectory()) {
    return ['directory', fs.readdirSync(file).sort().map(name => [name, fingerprint(path.join(file, name))])];
  }
  if (!info.isFile() || info.nlink !== 1 || (info.mode & 0o6000)) {
    throw new Error('Unexpected cua-driver file: ' + file);
  }
  return ['file', info.mode & 0o111, sha256(file)];
}

function inspect(payload, platform) {
  const mac = platform === 'darwin';
  const binary = mac ? path.join(payload, 'Contents', 'MacOS', 'cua-driver') : payload;
  if (mac && !fs.lstatSync(payload).isDirectory()) throw new Error('Expected CuaDriver.app');
  const info = fs.lstatSync(binary);
  if (!info.isFile() || !info.size || (platform !== 'win32' && !(info.mode & 0o100))) {
    throw new Error('Expected an executable cua-driver');
  }
  if (mac) verifyMacApp(payload);
  return JSON.stringify(fingerprint(payload));
}

function matches(target, platform, expected) {
  try {
    return inspect(target, platform) === expected;
  } catch {
    return false;
  }
}

function publish({candidate, target, platform, expected, previous, nextStamp, stamp}) {
  // File replacement is one rename. macOS needs a second move for a nonempty
  // bundle. Keep the old app until the replacement passes its final inspection.
  const swap = platform === 'darwin' && entry(target);
  if (swap) fs.renameSync(target, previous);
  let moved = false;
  try {
    fs.renameSync(candidate, target);
    moved = true;
    if (inspect(target, platform) !== expected) throw new Error('Installed cua-driver changed');
    fs.renameSync(nextStamp, stamp);
  } catch (error) {
    if (platform === 'darwin' && moved) fs.renameSync(target, candidate);
    if (swap) {
      if (entry(target)) {
        throw new Error('CuaDriver.app is occupied, previous app retained at ' + previous, {cause: error});
      }
      fs.renameSync(previous, target);
    }
    throw error;
  }
}

async function installCuaDriver(options = {}) {
  const platform = options.platform || process.platform;
  const arch = options.arch || process.arch;
  const root = options.root || path.resolve(__dirname, '..', '..');
  const asset = assetFor(platform, arch);
  if (!asset) throw new Error('no pinned cua-driver build for ' + platform + '/' + arch);

  const bin = path.join(root, 'bin');
  const directory = path.join(bin, 'cua-driver');
  fs.mkdirSync(bin, {recursive: true});
  if (!fs.lstatSync(bin).isDirectory()) throw new Error('Expected a real bin directory');
  fs.mkdirSync(directory, {recursive: true});
  if (!fs.lstatSync(directory).isDirectory()) throw new Error('Expected a real cua-driver directory');
  const binary = path.join(directory, driverEntry(platform));
  const name = platform === 'darwin' ? APP_NAME : binaryName(platform);
  const target = path.join(directory, name);
  const stamp = path.join(directory, 'VERSION');
  const cache = path.join(bin, `.cua-driver-${platform}-${arch}.archive`);
  const work = fs.mkdtempSync(path.join(bin, '.cua-install-'));
  const previous = path.join(work, 'previous.app');
  let complete = false;
  try {
    const extracted = await extractPinned(asset, cache, directory, work);
    const candidate = findBinary(extracted, name, platform === 'darwin');
    if (!candidate) throw new Error('cua-driver archive did not contain ' + name);
    if (platform === 'linux') fs.chmodSync(candidate, 0o755);
    const expected = inspect(candidate, platform);
    const installed = matches(target, platform, expected);
    const version = entry(stamp);
    if (version?.isDirectory()) throw new Error('Expected a VERSION file');
    const stampText = VERSION + '\n';
    if (installed && version?.isFile() && version.nlink === 1 && version.size === stampText.length &&
        fs.readFileSync(stamp, 'utf8') === stampText) {
      console.log('cua-driver ' + VERSION + ' already installed and verified.');
      return binary;
    }

    const nextStamp = path.join(work, 'VERSION');
    fs.writeFileSync(nextStamp, stampText, {flag: 'wx'});
    if (installed) fs.renameSync(nextStamp, stamp);
    else publish({candidate, target, platform, expected, previous, nextStamp, stamp});
    complete = true;
    console.log('installed ' + binary);
    return binary;
  } finally {
    // A second filesystem failure during rollback must never destroy the backup.
    if (complete || !entry(previous)) fs.rmSync(work, {recursive: true, force: true});
  }
}

module.exports = {
  ASSETS,
  VERSION,
  assetFor,
  driverEntry,
  installCuaDriver,
  verifyMacApp,
};

if (require.main === module) {
  installCuaDriver().catch((error) => {
    console.error(error.message || error);
    process.exit(1);
  });
}
