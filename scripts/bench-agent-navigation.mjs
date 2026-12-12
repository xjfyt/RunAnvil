// Manual, synthetic two-tool Codex experiment. Only --live invokes a model.
// The private stdio fixture accepts no shell, argv, user files or configurable roots.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash, randomBytes } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { createInterface } from 'node:readline';
import { parseArgs } from 'node:util';
import { pathToFileURL } from 'node:url';

const arms = ['source', 'outline', 'resident'];
const server = 'navigation_test';
const annotations = { readOnlyHint: true, destructiveHint: false, idempotentHint: false, openWorldHint: false };
const tools = [
  { name: 'list_index', annotations, description: 'Read the generated index in source order.',
    inputSchema: { type: 'object', properties: {}, additionalProperties: false } },
  { name: 'read_rule', annotations, description: 'Read the separate rule for one function name from list_index.',
    inputSchema: { type: 'object', properties: { name: { type: 'string' } },
      required: ['name'], additionalProperties: false } },
];
const hash = s => createHash('sha256').update(s).digest('hex');
const usage = 'node scripts/bench-agent-navigation.mjs <extracted executable> --smoke | --live --model <id> [--reverse]';

export function sample(seed) {
  assert.match(seed, /^[a-f0-9]{24}$/);
  const names = Array.from({ length: 40 }, (_, i) => 'score_' + hash(seed + ':' + i).slice(0, 10));
  const rules = names.map(name => hash(seed + ':rule:' + name).slice(0, 16));
  const source = names.map((name, i) => ['def ' + name + '(values):', '    total = 0',
    '    for value in values:', '        if value >= ' + (10 + i) + ':',
    '            total += (value * ' + (31 + i) + ') % 97', '    return total', '',
  ].join('\n')).join('\n');
  const outline = source.split('\n').map((line, i) =>
    line.startsWith('def ') ? 'index.py:' + (i + 1) + ': ' + line + '\n' : '').join('');
  const table = names.map((name, i) => name + ' = "' + rules[i] + '"\n').join('');
  const target = 8 + (parseInt(seed.slice(0, 6), 16) % 24);
  return { names, rules, source, outline, table, target };
}

function request(id, method, params) {
  return { jsonrpc: '2.0', id, method, params };
}

function checkRoot(dir) {
  assert.equal(fs.realpathSync(dir), dir);
  assert.equal(path.dirname(dir), fs.realpathSync(os.tmpdir()));
  assert.match(path.basename(dir), /^ra-navigation-[a-zA-Z0-9]{6}$/);
}

// The caller owns all files. A client can terminate its MCP child before the
// child's finally block runs, including after successful tool calls.
function cleanup(dir) {
  checkRoot(dir);
  fs.rmSync(dir, { recursive: true, maxRetries: 5, retryDelay: 100 });
}

const temp = () => fs.mkdtempSync(path.join(fs.realpathSync(os.tmpdir()), 'ra-navigation-'));

