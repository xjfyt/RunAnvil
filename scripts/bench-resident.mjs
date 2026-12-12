// node scripts/bench-resident.mjs <extracted runanvil> [--smoke | --rounds 7..31]
// Compare complete serial tasks. Each stdio sample owns one fresh session.
import assert from 'node:assert/strict';
import { execFile } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { pathToFileURL } from 'node:url';
import { parseArgs, promisify } from 'node:util';

const runFile = promisify(execFile);
const source = 'def score(items):\n    return len(items)\n\ndef ready(items):\n    return score(items) > 0\n';
const files = {
  'src/after.py': source,
  'src/before.py': source.replace('> 0', '> 1'),
  'src/helpers.py': '# helper\n',
  'worker.log': 'info worker processed an owned input\n'.repeat(10_000) + 'ERROR matched benchmark 中文\n',
};
const workloads = {
  navigation: [
    { argv: ['files', '--no-ignore', '--max-depth', '1', '--sort', 'path', '--ext', 'py', '--limit', '2', 'src'],
      backend: 'ripgrep', stdout: 'src/after.py\nsrc/before.py\n', filesHasMore: true },
    { argv: ['outline', '--symbols', '--limit', '20', 'src/after.py'], backend: 'builtin',
      stdout: 'src/after.py:1: def score(items):\nsrc/after.py:4: def ready(items):\n' },
    { argv: ['slice', '--batch', '-C', '0', 'src/after.py:4-5', 'src/after.py:1'], backend: 'builtin',
      stdout: '==> src/after.py:4-5 (of 5) <==\n4: def ready(items):\n5:     return score(items) > 0\n\n'
        + '==> src/after.py:1-1 (of 5) <==\n1: def score(items):\n' },
    { argv: ['diff', '--smart', 'src/before.py', 'src/after.py'], backend: 'builtin',
      stdout: 'change 5:27 "1" -> 5:27 "0"\n', exit: 1, meaning: 'different' },
  ],
  search: [
    { argv: ['ripgrep', '--no-config', '-n', '-F', '--', 'ERROR matched benchmark', 'worker.log'],
      backend: 'ripgrep', stdout: '10001:ERROR matched benchmark 中文\n' },
  ],
};

export function verifyReceipt(result, task) {
  const expected = {
    exitCode: task.exit ?? 0, exitCodeScope: 'process', termination: 'exited', backend: task.backend,
    stdoutTruncated: false, stderrTruncated: false, captureComplete: true,
    stdoutText: task.stdout, stdoutBase64: Buffer.from(task.stdout).toString('base64'),
    stderrText: '', stderrBase64: '', filesHasMore: task.filesHasMore, exitMeaning: task.meaning,
    fallback: undefined,
  };
  for (const [key, value] of Object.entries(expected)) {
    assert.equal(result[key], value, task.argv.join(' ') + ' ' + key);
  }
}

async function cli(executable, root, argv) {
  const args = ['--root', root, 'exec', '--timeout-ms', '10000', '--json', '--', ...argv];
  const { stdout, stderr, code = 0 } = await runFile(executable, args, {
    cwd: root, windowsHide: true, timeout: 15_000, encoding: 'utf8',
  }).catch(error => {
    if (error.code === 1 && !error.killed && !error.signal) return error; // diff
    throw error;
  });
  assert.equal(stderr, '');
  const result = JSON.parse(stdout);
  assert.equal(code, result.exitCode);
  return result;
}

const ms = value => Number(value.toFixed(3));

async function measure(mode, tasks, { openRunAnvil, executable, root, versions }) {
  const receipts = [];
  const start = performance.now();
  const client = mode === 'stdio'
    ? await openRunAnvil({ executable, root, agent: true, concurrency: 1, maxQueue: 0 })
    : undefined;
  const ready = client ? performance.now() : start;
  let done, closed;
  try {
    for (const { argv } of tasks) {
      receipts.push(client
        ? await client.execute({ argv, timeoutMs: 10_000, outputFormat: 'full' })
        : await cli(executable, root, argv));
    }
    done = performance.now();
  } finally {
    if (client) closed = await client.close();
  }
  const end = client ? performance.now() : done;
  if (client) {
    assert.deepEqual(closed, { code: 0, signal: null, forced: false });
    versions.add(client.serverInfo.version);
    assert.ok(Array.isArray(client.capabilities.runtime.examples), 'expected the agent handshake');
  }
  tasks.forEach((task, index) => verifyReceipt(receipts[index], task));
  return {
    total: ms(end - start), commands: ms(done - ready),
    ...(client && { openHandshake: ms(ready - start), close: ms(end - done) }),
  };
}

