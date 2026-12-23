'use strict';

const assert = require('node:assert/strict');
const {createHash} = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const {parseArgs} = require('node:util');
const {decode, runPlan, screenshots, verifyRun} = require('./test-native-rollout');

const hash = data => createHash('sha256').update(data).digest('hex');
const platforms = new Set(['macos-aarch64', 'linux-x86_64', 'windows-x86_64']);

function readRecord(file, limit) {
  const info = fs.lstatSync(file);
  assert.ok(info.isFile() && info.nlink === 1 && info.size <= limit, 'Expected a regular rollout record');
  const raw = fs.readFileSync(file);
  const data = JSON.parse(raw);
  assert.ok(raw.equals(Buffer.from(JSON.stringify(data, null, 2) + '\n')), 'Unexpected record encoding');
  return {data, sha256: hash(raw)};
}

function handoffRecord(options, stage, builds) {
  const {data, sha256} = readRecord(options.handoff, 16384);
  if (options['handoff-sha256'] !== undefined) {
    assert.equal(sha256, options['handoff-sha256'], 'Unexpected handoff digest');
  }
  assert.equal(data.schema, 'variant1.native-handoff.v1');
  assert.equal(data.desktop_check, 'conflicting_profiles_refused', 'Missing production desktop startup check');
  const desktop = data.staged.desktop_sha256;
  if (options['production-sha256'] !== undefined) {
    assert.equal(desktop, options['production-sha256'], 'Unexpected production desktop digest');
  }
  const tree = data.staged.tree_sha256;
  assert.match(desktop, /^[0-9a-f]{64}$/);
  assert.match(tree, /^[0-9a-f]{64}$/);
  assert.ok(!builds.includes(desktop) && tree !== stage.tree_sha256, 'Expected a distinct production desktop');
  const expected = {...stage, desktop_sha256: desktop, tree_sha256: tree};
  const withBrowser = Object.hasOwn(data.staged, 'managed_browser_sha256');
  if (options['production-browser']) assert.ok(withBrowser, 'Missing production browser payload');
  if (!withBrowser) delete expected.managed_browser_sha256;
  assert.deepEqual(data.staged, expected, 'Handoff and desktop builds differ');
  assert.deepEqual(data.runs, ['source', 'relocated'].map(layout => ({
    layout, turns: 3, messages: 6, provider_calls: 4, cell_executions: 1, rejected_duplicates: 5,
    verified_receipts: {budget_charges: 2, budget_events: 2, run_settlements: 2, tool_admissions: 1, tool_outcomes: 1},
    original_unchanged: true,
  })), 'Handoff did not preserve the original profile, transcript or receipts');
  const result = {sha256, production_desktop_sha256: desktop};
  if (data.previous_native !== undefined || options['previous-host-sha256'] !== undefined) {
    const prior = data.previous_native;
    assert.ok(prior && typeof prior.host_sha256 === 'string', 'Missing previous native host handoff');
    assert.match(prior.host_sha256, /^[0-9a-f]{64}$/);
    assert.ok(![...builds, desktop].includes(prior.host_sha256), 'Expected a distinct previous native host');
    if (options['previous-host-sha256'] !== undefined) {
      assert.equal(prior.host_sha256, options['previous-host-sha256'], 'Unexpected previous native host digest');
    }
    assert.deepEqual(prior.runs, data.runs, 'Previous native host handoff did not preserve the transcript or receipts');
    result.previous_host_sha256 = prior.host_sha256;
  }
  if (data.previous_packaged !== undefined || options['previous-tree-sha256'] !== undefined) {
    const earlier = data.previous_packaged;
    assert.ok(earlier, 'Missing previous package handoff');
    assert.ok(result.previous_host_sha256, 'Missing previous native host checks');
    assert.match(earlier.tree_sha256, /^[0-9a-f]{64}$/);
    assert.match(earlier.worker_sha256, /^[0-9a-f]{64}$/);
    assert.ok(![stage.tree_sha256, tree].includes(earlier.tree_sha256), 'Expected a distinct previous package');
    if (options['previous-tree-sha256'] !== undefined) {
      assert.equal(earlier.tree_sha256, options['previous-tree-sha256'], 'Unexpected previous tree digest');
    }
    assert.deepEqual(earlier, {
      tree_sha256: earlier.tree_sha256, host_sha256: result.previous_host_sha256, worker_sha256: earlier.worker_sha256,
      runs: data.runs.map(row => ({...row, provider_calls: 5, rollback_cell_executions: 1})),
    }, 'Earlier package did not preserve receipts or rerun the previous worker exactly once');
    result.previous_tree_sha256 = earlier.tree_sha256;
    result.previous_worker_sha256 = earlier.worker_sha256;
  }
  if (withBrowser) result.managed_browser_sha256 = stage.managed_browser_sha256;
  if (data.desktop_starts !== undefined || options['production-startup'] || options['second-launch'] || options['first-launch']) {
    const second = options['second-launch'] || (Array.isArray(data.desktop_starts) &&
      data.desktop_starts.some(row => row && Object.hasOwn(row, 'second_launch')));
    const profiles = ['regular', 'trial'];
    if (options['first-launch'] || (Array.isArray(data.desktop_starts) &&
      data.desktop_starts.some(row => row?.profile === 'default'))) profiles.push('default');
    const expected = profiles.flatMap(profile => [1, 2].map(launch => ({
      profile, launch, exit: launch === 1 ? 'abrupt' : 'quit',
      connected: true, scheduler_running: profile !== 'trial', host_released: true,
      ...(profile === 'default' ? {previous_profiles_unchanged: true, chat: launch === 1 ? 'created' : 'retained'} : {}),
      ...(second ? {second_launch: {forwarded: true, other_mode_refused: true, same_owner: true}} : {}),
    })));
    assert.deepEqual(data.desktop_starts, expected, 'Missing or invalid production launches');
    result.production_starts = expected.length;
    if (second) result.second_launches = expected.length;
  }
  return result;
}