async function serve(exe, arm, seed, owner) {
  assert.ok(arms.includes(arm) && path.isAbsolute(exe));
  const data = sample(seed);
  checkRoot(owner);
  const root = fs.mkdtempSync(path.join(owner, 'fixture-'));
  let client;
  let step = 0;
  async function read(argv) {
    if (arm === 'resident') {
      if (!client) {
        const url = pathToFileURL(path.join(path.dirname(exe), 'clients/node/runanvil.mjs'));
        const { openRunAnvil } = await import(url);
        client = await openRunAnvil({ executable: exe, root, agent: true, concurrency: 1 });
      }
      const result = await client.execute({ argv, timeoutMs: 10000 });
      assert.equal(result.termination, 'exited');
      assert.ok(result.captureComplete && !result.stdoutTruncated && !result.stderrTruncated);
      assert.equal(result.exitCode, 0);
      assert.equal(result.stderr, '');
      return result.stdout;
    }
    const result = spawnSync(exe, ['--root', root, 'exec', '--timeout-ms', '10000', '--', ...argv],
      { cwd: root, windowsHide: true, encoding: 'utf8', timeout: 15000, maxBuffer: 65536 });
    assert.equal(result.status, 0);
    assert.equal(result.stderr, '');
    return result.stdout;
  }
  async function call({ name, arguments: args = {} }) {
    let text;
    if (step === 0 && name === 'list_index') {
      assert.deepEqual(args, {});
      text = await read(arm === 'source' ? ['cat', 'index.py'] : ['outline', '--symbols', 'index.py']);
      assert.equal(text, arm === 'source' ? data.source : data.outline);
    } else if (step === 1 && name === 'read_rule') {
      const number = data.names.indexOf(args.name);
      assert.ok(number >= 0);
      assert.deepEqual(args, { name: data.names[number] });
      text = await read(['slice', '--batch', '-C', '0', 'rules.py:' + (number + 1)]);
      assert.ok(text.includes(data.names[number] + ' = "' + data.rules[number] + '"'));
    } else throw Error('out of order');
    step++;
    if (step === 2 && client) {
      const closed = await client.close();
      assert.deepEqual(closed, { code: 0, signal: null, forced: false });
      client = undefined;
    }
    return { content: [{ type: 'text', text }] };
  }
  try {
    fs.writeFileSync(path.join(root, 'index.py'), data.source, { flag: 'wx' });
    fs.writeFileSync(path.join(root, 'rules.py'), data.table, { flag: 'wx' });
    for await (const line of createInterface({ input: process.stdin, crlfDelay: Infinity })) {
      const { id, method, params } = JSON.parse(line);
      if (id === undefined) continue;
      const reply = { jsonrpc: '2.0', id };
      try {
        switch (method) {
          case 'initialize':
            reply.result = { protocolVersion: params.protocolVersion, capabilities: { tools: {} },
              serverInfo: { name: server, version: '1.0.0' } };
            break;
          case 'tools/list': reply.result = { tools }; break;
          case 'tools/call': reply.result = await call(params); break;
          case 'ping': reply.result = {}; break;
          default: reply.error = { code: -32601, message: 'Method not found' };
        }
      } catch {
        step = -1;
        reply.error = { code: -32602, message: 'Invalid test call or unavailable fixture' };
      }
      process.stdout.write(JSON.stringify(reply) + '\n');
    }
  } finally {
    if (client) await client.close();
  }
}

function serverArgs(exe, arm, seed, owner) {
  return [import.meta.filename, '--fixture', exe, arm, seed, owner];
}

function smoke(exe, arm, seed) {
  const data = sample(seed);
  const input = [
    request(1, 'initialize', { protocolVersion: '2025-06-18' }), request(2, 'tools/list', {}),
    request(3, 'tools/call', { name: 'list_index', arguments: {} }),
    request(4, 'tools/call', { name: 'read_rule', arguments: { name: data.names[data.target] } }),
    request(5, 'tools/call', { name: 'read_rule', arguments: { name: '../outside' } }),
  ].map(o => JSON.stringify(o) + '\n').join('');
  const owner = temp();
  let probe;
  try {
    probe = spawnSync(process.execPath, serverArgs(exe, arm, seed, owner),
      { windowsHide: true, timeout: 30000, input, encoding: 'utf8' });
  } finally { cleanup(owner); }
  assert.equal(probe.status, 0);
  const rows = probe.stdout.trim().split('\n').map(s => JSON.parse(s));
  assert.deepEqual(rows.map(r => r.id), [1, 2, 3, 4, 5]);
  assert.deepEqual(rows[1].result.tools, tools);
  const index = rows[2].result.content[0].text;
  assert.equal(index, arm === 'source' ? data.source : data.outline);
  const rule = rows[3].result.content[0].text;
  assert.ok(rule.includes(data.rules[data.target]));
  assert.equal(rows[4].error.code, -32602);
  return [index, rule];
}

