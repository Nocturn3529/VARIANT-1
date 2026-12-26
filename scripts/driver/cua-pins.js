'use strict';

const fs = require('node:fs');
const path = require('node:path');

const PREFIX = 'cua-driver-rs-v';
const PLATFORM_ASSETS = {
  'win32-x64': 'windows-x86_64-binary.zip',
  'win32-arm64': 'windows-arm64-binary.zip',
  'linux-x64': 'linux-x86_64-binary.tar.gz',
  'linux-arm64': 'linux-arm64-binary.tar.gz',
  'darwin-x64': 'darwin-universal.tar.gz',
  'darwin-arm64': 'darwin-universal.tar.gz',
};

function versionAt(directory) {
  const version = fs.readFileSync(path.join(directory, 'cua-driver.version'), 'utf8').trim();
  if (!/^\d+\.\d+\.\d+$/.test(version)) throw new Error('invalid cua-driver version');
  return version;
}

function assetNames(version) {
  return Object.entries(PLATFORM_ASSETS).map(([key, suffix]) =>
    [key, `cua-driver-rs-${version}-${suffix}`]);
}

function assetsFor(version, digests) {
  return Object.fromEntries(assetNames(version).map(([key, name]) => {
    const sha256 = digests[name];
    if (!/^[0-9a-f]{64}$/.test(sha256)) throw new Error(`missing or invalid pin for ${name}`);
    return [key, {name, sha256}];
  }));
}

module.exports = {PREFIX, assetNames, assetsFor, versionAt};
