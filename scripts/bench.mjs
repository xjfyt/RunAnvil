// Usage: node scripts/bench.mjs <staged executable> [second staged executable]
import assert from 'node:assert/strict';
import { spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createInterface } from 'node:readline';

const rounds = 11;
const timeout = 12_000;
const inputs = process.argv.slice(2);
assert.ok(inputs.length === 1 || inputs.length === 2, 'Pass one or two staged executable paths');
const lines = 'alpha\nbeta\n';
const last = 'ERROR matched benchmark 中文\n';
const log = 'info worker processed an owned input\n'.repeat(10_000) + last;
const cases = [
  { name: 'echo', argv: ['echo', 'ok'], expected: 'ok\n' },
  { name: 'cat', argv: ['cat', 'data.txt'], expected: lines },
  { name: 'rg', argv: ['rg', '-n', '-F', 'ERROR', 'log.txt'], expected: '10001:' + last },
];
const miss = { name: 'no-match', argv: ['rg', '-n', '-F', 'absent', 'log.txt'], expected: '', code: 1 };
const payload = '汉字'.repeat(1024);
const text = { name: 'utf8', argv: ['echo', payload], expected: payload + '\n' };

function cli(exe, root, args, code = 0) {
  const start = performance.now();
  const result = spawnSync(exe, args, {
    cwd: root, windowsHide: true, timeout, killSignal: 'SIGKILL', stdio: ['ignore', 'pipe', 'pipe'],
  });
  const ms = performance.now() - start;
  assert.ifError(result.error);
  assert.equal(result.status, code, args[0] + ': ' + result.stderr.toString());
  assert.equal(result.stderr.length, 0, result.stderr.toString());
  return { ms, stdout: result.stdout };
}

async function bounded(task) {
  let timer;
  try {
    return await Promise.race([task, new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error('stdio deadline exceeded')), timeout);
    })]);
  } finally {
    clearTimeout(timer);
  }
}

function server(exe, root) {
  const child = spawn(exe, ['--root', root, 'serve', 'stdio', '--allow-execution'], {
    cwd: root, windowsHide: true,
  });
  const replies = createInterface({ input: child.stdout, crlfDelay: Infinity })[Symbol.asyncIterator]();
  let stderr = '';
  let failure;
  child.stderr.setEncoding('utf8').on('data', chunk => { stderr = (stderr + chunk).slice(-4096); });
  child.on('error', error => { failure = error; });
  child.stdin.on('error', error => { failure = error; });
  const closed = new Promise(resolve => child.once('close', resolve));
  // Fixed-width IDs keep the size of the JSON-RPC envelope constant.
  let id = 1000;
  return {
    async call(method, params) {
      const frame = JSON.stringify({ jsonrpc: '2.0', id: ++id, method, params }) + '\n';
      const start = performance.now();
      child.stdin.write(frame);
      const { value, done } = await bounded(replies.next());
      const ms = performance.now() - start;
      assert.ifError(failure);
      assert.ok(!done, 'stdio ended early: ' + stderr);
      const reply = JSON.parse(value);
      assert.equal(reply.id, id);
      assert.equal(reply.jsonrpc, '2.0');
      assert.equal(reply.error, undefined, JSON.stringify(reply.error));
      return { ms, result: reply.result, bytes: Buffer.byteLength(value) };
    },
    async close() {
      child.stdin.end();
      try {
        const code = await bounded(closed);
        assert.ifError(failure);
        assert.equal(code, 0, stderr);
        assert.equal(stderr, '');
      } catch (error) {
        child.kill('SIGKILL');
        await bounded(closed);
        throw error;
      }
    },
  };
}

