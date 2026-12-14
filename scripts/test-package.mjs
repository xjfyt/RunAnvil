import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import os from 'node:os';

const exe = fs.realpathSync(process.argv[2]);
const windows = process.platform === 'win32';
const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'runanvil test '));
const file = '样本 file.txt';
const content = 'a\nneedle\nthird\n';
let count = 0;

function invoke(args, status = 0) {
  const child = spawnSync(exe, args, { cwd, timeout: 10000, windowsHide: true, encoding: 'utf8' });
  assert.ifError(child.error);
  assert.equal(child.status, status, args.join(' ') + ' ' + child.stderr);
  count++;
  return child.stdout;
}

function run(argv, status = 0) {
  const receipt = JSON.parse(invoke(['--root', cwd, 'exec', '--json', '--', ...argv], status));
  assert.equal(receipt.exitCode, status);
  assert.equal(receipt.termination, 'exited');
  assert.equal(receipt.captureComplete, true);
  assert.equal(receipt.stdoutTruncated, false);
  assert.equal(receipt.stderrText, '');
  assert.equal(receipt.stdoutText, Buffer.from(receipt.stdoutBase64, 'base64').toString());
  return receipt.stdoutText;
}

try {
  fs.writeFileSync(path.join(cwd, file), content);
  fs.writeFileSync(path.join(cwd, 'a.json'), '{"n":42}\n');
  const caps = JSON.parse(invoke(['capabilities']));
  const manifest = JSON.parse(fs.readFileSync(path.join(path.dirname(exe), 'components', 'manifest.json')));
  assert.equal(manifest.platform, caps.platform.os + '-' + caps.platform.arch);
  assert.equal(caps.hostSupervisedExec, windows);
  const registered = new Map(caps.registry.commands.map(item => [item.name, item]));
  assert.equal(registered.size, caps.registry.commands.length);
  const summary = JSON.parse(invoke(['capabilities', '--compact']));
  const view = invoke(['capabilities', '--agent']);
  const agent = JSON.parse(view);
  assert.ok(Buffer.byteLength(view.trim()) < 512);
  assert.equal(agent.executionEnabled, undefined);
  assert.equal(agent.limits.maxOutputBytesPerStream, caps.limits.maxOutputBytesPerStream);
  assert.equal(agent.limits.maxTimeoutMs, caps.limits.maxTimeoutMs);
  assert.equal(caps.registry.symbolOutline, true);
  assert.equal(summary.registry.symbolOutline, true);
  assert.equal(caps.registry.lsNames, windows);
  assert.equal(summary.registry.lsNames, windows);
  assert.equal(caps.registry.fileReaders, windows);
  assert.equal(summary.registry.fileReaders, windows);
  if (windows) {
    assert.equal(registered.get('ls').backend, 'coreutils');
    assert.equal(run(['ls', '--names', '-1A']), 'a.json\n样本 file.txt\n');
    // A host launching Coreutils directly can supply a locale. RunAnvil
    // deliberately clears these variables before spawning its own backends.
    const reference = spawnSync(path.join(path.dirname(exe), 'components', 'coreutils.exe'), ['ls', '-1a'], {
      cwd, timeout: 10000, windowsHide: true,
      env: { ...process.env, LC_ALL: 'C.UTF-8', QUOTING_STYLE: 'literal' },
    });
    assert.ifError(reference.error);
    assert.equal(reference.status, 0);
    assert.equal(reference.stderr.length, 0);
    assert.deepEqual(Buffer.from(run(['ls', '--names', '-1a'])), reference.stdout);
    const raw = "A '中文.bin";
    fs.writeFileSync(path.join(cwd, raw), Buffer.from([0xff, 0, 13, 10, 13, 10, 65, 10, 66]));
    try {
      for (const [selector, ...flags] of [
        ['cat'], ['head'], ['tail'], ['head', '-n', '0'], ['tail', '-n', '2'],
        ['head', '-c', '4'], ['tail', '-c', '20'],
      ]) {
        const direct = spawnSync(path.join(path.dirname(exe), 'components', 'coreutils.exe'),
          [selector, ...flags, '--', raw], { cwd, timeout: 10000, windowsHide: true });
        const read = JSON.parse(invoke(['--root', cwd, 'exec', '--json', '--', selector, '--read-file', ...flags, '--', raw]));
        assert.ifError(direct.error);
        assert.equal(direct.status, 0);
        assert.equal(read.backend, 'fastsh');
        assert.equal(read.exitCode, direct.status);
        assert.equal(read.stdoutBase64, direct.stdout.toString('base64'));
        assert.equal(read.stderrBase64, direct.stderr.toString('base64'));
      }
    } finally {
      fs.unlinkSync(path.join(cwd, raw));
    }
    const junction = path.join(cwd, 'junction');
    fs.symlinkSync(cwd, junction, 'junction');
    try {
      for (const dir of ['.', 'junction']) {
        const failure = JSON.parse(invoke(['--root', cwd, 'exec', '--json', '--', 'ls', '--names', dir], 2));
        assert.equal(failure.stdoutText, '');
        assert.match(failure.stderrText, /link/);
      }
    } finally {
      fs.unlinkSync(junction);
    }
  }
  assert.equal(registered.get('outline').backend, windows ? 'fastsh' : 'builtin');
  assert.equal(caps.registry.smartDiff, true);
  assert.equal(caps.registry.batchSlice, true);
  assert.equal(summary.registry.batchSlice, true);
  assert.equal(agent.examples.find(row => row.argv[0] === 'slice').argv[1], '--batch');
  assert.deepEqual(agent.examples.map(row => row.argv[0]),
    ['files', 'ripgrep', 'slice', 'compact', 'diff', 'processes']);
  invoke(['capabilities', '--compact', '--agent'], 2);
  assert.deepEqual(summary.registry.dialects, caps.registry.dialects);
  const names = Object.values(summary.registry.commandsByBackend).flat().sort();
  assert.deepEqual(names, caps.registry.commands.filter(c => c.available).map(c => c.name).sort());
  assert.deepEqual(Object.keys(summary.registry.nativeFastPaths).sort(), ['echo', 'false', 'true']);
  const extraFile = path.join(path.dirname(exe), 'extras', 'manifest.json');
  const extras = fs.existsSync(extraFile) ? JSON.parse(fs.readFileSync(extraFile)) : {};
  const optional = windows ? ['goawk', 'astgrep', 'fdfind', 'jqfull'] : ['goawk', 'astgrep'];
  assert.deepEqual(caps.registry.commands.filter(c => c.optional && !c.installation).map(c => c.name).sort(), optional.sort());
  const omni = registered.get('omnidiff');
  assert.equal(omni.installation, 'separate');
  assert.equal(omni.available, names.includes('omnidiff'));
  if (!omni.available) invoke(['exec', '--', 'omnidiff', 'a', 'b'], 125);
  for (const name of optional) {
    const installed = Boolean(extras[name]);
    assert.equal(registered.get(name)?.available, installed, name);
    assert.equal(names.includes(name), installed, name);
    if (!installed) invoke(['exec', '--', name, '--version'], 125);
  }
  for (const name of ['cat', 'head', 'rg', 'ripgrep', 'fd', 'jq', 'sed', 'awk', 'grep']) {
    assert.equal(registered.get(name)?.available, true, name);
  }
  assert.equal(run(['cat', file]), content);
  assert.equal(run(['head', '-n', '1', file]), 'a\n');
  assert.equal(run(['grep', '-n', '-F', 'needle', file]), '2:needle\n');
  assert.equal(run(['rg', '-n', '-F', 'needle', file]), '2:needle\n');
  assert.equal(run(['ripgrep', 'missing', file], 1), '');
  const quiet = ['files', '--quiet', '--ext', 'txt'];
  assert.equal(run(quiet), '');
  assert.equal(run([...quiet, '--exclude', '*.txt', '.'], 1), '');
  const none = JSON.parse(invoke(['exec', '--json', '--', 'files', '--quiet', '--ext', 'absent'], 1));
  assert.equal(none.exitMeaning, 'noMatch');
  const missing = JSON.parse(invoke(['exec', '--json', '--', ...quiet, 'missing-dir'], 2));
  assert.equal(missing.exitMeaning, undefined);
  assert.equal(missing.stdoutText, '');
  assert.ok(missing.stderrText);
  for (const invalid of [['--null'], ['--sort', 'path'], ['--reverse'], ['.', '.']]) {
    invoke(['exec', '--', ...quiet, ...invalid], 125);
  }
  const matches = run(['ripgrep', '--no-config', '--json', '-F', 'needle', file])
    .trim().split(/\r?\n/).map(line => JSON.parse(line));
  const hit = matches.find(item => item.type === 'match').data;
  assert.equal(hit.line_number, 2);
  assert.equal(hit.path.text, file);
  assert.equal(hit.lines.text, 'needle\n');
  assert.equal(matches.at(-1).data.stats.matches, 1);
  const older = 'z-older.txt';
  fs.writeFileSync(path.join(cwd, older), 'fixture');
  try {
    fs.utimesSync(path.join(cwd, older), 1700000000, 1700000000);
    assert.deepEqual(run(['ripgrep', '--files', '--sort=modified', '-g', '*.txt']).trim().split(/\r?\n/),
      [older, file]);
  } finally {
    fs.unlinkSync(path.join(cwd, older));
  }
  assert.equal(run(['fd', '--glob', '--max-results', '1', '*.json']).trim(), 'a.json');
  assert.equal(run(['jq', '-r', '.n', 'a.json']).trim(), '42');
  invoke(['exec', '--', 'sh', '-c', 'true'], 125);
  assert.equal(run(['echo', '$PATH', '|', '*.json']), '$PATH | *.json\n');
  if (windows) {
    invoke(['run', '--dialect', 'posix', '--', 'echo unsupported'], 2);
  } else {
    assert.deepEqual(caps.registry.dialects, ['argv', 'posix']);
    assert.equal(caps.registry.posix.backend, 'sh');
    assert.equal(caps.registry.posix.requiresTrustedExecution, true);
    assert.equal(run(['sed', '-n', '2p', file]), 'needle\n');
    assert.equal(run(['awk', 'NR == 3 { print $1 }', file]), 'third\n');
    assert.equal(run(['rg', '--no-config', '--count', 'needle', file]), '1\n');
    invoke(['run', '--', 'echo missing-dialect'], 2);
    invoke(['run', '--dialect', 'posix-subset', '--', 'echo unsupported'], 2);
    const shell = (script, status = 0) => {
      const result = JSON.parse(invoke(['--root', cwd, 'run', '--dialect', 'posix', '--json', '--', script], status));
      assert.equal(result.backend, 'sh');
      assert.equal(result.exitCodeScope, 'shell');
      assert.equal(result.exitCode, status);
      assert.equal(result.captureComplete, true);
      return result;
    };
    assert.equal(shell('printf "%s|%s|%s" "$0" "$#" "$PATH"').stdoutText, 'runanvil|0|/usr/bin:/bin');
    assert.equal(shell("jq -r '.n' a.json | rg --no-config -n 42").stdoutText, '1:42\n');
    assert.equal(shell("fd --glob '*.json' | rg -F 'a.json'").stdoutText, 'a.json\n');
    assert.equal(shell("printf 'ok'; printf 'details' >&2; exit 17", 17).stderrText, 'details');
    assert.equal(shell('false | true').exitCode, 0);
    assert.equal(registered.get('cat').backend, 'system');
  }
  console.log('Archive checks passed: ' + count);
} finally {
  fs.unlinkSync(path.join(cwd, file));
  fs.unlinkSync(path.join(cwd, 'a.json'));
  fs.rmdirSync(cwd);
}
