'use strict';

const fs = require('fs');
const path = require('path');
const {execFileSync} = require('child_process');

const REPO = 'trycua/cua';
const {PREFIX, assetNames, versionAt} = require('./cua-pins');

function gh(args) {
  return JSON.parse(execFileSync('gh', ['api', ...args], {encoding: 'utf8', maxBuffer: 64 * 1024 * 1024}));
}

function semver(value) {
  const match = /^(\d+)\.(\d+)\.(\d+)$/.exec(value);
  return match ? match.slice(1).map(Number) : null;
}

function newer(a, b) {
  for (let i = 0; i < 3; i += 1) if (a[i] !== b[i]) return a[i] > b[i];
  return false;
}

function newestVersion(api = gh) {
  let best = null;
  for (const page of [1, 2, 3]) {
    const rows = api([`repos/${REPO}/releases?per_page=100&page=${page}`,
      '--jq', '[.[] | {tag_name, draft}]']);
    for (const row of rows) {
      if (row.draft || !String(row.tag_name).startsWith(PREFIX)) continue;
      const version = String(row.tag_name).slice(PREFIX.length);
      const parsed = semver(version);
      if (parsed && (!best || newer(parsed, best.parsed))) best = {version, parsed};
    }
    if (rows.length < 100) break;
  }
  if (!best) throw new Error('no cua-driver-rs release found');
  return best.version;
}

function pinsFor(version, release) {
  if (release.draft || release.tag_name !== PREFIX + version) {
    throw new Error(`expected published release ${PREFIX}${version}`);
  }
  const pins = {};
  for (const name of new Set(assetNames(version).map(([, asset]) => asset))) {
    const matches = release.assets.filter(asset => asset.name === name);
    if (matches.length !== 1 || matches[0].state !== 'uploaded' ||
        !/^sha256:[0-9a-f]{64}$/.test(matches[0].digest)) {
      throw new Error(`expected one uploaded ${name} with a published sha256 digest`);
    }
    pins[name] = matches[0].digest.slice('sha256:'.length);
  }
  return pins;
}

function update(directory, requested, api = gh) {
  const current = versionAt(directory);
  const version = requested || newestVersion(api);
  if (!semver(version)) throw new Error(`not a release version: ${version}`);
  if (version === current || (!requested && !newer(semver(version), semver(current)))) {
    return {version: current, changed: false};
  }
  const release = api([`repos/${REPO}/releases/tags/${PREFIX}${version}`]);
  const pins = pinsFor(version, release);
  fs.writeFileSync(path.join(directory, 'cua-driver-sha256.json'), JSON.stringify(pins, null, 2) + '\n');
  fs.writeFileSync(path.join(directory, 'cua-driver.version'), version + '\n');
  return {version, changed: true};
}

module.exports = {newestVersion, pinsFor, update};

if (require.main === module) {
  try {
    const {version, changed} = update(__dirname, process.argv[2]);
    console.log(`version=${version}`);
    console.log(`changed=${changed}`);
  } catch (error) {
    console.error(error.message || error);
    process.exitCode = 1;
  }
}
