'use strict';
const fs = require('node:fs');
const path = require('node:path');

module.exports = function nativeTestArtifacts(category, base = process.env.VARIANT1_FRONTEND_TEST_ARTIFACTS || path.resolve(__dirname, '../artifacts/native-tests')) {
  if (!/^[a-z0-9][a-z0-9-]*$/.test(category)) throw new Error('Invalid native fixture category');
  const parent = path.resolve(base);
  fs.mkdirSync(parent, {recursive:true});
  const directory = fs.mkdtempSync(path.join(parent, category + '-'));
  console.log('Native fixture evidence: ' + directory);
  return directory;
};
