// Exercise only the extracted distribution, including a real Node client session.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import { pathToFileURL } from 'node:url';

const exe = fs.realpathSync(process.argv[2]);
const windows = process.platform === 'win32';
const base = path.dirname(exe);
const { openRunAnvil } = await import(pathToFileURL(path.join(base, 'clients/node/runanvil.mjs')));
const root = fs.mkdtempSync(path.join(fs.realpathSync(os.tmpdir()), 'runanvil workspace '));
const fixture = {
  '.gitignore': 'omitted.rs\n',
  'omitted.rs': 'skip\n',
  '.secret.rs': 'hidden\n',
  '.git/ignore.rs': 'metadata\n',
  'before.txt': 'one\ntwo\nthree\n',
  'after.txt': 'one\nother\nthree\n',
  'events.log': 'ok\n'.repeat(100) + 'fatal error\n',
  'a.rs': 'fn main() {}\n',
  'src/other.md': '## Heading\n',
  'src/中文 文件.rs': 'fn f() {}\n',
};
let count = 0;

function invoke(args, status = 0) {
  const out = spawnSync(exe, ['--root', root, ...args], {
    cwd: root, windowsHide: true, timeout: 20000, encoding: 'utf8',
  });
  assert.ifError(out.error);
  assert.equal(out.status, status, args.join(' ') + ' ' + out.stderr);
  count++;
  return out;
}

function execute(argv, status = 0, opts = []) {
  const out = invoke([...opts, '--json', '--', ...argv], status);
  const receipt = JSON.parse(out.stdout);
  assert.equal(receipt.termination, 'exited');
  assert.equal(receipt.exitCode, status);
  assert.equal(receipt.captureComplete, true);
  assert.equal(receipt.stdoutTruncated, false);
  return receipt;
}
const run = (argv, status = 0) => execute(argv, status, ['exec']);
const fallback = ['exec', '--allow-fallback'];
const comparison = ['omnidiff', 'before.txt', 'after.txt'];
const routes = { requested: 'omnidiff', selected: 'diff', reason: 'component_unavailable' };

