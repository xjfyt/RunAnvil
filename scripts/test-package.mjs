import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import os from 'node:os';

const exe = fs.realpathSync(process.argv[2]);
const windows = process.platform === 'win32';
const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'runanvil test '));
const file = '样本 file.txt';
const content = 'a\nneedle\nthird\n';
let count = 0;

function invoke(args, status = 0) {
  const child = spawnSync(exe, args, { cwd, timeout: 10000, windowsHide: true, encoding: 'utf8' });
  assert.ifError(child.error);
  assert.equal(child.status, status, args.join(' ') + ' ' + child.stderr);
  count++;
  return child.stdout;
}

function run(argv, status = 0) {
  const receipt = JSON.parse(invoke(['--root', cwd, 'exec', '--json', '--', ...argv], status));
  assert.equal(receipt.exitCode, status);
  assert.equal(receipt.termination, 'exited');
  assert.equal(receipt.captureComplete, true);
  assert.equal(receipt.stdoutTruncated, false);
  assert.equal(receipt.stderrText, '');
  assert.equal(receipt.stdoutText, Buffer.from(receipt.stdoutBase64, 'base64').toString());
  return receipt.stdoutText;
}

try {
  fs.writeFileSync(path.join(cwd, file), content);
  fs.writeFileSync(path.join(cwd, 'a.json'), '{"n":42}\n');
  const caps = JSON.parse(invoke(['capabilities']));
  const manifest = JSON.parse(fs.readFileSync(path.join(path.dirname(exe), 'components', 'manifest.json')));
  assert.equal(manifest.platform, caps.platform.os + '-' + caps.platform.arch);
  assert.equal(caps.hostSupervisedExec, windows);
  const registered = new Map(caps.registry.commands.map(item => [item.name, item]));
  assert.equal(registered.size, caps.registry.commands.length);
  const summary = JSON.parse(invoke(['capabilities', '--compact']));
  assert.deepEqual(summary.registry.dialects, caps.registry.dialects);
  const names = Object.values(summary.registry.commandsByBackend).flat().sort();
  assert.deepEqual(names, caps.registry.commands.filter(c => c.available).map(c => c.name).sort());
  assert.deepEqual(Object.keys(summary.registry.nativeFastPaths).sort(), ['echo', 'false', 'true']);
  for (const name of ['cat', 'head', 'rg', 'ripgrep', 'fd', 'jq', 'sed', 'awk', 'grep']) {
    assert.equal(registered.get(name)?.available, true, name);
  }
  assert.equal(run(['cat', file]), content);
  assert.equal(run(['head', '-n', '1', file]), 'a\n');
  assert.equal(run(['grep', '-n', '-F', 'needle', file]), '2:needle\n');
  assert.equal(run(['rg', '-n', '-F', 'needle', file]), '2:needle\n');
  assert.equal(run(['ripgrep', 'missing', file], 1), '');
  const matches = run(['ripgrep', '--no-config', '--json', '-F', 'needle', file])
    .trim().split(/\r?\n/).map(line => JSON.parse(line));
  const hit = matches.find(item => item.type === 'match').data;
  assert.equal(hit.line_number, 2);
  assert.equal(hit.path.text, file);
  assert.equal(hit.lines.text, 'needle\n');
  assert.equal(matches.at(-1).data.stats.matches, 1);
  const older = 'z-older.txt';
  fs.writeFileSync(path.join(cwd, older), 'fixture');
  try {
    fs.utimesSync(path.join(cwd, older), 1700000000, 1700000000);
    assert.deepEqual(run(['ripgrep', '--files', '--sort=modified', '-g', '*.txt']).trim().split(/\r?\n/),
      [older, file]);
  } finally {
    fs.unlinkSync(path.join(cwd, older));
  }
  assert.equal(run(['fd', '--glob', '--max-results', '1', '*.json']).trim(), 'a.json');
  assert.equal(run(['jq', '-r', '.n', 'a.json']).trim(), '42');
  if (!windows) {
    assert.deepEqual(caps.registry.dialects, ['argv']);
    assert.equal(run(['sed', '-n', '2p', file]), 'needle\n');
    assert.equal(run(['awk', 'NR == 3 { print $1 }', file]), 'third\n');
    assert.equal(run(['rg', '--no-config', '--count', 'needle', file]), '1\n');
    invoke(['run', '--', 'echo unsupported'], 125);
    assert.equal(registered.get('cat').backend, 'system');
  }
  console.log('Archive checks passed: ' + count);
} finally {
  fs.unlinkSync(path.join(cwd, file));
  fs.unlinkSync(path.join(cwd, 'a.json'));
  fs.rmdirSync(cwd);
}