async function measure(target, root, test, mode) {
  const { argv, expected, code = 0 } = test;
  if (mode === 'cli') {
    const { ms, stdout } = cli(target.exe, root, ['--root', root, 'exec', '--', ...argv], code);
    assert.deepEqual(stdout, Buffer.from(expected));
    return { ms, bytes: stdout.length };
  }
  const compact = mode === 'compact';
  const params = compact ? { argv, outputFormat: 'compact' } : { argv };
  const { ms, result, bytes } = await target.worker.call('execute', params);
  assert.equal(result.termination, 'exited');
  assert.equal(result.exitCode, code);
  assert.equal(result.captureComplete, true);
  for (const [stream, value] of [['stdout', expected], ['stderr', '']]) {
    assert.equal(result[stream + 'Truncated'], false);
    assert.equal(result[compact ? stream : stream + 'Text'], value);
    const base64 = compact ? undefined : Buffer.from(value).toString('base64');
    assert.equal(result[stream + 'Base64'], base64);
  }
  return { ms, bytes, backend: result.backend };
}

const tempParent = fs.realpathSync(os.tmpdir());
const root = fs.mkdtempSync(path.join(tempParent, 'runanvil-bench-'));
const targets = [];
try {
  fs.writeFileSync(path.join(root, 'data.txt'), lines);
  fs.writeFileSync(path.join(root, 'log.txt'), log);
  for (const file of inputs) {
    const exe = fs.realpathSync(file);
    assert.ok(fs.statSync(exe).isFile(), 'expected a staged executable');
    const version = cli(exe, root, ['--version']).stdout.toString().trim();
    const binary = fs.readFileSync(exe);
    const manifest = path.join(path.dirname(exe), 'components', 'manifest.json');
    const result = {
      version, exeBytes: binary.length, sha256: createHash('sha256').update(binary).digest('hex'),
      manifestSha256: createHash('sha256').update(fs.readFileSync(manifest)).digest('hex'),
      modes: ['cli', 'full'], timings: {}, utf8ReplyBytes: { compact: null },
    };
    const worker = server(exe, root);
    const target = { exe, worker, result };
    targets.push(target);
    const init = await worker.call('initialize', { protocolVersion: 1 });
    assert.equal(init.result.protocolVersion, 1);
    const caps = await worker.call('capabilities');
    assert.equal(caps.result.executionEnabled, true);
    if (caps.result.outputFormats?.includes('compact')) result.modes.push('compact');
    for (const mode of result.modes) {
      await measure(target, root, miss, mode);
      if (mode !== 'cli') result.utf8ReplyBytes[mode] = (await measure(target, root, text, mode)).bytes;
    }
  }
  for (const test of cases) {
    // Discard the first pass, then alternate executable order and transport order.
    for (let round = 0; round <= rounds; round++) {
      for (const target of round % 2 ? targets : targets.toReversed()) {
        const { modes, timings } = target.result;
        for (const mode of round % 2 ? modes : modes.toReversed()) {
          const { ms, ...meta } = await measure(target, root, test, mode);
          const key = test.name + '.' + mode;
          const row = timings[key] ??= { ...meta, samplesMs: [] };
          assert.equal(row.bytes, meta.bytes);
          assert.equal(row.backend, meta.backend);
          if (round > 0) row.samplesMs.push(Number(ms.toFixed(3)));
          if (round === rounds) row.p50Ms = row.samplesMs.toSorted((a, b) => a - b)[Math.floor(rounds / 2)];
        }
      }
    }
  }
} finally {
  const closed = await Promise.allSettled(targets.map(target => target.worker.close()));
  const resolved = fs.realpathSync(root);
  assert.equal(path.dirname(resolved), tempParent);
  assert.ok(path.basename(resolved).startsWith('runanvil-bench-'));
  fs.rmSync(resolved, { recursive: true, force: true });
  for (const item of closed) if (item.status === 'rejected') throw item.reason;
}
console.log(JSON.stringify({
  platform: process.platform, arch: process.arch, os: os.release(), node: process.version,
  rounds, logBytes: Buffer.byteLength(log), utf8Bytes: Buffer.byteLength(text.expected),
  results: targets.map(target => target.result),
}, null, 2));
