'use strict';


const { execFileSync } = require('child_process');
const path = require('path');
const fs = require('fs');

const isWin = process.platform === 'win32';
const root = path.join(__dirname, '..');
const backendDir = path.join(root, 'backend');
const venvPy = isWin
  ? path.join(backendDir, '.venv', 'Scripts', 'python.exe')
  : path.join(backendDir, '.venv', 'bin', 'python');
const py = venvPy;
const PYINSTALLER_VERSION = '6.20.0';

function run(file, args, cwd) {
  console.log('> ' + file + ' ' + args.join(' '));
  execFileSync(file, args, { stdio: 'inherit', cwd: cwd || root });
}

try {
  const packageVersion = JSON.parse(fs.readFileSync(path.join(root, 'package.json'), 'utf8')).version;
  const backendVersion = fs.readFileSync(path.join(backendDir, 'server.py'), 'utf8')
    .match(/^VERSION = "([^"]+)"/m)?.[1];
  if (!packageVersion || backendVersion !== packageVersion) {
    throw new Error('package.json and backend/server.py versions must match before freezing');
  }
  if (!fs.existsSync(venvPy)) {
    throw new Error('backend/.venv is required; run `npm run setup:backend` first');
  }
  try {
    execFileSync(py, ['-c',
      `import PyInstaller; assert PyInstaller.__version__ == '${PYINSTALLER_VERSION}', PyInstaller.__version__`],
    { stdio: 'ignore' });
  } catch (_) {
    console.log(`Installing pinned PyInstaller ${PYINSTALLER_VERSION} into the build interpreter…`);
    run(py, ['-m', 'pip', 'install', '-r',
      path.join(backendDir, 'requirements-build.lock')]);
  }

  for (const d of ['build', 'dist']) {
    const p = path.join(backendDir, d);
    try { fs.rmSync(p, { recursive: true, force: true }); } catch (_) {}
  }

  run(py, ['-m', 'PyInstaller', '--noconfirm', '--clean', 'variant1_backend.spec'], backendDir);

  const exe = path.join(backendDir, 'dist', 'Variant1Backend',
    isWin ? 'Variant1Backend.exe' : 'Variant1Backend');
  if (!fs.existsSync(exe)) {
    throw new Error('expected output missing: ' + exe);
  }
  const kernelExe = path.join(backendDir, 'dist', 'Variant1Backend',
    isWin ? 'Variant1Kernel.exe' : 'Variant1Kernel');
  if (!fs.existsSync(kernelExe)) {
    throw new Error('expected kernel output missing: ' + kernelExe);
  }
  run(py, [path.join(root, 'scripts', 'collect-python-notices.py')]);
  console.log('\nBackend frozen: ' + exe);
  console.log('Kernel frozen: ' + kernelExe);
  console.log('Now run `npm run dist` to build the installer (it bundles this exe).');
} catch (err) {
  console.error('\nBackend freeze failed:', err.message);
  console.error('Tips: run `npm run setup:backend` first; if the backend then fails to start '
    + 'in a packaged build, set console=True in backend/variant1_backend.spec to see the traceback.');
  process.exit(1);
}
