'use strict';

const assert = require('node:assert/strict');
const {execFile} = require('node:child_process');
const fs = require('node:fs/promises');
const path = require('node:path');
const {setTimeout: delay} = require('node:timers/promises');
const {promisify} = require('node:util');

function alive(pid) {
  try {
    process.kill(pid, 0);
    return true;
  } catch (error) {
    if (error.code !== 'ESRCH') throw error;
    return false;
  }
}

module.exports = async function inferenceFixture(dataDir, recipes) {
  const root = await fs.realpath(dataDir);
  const engine = path.join(root, 'Local simulator');
  await fs.mkdir(engine);
  const binary = path.join(engine, process.platform === 'win32' ? 'llama-server.exe' : 'llama-server');
  const source = path.resolve(__dirname, '../../rust/host/tests/model_local/server.rs');
  await promisify(execFile)(process.env.RUSTC || 'rustc', ['--edition', '2021', source, '-o', binary], {timeout: 60000});
  const models = path.join(root, 'models', 'user');
  await fs.mkdir(models, {recursive: true});
  for (const name of ['Amber.gguf', 'Indigo.gguf']) {
    await fs.writeFile(path.join(models, name), 'fixture', {flag: 'wx'});
  }
  const marker = 'fixture-hidden-arg';
  const store = path.join(root, 'data', 'inference', 'recipes.json');
  if (recipes) {
    await fs.writeFile(path.join(models, 'wait.gguf'), 'fixture', {flag: 'wx'});
    await fs.mkdir(path.dirname(store), {recursive: true});
    const row = {id: 'recipe-demo', name: 'Studio', model_path: path.join(models, 'Indigo.gguf'),
      runtime_id: 'llamacpp', updated_at: 1782139630.3421047, arguments: ['--ignored', marker],
      environment: {IGNORED: marker}};
    await fs.writeFile(store, JSON.stringify({version: 1, items: [row]}), {flag: 'wx'});
  }
  const file = path.join(root, 'config', 'llm_config.json');
  const config = JSON.parse(await fs.readFile(file, 'utf8'));
  config.local = {binary, model: path.join(models, 'Amber.gguf'), backend: 'cpu', ctx_size: 'auto',
    port: 0, autostart: true, prewarm: false};
  config.action_surface.support_matrix.push({profile: 'trusted-local.v1', provider: 'local',
    model: '*.gguf', adapter: 'llama_cpp.chat_completions', status: 'developer'});
  await fs.writeFile(file, JSON.stringify(config), {mode: 0o600});
  return async () => {
    const starts = (await fs.readFile(path.join(engine, 'starts'), 'utf8')).trim().split('\n');
    const names = recipes ? ['Indigo.gguf', 'Indigo.gguf', 'wait.gguf'] : ['Indigo.gguf'];
    assert.deepEqual(starts.map((line) => line.split('\t')[2]), names, 'Only confirmed changes may start an engine');
    if (recipes) {
      const {items} = JSON.parse(await fs.readFile(store, 'utf8'));
      assert.equal(items.length, 1);
      assert.equal(items[0].id, 'recipe-demo');
      assert.equal(items[0].name, 'Studio Δ');
      assert.deepEqual(items[0].arguments, ['--ignored', marker]);
      assert.deepEqual(items[0].environment, {IGNORED: marker});
    }
    const pids = [];
    for (const line of starts) {
      const [pid, port] = line.split('\t');
      assert.ok(Number(port) > 0);
      assert.ok(!(await fs.readFile(path.join(engine, pid + '.argv'), 'utf8')).includes(marker));
      const child = await fs.readFile(path.join(engine, pid + '.child'), 'utf8');
      pids.push(Number(pid), Number(child));
    }
    assert.ok(pids.every((n) => Number.isSafeInteger(n) && n > 0));
    const deadline = Date.now() + 10000;
    while (pids.some(alive) && Date.now() < deadline) await delay(50);
    assert.ok(!pids.some(alive), 'Every simulator and its child must be gone');
    const files = await fs.readdir(engine);
    assert.ok(!files.some((name) => name.endsWith('.request') || name === 'unexpected-headers'));
    const saved = JSON.parse(await fs.readFile(file, 'utf8'));
    const expected = path.join(models, 'Indigo.gguf');
    assert.ok([expected, path.toNamespacedPath(expected)].includes(saved.local.model),
      'The saved local model must name the selected Indigo file');
    if (!recipes) assert.equal(saved.local.prewarm, false, 'Declining startup must preserve the current preference');
  };
};
