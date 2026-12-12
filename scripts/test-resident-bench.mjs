import assert from 'node:assert/strict';
import test from 'node:test';
import { compare, verifyReceipt } from './bench-resident.mjs';

test('smoke covers both command cycles in both modes without reporting latency', async () => {
  const commands = { cli: [], stdio: [] };
  const cases = await compare(0, async (mode, tasks) => {
    commands[mode].push(...tasks.map(task => task.argv[0]));
    return { total: 20 };
  });
  assert.deepEqual(commands.cli, commands.stdio);
  assert.deepEqual(commands.cli.sort(), ['diff', 'files', 'outline', 'ripgrep', 'slice']);
  assert.ok(cases.every(row => !row.samplesMs && !row.p50Ms));
});

test('pairs are serial, rotate case position, exclude warmup and alternate order', async () => {
  const visits = new Map(), calls = [];
  const durations = [999, 80, 20, 30, 40, 60, 70, 10, 50];
  let running = false;
  const cases = await compare(8, async (mode, tasks) => {
    assert.equal(running, false);
    running = true;
    const key = mode + '-' + tasks.length + '-' + tasks[0].argv[0];
    const visit = visits.get(key) ?? 0;
    visits.set(key, visit + 1);
    calls.push({ mode, tasks });
    await Promise.resolve();
    running = false;
    const commands = durations[visit];
    return mode === 'cli' ? { commands, total: commands }
      : { openHandshake: 5, commands, close: 1, total: commands + 6 };
  });
  assert.equal(calls.length, 9 * 8 * 2);
  for (let i = 0; i < calls.length; i += 2) {
    assert.notEqual(calls[i].mode, calls[i + 1].mode);
    assert.deepEqual(calls[i].tasks, calls[i + 1].tasks);
  }
  const first = calls.filter((_, i) => i % 16 === 0);
  assert.equal(new Set(first.map(({ tasks }) => tasks.length + '-' + tasks[0].argv[0])).size, 8);
  for (const workload of ['navigation', 'search']) {
    assert.deepEqual(cases.filter(row => row.workload === workload).map(row => row.count), [1, 2, 4, 8]);
  }
  for (const row of cases) {
    assert.equal(row.samplesMs.length, 8);
    assert.deepEqual(row.samplesMs.map(s => s.cli.total), durations.slice(1));
    assert.equal(row.samplesMs.filter(s => s.first === 'stdio').length, 4);
    assert.ok(row.samplesMs.every((s, i, all) => !i || s.first !== all[i - 1].first));
    assert.deepEqual(row.p50Ms, {
      cli: { commands: 45, total: 45 },
      stdio: { openHandshake: 5, commands: 45, close: 1, total: 51 },
    });
  }
});

test('odd rounds use the middle observation and a failed sample aborts the comparison', async () => {
  let calls = 0;
  const rows = await compare(7, async () => ({ total: [0, 19, 21, 8, 7, 9, 11, 64][Math.floor(calls++ / 16)] }));
  assert.ok(rows.every(row => row.p50Ms.stdio.total === 11));
  await assert.rejects(compare(7, async () => { throw new Error('receipt mismatch'); }), /receipt mismatch/);
});

test('nonzero diff status is required and incomplete or changed results fail', () => {
  const task = { argv: ['diff', '--smart', 'a', 'b'], backend: 'builtin', stdout: 'a\n', exit: 1, meaning: 'different' };
  const receipt = {
    exitCode: 1, exitCodeScope: 'process', exitMeaning: 'different', backend: 'builtin', termination: 'exited',
    stdoutText: 'a\n', stdoutBase64: 'YQo=', stderrText: '', stderrBase64: '',
    captureComplete: true, stdoutTruncated: false, stderrTruncated: false,
  };
  verifyReceipt(receipt, task);
  for (const [key, value] of Object.entries(receipt)) {
    const wrong = typeof value === 'boolean' ? !value : null;
    assert.throws(() => verifyReceipt({ ...receipt, [key]: wrong }, task), new RegExp(key));
  }
  assert.throws(() => verifyReceipt(receipt, { ...task, filesHasMore: true }), /filesHasMore/);
  assert.throws(() => verifyReceipt({ ...receipt, fallback: {} }, task), /fallback/);
});
