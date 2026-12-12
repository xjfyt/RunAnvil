// Usage: node scripts/test-resident.mjs <extracted runanvil executable>
// Uses only the packaged client and real stdio workers in owned temporary roots.
import assert from 'node:assert/strict';
import childProcess from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { mock } from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { pathToFileURL } from 'node:url';

assert.equal(process.argv.length, 3, 'Usage: node scripts/test-resident.mjs <extracted runanvil>');
const executable = fs.realpathSync(process.argv[2]);
const clientFile = path.join(path.dirname(executable), 'clients', 'node', 'runanvil.mjs');
const { openRunAnvil } = await import(pathToFileURL(clientFile));
const temp = fs.realpathSync(os.tmpdir());
const base = fs.mkdtempSync(path.join(temp, 'runanvil-resident-'));
const rootA = path.join(base, 'workspace A');
const rootB = path.join(base, 'workspace B');
const clients = [];
// Observe real child handles so the test can send EOF independently of client.close().
// No process, request, pipe write, or response is replaced.
const spawns = mock.method(childProcess, 'spawn');
const outline = { argv: ['outline', '--symbols', 'sample.py'] };
const read = { argv: ['cat', 'sample.py'] };
const cleanExit = { code: 0, signal: null, forced: false };

async function open(root, allowScripts = false) {
  const client = await openRunAnvil({ executable, root, allowScripts, agent: true, concurrency: 2, maxQueue: 4 });
  clients.push(client);
  assert.equal(spawns.mock.callCount(), clients.length, 'expected exactly one worker per explicitly opened client');
  const child = spawns.mock.calls.at(-1).result;
  assert.equal(child.spawnfile, executable);
  assert.equal(child.pid, client.pid);
  return { client, child };
}

function source(name) {
  return 'def ' + name + '():\n    return 42\n';
}

function replace(root, name) {
  const file = path.join(root, 'sample.py');
  fs.writeFileSync(file, source(name));
  // An equal-length rewrite with unchanged mtime must still be visible.
  fs.utimesSync(file, 1700000000, 1700000000);
}

function verify(receipt, expected) {
  assert.equal(receipt.termination, 'exited');
  assert.equal(receipt.exitCode, 0);
  assert.equal(receipt.captureComplete, true);
  assert.equal(receipt.stdoutTruncated, false);
  assert.equal(receipt.stderrTruncated, false);
  assert.equal(receipt.stderr, '');
  assert.equal(receipt.stdout, expected);
}

async function verifyRoot(client, name) {
  const rows = await client.executeMany([read, outline, read, outline], { deadlineMs: 10_000 });
  assert.equal(rows.length, 4);
  for (const [i, row] of rows.entries()) {
    if (row.status === 'rejected') throw row.reason;
    verify(row.value, i % 2 ? 'sample.py:1: def ' + name + '():\n' : source(name));
  }
}

function slow(marker) {
  return { script: 'mkdir ' + marker + '; sleep 4; mkdir late-' + marker, timeoutMs: 10_000 };
}

async function started(...markers) {
  const limit = performance.now() + 5_000;
  while (!markers.every(name => fs.existsSync(path.join(rootA, name)))) {
    assert.ok(performance.now() < limit, 'expected real command start markers: ' + markers.join(', '));
    await delay(15);
  }
}

function rejected(row, code, sent) {
  assert.equal(row.status, 'rejected');
  assert.equal(row.reason.code, code);
  assert.equal(row.reason.sent, sent);
}

