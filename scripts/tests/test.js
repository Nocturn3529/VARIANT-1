'use strict';

// Run the native tests and exercise the built host over loopback. The test
// fixtures use disposable homes. No desktop window or provider is required.
const {execFileSync} = require('node:child_process');
const path = require('node:path');
const root = path.resolve(__dirname, '..', '..');
const target = path.resolve(root, process.env.CARGO_TARGET_DIR || 'target');
const exe = process.platform === 'win32' ? 'variant1-host.exe' : 'variant1-host';
const options = {cwd: root, stdio: 'inherit'};
for (const script of ['test:scripts', 'test:rust']) {
  execFileSync(process.execPath, [process.env.npm_execpath, 'run', script], options);
}
execFileSync('cargo', ['build', '--frozen', '-p', 'variant1-host'], options);
execFileSync(process.execPath, [path.join(__dirname, 'test-python.js')], {
  ...options,
  env: {...process.env, VARIANT1_RUST_HOST: path.join(target, 'debug', exe)},
});
