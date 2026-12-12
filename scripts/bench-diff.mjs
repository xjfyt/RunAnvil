// Usage: node scripts/bench-diff.mjs <staged executable>
// Include the external comparator only if its locked binary is installed.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const exe = fs.realpathSync(process.argv[2]);
function invoke(cwd, args, expected) {
  const start = performance.now();
  const r = spawnSync(exe, args, { cwd, windowsHide: true, timeout: 15_000 });
  const ms = performance.now() - start;
  assert.ifError(r.error);
  assert.equal(r.status, expected, r.stderr.toString());
  assert.equal(r.stderr.length, 0, r.stderr.toString());
  return { ms, bytes: r.stdout.length, body: r.stdout.toString() };
}

function source(count, swap = false) {
  const order = Array.from({ length: 12 }, (_, i) => i);
  if (swap) [order[0], order[1]] = [order[1], order[0]];
  return order.map(i => 'def f_' + String(i).padStart(2, '0') + '(x):\n'
    + Array.from({ length: count }, (_, j) => '    x = x + ' + (100 * i + j) + '\n').join('')
    + '    return x\n\n').join('');
}
const small = source(1);
const large = source(40);
const cases = {
  operator: [small, small.replace('x + 0', 'x * 0')],
  swap: [small, source(1, true)],
  largeSwap: [large, source(40, true)],
  moveAndEdit: [large, source(40, true).replace('x + 21\n', 'x - 21\n')],
  format: [small, small.replaceAll(' = ', '=').replaceAll(' + ', '+')],
  stringSpace: ['x = "New York"\n', 'x = "NewYork"\n'],
  indentation: ['if enabled:\n    update()\nnotify()\n', 'if enabled:\n    update()\n    notify()\n'],
};
const caps = JSON.parse(invoke(process.cwd(), ['capabilities'], 0).body);
assert.equal(caps.registry.smartDiff, true);
const modes = { unified: ['diff', '-U', '1'], smart: ['diff', '--smart'] };
if (caps.registry.commands.some(c => c.name === 'omnidiff' && c.available)) {
  modes.omni = ['omnidiff'];
  modes.omniJson = ['omnidiff', '--json'];
}
const result = {
  version: caps.version, platform: caps.platform, rounds: 5,
  sha256: createHash('sha256').update(fs.readFileSync(exe)).digest('hex'), cases: {},
};
const root = fs.mkdtempSync(path.join(os.tmpdir(), 'runanvil-compare-'));
try {
  for (const [label, [before, after]] of Object.entries(cases)) {
    fs.writeFileSync(path.join(root, 'a.py'), before);
    fs.writeFileSync(path.join(root, 'b.py'), after);
    const data = result.cases[label] = {};
    const keys = Object.keys(modes);
    for (let i = 0; i <= result.rounds; i++) {
      for (const key of keys) {
        const { ms, bytes, body } = invoke(root, ['exec', '--', ...modes[key], 'a.py', 'b.py'], 1);
        const row = data[key] ??= { bytes, samplesMs: [] };
        assert.ok(bytes > 0);
        if (key === 'smart') {
          assert.equal(row.bytes, bytes);
          assert.ok(body.includes(['swap', 'largeSwap', 'moveAndEdit'].includes(label) ? 'move ' : 'change '));
        } else if (key === 'omniJson') {
          const json = JSON.parse(body);
          row.summary = json.summary;
        }
        if (i) row.samplesMs.push(Number(ms.toFixed(2)));
      }
      keys.push(keys.shift());
    }
    for (const row of Object.values(data)) row.p50Ms = row.samplesMs.toSorted((a, b) => a - b)[2];
  }
  console.log(JSON.stringify(result, null, 2));
} finally {
  for (const file of ['a.py', 'b.py']) fs.rmSync(path.join(root, file), { force: true });
  fs.rmdirSync(root);
}
