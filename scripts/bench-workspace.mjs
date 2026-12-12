// node scripts/bench-workspace.mjs <extracted executable> [prior executable]
// Compare end-to-end CLI latency and raw response bytes. No token estimates.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { performance } from 'node:perf_hooks';

const exe = fs.realpathSync(process.argv[2]);
const prior = process.argv[3] && fs.realpathSync(process.argv[3]);
const root = fs.mkdtempSync(path.join(fs.realpathSync(os.tmpdir()), 'runanvil bench '));
const rounds = 9;

function call(binary, args, expected = 0, input) {
  const start = performance.now();
  const result = spawnSync(binary, ['--root', root, ...args], {
    cwd: root, input, timeout: 20_000, windowsHide: true,
  });
  const ms = performance.now() - start;
  assert.ifError(result.error);
  assert.equal(result.status, expected, args.join(' ') + ': ' + result.stderr);
  assert.equal(result.stderr.length, 0, result.stderr.toString());
  return { ms, bytes: result.stdout.length, text: result.stdout.toString('utf8') };
}

function handshake(agent) {
  const params = { protocolVersion: 1 };
  if (agent) params.agent = true;
  const request = JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params }) + '\n';
  const { bytes, text } = call(exe, ['serve', 'stdio', '--allow-execution'], 0, request);
  const { runtime, ...session } = JSON.parse(text).result.capabilities;
  if (agent) assert.equal(runtime.examples.length, 6);
  else assert.ok(runtime.registry.commands.length > 6);
  return { bytes, session };
}

try {
  const record = '0123456789'.repeat(3) + 'x';
  fs.writeFileSync(path.join(root, 'sample.txt'), (record + '\n').repeat(65536));
  const ranges = [];
  const sections = [];
  for (let i = 1; i <= 7001; i += 1000) {
    const spec = 'sample.txt:' + i + '-' + (i + 1);
    ranges.push(spec);
    sections.push('==> ' + spec + ' (of 65536) <==\n' + i + ': ' + record + '\n' + (i + 1) + ': ' + record + '\n');
  }
  const expected = sections.join('\n');
  const names = [];
  for (let i = 0; i < 20; i++) {
    const dir = 'src/module-' + String(i).padStart(2, '0');
    fs.mkdirSync(path.join(root, dir), { recursive: true });
    for (let j = 0; j < 50; j++) {
      const file = dir + '/source-file-' + String(j).padStart(2, '0') + '.rs';
      fs.writeFileSync(path.join(root, file), '');
      names.push(file);
    }
  }
  const source = [];
  const declarations = [];
  for (let i = 0; i < 80; i++) {
    const label = 'fn step_' + i + '(v: usize) -> usize';
    declarations.push('sample.rs:' + (source.length + 1) + ': ' + label);
    source.push(label + ' {', ...Array(10).fill('    let v = v.saturating_add(1);'), '    v', '}');
  }
  const code = source.join('\n') + '\n';
  fs.writeFileSync(path.join(root, 'sample.rs'), code);
  const full = handshake(false);
  const small = handshake(true);
  assert.deepEqual(small.session, full.session);
  const empty = path.join(root, 'empty');
  fs.mkdirSync(empty);
  const manifest = path.join(path.dirname(exe), 'components/manifest.json');
  const { platform } = JSON.parse(fs.readFileSync(manifest));
  fs.writeFileSync(path.join(empty, 'manifest.json'), JSON.stringify({ schemaVersion: 1, platform }));
  const tasks = [];
  const checkSlice = text => assert.equal(text, expected);
  function task(name, args, check, binary = exe) {
    tasks.push({ name, args, check, binary, times: [] });
  }
  const files = ['--ext', 'rs', 'src'];
  task('files', ['exec', '--', 'files', ...files], text => {
    assert.ok(text.endsWith('\n'));
    assert.deepEqual(text.slice(0, -1).split('\n').sort(), names);
  });
  const paths = new Set(names);
  task('files --limit 20', ['exec', '--', 'files', '--limit', '20', ...files], text => {
    assert.ok(text.endsWith('\n'));
    const subset = text.slice(0, -1).split('\n');
    assert.equal(subset.length, 20);
    assert.equal(new Set(subset).size, subset.length);
    assert.ok(subset.every(name => paths.has(name)));
  });
  task('files --sort path --limit 20', ['exec', '--', 'files', '--sort', 'path', '--limit', '20', ...files],
    text => assert.equal(text, names.slice(0, 20).join('\n') + '\n'));
  task('cat', ['exec', '--', 'cat', 'sample.rs'], text => assert.equal(text, code));
  task('outline --symbols', ['exec', '--', 'outline', '--symbols', 'sample.rs'],
    text => assert.equal(text, declarations.join('\n') + '\n'));
  task('files --quiet', ['exec', '--', 'files', '--quiet', ...files], text => assert.equal(text, ''));
  assert.equal(call(exe, ['exec', '--', 'files', '--quiet', '--ext', 'absent', 'src'], 1).bytes, 0);
  task('slice', ['exec', '--', 'slice', ...ranges], checkSlice);
  task('slice --batch', ['exec', '--', 'slice', '--batch', ...ranges], checkSlice);
  if (prior) {
    // Force the same built-in implementation family even on Windows.
    const args = ['--components', empty, 'exec', '--allow-fallback', '--json', '--', 'slice', ...ranges];
    const check = text => {
      const receipt = JSON.parse(text);
      assert.equal(receipt.backend, 'builtin');
      assert.equal(receipt.captureComplete, true);
      assert.equal(receipt.stdoutTruncated, false);
      checkSlice(receipt.stdoutText);
    };
    task('builtin slice (prior, JSON)', args, check, prior);
    task('builtin slice (current, JSON)', args, check);
  }
  for (let i = 0; i <= rounds; i++) {
    for (const task of i % 2 ? tasks.toReversed() : tasks) {
      const result = call(task.binary, task.args);
      task.check(result.text);
      task.bytes ??= result.bytes;
      assert.equal(result.bytes, task.bytes);
      if (i) task.times.push(result.ms);
    }
  }
  console.log(JSON.stringify({
    platform, rounds, node: process.version,
    initializeBytes: { full: full.bytes, agent: small.bytes },
    results: tasks.map(({ name, times, bytes }) => ({
      name, bytes, p50Ms: Number(times.sort((a, b) => a - b)[Math.floor(rounds / 2)].toFixed(2)),
    })),
  }, null, 2));
} finally {
  fs.rmSync(root, { recursive: true, force: true });
}
