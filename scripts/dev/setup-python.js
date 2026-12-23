'use strict';

const childProcess = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');

function supportedPython(command, args = []) {
  const check = [
    'import platform, struct, sys, sysconfig',
    'machine = sysconfig.get_platform() if sys.platform == "win32" else platform.machine()',
    'print(sys.implementation.name, "%d.%d" % sys.version_info[:2], machine.lower(), struct.calcsize("P"))',
  ].join('\n');
  const probe = childProcess.spawnSync(command, [...args, '-c', check], {encoding: 'utf8'});
  if (probe.status !== 0) return false;
  const [implementation, version, machine, pointerSize] = probe.stdout.trim().split(/\s+/);
  const arch = {amd64: 'x64', x86_64: 'x64', aarch64: 'arm64', 'win-amd64': 'x64', 'win-arm64': 'arm64'}[machine] || machine;
  const needs64Bit = process.arch === 'x64' || process.arch === 'arm64';
  return implementation === 'cpython' && version === '3.13' && arch === process.arch && (!needs64Bit || pointerSize === '8');
}

function findPython(root) {
  const isWin = process.platform === 'win32';
  const choices = [];
  if (process.env.VARIANT1_PYTHON) choices.push([process.env.VARIANT1_PYTHON]);
  if (isWin) choices.push(['py', '-3.13']);
  choices.push(['python3.13'], [isWin ? 'python' : 'python3']);
  const bundled = path.join(root, 'runtimes', 'python');
  if (fs.existsSync(bundled)) {
    for (const dir of fs.readdirSync(bundled).sort().reverse()) {
      choices.push([path.join(bundled, dir, isWin ? 'python.exe' : 'bin/python3.13')]);
    }
  }
  const choice = choices.find(([command, ...args]) => supportedPython(command, args));
  if (choice) return choice;

  const managed = childProcess.spawnSync('uv', [
    'python', 'find', '--system', '--managed-python', '--no-python-downloads', '--offline', 'cpython@3.13',
  ], {cwd: root, encoding: 'utf8'});
  if (managed.status === 0) {
    const executable = managed.stdout.trim();
    if (path.isAbsolute(executable) && supportedPython(executable)) return [executable];
  }
  throw new Error('Set VARIANT1_PYTHON to a CPython 3.13 executable for ' + process.arch + '.');
}

module.exports = {findPython, supportedPython};
