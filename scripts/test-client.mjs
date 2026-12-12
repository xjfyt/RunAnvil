// Usage: node scripts/test-client.mjs <staged runanvil> [--packaged]
import assert from 'node:assert/strict';
import childProcess from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createInterface } from 'node:readline';
import { mock } from 'node:test';
import { setTimeout as delay } from 'node:timers/promises';
import { fileURLToPath, pathToFileURL } from 'node:url';

if (process.argv[2] === '--fixture') {
  await fixture(process.argv[3]);
} else {
  const executable = fs.realpathSync(process.argv[2]);
  const clientFile = process.argv[3] === '--packaged'
    ? pathToFileURL(path.join(path.dirname(executable), 'clients', 'node', 'runanvil.mjs'))
    : new URL('../clients/node/runanvil.mjs', import.meta.url);
  const { openRunAnvil } = await import(clientFile);
  const root = fs.mkdtempSync(path.join(fs.realpathSync(os.tmpdir()), 'runanvil client '));
  try {
    await tests(openRunAnvil, executable, root);
  } finally {
    for (const file of ['样本.txt', 'bytes.bin', 'controls.bin']) {
      fs.rmSync(path.join(root, file), { force: true });
    }
    fs.rmdirSync(root);
  }
}

async function tests(open, executable, root) {
  let passed = 0;
  async function scenario(label, fn) {
    await fn();
    console.log('PASS ' + label);
    passed++;
  }
  const connect = (options = {}) => open({ executable, root, ...options });
  const echo = text => ({ argv: ['echo', text] });
  const slow = { argv: ['sleep', '30'] };
  await scenario('short agent examples are opt-in and share queue bounds', async () => {
    await using client = await connect({ concurrency: 1, maxQueue: 1 });
    assert.ok(client.capabilities.runtime.registry.commands.length > 6);
    const agent = await client.agentCapabilities();
    assert.equal(agent.executionEnabled, true);
    assert.equal(agent.examples.length, 6);
    const query = agent.examples.find(row => row.argv[0] === 'processes');
    assert.match((await client.execute(query)).stdout, /^PID\tPPID\tNAME/);
    const active = client.execute({ ...slow, timeoutMs: 250 });
    const queued = client.agentCapabilities({ deadlineMs: 40 });
    await assert.rejects(client.agentCapabilities(), { code: 'queue_full', sent: false });
    await assert.rejects(queued, { code: 'deadline_exceeded', sent: false });
    assert.equal((await active).termination, 'timedOut');
    assert.deepEqual(await client.agentCapabilities(), agent);
  });
  await scenario('agent handshake serves isolated examples without a request slot', async () => {
    await using client = await connect({
      agent: true, allowScripts: true, allowFallback: true, concurrency: 1, maxQueue: 0,
    });
    const { runtime, scriptsEnabled } = client.capabilities;
    assert.equal(scriptsEnabled, true);
    assert.equal(runtime.registry, undefined);
    assert.equal(runtime.fallbackEnabled, true);
    const reference = structuredClone(await client.agentCapabilities());
    assert.equal(reference.examples.length, 6);
    assert.equal(reference.fallbackEnabled, undefined);
    runtime.examples[0].argv[0] = 'changed';
    runtime.limits.maxTimeoutMs = -1;
    const active = client.execute({ ...slow, timeoutMs: 250 });
    const first = await client.agentCapabilities();
    assert.deepEqual(first, reference);
    first.examples[0].argv.length = 0;
    first.exit1.diff = 'changed';
    assert.deepEqual(await client.agentCapabilities(), reference);
    await assert.rejects(client.agentCapabilities({ signal: AbortSignal.abort() }), { code: 'aborted', sent: false });
    await assert.rejects(client.agentCapabilities({ deadlineMs: 0 }), RangeError);
    assert.equal((await active).termination, 'timedOut');
    assert.equal((await client.execute({ script: "printf '%s' ok" })).stdout, 'ok');
    await client.close();
    await assert.rejects(client.agentCapabilities(), { code: 'closed', sent: false });
  });
  await scenario('trusted paths, bounded options and startup failure', async () => {
    await assert.rejects(connect({ executable: 'runanvil' }), TypeError);
    await assert.rejects(connect({ root: '.' }), TypeError);
    await assert.rejects(connect({ executable: path.join(root, 'missing') }), { code: 'disconnected' });
    await assert.rejects(connect({ concurrency: 5 }), RangeError);
    await assert.rejects(connect({ maxQueue: -1 }), RangeError);
    await assert.rejects(connect({ agent: 'true' }), TypeError);
  });
  await scenario('one worker, concurrent calls, nonzero exits and protocol errors', async () => {
    await using client = await connect();
    const pid = client.pid;
    assert.ok(pid > 0);
    assert.equal(client.serverInfo.name, 'RunAnvil');
    const marker = 'literal $x | & 中文';
    const inputs = Array.from({ length: 20 }, (_, i) => marker + i);
    const values = await Promise.all(inputs.map(text => client.execute(echo(text))));
    assert.deepEqual(values.map(row => row.stdout), inputs.map(text => text + '\n'));
    assert.ok(values.every(row => row.stdoutBase64 === undefined));
    assert.equal((await client.execute({ argv: ['false'] })).exitCode, 1);
    await assert.rejects(client.execute({ script: 'echo x' }), { code: 'scripts_disabled', sent: false });
    await assert.rejects(client.execute({ argv: ['__bad__'] }), { code: 'rpc_error', rpcCode: -32010, sent: true });
    await assert.rejects(client.execute({ argv: ['cat', 'none'], extra: true }), TypeError);
    await assert.rejects(client.execute(echo('x'.repeat(65536))), { code: 'frame_too_large', sent: false });
    assert.equal((await client.execute(echo('still alive'))).stdout, 'still alive\n');
    assert.equal(client.pid, pid);
  });
  await scenario('ordered batches refill a zero-queue session and keep every receipt', async () => {
    await using client = await connect({ agent: true, concurrency: 2, maxQueue: 0 });
    const inputs = Array.from({ length: 40 }, (_, i) => echo('item-' + i));
    const pending = client.executeMany(inputs, { concurrency: 4 });
    inputs.at(-1).argv[1] = 'late mutation';
    const rows = await pending;
    assert.equal(rows.length, 40);
    for (const [index, row] of rows.entries()) {
      assert.equal(row.status, 'fulfilled');
      assert.equal(row.value.stdout, 'item-' + index + '\n');
    }
    const mixed = await client.executeMany([
      { argv: ['false'] }, { argv: ['__bad__'] }, { ...slow, timeoutMs: 120 },
      { ...echo('ok'), outputFormat: 'full' },
    ]);
    assert.equal(mixed[0].value.exitCode, 1);
    assert.equal(mixed[1].status, 'rejected');
    assert.equal(mixed[1].reason.code, 'rpc_error');
    assert.equal(mixed[1].reason.sent, true);
    assert.equal(mixed[2].value.termination, 'timedOut');
    assert.equal(mixed[3].value.stdoutText, 'ok\n');
    const busy = [client.execute(echo('busy')), client.execute(echo('busy'))];
    const [refused] = await client.executeMany([echo('cannot queue')]);
    assert.equal(refused.reason.code, 'queue_full');
    assert.equal(refused.reason.sent, false);
    await Promise.all(busy);
  });
  await scenario('batch cancellation, deadlines and close distinguish dispatched from unsent', async () => {
    await using client = await connect({ concurrency: 1, maxQueue: 1 });
    for (const code of ['aborted', 'deadline_exceeded', 'closed']) {
      const controller = new AbortController();
      const pending = client.executeMany([slow, echo('later'), echo('last')], {
        signal: controller.signal, deadlineMs: code === 'deadline_exceeded' ? 80 : 5000,
      });
      if (code === 'aborted') controller.abort();
      if (code === 'closed') await client.close();
      const rows = await pending;
      assert.deepEqual(rows.map(r => [r.status, r.reason.code, r.reason.sent]),
        [true, false, false].map(sent => ['rejected', code, sent]));
      if (code !== 'closed') assert.equal((await client.execute(echo('reused'))).stdout, 'reused\n');
    }
    const late = await client.executeMany([echo('late')]);
    assert.equal(late[0].reason.code, 'closed');
    assert.equal(late[0].reason.sent, false);
  });
  await scenario('UTF-8, raw bytes, truncation and large fragmented replies', async () => {
    await using client = await connect();
    fs.writeFileSync(path.join(root, '样本.txt'), '中文数据\n');
    const bytes = Buffer.from([0, 255, 1, 2, 13, 10]);
    fs.writeFileSync(path.join(root, 'bytes.bin'), bytes);
    fs.writeFileSync(path.join(root, 'controls.bin'), Buffer.alloc(160 * 1024));
    const literal = await client.execute({ argv: ['cat', '样本.txt'] });
    assert.equal(literal.stdout, '中文数据\n');
    const binary = await client.execute({ argv: ['cat', 'bytes.bin'] });
    assert.equal(binary.stdout, undefined);
    assert.deepEqual(Buffer.from(binary.stdoutBase64, 'base64'), bytes);
    const partial = await client.execute({ ...echo('中'), maxOutputBytes: 1 });
    assert.equal(partial.stdoutBase64, '5A==');
    assert.equal(partial.stdoutTruncated, true);
    const full = await client.execute({
      argv: ['cat', 'controls.bin'], outputFormat: 'full', maxOutputBytes: 200 * 1024,
    });
    assert.equal(full.stdoutText, '\0'.repeat(160 * 1024));
    assert.equal(full.stdoutTruncated, false);
    assert.deepEqual(Buffer.from(full.stdoutBase64, 'base64'), Buffer.alloc(160 * 1024));
  });
  await scenario('explicit script permission and actual shell receipt', async () => {
    await using client = await connect({ allowScripts: true });
    const receipt = await client.execute({ script: "printf '%s' 'two words'" });
    assert.equal(receipt.stdout, 'two words');
    assert.equal(receipt.exitCodeScope, 'shell');
    assert.equal(receipt.exitCode, 0);
  });
  await scenario('queue limits, deadlines and abort before or after dispatch', async () => {
    await using client = await connect({ concurrency: 1, maxQueue: 1 });
    const aborted = AbortSignal.abort();
    await assert.rejects(client.execute(slow, { signal: aborted }), { code: 'aborted', sent: false });
    const active = new AbortController();
    const first = assert.rejects(client.execute(slow, { signal: active.signal }), { code: 'aborted', sent: true });
    const queued = new AbortController();
    const second = assert.rejects(client.execute(slow, { signal: queued.signal }), { code: 'aborted', sent: false });
    await assert.rejects(client.execute(slow), { code: 'queue_full', sent: false });
    queued.abort();
    await second;
    await assert.rejects(client.execute(slow, { deadlineMs: 40 }), { code: 'deadline_exceeded', sent: false });
    active.abort();
    await first;
    assert.equal((await client.execute(echo('reused'))).stdout, 'reused\n');
    await assert.rejects(client.execute(slow, { deadlineMs: 100 }), { code: 'deadline_exceeded', sent: true });
    const timeout = await client.execute({ ...slow, timeoutMs: 100 });
    assert.equal(timeout.termination, 'timedOut');
    assert.equal(timeout.captureComplete, false);
  });
  await scenario('close rejects queued and sent work, waits for exit and is idempotent', async () => {
    const client = await connect({ concurrency: 1 });
    const active = assert.rejects(client.execute(slow), { code: 'closed', sent: true });
    const queued = assert.rejects(client.execute(slow), { code: 'closed', sent: false });
    assert.equal(client.close(), client.close());
    await Promise.all([active, queued]);
    assert.deepEqual(await client.closed, { code: 0, signal: null, forced: false });
    await assert.rejects(client.execute(echo('late')), { code: 'closed', sent: false });
  });

  // Test only: replace spawn with a disposable subprocess speaking the wire protocol.
  async function peer(mode, run) {
    const original = childProcess.spawn;
    const spawns = [];
    let paused = false;
    const patch = mock.method(childProcess, 'spawn', () => {
      const child = original(process.execPath, [fileURLToPath(import.meta.url), '--fixture', mode], {
        stdio: ['pipe', 'pipe', 'inherit'], cwd: root, windowsHide: true,
      });
      spawns.push(child);
      if (mode === 'pressure') {
        const send = child.stdin.write.bind(child.stdin);
        child.stdin.write = frame => {
          if (JSON.parse(frame).method === 'execute' && !paused) {
            paused = true;
            send(frame);
            return false;
          }
          return send(frame);
        };
      }
      return child;
    });
    try {
      await run(spawns);
      assert.equal(spawns.length, 1, 'client restarted the worker');
    } finally {
      patch.mock.restore();
      for (const child of spawns) if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
    }
  }
  await scenario('out-of-order IDs, split UTF-8 frames and multiple responses per chunk', () =>
    peer('reverse', async () => {
      await using client = await connect();
      const results = await Promise.all(['一', '二'].map(text => client.execute(echo(text))));
      assert.deepEqual(results.map(r => r.stdout), ['一', '二']);
    }));
  await scenario('batch preflight is local and all-or-nothing, including permissions and bytes', () =>
    peer('reverse', async spawns => {
      await using client = await connect();
      const write = mock.method(spawns[0].stdin, 'write');
      try {
        assert.deepEqual(await client.executeMany([]), []);
        const first = echo('first');
        await assert.rejects(client.executeMany([first, { script: 'echo blocked' }]), { code: 'scripts_disabled', sent: false });
        await assert.rejects(client.executeMany([first, echo('x'.repeat(65536))]), { code: 'frame_too_large', sent: false });
        await assert.rejects(client.executeMany([first, { argv: [1] }]), TypeError);
        await assert.rejects(client.executeMany([first, , first]), TypeError);
        await assert.rejects(client.executeMany(Array(65).fill(first)), RangeError);
        await assert.rejects(client.executeMany(Array(5).fill({ ...first, maxOutputBytes: 1048576 })), RangeError);
        await assert.rejects(client.executeMany([first], { deadlineMs: 0 }), RangeError);
        await assert.rejects(client.executeMany([first], { concurrency: 5 }), RangeError);
        const skipped = await client.executeMany([first], { signal: AbortSignal.abort() });
        assert.equal(skipped[0].reason.code, 'aborted');
        assert.equal(skipped[0].reason.sent, false);
        assert.equal(write.mock.callCount(), 0);
        const rows = await client.executeMany([echo('一'), echo('二')]);
        assert.deepEqual(rows.map(r => r.value.stdout), ['一', '二']);
        assert.equal(write.mock.callCount(), 2);
      } finally {
        write.mock.restore();
      }
    }));
  await scenario('disconnect during batch preserves partial state without replay', () =>
    peer('eof', async () => {
      await using client = await connect();
      const rows = await client.executeMany([echo('sent'), echo('never')], { concurrency: 1 });
      assert.deepEqual(rows.map(r => [r.reason.code, r.reason.sent]), [['disconnected', true], ['closed', false]]);
    }));
  await scenario('older server ignores agent at startup and answers discovery on demand', () =>
    peer('legacy-agent', async () => {
      await using client = await connect({ agent: true });
      assert.ok(client.capabilities.runtime.registry);
      const view = await client.agentCapabilities();
      assert.deepEqual(view.examples, [{ argv: ['echo', 'legacy'] }]);
    }));
  await scenario('no write during backpressure, queue expiry and drain recovery', () =>
    peer('pressure', async spawns => {
      await using client = await connect({ maxQueue: 1 });
      assert.equal((await client.execute(echo('first'))).stdout, 'first');
      await assert.rejects(client.execute(echo('expired'), { deadlineMs: 30 }),
        { code: 'deadline_exceeded', sent: false });
      const next = client.execute(echo('next'));
      await assert.rejects(client.execute(echo('too many')), { code: 'queue_full', sent: false });
      spawns[0].stdin.emit('drain');
      assert.equal((await next).stdout, 'next');
    }));
  for (const [mode, code] of [
    ['broken', 'protocol_error'], ['wrong-id', 'protocol_error'], ['oversized', 'protocol_error'],
    ['eof', 'disconnected'],
  ]) {
    await scenario(mode + ' fails sent and queued requests without replay', () =>
      peer(mode, async () => {
        await using client = await connect({ concurrency: 1 });
        await Promise.all([
          assert.rejects(client.execute(echo('sent')), { code, sent: true }),
          assert.rejects(client.execute(echo('queued')), { code, sent: false }),
        ]);
        await client.closed;
        await assert.rejects(client.execute(slow), { code: 'closed', sent: false });
      }));
  }
  await scenario('incompatible handshake and stalled startup', async () => {
    await peer('incompatible', () => assert.rejects(connect(), { code: 'incompatible' }));
    await peer('bad-agent', () => assert.rejects(connect({ agent: true }), { code: 'incompatible', sent: true }));
    await peer('stalled', () => assert.rejects(connect({ startupTimeoutMs: 120 }), { code: 'deadline_exceeded' }));
  });
  await scenario('cancel acknowledgement alone does not release the slot', () =>
    peer('abandoned', async () => {
      await using client = await connect({ concurrency: 1 });
      await assert.rejects(client.execute(slow, { deadlineMs: 40 }), { code: 'deadline_exceeded', sent: true });
      await assert.rejects(client.execute(echo('queued')), { code: 'disconnected', sent: false });
      assert.equal((await client.closed).forced, false);
    }));
  await scenario('bounded shutdown when a peer ignores EOF', () =>
    peer('ignore-eof', async () => {
      await using client = await connect();
      assert.equal((await client.close()).forced, true);
    }));
  console.log('Node client checks passed: ' + passed);
}

