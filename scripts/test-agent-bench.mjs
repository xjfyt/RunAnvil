// Offline only: inject synthetic Codex JSONL; never invoke an installed agent.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { benchmark, score } from './bench-agent.mjs';

const fakeExe = fileURLToPath(import.meta.url);
const args = [fakeExe, '--live', '--model', 'example-model'];
const sample = { anchor: 'origin', answer: 'next_score' };
const expected = 'Get-Content -LiteralPath ./sample.py';
const usage = { input_tokens: 581, cached_input_tokens: 400, output_tokens: 47 };
const encode = events => events.map(event => JSON.stringify(event)).join('\r\n') + '\r\n';
function events(command, output = 'def origin():\ndef next_score():', answer = sample.answer) {
  const item = { id: 'item_1', type: 'command_execution', command };
  return [
    { type: 'thread.started', thread_id: 'do-not-publish' },
    { type: 'turn.started' },
    { type: 'item.started', item: { ...item, status: 'in_progress' } },
    { type: 'item.completed', item: { ...item, status: 'completed', exit_code: 0, aggregated_output: output } },
    { type: 'item.completed', item: { id: 'item_2', type: 'agent_message', text: answer } },
    { type: 'turn.completed', usage: { ...usage } },
  ];
}

test('live, model, bounded count and timeout must be explicit or valid before invoking Codex', () => {
  let calls = 0;
  for (const bad of [
    [], [fakeExe], [fakeExe, '--live'], [fakeExe, '--model', 'example-model'], [fakeExe, '--live', '--model', '-m'],
    [fakeExe, '--replay', '--model', 'example-model'], [fakeExe, '--live', '--replay'],
    [...args, '--rounds', '0'], [...args, '--rounds', '4'], [...args, '--rounds', '1.1'],
    [...args, '--timeout-ms', '999'], [...args, '--timeout-ms', '180001'], [...args, '--timeout-ms', 'NaN'],
    [...args, '--live'], [...args, '--extra'], [...args, '--model', 'other'],
  ]) assert.throws(() => benchmark(bad, () => { calls++; }));
  assert.equal(calls, 0);
});

test('literal commands survive Codex shell wrapping on Windows, Linux and macOS', () => {
  const cat = 'cat ./sample.py';
  const outline = './runanvil.exe exec -- outline --symbols sample.py';
  for (const [command, wire] of [
    [expected, expected],
    [expected, '"C:\\Program Files\\PowerShell\\7\\pwsh.exe" -Command "' + expected + '"'],
    [expected, '"C:\\Users\\样本\\AppData\\Local\\Programs\\Codex\\bin\\pwsh.exe" -NoLogo -Command "' + expected + '"'],
    [outline, 'C:\\Windows\\System32\\WindowsPowerShell\\v1.0\\powershell.exe -NoProfile -Command "' + outline + '"'],
    [cat, "/usr/bin/bash -lc '" + cat + "'"],
    [cat, '/bin/zsh -c "' + cat + '"'],
  ]) {
    const result = score(encode(events(wire)), command, sample);
    assert.deepEqual(result, { failure: null, commands: 1, otherTools: 0, usage: { input: 581, output: 47, cached: 400 } });
  }
});