function medians(samples, mode) {
  return Object.fromEntries(Object.keys(samples[0][mode]).map(key => {
    const sorted = samples.map(row => row[mode][key]).sort((a, b) => a - b);
    const middle = Math.floor(sorted.length / 2);
    return [key, sorted.length % 2 ? sorted[middle] : ms((sorted[middle - 1] + sorted[middle]) / 2)];
  }));
}

export async function compare(rounds, run) {
  // Zero means correctness smoke only. Every command runs once per mode.
  const cases = [1, 2, 4, 8].flatMap(count => Object.entries(workloads)
    .filter(([, cycle]) => rounds || count === cycle.length)
    .map(([workload, cycle]) => ({
      workload, count, samplesMs: [], tasks: Array.from({ length: count }, (_, i) => cycle[i % cycle.length]),
    })));
  // Round 0 warms each pair. Rotate cases and alternate which mode goes first
  // for each pair independently of its position in the round.
  for (let round = 0; round <= rounds; round++) {
    for (let step = 0; step < cases.length; step++) {
      const index = (step + round) % cases.length;
      const { tasks, samplesMs } = cases[index];
      const order = (index + round) % 2 ? ['stdio', 'cli'] : ['cli', 'stdio'];
      const sample = { first: order[0] };
      for (const mode of order) sample[mode] = await run(mode, tasks);
      if (round) samplesMs.push(sample);
    }
  }
  return cases.map(({ workload, count, samplesMs }) => ({
    workload, count,
    ...(rounds && { p50Ms: { cli: medians(samplesMs, 'cli'), stdio: medians(samplesMs, 'stdio') }, samplesMs }),
  }));
}

async function main() {
  const { values, positionals } = parseArgs({ allowPositionals: true,
    options: { smoke: { type: 'boolean' }, rounds: { type: 'string' } } });
  if (positionals.length !== 1 || (values.smoke && values.rounds !== undefined)
      || (values.rounds !== undefined && !/^(?:[7-9]|[12]\d|3[01])$/.test(values.rounds))) {
    throw new Error('Usage: node scripts/bench-resident.mjs <runanvil> [--smoke | --rounds 7..31]');
  }
  const rounds = values.smoke ? 0 : Number(values.rounds ?? 8);
  const executable = fs.realpathSync(positionals[0]);
  const base = path.dirname(executable);
  const modulePath = path.join(base, 'clients/node/runanvil.mjs');
  const { openRunAnvil } = await import(pathToFileURL(modulePath));
  const digest = file => createHash('sha256').update(fs.readFileSync(file)).digest('hex');
  const root = fs.mkdtempSync(path.join(fs.realpathSync(os.tmpdir()), 'runanvil resident '));
  const versions = new Set();
  try {
    fs.mkdirSync(path.join(root, 'src'));
    for (const [name, content] of Object.entries(files)) {
      fs.writeFileSync(path.join(root, name), content, { flag: 'wx' });
    }
    const cases = await compare(rounds, (mode, tasks) =>
      measure(mode, tasks, { openRunAnvil, executable, root, versions }));
    assert.equal(versions.size, 1);
    console.log(JSON.stringify({
      mode: rounds ? 'benchmark' : 'smoke', rounds, warmupsPerCase: rounds ? 1 : 0,
      runtime: [...versions][0], sha256: digest(executable), clientSha256: digest(modulePath),
      manifestSha256: digest(path.join(base, 'components/manifest.json')),
      platform: process.platform, arch: process.arch, os: os.release(), node: process.version,
      logBytes: Buffer.byteLength(files['worker.log']),
      scope: 'Serial full receipts. CLI commands include a new process per call. Each stdio total includes open, agent handshake, commands and close. Medians are independent.',
      cycles: Object.fromEntries(Object.entries(workloads).map(([k, cycle]) => [k, cycle.map(t => t.argv)])),
      cases,
    }, null, 2));
  } finally {
    for (const name of Object.keys(files)) fs.rmSync(path.join(root, name), { force: true });
    fs.rmdirSync(path.join(root, 'src'));
    fs.rmdirSync(root);
  }
}

if (import.meta.main) await main();
