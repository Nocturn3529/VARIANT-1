'use strict';

const fs = require('node:fs/promises');
const http = require('node:http');
const path = require('node:path');

const provider = 'custom-restart-test';
const scenarios = ['amber', 'indigo'].map(color => ({
  model: 'restart-' + color,
  message: 'Keep the ' + color + ' notebook in this conversation.',
  answer: 'The ' + color + ' notebook is here.',
}));
const defaultModel = 'restart-default';
const models = [defaultModel, ...scenarios.map(chat => chat.model)];

async function startChatFixture(dataDir, {completionFor, usageFor, streamPrelude} = {}) {
  // Use the normal custom endpoint and support configuration in a disposable install.
  // The deliberately different default makes losing either saved selection observable.
  const server = http.createServer(async (req, res) => {
    const json = (code, value) => {
      res.writeHead(code, {'Content-Type': 'application/json'});
      res.end(JSON.stringify(value));
    };
    try {
      if (req.method === 'GET' && req.url === '/v1/models') {
        return json(200, {object: 'list', data: models.map(id => ({id, object: 'model'}))});
      }
      if (req.method !== 'POST' || req.url !== '/v1/chat/completions') return json(404, {});
      const chunks = [];
      for await (const chunk of req) chunks.push(chunk);
      const body = JSON.parse(Buffer.concat(chunks).toString());
      if (!models.includes(body.model)) return json(400, {error: {message: 'Unexpected fixture model'}});

      const chat = scenarios.find(item => item.model === body.model);
      const reply = await completionFor?.(body) || {content: chat?.answer || 'Ready.'};
      const usage = usageFor?.(body);
      const common = {id: 'chatcmpl-restart', model: body.model, created: Math.floor(Date.now() / 1000)};
      const finish_reason = reply.tool_calls ? 'tool_calls' : 'stop';
      if (!body.stream) {
        return json(200, {...common, object: 'chat.completion', usage,
          choices: [{index: 0, message: {role: 'assistant', ...reply}, finish_reason}]});
      }
      const chunk = (delta, finish) => 'data: ' + JSON.stringify({...common, object: 'chat.completion.chunk', usage: finish ? usage : undefined,
        choices: [{index: 0, delta, finish_reason: finish}]}) + '\n\n';
      const delta = {role: 'assistant', ...reply};
      if (reply.tool_calls) delta.tool_calls = reply.tool_calls.map((tool, index) => ({...tool, index}));
      res.writeHead(200, {'Content-Type': 'text/event-stream'});
      if (streamPrelude) await streamPrelude(body, (part) => res.write(chunk(part, null)));
      res.end(chunk(delta, null) + chunk({}, finish_reason) + 'data: [DONE]\n\n');
    } catch (error) {
      if (!res.headersSent) json(500, {error: {message: error.message}});
      else res.destroy(error);
    }
  });
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  const close = () => new Promise(resolve => {
    server.close(resolve);
    server.closeAllConnections();
  });
  try {
    const source = path.join(__dirname, '..', '..', 'config', 'llm_config.default.json');
    const config = JSON.parse(await fs.readFile(source, 'utf8'));
    config.mode = 'cloud';
    config.cloud.provider = provider;
    config.cloud.model = defaultModel;
    config.cloud[provider + '_model'] = defaultModel;
    config.cloud.custom_endpoints = [{
      id: provider, name: 'Restart test', base_url: 'http://127.0.0.1:' + server.address().port + '/v1',
      model: defaultModel, models, context_length: 32768, discover_models: false,
    }];
    config.action_surface.support_matrix.push({
      profile: 'trusted-local.v1', provider, model: 'restart-*', adapter: 'openai.*', status: 'developer',
    });
    const dir = path.join(dataDir, 'config');
    await fs.mkdir(dir, {recursive: true});
    await fs.writeFile(path.join(dir, 'llm_config.json'), JSON.stringify(config), {flag: 'wx', mode: 0o600});
    return {close};
  } catch (error) {
    await close();
    throw error;
  }
}

module.exports = {provider, scenarios, startChatFixture};