async function fixture(mode) {
  const replies = [];
  for await (const line of createInterface({ input: process.stdin })) {
    const { id, method, params } = JSON.parse(line);
    const frame = result => JSON.stringify({ jsonrpc: '2.0', id, result }) + '\n';
    if (method === 'initialize') {
      if (mode === 'legacy-agent' || mode === 'bad-agent') assert.deepEqual(params, { protocolVersion: 1, agent: true });
      else assert.deepEqual(params, { protocolVersion: 1 });
      if (mode !== 'stalled') process.stdout.write(frame({
        protocolVersion: 1, serverInfo: { name: 'RunAnvil' },
        capabilities: {
          executionEnabled: mode !== 'incompatible', outputFormats: ['compact'],
          maxConcurrentRequests: 4, maxRequestBytes: 65536,
          runtime: mode === 'bad-agent' ? { schemaVersion: 1, examples: null } : { registry: { commands: [] } },
        },
      }));
      continue;
    }
    if (method === 'capabilities' && mode === 'legacy-agent') {
      assert.deepEqual(params, { agent: true });
      process.stdout.write(frame({ schemaVersion: 1, executionEnabled: true, examples: [{ argv: ['echo', 'legacy'] }] }));
      continue;
    }
    if (method === 'cancel') {
      process.stdout.write(frame({ cancelled: true }));
      continue;
    }
    const result = frame({
      stdout: params.argv[1], stderr: '', exitCode: 0, exitCodeScope: 'process', termination: 'exited',
      backend: 'native', stdoutTruncated: false, stderrTruncated: false, captureComplete: true,
    });
    if (mode === 'eof') process.exit(7);
    if (mode === 'oversized') process.stdout.write(Buffer.alloc(16 * 1024 * 1024 + 1, 65));
    if (mode === 'broken') process.stdout.write('{invalid\n');
    if (mode === 'wrong-id') process.stdout.write(JSON.stringify({ ...JSON.parse(result), id: 'bad' }) + '\n');
    if (mode === 'pressure' || (mode === 'abandoned' && params.argv[0] !== 'sleep')) process.stdout.write(result);
    if (mode === 'reverse') {
      replies.unshift(result);
      if (replies.length === 2) {
        const data = Buffer.from(replies.join(''));
        const split = data.indexOf(Buffer.from('二')) + 1;
        process.stdout.write(data.subarray(0, split));
        await delay(10);
        process.stdout.write(data.subarray(split));
      }
    }
  }
  if (mode === 'ignore-eof') await delay(30_000);
}
