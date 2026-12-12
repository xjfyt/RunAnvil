// Compare CLI with a reused session and batches of four on identical short tasks.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { openRunAnvil } from './runanvil.mjs';

const executable = fs.realpathSync(process.argv[2]);
const root = fs.mkdtempSync(path.join(fs.realpathSync(os.tmpdir()), 'runanvil client bench '));
const rounds = 11;
const log = 'info worker processed an owned input\n'.repeat(10_000) + 'ERROR matched benchmark 中文\n';
const tasks = [
  { argv: ['echo', 'ok'], expected: 'ok\n' },
  { argv: ['cat', 'short.txt'], expected: 'alpha\nbeta\n' },
  { argv: ['ripgrep', '-n', '-F', 'ERROR', 'log.txt'], expected: '10001:ERROR matched benchmark 中文\n' },
  { argv: ['jq', '-r', '.name', 'sample.json'], expected: 'fixture\n' },
];
const elapsed = start => Number((performance.now() - start).toFixed(3));
const digest = file => createHash('sha256').update(fs.readFileSync(file)).digest('hex');

function cli({ argv, expected }) {
  const result = spawnSync(executable, ['--root', root, 'exec', '--', ...argv], {
    cwd: root, timeout: 15_000, windowsHide: true, stdio: ['ignore', 'pipe', 'pipe'],
  });
  assert.ifError(result.error);
  assert.equal(result.status, 0, result.stderr.toString());
  assert.equal(result.stderr.length, 0);
  assert.deepEqual(result.stdout, Buffer.from(expected));
}

function checkReceipt(result, expected) {
  assert.equal(result.exitCode, 0);
  assert.equal(result.termination, 'exited');
  assert.equal(result.captureComplete, true);
  assert.equal(result.stdoutTruncated, false);
  assert.equal(result.stderrTruncated, false);
  assert.equal(result.stderr, '');
  assert.equal(result.stdout, expected);
}

async function check(client, { argv, expected }) {
  checkReceipt(await client.execute({ argv }, { deadlineMs: 15_000 }), expected);
}

// Capacity check only. Never compare latency with another mode that did less work.
async function burst(client) {
  const inputs = Array.from({ length: 40 }, (_, i) => ({ argv: ['echo', 'item-' + i] }));
  const direct = await Promise.allSettled(inputs.map(params => client.execute(params)));
  const batch = await client.executeMany(inputs, { deadlineMs: 15_000 });
  function verify(rows, accepted) {
    assert.equal(rows.length, inputs.length);
    for (const [i, row] of rows.entries()) {
      if (i < accepted) checkReceipt(row.value, 'item-' + i + '\n');
      else {
        assert.equal(row.reason.code, 'queue_full');
        assert.equal(row.reason.sent, false);
      }
    }
    return { completed: accepted, queueFull: rows.length - accepted };
  }
  return { requests: inputs.length, concurrency: 4, maxQueue: 0,
    direct: verify(direct, 4), executeMany: verify(batch, inputs.length) };
}

try {
  fs.writeFileSync(path.join(root, 'short.txt'), tasks[1].expected);
  fs.writeFileSync(path.join(root, 'log.txt'), log);
  fs.writeFileSync(path.join(root, 'sample.json'), '{"name":"fixture"}\n');
  const start = performance.now();
  await using client = await openRunAnvil({ executable, root, maxQueue: 0 });
  const startupMs = elapsed(start);
  const modes = {
    cli: () => tasks.forEach(cli),
    stdio: async () => { for (const task of tasks) await check(client, task); },
    concurrent: () => Promise.all(tasks.map(task => check(client, task))),
    executeMany: async () => {
      const rows = await client.executeMany(tasks.map(({ argv }) => ({ argv })), { deadlineMs: 15_000 });
      assert.equal(rows.length, tasks.length);
      for (const [i, row] of rows.entries()) {
        if (row.status === 'rejected') throw row.reason;
        checkReceipt(row.value, tasks[i].expected);
      }
    },
  };
  const samples = Object.fromEntries(Object.keys(modes).map(key => [key, []]));
  const keys = Object.keys(modes);
  for (let i = 0; i <= rounds; i++) {
    for (const key of keys) {
      const begin = performance.now();
      await modes[key]();
      if (i > 0) samples[key].push(elapsed(begin));
    }
    keys.push(keys.shift());
  }
  const capacity = await burst(client);
  const closeStart = performance.now();
  assert.deepEqual(await client.close(), { code: 0, signal: null, forced: false });
  const closeMs = elapsed(closeStart);
  const p50Ms = Object.fromEntries(Object.entries(samples).map(([k, series]) =>
    [k, series.toSorted((a, b) => a - b)[Math.floor(rounds / 2)]]));
  console.log(JSON.stringify({
    runtime: client.serverInfo.version, sha256: digest(executable),
    manifestSha256: digest(path.join(path.dirname(executable), 'components', 'manifest.json')),
    platform: process.platform, arch: process.arch, os: os.release(), node: process.version,
    logBytes: Buffer.byteLength(log), rounds, startupMs, closeMs, p50Ms, capacity, samples,
  }, null, 2));
} finally {
  for (const file of ['short.txt', 'log.txt', 'sample.json']) fs.rmSync(path.join(root, file), { force: true });
  fs.rmdirSync(root);
}
