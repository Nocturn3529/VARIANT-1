'use strict';

const assert = require('node:assert/strict');
const {createHash} = require('node:crypto');

function digest(bytes) {
  return createHash('sha256').update(bytes).digest('hex');
}

function verifyPreview(bytes, {sha256, rgb}) {
  assert.equal(bytes.subarray(0, 8).toString('hex'), '89504e470d0a1a0a', 'Expected a PNG preview');
  assert.equal(sha256, digest(bytes), 'The preview changed after decoding');
  assert.ok(Array.isArray(rgb) && rgb.length === 3 &&
    rgb.every(c => Number.isInteger(c) && c >= 0 && c <= 255), 'Invalid preview color');
  const [r, g, b] = rgb;
  assert.ok(b > Math.max(r, g) + 50, 'Expected a blue center pixel in the tab preview');
}

module.exports = verifyPreview;

if (require.main === module) {
  const blue = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgYPgPAAEDAQAIicLsAAAAAElFTkSuQmCC', 'base64');
  const red = Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGP4z8AAAAMBAQDJ/pLvAAAAAElFTkSuQmCC', 'base64');
  const sample = {sha256: digest(blue), rgb: [0, 0, 255]};
  verifyPreview(blue, sample);
  assert.throws(() => verifyPreview(red, {sha256: digest(red), rgb: [255, 0, 0]}), /blue center pixel/);
  assert.throws(() => verifyPreview(red, sample), /changed after decoding/);
  assert.throws(() => verifyPreview(blue, {...sample, rgb: [0, 0, 256]}), /Invalid preview color/);
  assert.throws(() => verifyPreview(blue.subarray(8), sample), /Expected a PNG/);
}
