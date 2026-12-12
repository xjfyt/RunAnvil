// Manual integration check. Supply a complete RunAnvil install with a separately installed provider.
// Usage: node scripts/test-omnidiff.mjs <path to runanvil>
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { openRunAnvil } from '../clients/node/runanvil.mjs';

assert.equal(process.argv.length, 3, 'Usage: node scripts/test-omnidiff.mjs <path to runanvil>');
const executable = fs.realpathSync(process.argv[2]);
const windows = process.platform === 'win32';
const provider = path.join(path.dirname(executable), 'providers', windows ? 'omnidiff.exe' : 'omnidiff');
assert.ok(fs.lstatSync(provider, { throwIfNoEntry: false })?.isFile(),
  'Install the pinned OmniDiff binary first: ' + provider);

const before = '对照 before.py';
const after = '更新 after.py';
const prefixed = '--修改 after.py';
const spaces = 'whitespace.py';
const missing = 'absent.py';
const original = 'first = 1\nunchanged = 0\nresult = "中文"\nneighbor = 4\nend = 9\n';
const updated = original.replace('中文', '修改');
const fixtures = {
  [before]: original,
  [after]: updated,
  [prefixed]: updated,
  [spaces]: original.replaceAll(' = ', '  =   '),
  'left.bin': Buffer.from([0x89, 0, 0x61, 0xff, 0]),
  'right.bin': Buffer.from([0x89, 0, 0x62, 0xff, 0]),
};
const root = fs.mkdtempSync(path.join(fs.realpathSync(os.tmpdir()), 'runanvil omni '));
let count = 0;

function cli(args, expected = 0) {
  const child = spawnSync(executable, ['--root', root, ...args], {
    cwd: root, windowsHide: true, encoding: 'utf8', timeout: 30_000,
  });
  assert.ifError(child.error);
  assert.equal(child.status, expected, args.join(' ') + ' ' + child.stderr);
  count++;
  return child;
}

function checkReceipt(receipt, status, backend = 'omnidiff', truncated = false) {
  assert.equal(receipt.backend, backend);
  assert.equal(receipt.termination, 'exited');
  assert.equal(receipt.exitCodeScope, backend === 'fastsh' ? 'shell' : 'process');
  assert.equal(receipt.exitCode, status);
  assert.equal(receipt.captureComplete, true);
  assert.equal(receipt.stdoutTruncated, truncated);
  assert.equal(receipt.stderrTruncated, false);
}

function verifyUpdate(data, file) {
  assert.equal(data.large_residual, false);
  for (const [side, name] of [[data.before, before], [data.after, file]]) {
    assert.equal(side.path, name);
    assert.equal(side.language, 'Python');
    assert.equal(side.hunks.length, 1);
    assert.equal(side.hunks[0].operation, 'update');
    // Two CJK characters occupy six UTF-8 bytes on zero-based row 2.
    assert.deepEqual(side.hunks[0].range, {
      start_row: 2, start_column: 10, end_row: 2, end_column: 16,
    });
  }
}