try {
  for (const [name, text] of Object.entries(fixture)) {
    const file = path.join(root, name);
    fs.mkdirSync(path.dirname(file), { recursive: true });
    fs.writeFileSync(file, text);
  }
  const files = (...args) => {
    const receipt = run(['files', '--sort', 'path', ...args]);
    assert.equal(receipt.backend, 'ripgrep');
    return receipt.stdoutText;
  };
  assert.equal(files('--ext', 'rs'), 'a.rs\nsrc/中文 文件.rs\n');
  assert.equal(files('--glob', '*.rs', '--exclude', 'src/**'), 'a.rs\n');
  assert.equal(files('--ext', '.rs', '--max-depth', '1', '--null'), 'a.rs\0');
  assert.equal(files('--ext', 'rs', '--hidden'), '.secret.rs\na.rs\nsrc/中文 文件.rs\n');
  assert.equal(files('--no-ignore', '--ext', 'rs', '--reverse'), 'src/中文 文件.rs\nomitted.rs\na.rs\n');
  assert.equal(files('--glob', '*.md', '--ext', 'rs', '--', 'src'), 'src/other.md\nsrc/中文 文件.rs\n');
  assert.equal(run(['files', '--ext', 'absent'], 1).exitMeaning, 'noMatch');
  for (const args of [['--', '..'], ['--ext', 'a/b'], ['--pre', 'anything']]) {
    invoke(['exec', '--', 'files', ...args], 125);
  }

  const limitedFiles = ['files', '--ext', 'rs', '--sort', 'path', '--limit'];
  const unordered = run(['files', '--ext', 'rs', '--limit', '1']);
  assert.ok(['a.rs\n', 'src/中文 文件.rs\n'].includes(unordered.stdoutText));
  assert.equal(unordered.filesHasMore, true);
  const first = run([...limitedFiles, '1']);
  assert.equal(first.stdoutText, 'a.rs\n');
  assert.equal(first.filesHasMore, true);
  assert.equal(first.backend, 'ripgrep');
  assert.equal(invoke(['exec', '--', ...limitedFiles, '1']).stdout, 'a.rs\n');
  const exact = run([...limitedFiles, '2', '--null']);
  assert.equal(exact.stdoutText, 'a.rs\0src/中文 文件.rs\0');
  assert.equal(exact.filesHasMore, false);
  assert.equal(run([...limitedFiles, '3']).filesHasMore, false);
  assert.equal(run(['files', '--ext', 'rs']).filesHasMore, undefined);
  assert.equal(run(['files', '--limit', '1', '--ext', 'absent'], 1).filesHasMore, false);
  assert.equal(run([...limitedFiles, '2', 'missing-dir'], 2).filesHasMore, undefined);
  const over = JSON.parse(invoke(['exec', '--json', '--max-output-bytes', '11', '--', ...limitedFiles, '2']).stdout);
  assert.equal(over.stdoutText, 'a.rs\n');
  assert.equal(over.stdoutTruncated, true);
  assert.equal(over.filesHasMore, false);
  for (const args of [['0'], ['10001'], ['1', '--quiet'], ['1', '.', 'src']]) {
    invoke(['exec', '--', ...limitedFiles, ...args], 125);
  }
  if (!windows) {
    fs.writeFileSync(path.join(root, 'a\nb.dat'), '');
    fs.writeFileSync(path.join(root, 'other.dat'), '');
    const odd = run(['files', '--limit', '1', '--sort', 'path', '--ext', 'dat', '--null']);
    assert.equal(odd.stdoutText, 'a\nb.dat\0');
    assert.equal(odd.filesHasMore, true);
  }

  const self = ['processes', '--pid', String(process.pid), '--name', 'NoDe', '--json'];
  const report = run(self);
  assert.equal(report.backend, 'builtin');
  const listing = JSON.parse(report.stdoutText);
  assert.equal(listing.matched, 1);
  assert.equal(listing.truncated, false);
  assert.deepEqual(Object.keys(listing.processes[0]).sort(), ['name', 'pid', 'ppid']);
  assert.equal(listing.processes[0].pid, process.pid);
  if (process.platform === 'linux') {
    // The kernel comm can be MainThread. Only the file name may reach the caller.
    assert.equal(listing.processes[0].name, path.basename(fs.realpathSync(process.execPath)));
  }
  assert.equal(listing.processes[0].ppid, process.ppid);
  const limited = JSON.parse(run(['processes', '--limit', '1', '--json']).stdoutText);
  assert.equal(limited.truncated, limited.matched > 1);
  assert.equal(limited.processes.length, 1);
  assert.equal(JSON.parse(run(['processes', '--name', 'runanvil-no-such-process-xyz', '--json']).stdoutText).matched, 0);
  assert.equal(run(['processes', '--limit', '0'], 1).stdoutText, '');
  assert.match(run(['processes', '--pid', String(process.pid)]).stdoutText, /^PID\tPPID\tNAME\n/);

  const outline = ['outline', '--symbols'];
  const symbols = run([...outline, 'src/中文 文件.rs']);
  assert.equal(symbols.backend, 'builtin');
  assert.equal(symbols.stdoutText, 'src/中文 文件.rs:1: fn f()\n');
  fs.writeFileSync(path.join(root, 'api.py'), '"""def ghost(): pass"""\nclass Store:\n    async def find(self): pass\n');
  assert.equal(run([...outline, '--contains', 'find', 'api.py']).stdoutText, 'api.py:3: async def find(self):\n');
  assert.equal(run([...outline, '--contains', 'ghost', 'api.py']).stdoutText, '');
  assert.equal(run([...outline, '--limit', '1', 'api.py']).stdoutText, 'api.py:2: class Store:\n... [truncated at 1 outline lines]\n');
  if (!windows) assert.equal(run(['outline', 'a.rs']).stdoutText, 'a.rs:1: fn main()\n');
  for (const arg of ['../a.rs', 'before.txt', 'missing.rs']) {
    const failed = execute([...outline, arg], 1, fallback);
    assert.equal(failed.stdoutText, '');
    assert.equal(failed.fallback, undefined);
    assert.match(failed.stderrText, /^outline:/);
  }

  const ranges = ['slice', 'before.txt:2-3', 'after.txt:1-1'];
  const lines = '==> before.txt:2-3 (of 3) <==\n2: two\n3: three\n\n==> after.txt:1-1 (of 3) <==\n1: one\n';
  assert.equal(run(ranges).stdoutText, lines);
  const batch = ['slice', '--batch', ...ranges.slice(1), 'before.txt:1-1'];
  const ordered = lines + '\n==> before.txt:1-1 (of 3) <==\n1: one\n';
  const grouped = run(batch);
  assert.equal(grouped.backend, 'builtin');
  assert.equal(grouped.stdoutText, ordered);
  const bad = execute([...batch, 'missing.txt:1-1'], 1, fallback);
  assert.equal(bad.stdoutText, '');
  assert.match(bad.stderrText, /^slice: .*missing\.txt/);
  assert.equal(bad.fallback, undefined);
  assert.equal(bad.exitMeaning, undefined);
  fs.writeFileSync(path.join(root, 'big.txt'), ('x'.repeat(31) + '\n').repeat(65536));
  const many = Array.from({ length: 9 }, (_, i) => 'big.txt:' + (i + 1));
  const repeated = run(['slice', '--batch', '-C', '0', ...many]);
  assert.equal(repeated.stdoutText.match(/of 65536/g)?.length, 9);
  assert.equal(run([...batch, 'src:2'], 1).stdoutText, '');
  function verifyOrdinaryBudget(opts) {
    const limit = execute(['slice', ...many], 1, opts);
    assert.equal(limit.stdoutText, '');
    assert.match(limit.stderrText, /16 MiB/);
    assert.equal(limit.fallback?.requested, windows ? 'slice' : undefined);
  }
  if (!windows) verifyOrdinaryBudget(['exec']);
  const folded = run(['compact', 'events.log']).stdoutText;
  assert.ok(folded.includes('fatal error') && folded.length < 100);
  if (!windows) {
    assert.equal(run(['jqfull', '-n', '42']).stdoutText.trim(), '42');
    assert.equal(run(['fdfind', '--glob', 'before.txt']).stdoutText.trim(), 'before.txt');
  }

  const smart = ['diff', '--smart'];
  assert.equal(run([...smart, 'before.txt', 'before.txt']).stdoutText, '');
  const change = run([...smart, 'before.txt', 'after.txt'], 1);
  assert.equal(change.backend, 'builtin');
  assert.equal(change.exitMeaning, 'different');
  assert.equal(change.stdoutText, 'change 2:1 "two" -> 2:1 "other"\n');
  fs.writeFileSync(path.join(root, '-old.txt'), 'A\nB\nC\n');
  fs.writeFileSync(path.join(root, '移动.txt'), 'B\nC\nA\n');
  const moved = run([...smart, '--', '-old.txt', '移动.txt'], 1);
  assert.equal(moved.stdoutText, 'move 1 -> 3 "A"\n');
  fs.writeFileSync(path.join(root, 'binary'), new Uint8Array([97, 0, 98]));
  for (const name of ['binary', 'missing.txt', '../before.txt', 'src']) {
    const problem = run([...smart, 'before.txt', name], 2);
    assert.equal(problem.stdoutText, '');
    assert.ok(problem.stderrText.includes('diff --smart:'));
    assert.equal(problem.exitMeaning, undefined);
  }
  for (const args of [['a'], ['--json', 'a'], ['a', 'b', 'c'], ['-', 'b']]) {
    invoke(['exec', '--', ...smart, ...args], 125);
  }

  const refused = invoke(['exec', '--json', '--', ...comparison], 125);
  assert.equal(refused.stdout, '');
  const failure = JSON.parse(refused.stderr);
  assert.equal(failure.code, 'component_unavailable');
  assert.equal(failure.executionState, 'notStarted');
  assert.equal(failure.phase, 'selection');
  const alternate = execute(comparison, 1, fallback);
  assert.equal(alternate.exitMeaning, 'different');
  assert.deepEqual(alternate.fallback, routes);
  assert.equal(alternate.backend, windows ? 'fastsh' : 'system');
  assert.match(alternate.stdoutText, /^@@ /m);
  assert.match(invoke([...fallback, '--', ...comparison], 1).stderr, /selected diff/);
  assert.equal(execute(['false'], 1, fallback).fallback, undefined);
  for (const argv of [['omnidiff', '--json', ...comparison.slice(1)], ['unknown'], ['omnidiff', '--bad', 'a', 'b']]) {
    const rejected = invoke([...fallback, '--json', '--', ...argv], 125);
    assert.equal(JSON.parse(rejected.stderr).executionState, 'notStarted');
  }
  if (windows) {
    // The assigned component directory has no fastsh. An invalid one must never be skipped.
    const dir = path.join(root, 'empty');
    fs.mkdirSync(dir);
    const manifest = path.join(dir, 'manifest.json');
    const platform = JSON.parse(fs.readFileSync(path.join(base, 'components/manifest.json'))).platform;
    fs.writeFileSync(manifest, JSON.stringify({ schemaVersion: 1, platform }));
    const opts = ['--components', dir, ...fallback];
    const direct = execute(batch, 0, ['--components', dir, 'exec']);
    assert.equal(direct.backend, 'builtin');
    assert.equal(direct.stdoutText, ordered);
    assert.equal(direct.fallback, undefined);
    const reduced = JSON.parse(invoke(['--components', dir, 'capabilities', '--agent']).stdout);
    assert.ok(reduced.examples.some(row => row.argv[0] === 'slice' && row.argv[1] === '--batch'));
    assert.ok(!reduced.examples.some(row => row.argv[0] === 'compact'));
    verifyOrdinaryBudget(opts);
    const selected = execute(ranges, 0, opts);
    assert.equal(selected.backend, 'builtin');
    assert.equal(selected.fallback.requested, 'slice');
    assert.equal(selected.stdoutText, lines);
    assert.equal(execute(['compact', 'events.log'], 0, opts).stdoutText, folded);
    fs.writeFileSync(manifest, '{}');
    const damaged = invoke([...opts, '--json', '--', ...ranges], 125);
    assert.equal(JSON.parse(damaged.stderr).phase, 'verification');
  }

  await using client = await openRunAnvil({ executable: exe, root, allowFallback: true });
  const request = argv => {
    count++;
    return client.execute({ argv });
  };
  const result = await request(comparison);
  assert.deepEqual(result.fallback, routes);
  assert.equal(result.exitCode, 1);
  assert.equal(result.exitMeaning, 'different');
  assert.equal((await request(['false'])).exitMeaning, undefined);
  assert.equal(JSON.parse((await request(self)).stdout).matched, 1);
  await assert.rejects(request(['omnidiff', '--json', ...comparison.slice(1)]),
    e => e.data?.code === 'component_unavailable' && e.data.executionState === 'notStarted');
  const sampled = await request([...limitedFiles, '1']);
  assert.equal(sampled.filesHasMore, true);
  assert.equal(sampled.stdout, first.stdoutText);
  const symbolReply = await request([...outline, 'src/中文 文件.rs']);
  assert.equal(symbolReply.stdout, symbols.stdoutText);
  assert.equal(symbolReply.backend, 'builtin');
  const viaClient = await request(batch);
  assert.equal(viaClient.stdout, ordered);
  assert.equal(viaClient.fallback, undefined);
  console.log('Workspace checks passed: ' + count);
} finally {
  fs.rmSync(root, { recursive: true, force: true });
}