function inspect(folder, options = {}) {
  const out = path.resolve(folder);
  assert.ok(fs.lstatSync(out).isDirectory(), 'Expected the rollout directory');
  const {data: report, sha256} = readRecord(path.join(out, 'checks.json'), 2 ** 20);
  if (options.sha256 !== undefined) assert.equal(sha256, options.sha256, 'Unexpected report digest');
  assert.equal(report.schema, 'variant1.native-rollout.v1');
  assert.ok(report.settings === undefined || report.settings === true);
  if (options.settings) assert.equal(report.settings, true, 'Missing settings checks');
  assert.ok(report.project_files === undefined || report.project_files === true);
  if (options['project-files']) assert.equal(report.project_files, true, 'Missing project file checks');
  assert.ok(report.managed_browser === undefined || report.managed_browser === true);
  if (options['managed-browser']) assert.equal(report.managed_browser, true, 'Missing managed browser checks');
  assert.ok(report.verify_artifacts === undefined || report.verify_artifacts === true);
  if (options['verify-artifacts']) {
    assert.ok(options['compare-profiles'], 'Use --verify-artifacts with --compare-profiles');
    assert.equal(report.verify_artifacts, true, 'Missing file verification');
  }
  assert.ok(report.compare_profiles === undefined || report.compare_profiles === true);
  if (options['compare-profiles']) assert.equal(report.compare_profiles, true, 'Missing profile comparison');
  const fixture = fs.readFileSync(path.join(__dirname, 'test-rust-desktop.js'), 'utf8').replaceAll('\r\n', '\n');
  assert.ok([hash(fixture), hash(fixture.replaceAll('\n', '\r\n'))].includes(report.fixture),
    'The desktop fixture differs from this checkout');
  const stage = readRecord(path.join(out, 'staged.json'), 16384).data;
  assert.deepEqual(stage, report.staged, 'Staging record mismatch');
  assert.equal(stage.schema, 'variant1.installation-stage.v1');
  assert.equal(stage.status, 'staged');
  assert.equal(stage.desktop_verified, true);
  const target = stage.platform + '-' + stage.arch;
  assert.ok(platforms.has(target), 'Unexpected build target');
  if (options.target !== undefined) assert.equal(target, options.target, 'Report target mismatch');
  const {source, bundled, host, worker} = report.hashes;
  const builds = [source, bundled, host, worker];
  assert.equal(new Set(builds).size, 4);
  for (const value of [...builds, stage.tree_sha256, stage.runtime_sha256, stage.worker_contract_sha256]) {
    assert.match(value, /^[0-9a-f]{64}$/);
  }
  assert.equal(stage.desktop_sha256, bundled);
  assert.equal(stage.host_sha256, host);
  assert.equal(stage.worker_sha256, worker);
  if (report.managed_browser) {
    assert.match(stage.managed_browser_sha256, /^[0-9a-f]{64}$/);
  } else {
    assert.equal(stage.managed_browser_sha256, undefined);
  }
  assert.ok(options.handoff !== undefined || options['handoff-sha256'] === undefined,
    'Supply --handoff with --handoff-sha256');
  assert.ok(options.handoff !== undefined ||
    (!options['production-startup'] && !options['first-launch'] && !options['second-launch'] && !options['production-browser'] && options['production-sha256'] === undefined &&
      options['previous-host-sha256'] === undefined && options['previous-tree-sha256'] === undefined),
  'Supply --handoff with production checks');
  const handoff = options.handoff === undefined ? null : handoffRecord(options, stage, builds);
  const plan = [...runPlan(report, false), ...runPlan(report, true)];
  assert.ok(Array.isArray(report.runs));
  assert.equal(report.runs.length, plan.length, 'Incomplete run list');
  let captures = 0;
  for (const [index, {name, scenario, bundled, abrupt}] of plan.entries()) {
    const row = report.runs[index];
    assert.equal(row.name, name, 'Incomplete or misordered scenarios');
    assert.deepEqual(readRecord(path.join(out, name + '.json'), 65536).data, row, 'Run record mismatch');
    const expected = verifyRun(row.result, scenario, bundled, abrupt, stage.platform);
    const images = screenshots(path.join(out, name), row.result.captures, expected);
    assert.deepEqual(images, row.images, 'Capture digest mismatch');
    captures += expected.length;
  }
  const summary = {target, version: stage.version, runs: plan.length, captures, sha256};
  if (handoff) summary.handoff = handoff;
  return {report, summary};
}

function verify(folder, options) {
  const {report, summary} = inspect(folder, options);
  decode(path.resolve(folder), report.runs, report.staged);
  return summary;
}

if (require.main === module) {
  const {values, positionals} = parseArgs({
    allowPositionals: true,
    options: {
      target: {type: 'string'}, settings: {type: 'boolean'}, sha256: {type: 'string'},
      'managed-browser': {type: 'boolean'}, 'project-files': {type: 'boolean'},
      'compare-profiles': {type: 'boolean'}, 'verify-artifacts': {type: 'boolean'},
      handoff: {type: 'string'}, 'handoff-sha256': {type: 'string'},
      'production-startup': {type: 'boolean'}, 'production-sha256': {type: 'string'},
      'previous-host-sha256': {type: 'string'}, 'previous-tree-sha256': {type: 'string'},
      'production-browser': {type: 'boolean'}, 'second-launch': {type: 'boolean'}, 'first-launch': {type: 'boolean'},
    },
  });
  assert.equal(positionals.length, 1, 'Specify one completed rollout directory');
  console.log(JSON.stringify(verify(positionals[0], values)));
}

module.exports = {inspect, verify};
