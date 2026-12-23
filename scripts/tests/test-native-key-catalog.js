'use strict';

const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

test('native API key reviews pin the built-in provider list and exact HTTPS destinations', () => {
  const source = (name) => fs.readFileSync(path.resolve(__dirname, '..', '..', 'rust', name), 'utf8');
  const builtin = source('host/src/models/builtin.rs');
  const names = new Map(Array.from(builtin.matchAll(/^pub\(super\) const (\w+): &str = "([^"]+)"/gm), ([, k, v]) => [k, v]));
  const providers = builtin.split('const PROVIDERS:')[1].split('];')[0]
    .replace(/\b(XAI|XAI_BASE)\b/g, (key) => JSON.stringify(names.get(key)));
  const desktop = source('desktop/src/accounts/key_catalog.rs');
  const rows = (text, regex) => Array.from(text.matchAll(regex), (m) => m.slice(1)).sort();
  const expected = rows(providers, /provider\(\s*"([^"]+)",\s*"([^"]+)",\s*"([^"]+)",/g);
  const actual = rows(desktop, /\(\s*"([^"]+)",\s*"([^"]+)",\s*"([^"]+)",?\s*\)/g);
  assert.equal(expected.length, providers.match(/provider\(/g).length);
  assert.equal(actual.length, desktop.match(/https:\/\//g).length);
  assert.equal(new Set(actual.map(([id]) => id)).size, actual.length);
  for (const [, address] of actual) assert.match(address, /^https:\/\/[a-z0-9.-]+(\/[a-z0-9_.-]+)*$/i);
  assert.deepEqual(actual, expected);
});
