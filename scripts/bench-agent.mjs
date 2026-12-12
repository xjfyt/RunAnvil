// Manual only. This invokes the installed Codex CLI and can consume paid quota.
// node scripts/bench-agent.mjs <runanvil> --model <id> --live [--replay] [--rounds 1] [--timeout-ms 90000]
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { parseArgs } from 'node:util';

const help = 'Usage: node scripts/bench-agent.mjs <runanvil> --model <id> --live [--replay] [--rounds 1..3] [--timeout-ms 1000..180000]';
const windows = process.platform === 'win32';
const binary = windows ? 'runanvil.exe' : 'runanvil';
const baseline = windows ? 'Get-Content -LiteralPath ./sample.py' : 'cat ./sample.py';
const outline = './' + binary + ' exec -- outline --symbols sample.py';

function options(args) {
  const { values, positionals, tokens } = parseArgs({
    args, tokens: true, allowPositionals: true,
    options: {
      model: { type: 'string' }, live: { type: 'boolean' }, replay: { type: 'boolean' },
      rounds: { type: 'string', default: '1' }, 'timeout-ms': { type: 'string', default: '90000' },
    },
  });
  const flags = tokens.filter(t => t.kind === 'option').map(t => t.name);
  const timeout = Number(values['timeout-ms']);
  if (!values.live || !values.model || !/^[a-z0-9][a-z0-9_.-]{0,79}$/i.test(values.model)
    || positionals.length !== 1 || new Set(flags).size !== flags.length
    || !/^[1-3]$/.test(values.rounds) || !/^\d+$/.test(values['timeout-ms'])
    || timeout < 1000 || timeout > 180000) throw new Error(help);
  const exe = fs.realpathSync(positionals[0]);
  if (!fs.statSync(exe).isFile()) throw new Error(help);
  return { exe, model: values.model, rounds: Number(values.rounds), timeout, replay: values.replay === true };
}

// Each pair has identical input. Names do not reveal their source order.
function fixture(round) {
  const names = Array.from({ length: 40 }, (_, i) =>
    'score_' + createHash('sha256').update('outline-' + round + '-' + i).digest('hex').slice(0, 10));
  const source = names.map((name, i) => [
    'def ' + name + '(values):',
    '    total = 0',
    '    for value in values:',
    '        if value >= ' + (10 + i) + ':',
    '            total += (value * ' + (31 + i) + ') % 97',
    '    return total',
    '',
  ].join('\n')).join('\n');
  return { source, anchor: names[19], answer: names[20] };
}

function prompt(anchor, command, content) {
  const question = 'In sample.py, which top-level Python function is defined immediately after ' + anchor + '?';
  if (command === null) return [
    question,
    'Use only the supplied content. Do not use tools or execute commands.',
    'Return only the function name without punctuation or commentary.',
    '', content,
  ].join('\n');
  return [
    question,
    'Use the shell exactly once. Execute this literal command, with no changes:',
    command,
    'Use no other tools or commands. Return only the function name without punctuation or commentary.',
  ].join('\n');
}