async function tests() {
  const caps = JSON.parse(cli(['capabilities']).stdout);
  const command = caps.registry.commands.find(entry => entry.name === 'omnidiff');
  assert.equal(command.installation, 'separate');
  assert.equal(command.available, true);
  assert.equal(command.backend, 'omnidiff');
  assert.equal(caps.components.omnidiff.configured, true);
  const text = cli(['exec', '--', 'omnidiff', before, after], 1).stdout;
  assert.ok(!text.includes('\x1b'), 'agent-facing output must not contain ANSI sequences');
  for (const line of ['中文', '修改', 'unchanged = 0', 'neighbor = 4']) assert.ok(text.includes(line));
  assert.ok(!text.includes('first = 1') && !text.includes('end = 9'), 'default context must be one line');
  const raw = cli(['exec', '--', 'omnidiff', '--json', '--', before, prefixed], 1);
  verifyUpdate(JSON.parse(raw.stdout), prefixed);
  const equal = JSON.parse(cli(['exec', '--json', '--', 'omnidiff', '--json', before, before]).stdout);
  checkReceipt(equal, 0);
  assert.equal(JSON.parse(equal.stdoutText).summary, 'no_changes');
  assert.match(cli(['exec', '--', 'omnidiff', before, missing], 2).stderr, /absent\.py/);
  const partial = JSON.parse(cli([
    'exec', '--json', '--max-output-bytes', '8', '--', 'omnidiff', '--json', '--', before, prefixed,
  ], 1).stdout);
  checkReceipt(partial, 1, 'omnidiff', true);
  assert.deepEqual(Buffer.from(partial.stdoutBase64, 'base64'), Buffer.from(raw.stdout).subarray(0, 8));

  for (const args of [
    ['--context', '-1', before, after], ['--context', '21', before, after],
    ['--json', '--context', '1', before, after], ['--color', 'always', before, after],
    [before, prefixed], ['--', '-', after], [before], [before, after, prefixed],
  ]) {
    const rejected = cli(['exec', '--', 'omnidiff', ...args], 125);
    assert.match(rejected.stderr, /invalid_invocation/);
    assert.equal(rejected.stdout, '');
  }

  const diff = ['diff', '-u', before, after];
  const baseline = JSON.parse(cli(['exec', '--json', '--', ...diff], 1).stdout);
  const backend = windows ? 'fastsh' : 'system';
  checkReceipt(baseline, 1, backend);
  assert.match(baseline.stdoutText, /^@@ /m);

  await using client = await openRunAnvil({ executable, root, startupTimeoutMs: 30_000 });
  const pid = client.pid;
  assert.equal(client.capabilities.runtime.components.omnidiff.configured, true);
  async function run(args, status, maxOutputBytes) {
    const receipt = await client.execute({ argv: ['omnidiff', ...args], maxOutputBytes });
    checkReceipt(receipt, status, 'omnidiff', maxOutputBytes === 8);
    count++;
    return receipt;
  }

  const nothing = await run(['--json', before, before], 0);
  assert.equal(JSON.parse(nothing.stdout).summary, 'no_changes');
  const changed = await run(['--json', '--', before, prefixed], 1);
  verifyUpdate(JSON.parse(changed.stdout), prefixed);
  assert.deepEqual(JSON.parse(changed.stdout), JSON.parse(raw.stdout));
  const truncated = await run(['--json', '--', before, prefixed], 1, 8);
  assert.equal(truncated.stdout, changed.stdout.slice(0, 8));
  const whitespace = JSON.parse((await run(['--json', before, spaces], 1)).stdout);
  assert.equal(whitespace.summary, 'whitespace_only');
  assert.deepEqual(whitespace.before.hunks, []);
  assert.deepEqual(whitespace.after.hunks, []);
  const binary = JSON.parse((await run(['--json', 'left.bin', 'right.bin'], 1)).stdout);
  assert.equal(binary.binary, true);
  const narrow = await run(['--context', '0', '--', prefixed, before], 1);
  assert.ok(narrow.stdout.includes('修改') && !narrow.stdout.includes('neighbor = 4'));
  const wide = await run(['--context', '20', before, after], 1);
  assert.ok(wide.stdout.includes('first = 1') && wide.stdout.includes('end = 9'));
  const error = await run(['--json', before, missing], 2);
  assert.match(error.stderr, /absent\.py/);
  await assert.rejects(client.execute({ argv: ['omnidiff', '--context', '21', before, after] }),
    { code: 'rpc_error', rpcCode: -32010 });
  const originalDiff = await client.execute({ argv: diff });
  checkReceipt(originalDiff, 1, backend);
  assert.equal(originalDiff.stdout, baseline.stdoutText);
  assert.equal(client.pid, pid);
  count += 2;
}

try {
  for (const [name, data] of Object.entries(fixtures)) fs.writeFileSync(path.join(root, name), data);
  await tests();
  console.log('OmniDiff integration checks passed: ' + count);
} finally {
  for (const name of Object.keys(fixtures)) fs.rmSync(path.join(root, name), { force: true });
  fs.rmdirSync(root);
}