async function check() {
  fs.mkdirSync(rootA);
  fs.mkdirSync(rootB);
  replace(rootA, 'alpha_1');
  replace(rootB, 'bravo_1');
  const a = await open(rootA, true);
  const b = await open(rootB);
  assert.notEqual(a.client.pid, b.client.pid);
  await assert.rejects(b.client.execute({ script: 'mkdir forbidden' }), { code: 'scripts_disabled', sent: false });
  for (let i = 1; i <= 4; i++) {
    if (i > 1) replace(rootA, 'alpha_' + i);
    await Promise.all([verifyRoot(a.client, 'alpha_' + i), verifyRoot(b.client, 'bravo_1')]);
  }
  fs.unlinkSync(path.join(rootA, 'sample.py'));
  const [missing] = await Promise.all([a.client.execute(outline), verifyRoot(b.client, 'bravo_1')]);
  assert.equal(missing.termination, 'exited');
  assert.equal(missing.exitCode, 1);
  assert.equal(missing.stdout, '');
  assert.match(missing.stderr, /^outline:/);
  replace(rootA, 'alpha_5');
  await verifyRoot(a.client, 'alpha_5');
  console.log('PASS separate roots, script permissions, rewrites, missing file and recovery');

  // Occupy both slots with live commands. A third read must survive both cancellations.
  const controller = new AbortController();
  const inFlight = Promise.allSettled([
    a.client.execute(slow('abort'), { signal: controller.signal }),
    a.client.execute(slow('deadline'), { deadlineMs: 2000 }),
    a.client.execute(read, { deadlineMs: 8000 }),
  ]);
  await started('abort', 'deadline');
  controller.abort();
  const [aborted, expired, queued] = await inFlight;
  rejected(aborted, 'aborted', true);
  rejected(expired, 'deadline_exceeded', true);
  assert.equal(queued.status, 'fulfilled');
  verify(queued.value, source('alpha_5'));
  replace(rootA, 'alpha_6');
  await Promise.all([verifyRoot(a.client, 'alpha_6'), verifyRoot(b.client, 'bravo_1')]);
  assert.equal(spawns.mock.callCount(), 2);
  console.log('PASS concurrent abort and deadline, queued read and continued worker reuse');

  // End only A's input while two commands are running. The service handles EOF
  // and reaps its own descendants on both Windows and Unix.
  const writes = mock.method(a.child.stdin, 'write');
  const interrupted = Promise.allSettled([
    a.client.execute(slow('first'), { deadlineMs: 8000 }),
    a.client.execute(slow('second'), { deadlineMs: 8000 }),
    a.client.execute({ script: 'mkdir unsent' }, { deadlineMs: 8000 }),
  ]);
  await started('first', 'second');
  a.child.stdin.end();
  const [first, second, unsent] = await interrupted;
  rejected(first, 'disconnected', true);
  rejected(second, 'disconnected', true);
  rejected(unsent, 'disconnected', false);
  assert.deepEqual(await a.client.closed, cleanExit);
  await assert.rejects(a.client.execute(read), { code: 'closed', sent: false });
  await assert.rejects(a.client.agentCapabilities(), { code: 'closed', sent: false });
  await verifyRoot(b.client, 'bravo_1');
  assert.deepEqual(writes.mock.calls.map(call => JSON.parse(call.arguments[0]).params.script),
    [slow('first').script, slow('second').script], 'only the two original requests reached the worker');
  writes.mock.restore();
  assert.equal(spawns.mock.callCount(), 2, 'disconnection must not trigger automatic restart');
  replace(rootA, 'alpha_7');
  const replacement = await open(rootA);
  await assert.rejects(replacement.client.execute({ script: 'mkdir inherited' }), { code: 'scripts_disabled', sent: false });
  await verifyRoot(replacement.client, 'alpha_7');
  console.log('PASS isolated EOF, no automatic restart or replay, explicit new session');

  for (const client of clients) assert.deepEqual(await client.close(), cleanExit);
  for (const { result: child } of spawns.mock.calls) {
    assert.equal(child.exitCode, 0);
    assert.equal(child.signalCode, null);
  }
  // Observe past the last script's delay before checking for late side effects.
  await delay(4300);
  assert.deepEqual(fs.readdirSync(rootA).sort(), ['abort', 'deadline', 'first', 'sample.py', 'second']);
  assert.deepEqual(fs.readdirSync(rootB), ['sample.py']);
  assert.equal(spawns.mock.callCount(), 3);
  console.log('PASS all three real workers exited cleanly, no queued or late writes');
}

try {
  await check();
} finally {
  await Promise.allSettled(clients.map(client => client.close()));
  spawns.mock.restore();
  assert.equal(path.dirname(fs.realpathSync(base)), temp);
  assert.ok(path.basename(base).startsWith('runanvil-resident-'));
  fs.rmSync(base, { recursive: true, maxRetries: 3, retryDelay: 100 });
}