test('strict evidence rejects guesses, extra commands or tools, invalid output, failed or incomplete turns', () => {
  const reject = (rows, reason) => {
    const { failure } = score(encode(rows), expected, sample);
    assert.ok(failure);
    if (reason) assert.equal(failure, reason);
  };
  for (const actual of [expected + '; pwd', expected + ' | sort', expected + '\necho extra',
    'pwsh -Command "' + expected + '" extra', 'pwsh -Command "' + expected + ' && pwd"']) {
    reject(events(actual), 'command');
  }
  reject(events(expected, 'def origin():'), 'output');
  reject(events(expected, 'def next_score():\ndef origin():'));
  reject(events(expected, undefined, 'next_score.'));
  reject(events(expected, undefined, 'wrong_score'), 'answer');
  const rows = events(expected);
  reject(rows.filter(row => row.item?.type !== 'command_execution'));
  reject(rows.slice(0, -1));
  reject([...rows, ...rows]);
  const twice = rows.toSpliced(4, 0, rows[2], rows[3]);
  reject(twice);
  assert.equal(score(encode(twice), expected, sample).commands, 2);
  const retried = rows.toSpliced(3, 0, { type: 'item.completed', item: { ...rows[3].item, exit_code: 1 } });
  reject(retried);
  assert.equal(score(encode(retried), expected, sample).commands, 2);
  for (const type of ['mcp_tool_call', 'web_search', 'file_change', 'todo_list', 'unknown']) {
    reject(rows.toSpliced(4, 0, { type: 'item.completed', item: { id: 'item_3', type } }), 'extraTool');
  }
  for (const change of [{ exit_code: 1 }, { status: 'failed' }, { id: 'different' }]) {
    const copy = events(expected);
    Object.assign(copy[3].item, change);
    reject(copy);
  }
  reject(rows.toSpliced(4, 0, { type: 'error', message: 'private' }));
  assert.equal(score('not-json\n' + encode(rows), expected, sample).failure, 'format');
  reject(rows.toSpliced(5, 1, { type: 'turn.completed' }), 'missingUsage');
});