// Codex can report either the command itself or a shell with one literal command.
// Reject compound commands, redirects, unrecognized flags and trailing arguments.
function matchesCommand(actual, expected) {
  if (actual === expected) return true;
  if (typeof actual !== 'string' || /[\r\n]/.test(actual)) return false;
  const posix = actual.match(/^(?:\/(?:usr\/)?(?:local\/)?bin\/)?(?:bash|sh|zsh) +-l?c +(.+)$/);
  const ps = actual.match(/^(.+?)(?: +-(?:NoProfile|NonInteractive|NoLogo))* +-(?:Command|c) +(.+)$/i);
  if (!posix && !ps) return false;
  if (!posix) {
    // Codex can bundle pwsh under a versioned installation directory.
    const exe = ps[1].replace(/^(["'])(.*)\1$/, '$2');
    if (!/^(?:[a-z]:[\\/](?:[\p{L}\p{N}_ .()~-]+[\\/])*)?(?:pwsh|powershell)(?:\.exe)?$/iu.test(exe)) return false;
  }
  const arg = posix ? posix[1] : ps[2];
  return arg === expected || arg === '"' + expected + '"' || arg === "'" + expected + "'";
}

function counters(usage) {
  const { input_tokens: input, cached_input_tokens: cached, output_tokens: output } = usage ?? {};
  const valid = n => Number.isSafeInteger(n) && n >= 0;
  if (!valid(input) || !valid(output) || input + output === 0) return null;
  return { input, output, cached: valid(cached) && cached <= input ? cached : null };
}

// Only a complete, single-turn transcript can prove a successful measurement.
// Raw JSONL, messages, paths and stderr are never returned in the report.
export function score(output, command, { anchor, answer }) {
  const replay = command === null;
  let failure = null, started = false, finished = false;
  let commandId, completed = false, commands = 0, otherTools = 0, replies = 0, usage = null;
  for (const line of output.split('\n')) {
    if (!line.trim()) continue;
    let event;
    try { event = JSON.parse(line); } catch { failure ??= 'format'; continue; }
    if (finished) failure ??= 'format';
    if (event?.type === 'thread.started' && !started) continue;
    if (event?.type === 'turn.started' && !started) { started = true; continue; }
    if (!started) failure ??= 'format';
    if (event?.type === 'turn.completed') {
      usage = finished ? null : counters(event.usage);
      finished = true;
      continue;
    }
    if (!['item.started', 'item.updated', 'item.completed'].includes(event?.type) || !event.item) {
      failure ??= 'format';
      continue;
    }
    const item = event.item;
    const done = event.type === 'item.completed';
    if (item.type === 'reasoning') continue;
    if (item.type === 'agent_message') {
      if (done) {
        replies++;
        if ((!replay && !completed) || typeof item.text !== 'string' || item.text.trim() !== answer) failure ??= 'answer';
      }
      continue;
    }
    if (item.type !== 'command_execution') {
      if (done) otherTools++;
      failure ??= 'extraTool';
      continue;
    }
    if (replay || typeof item.id !== 'string' || !item.id || !matchesCommand(item.command, command)) failure ??= 'command';
    if (commandId === undefined || commandId !== item.id || event.type === 'item.started') {
      commands++;
      commandId = item.id;
    }
    if (done) {
      commandId = undefined;
      const text = item.aggregated_output;
      const first = typeof text === 'string' ? text.indexOf('def ' + anchor + '(') : -1;
      completed = item.status === 'completed' && item.exit_code === 0 && first >= 0
        && text.indexOf('def ' + answer + '(', first + 1) > first;
      if (!completed) failure ??= 'output';
    }
  }
  if (!started || !finished) failure ??= 'format';
  if (commands !== (replay ? 0 : 1)) failure ??= 'command';
  if (!replay && !completed) failure ??= 'output';
  if (replies !== 1) failure ??= 'answer';
  if (!usage) failure ??= 'missingUsage';
  return { failure, commands, otherTools, usage };
}

function workspace(config, sample, command, run) {
  const dir = fs.mkdtempSync(path.join(fs.realpathSync(os.tmpdir()), 'runanvil-agent-'));
  try {
    if (command !== null) fs.writeFileSync(path.join(dir, 'sample.py'), sample.source, { flag: 'wx' });
    if (command === outline) fs.copyFileSync(config.exe, path.join(dir, binary), fs.constants.COPYFILE_EXCL);
    return run(dir);
  } finally {
    if (command !== null) fs.rmSync(path.join(dir, 'sample.py'), { force: true });
    if (command === outline) fs.rmSync(path.join(dir, binary), { force: true });
    fs.rmdirSync(dir);
  }
}

// Validate all line numbers and declarations before sending either prompt.
// The model runs in a separate empty directory and receives only one representation.
function replayInputs(config, sample, invoke) {
  return workspace(config, sample, outline, dir => {
    const result = invoke(path.join(dir, binary), ['exec', '--', 'outline', '--symbols', 'sample.py'], {
      cwd: dir, windowsHide: true, shell: false, stdio: ['ignore', 'pipe', 'ignore'],
      encoding: 'utf8', maxBuffer: 64 * 1024, timeout: Math.min(config.timeout, 10_000), killSignal: 'SIGKILL',
    });
    const expected = sample.source.split('\n').map((line, i) =>
      line.startsWith('def ') ? 'sample.py:' + (i + 1) + ': ' + line + '\n' : '').join('');
    if (result.error || result.status !== 0 || result.stdout !== expected) throw new Error('outline mismatch');
    return { baseline: sample.source, outline: result.stdout };
  });
}

function trial(config, sample, command, invoke, content) {
  return workspace(config, sample, command, dir => {
    const question = prompt(sample.anchor, command, content);
    const args = ['exec', '--ephemeral', '--skip-git-repo-check', '-s', 'read-only',
      '--ignore-user-config', '--json', '-m', config.model, config.replay ? '-' : question];
    const start = performance.now();
    const child = invoke('codex', args, {
      cwd: dir, windowsHide: true, shell: false, stdio: [config.replay ? 'pipe' : 'ignore', 'pipe', 'ignore'],
      input: config.replay ? question : undefined,
      encoding: 'utf8', maxBuffer: 1024 * 1024, timeout: config.timeout, killSignal: 'SIGKILL',
    });
    const elapsedMs = performance.now() - start;
    const result = score(child.stdout ?? '', command, sample);
    if (child.error?.code === 'ETIMEDOUT') result.failure = 'timeout';
    else if (child.error || child.status !== 0) result.failure = 'cliExit';
    return { ...result, elapsedMs };
  });
}

function summarize(rows) {
  const sum = fn => rows.reduce((total, row) => total + Number(fn(row)), 0);
  const tokens = name => rows.every(row => row.usage?.[name] != null) ? sum(row => row.usage[name]) : null;
  const input = tokens('input'), cached = tokens('cached'), output = tokens('output');
  const failures = { format: 0, command: 0, extraTool: 0, output: 0, answer: 0, missingUsage: 0, timeout: 0, cliExit: 0 };
  for (const row of rows) if (row.failure) failures[row.failure]++;
  return {
    attempts: rows.length, passed: sum(r => r.failure === null), commands: sum(r => r.commands),
    otherTools: sum(r => r.otherTools), failures,
    elapsedMs: Math.round(sum(r => r.elapsedMs)), usageReports: sum(r => r.usage !== null),
    inputTokens: input, cachedInputTokens: cached, uncachedInputTokens: cached === null ? null : input - cached,
    outputTokens: output, totalTokens: input === null ? null : input + output,
  };
}

export function benchmark(args, invoke = spawnSync) {
  const config = options(args);
  const groups = { baseline: [], outline: [] };
  for (let i = 0; i < config.rounds; i++) {
    const sample = fixture(i);
    const inputs = config.replay ? replayInputs(config, sample, invoke) : null;
    const arms = [['baseline', baseline], ['outline', outline]];
    for (const [name, command] of i % 2 ? arms.reverse() : arms) {
      groups[name].push(trial(config, sample, inputs ? null : command, invoke, inputs?.[name]));
    }
  }
  return { ...(config.replay ? { mode: 'replay' } : {}),
    baseline: summarize(groups.baseline), outline: summarize(groups.outline) };
}

if (import.meta.main) {
  try {
    const report = benchmark(process.argv.slice(2));
    console.log(JSON.stringify(report, null, 2));
    if ([report.baseline, report.outline].some(group => group.attempts !== group.passed)) process.exitCode = 1;
  } catch {
    console.error(help);
    process.exitCode = 2;
  }
}