export function score(output, data, expected) {
  let started = false, done = false, answer = false;
  let calls = 0, failure, usage;
  const kinds = new Set();
  const checks = [];
  const pending = new Set(), finished = new Set();
  for (const line of output.trim().split('\n')) {
    let event;
    try { event = JSON.parse(line); } catch { failure ??= 'format'; continue; }
    const { type, item } = event;
    if (done) failure ??= 'format';
    if (type === 'thread.started' && !started) continue;
    if (type === 'turn.started' && !started) { started = true; continue; }
    if (!started) failure ??= 'format';
    if (type === 'turn.completed') {
      done = true;
      const { input_tokens: input, output_tokens: output, cached_input_tokens: cached } = event.usage ?? {};
      if (Number.isSafeInteger(input) && input > 0 && Number.isSafeInteger(output) && output > 0) {
        usage = { input, output, cached: Number.isSafeInteger(cached) && cached >= 0 && cached <= input ? cached : null };
      }
      continue;
    }
    if (!item || !['item.completed', 'item.updated', 'item.started'].includes(type)) {
      failure ??= 'format';
      continue;
    }
    if (/^[a-z_]{1,40}$/.test(item.type)) kinds.add(item.type);
    if (item.type === 'reasoning') continue;
    if (item.type === 'agent_message') {
      if (type === 'item.completed') {
        if (answer || calls !== 2 || item.text?.trim() !== data.rules[data.target]) failure ??= 'answer';
        answer = true;
      }
      continue;
    }
    if (item.type !== 'mcp_tool_call') { failure ??= 'extraTool'; continue; }
    if (typeof item.id !== 'string' || !item.id || finished.has(item.id)) failure ??= 'format';
    if (type !== 'item.completed') {
      if (type === 'item.started' && pending.has(item.id)) failure ??= 'format';
      pending.add(item.id);
      continue;
    }
    pending.delete(item.id);
    finished.add(item.id);
    const index = calls++;
    const args = index === 0 ? {} : { name: data.names[data.target] };
    const content = item.result?.content;
    const check = {
      tool: item.server === server && item.tool === tools[index]?.name,
      completed: item.status === 'completed' && !item.error && !item.result?.isError,
      arguments: JSON.stringify(item.arguments) === JSON.stringify(args),
      result: content?.length === 1 && content[0].type === 'text' && content[0].text === expected[index],
    };
    if (!check.completed) {
      const message = String(item.error?.message ?? '');
      check.diagnostic = /approval|rejected|declined/i.test(message) ? 'approval'
        : /timed? out|timeout/i.test(message) ? 'timeout'
        : /invalid test call|unavailable fixture/i.test(message) ? 'fixture'
        : /disconnect|transport|closed/i.test(message) ? 'transport' : 'other';
    }
    checks.push(check);
    if (!check.tool || !check.completed || !check.arguments || !check.result) failure ??= 'tool';
  }
  if (!done || !started || calls !== 2 || pending.size || !answer || !usage) failure ??= 'incomplete';
  return { failure: failure ?? null, calls, kinds: [...kinds], usage, checks };
}

export function live(exe, model, arm, seed, expected, invoke = spawnSync) {
  const data = sample(seed);
  const prompt = 'Use only navigation_test. Call list_index exactly once. Find the function immediately after '
    + data.names[data.target - 1] + ' in source order. Then call read_rule exactly once with that next function name. '
    + 'Do not run shell commands or use other tools. Return only the rule value without quotes or commentary.';
  const owner = temp();
  try {
    const dir = path.join(owner, 'workspace');
    fs.mkdirSync(dir);
    const config = 'mcp_servers.' + server + '={command=' + JSON.stringify(process.execPath)
      + ',args=' + JSON.stringify(serverArgs(exe, arm, seed, owner)) + ',required=true}';
    const start = performance.now();
    const result = invoke('codex', ['exec', '--ignore-user-config', '--ephemeral', '--skip-git-repo-check',
      '-s', 'read-only', '--json', '-m', model, '-c', config, '-'],
    { cwd: dir, input: prompt, windowsHide: true, timeout: 90000, encoding: 'utf8', maxBuffer: 4*1024*1024 });
    const elapsedMs = Math.round(performance.now()-start);
    const row = score(result.stdout ?? '', data, expected);
    if (result.status !== 0) row.failure = result.error?.code === 'ETIMEDOUT' ? 'timeout' : 'cliExit';
    return { arm, elapsedMs, ...row };
  } finally { cleanup(owner); }
}

function benchmark() {
  const { values, positionals } = parseArgs({ allowPositionals: true, options: {
    live: { type: 'boolean' }, smoke: { type: 'boolean' }, model: { type: 'string' }, reverse: { type: 'boolean' },
  } });
  assert.ok(positionals.length === 1 && (values.smoke === true) !== (values.live === true));
  assert.ok(values.live ? /^[a-z0-9][a-z0-9_.-]{0,79}$/i.test(values.model ?? '') : !values.model && !values.reverse);
  const exe = fs.realpathSync(positionals[0]);
  const seed = randomBytes(12).toString('hex');
  const results = [];
  const expected = arms.map(arm => smoke(exe, arm, seed));
  assert.deepEqual(expected[1], expected[2]);
  const order = [...arms.entries()];
  if (values.reverse) order.reverse();
  for (const [i, arm] of order) {
    const row = values.live ? live(exe, values.model, arm, seed, expected[i]) : { arm };
    results.push({ ...row, toolBytes: expected[i].map(text => Buffer.byteLength(text)) });
    if (row.failure) { process.exitCode = 1; break; }
  }
  console.log(JSON.stringify({ mode: values.live?'live': 'smoke', model: values.model, results }, null, 2));
}

if (import.meta.main) {
  try {
    if (process.argv[2] === '--fixture') await serve(...process.argv.slice(3));
    else benchmark();
  } catch {
    if (process.argv[2] !== '--fixture') console.error(usage);
    process.exitCode = 2;
  }
}