test('two isolated arms use equal source, fixed sandbox and model, alternating order and sanitized totals', () => {
  const dirs = [], samples = [], arms = [];
  const report = benchmark([...args, '--rounds', '2'], (file, argv, opts) => {
    assert.equal(file, 'codex');
    assert.deepEqual(argv.slice(0, -1), ['exec', '--ephemeral', '--skip-git-repo-check', '-s', 'read-only',
      '--ignore-user-config', '--json', '-m', 'example-model']);
    assert.equal(opts.shell, false);
    assert.equal(opts.timeout, 90_000);
    assert.deepEqual(opts.stdio, ['ignore', 'pipe', 'ignore']);
    dirs.push(opts.cwd);
    const source = fs.readFileSync(path.join(opts.cwd, 'sample.py'), 'utf8');
    samples.push(source);
    assert.ok(Buffer.byteLength(source) >= 5120 && Buffer.byteLength(source) <= 8192);
    const prompt = argv.at(-1);
    const names = Array.from(source.matchAll(/^def (\w+)\(/gm), m => m[1]);
    assert.ok(prompt.includes(names[19]) && !prompt.includes(names[20]));
    const command = prompt.split('\n')[2];
    const isOutline = command.startsWith('./runanvil');
    arms.push(isOutline);
    const binary = process.platform === 'win32' ? 'runanvil.exe' : 'runanvil';
    assert.equal(command, isOutline ? './' + binary + ' exec -- outline --symbols sample.py'
      : process.platform === 'win32' ? expected : 'cat ./sample.py');
    assert.deepEqual(fs.readdirSync(opts.cwd).sort(), isOutline ? [binary, 'sample.py'] : ['sample.py']);
    const output = isOutline ? names.map((name, i) => 'sample.py:' + i + ': def ' + name + '(values):').join('\n') : source;
    return { status: 0, stdout: encode(events(command, output, names[20])), stderr: 'private-error' };
  });
  assert.deepEqual(arms, [false, true, true, false]);
  assert.equal(new Set(dirs).size, 4);
  assert.ok(dirs.every(dir => !fs.existsSync(dir)));
  assert.equal(samples[0], samples[1]);
  assert.equal(samples[2], samples[3]);
  assert.notEqual(samples[0], samples[2]);
  for (const row of Object.values(report)) {
    assert.deepEqual(row, {
      attempts: 2, passed: 2, commands: 2, otherTools: 0,
      failures: { format: 0, command: 0, extraTool: 0, output: 0, answer: 0, missingUsage: 0, timeout: 0, cliExit: 0 },
      elapsedMs: row.elapsedMs, usageReports: 2, inputTokens: 1162, cachedInputTokens: 800,
      uncachedInputTokens: 362, outputTokens: 94, totalTokens: 1256,
    });
    assert.ok(Number.isFinite(row.elapsedMs) && row.elapsedMs >= 0);
  }
  assert.doesNotMatch(JSON.stringify(report), /score_|sample\.py|private|do-not-publish|example-model|runanvil-agent-/);
});

test('timeouts and incomplete usage stay visible, with no replay or invented zero cache hits', () => {
  let calls = 0;
  const report = benchmark([...args, '--timeout-ms', '3000'], (_, argv, opts) => {
    assert.equal(opts.timeout, 3000);
    if (++calls === 1) return { error: { code: 'ETIMEDOUT' }, status: null, stdout: null };
    const rows = events(argv.at(-1).split('\n')[2]);
    delete rows.at(-1).usage.cached_input_tokens;
    return { status: 1, stdout: encode(rows) };
  });
  assert.equal(calls, 2);
  assert.equal(report.baseline.failures.timeout, 1);
  assert.equal(report.baseline.passed, 0);
  assert.equal(report.baseline.totalTokens, null);
  assert.equal(report.outline.passed, 0);
  assert.equal(report.outline.failures.cliExit, 1);
  assert.equal(report.outline.cachedInputTokens, null);
  assert.equal(report.outline.uncachedInputTokens, null);
  assert.equal(report.outline.totalTokens, 628);
});

test('replay validates the full outline before any model request, then sends only paired stdin in empty directories', () => {
  const dirs = [], contents = [];
  let source, outline, prefix, answer;
  const report = benchmark([...args, '--replay'], (file, argv, opts) => {
    dirs.push(opts.cwd);
    if (file !== 'codex') {
      assert.equal(file, path.join(opts.cwd, process.platform === 'win32' ? 'runanvil.exe' : 'runanvil'));
      assert.deepEqual(argv, ['exec', '--', 'outline', '--symbols', 'sample.py']);
      source = fs.readFileSync(path.join(opts.cwd, 'sample.py'), 'utf8');
      outline = source.split('\n').flatMap((line, i) =>
        line.startsWith('def ') ? ['sample.py:' + (i + 1) + ': ' + line] : []).join('\n') + '\n';
      answer = Array.from(source.matchAll(/^def (\w+)\(/gm))[20][1];
      return { status: 0, stdout: outline };
    }
    assert.ok(source && outline);
    assert.deepEqual(fs.readdirSync(opts.cwd), []);
    assert.deepEqual(argv, ['exec', '--ephemeral', '--skip-git-repo-check', '-s', 'read-only',
      '--ignore-user-config', '--json', '-m', 'example-model', '-']);
    assert.deepEqual(opts.stdio, ['pipe', 'pipe', 'ignore']);
    const split = opts.input.indexOf('\n\n');
    prefix ??= opts.input.slice(0, split);
    assert.equal(opts.input.slice(0, split), prefix);
    assert.ok(!prefix.includes(answer));
    contents.push(opts.input.slice(split + 2));
    return { status: 0, stdout: encode(events('', '', answer).toSpliced(2, 2)) };
  });
  assert.equal(report.mode, 'replay');
  assert.equal(new Set(dirs).size, 3);
  assert.ok(dirs.every(dir => !fs.existsSync(dir)));
  assert.deepEqual(contents, [source, outline]);
  for (const row of [report.baseline, report.outline]) {
    assert.equal(row.commands, 0);
    assert.equal(row.passed, 1);
    assert.equal(row.totalTokens, 628);
  }
  let calls = 0;
  assert.throws(() => benchmark([...args, '--replay'], () => {
    calls++;
    return { status: 0, stdout: outline.replace('sample.py:1:', 'sample.py:2:') };
  }), /outline mismatch/);
  assert.equal(calls, 1);
});

test('replay disallows tools and requires exact answers and usage', () => {
  const rows = events(expected).toSpliced(2, 2);
  const reason = input => score(encode(input), null, sample).failure;
  assert.equal(reason(events(expected)), 'command');
  assert.equal(reason(rows.toSpliced(2, 0, { type: 'item.started', item: { type: 'mcp_tool_call' } })), 'extraTool');
  assert.equal(reason(rows.toSpliced(3, 1, { type: 'turn.completed' })), 'missingUsage');
  assert.equal(reason(events('', '', 'wrong').toSpliced(2, 2)), 'answer');
  assert.equal(score(encode(rows), expected, sample).failure !== null, true);
});
