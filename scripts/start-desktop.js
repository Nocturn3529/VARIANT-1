'use strict';

const fs = require('node:fs');
const path = require('node:path');
const {createHash} = require('node:crypto');
const {execFileSync, spawn} = require('node:child_process');
const {build} = require('../package.json');

function macDevelopmentExecutable(electron) {
  const source = path.resolve(path.dirname(electron), '../..');
  const plist = 'Contents/Info.plist';
  const icon = path.resolve(__dirname, '..', build.mac.icon);
  const key = createHash('sha256');
  for (const file of [__filename, electron, path.join(source, plist), icon]) key.update(fs.readFileSync(file));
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
    execFileSync('/usr/bin/codesign', ['--force', '--sign', '-', candidate]);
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

if (require.main === module) {
  const electron = require('electron');
  const executable = process.platform === 'darwin' ? macDevelopmentExecutable(electron) : electron;
  const child = spawn(executable, process.argv.slice(2), {stdio: 'inherit'});
  for (const signal of ['SIGINT', 'SIGTERM', 'SIGUSR2']) {
    process.on(signal, () => { if (child.exitCode === null && child.signalCode === null) child.kill(signal); });
  }
  child.on('error', error => { console.error(error.message); process.exitCode = 1; });
  child.on('close', code => { process.exitCode = code ?? 1; });
}

module.exports = {macDevelopmentExecutable};
