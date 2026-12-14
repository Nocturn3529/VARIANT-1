'use strict';

const {createHash} = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const {parseArgs} = require('node:util');

const source = path.resolve(__dirname, '..');
const defaults = [
  'config/TOOLS.md',
  'config/llm_config.default.json',
  'config/messaging.default.json',
  'config/prompts/subagent.txt',
  'config/searxng/settings.yml',
  'config/tools.default.json',
  'LICENSE',
  'THIRD_PARTY_NOTICES.md',
];

function inside(directory, target) {
  const relative = path.relative(directory, target);
  return relative !== '..' && !relative.startsWith('..' + path.sep) && !path.isAbsolute(relative);
}

function copyFile(input, output, executable = false) {
  if (!fs.lstatSync(input).isFile()) throw new Error('Expected regular file ' + input);
  if (executable) fs.accessSync(input, fs.constants.X_OK);
  fs.mkdirSync(path.dirname(output), {recursive: true});
  fs.copyFileSync(input, output, fs.constants.COPYFILE_EXCL);
}

function copyTree(input, output, label) {
  if (!fs.lstatSync(input).isDirectory()) throw new Error('Expected a real ' + label + ' directory');
  const base = fs.realpathSync(input);
  if (inside(base, fs.realpathSync(path.dirname(output)))) throw new Error('Cannot stage inside the ' + label);
  fs.cpSync(base, output, {
    recursive: true,
    force: false,
    errorOnExist: true,
    verbatimSymlinks: true,
    filter(file) {
      const entry = fs.lstatSync(file);
      if (entry.isDirectory() || entry.isFile()) return true;
      if (entry.isSymbolicLink()) {
        const target = fs.readlinkSync(file);
        if (!path.isAbsolute(target) && inside(base, path.resolve(path.dirname(file), target))
            && inside(base, fs.realpathSync(file))) return true;
      }
      throw new Error('Unsafe ' + label + ' entry ' + file);
    },
  });
}

function copyWorker(worker, bin, platform, version) {
  const from = path.dirname(worker);
  const name = 'variant1-worker.json';
  const manifest = path.join(from, name);
  const info = fs.lstatSync(manifest);
  if (!info.isFile() || !info.size || info.size > 16384) throw new Error('Invalid worker manifest');
  const data = fs.readFileSync(manifest);
  const metadata = JSON.parse(data);
  if (metadata?.schema !== 'variant1.worker-bundle.v1' || metadata.platform !== platform || metadata.version !== version)
    throw new Error('Incompatible worker manifest');
  const installed = path.join(bin, platform === 'win32' ? 'variant1-worker.exe' : 'variant1-worker');
  copyFile(worker, installed, true);
  const hash = createHash('sha256');
  const chunk = Buffer.alloc(1024 * 1024);
  const fd = fs.openSync(installed, 'r');
  try {
    let bytes;
    while ((bytes = fs.readSync(fd, chunk))) hash.update(chunk.subarray(0, bytes));
  } finally {
    fs.closeSync(fd);
  }
  if (metadata.executable_sha256 !== hash.digest('hex')) throw new Error('Worker does not match its manifest');
  copyTree(path.join(from, '_internal'), path.join(bin, '_internal'), 'worker runtime');
  fs.writeFileSync(path.join(bin, name), data, {flag: 'wx', mode: 0o600});
}

function copyDriver(input, output, platform) {
  const {VERSION, driverEntry, verifyMacApp} = require('./install-cua-driver');
  if (!path.isAbsolute(input) || !fs.lstatSync(input).isDirectory())
    throw new Error('Specify an absolute --driver directory');
  const stamp = path.join(input, 'VERSION');
  const info = fs.lstatSync(stamp);
  if (!info.isFile() || info.size > 64 || fs.readFileSync(stamp, 'utf8').trim() !== VERSION)
    throw new Error('Expected cua-driver ' + VERSION);
  const name = driverEntry(platform);
  const file = path.join(input, name);
  const executable = fs.lstatSync(file);
  if (!executable.isFile() || !executable.size || fs.realpathSync(file) !== path.join(fs.realpathSync(input), name))
    throw new Error('Expected the installed desktop driver binary');
  fs.accessSync(file, fs.constants.X_OK);
  fs.mkdirSync(output);
  if (platform === 'darwin') {
    if (process.platform !== 'darwin') throw new Error('Use macOS to verify CuaDriver.app');
    const app = path.join(input, 'CuaDriver.app');
    const copy = path.join(output, 'CuaDriver.app');
    verifyMacApp(app);
    copyTree(app, copy, 'CuaDriver.app');
    verifyMacApp(copy);
  } else {
    copyFile(file, path.join(output, name), true);
  }
  fs.writeFileSync(path.join(output, 'VERSION'), VERSION + '\n', {flag: 'wx'});
}

function plist(version) {
  const numeric = /^\d+\.\d+\.\d+/.exec(version)?.[0];
  if (!numeric) throw new Error('Invalid application version');
  return `<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
  <key>CFBundleIdentifier</key><string>app.variant1.desktop.native</string>
  <key>CFBundleExecutable</key><string>variant1-desktop</string>
  <key>CFBundleIconFile</key><string>icon.icns</string>
  <key>CFBundleName</key><string>VARIANT-1 Native</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleVersion</key><string>${numeric}</string>
  <key>CFBundleShortVersionString</key><string>${numeric}</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSMicrophoneUsageDescription</key><string>Record a voice note for your draft. You choose whether to send it to your transcription provider.</string>
</dict></plist>
`;
}

function stage({desktop, host, worker, out, driver}, platform = process.platform) {
  if (![desktop, host, worker, out].every((p) => p && path.isAbsolute(p)))
    throw new Error('Specify absolute paths for --desktop, --host, --worker and --out');
  const mac = platform === 'darwin';
  if (mac && path.extname(out) !== '.app') throw new Error('Use a new .app path on macOS');
  const suffix = platform === 'win32' ? '.exe' : '';
  const root = mac ? path.join(out, 'Contents', 'Resources') : out;
  const ui = path.join(mac ? path.join(out, 'Contents', 'MacOS') : root, 'variant1-desktop' + suffix);
  const bin = path.join(root, 'bin');
  const {version} = JSON.parse(fs.readFileSync(path.join(source, 'package.json'), 'utf8'));
  fs.mkdirSync(out, {mode: 0o700});
  try {
    copyFile(desktop, ui, true);
    copyFile(host, path.join(bin, 'variant1-host' + suffix), true);
    copyWorker(worker, bin, platform, version);
    if (driver !== undefined) copyDriver(driver, path.join(bin, 'cua-driver'), platform);
    for (const name of defaults) copyFile(path.join(source, name), path.join(root, name));
    fs.writeFileSync(path.join(root, 'package.json'), JSON.stringify({version}) + '\n', {flag: 'wx'});
    if (mac) {
      copyFile(path.join(source, 'assets/branding/icon.icns'), path.join(root, 'icon.icns'));
      fs.writeFileSync(path.join(out, 'Contents/Info.plist'), plist(version), {flag: 'wx'});
    }
    return {desktop: ui, root, version};
  } catch (error) {
    fs.rmSync(out, {recursive: true, maxRetries: 3});
    throw error;
  }
}

if (require.main === module) {
  const {values} = parseArgs({
    options: {
      desktop: {type: 'string'},
      host: {type: 'string'},
      worker: {type: 'string'},
      driver: {type: 'string'},
      out: {type: 'string'},
    },
  });
  console.log(JSON.stringify(stage(values)));
}

module.exports = {stage};
