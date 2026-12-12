import { test } from 'node:test';
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { live, sample, score } from './bench-agent-navigation.mjs';

const data = sample('b3d52a2730e4d1699708f6f2');
const expected = [data.outline, data.table.split('\n')[data.target]];
function events() {
  const completed = (tool, args, text) => ({
    type: 'item.completed',
    item: { type: 'mcp_tool_call', id: tool, status: 'completed', server: 'navigation_test',
      tool, arguments: args, result: { content: [{ type: 'text', text }] } },
  });
  return [
    { type: 'turn.started' },
    completed('list_index', {}, expected[0]),
    completed('read_rule', { name: data.names[data.target] }, expected[1]),
    { type: 'item.completed', item: { type: 'agent_message', text: data.rules[data.target] } },
    { type: 'turn.completed', usage: { input_tokens: 150, cached_input_tokens: 42, output_tokens: 15 } },
  ];
}
function read(rows) {
  return score(rows.map(row => JSON.stringify(row)).join('\n'), data, expected);
}

test('two verified tool results precede the exact answer and usage', () => {
  assert.ok(!data.source.includes(data.rules[data.target]));
  const result = read(events());
  assert.equal(result.failure, null);
  assert.equal(result.calls, 2);
  assert.deepEqual(result.usage, { input: 150, output: 15, cached: 42 });
  assert.ok(!JSON.stringify(result).includes(data.names[data.target]));
});

test('a guess, unexpected tool, wrong arguments, edited content or incomplete usage cannot pass', () => {
  for (const change of [
    rows => rows.splice(1, 2),
    rows => rows.splice(2, 0, { type: 'item.completed', item: { type: 'command_execution' } }),
    rows => rows[1].item.server = 'other',
    rows => rows[1].item.id = rows[2].item.id,
    rows => rows.splice(3, 0, { type: 'item.started', item: { id: 'unanswered', type: 'mcp_tool_call' } }),
    rows => rows[2].item.arguments = { name: 'wrong' },
    rows => rows[1].item.result.content[0].text = 'truncated',
    rows => rows[2].item.status = 'failed',
    rows => rows[2].item.error = { message: 'not approved' },
    rows => rows[3].item.text = 'other',
    rows => rows[4].usage = {},
    rows => rows.pop(),
  ]) {
    const rows = events();
    change(rows);
    assert.ok(read(rows).failure);
  }
});

test('missing or ambiguous opt-in never reaches the model', () => {
  for (const args of [[], ['--live'], ['--model', 'test'], ['--live', '--smoke', '--model', 'test']]) {
    const result = spawnSync(process.execPath, ['scripts/bench-agent-navigation.mjs', 'missing', ...args],
      { windowsHide: true, encoding: 'utf8', timeout: 5000 });
    assert.equal(result.status, 2);
    assert.match(result.stderr, /--smoke/);
  }
});

test('the parent removes the fixture even if the CLI stops before the server can close', () => {
  let owner;
  const result = live(process.execPath, 'test', 'outline', 'b3d52a2730e4d1699708f6f2', expected,
    (program, args, { cwd }) => {
      assert.equal(program, 'codex');
      assert.equal(args[args.indexOf('-s') + 1], 'read-only');
      assert.ok(args.includes('--ephemeral'));
      assert.deepEqual(fs.readdirSync(cwd), []);
      owner = path.dirname(cwd);
      const fixture = fs.mkdtempSync(path.join(owner, 'fixture-'));
      fs.writeFileSync(path.join(fixture, 'index.py'), 'synthetic');
      return { status: 1, stdout: '' };
    });
  assert.equal(result.failure, 'cliExit');
  assert.ok(!fs.existsSync(owner));
});
