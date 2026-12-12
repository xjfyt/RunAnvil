import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';

const base = fs.realpathSync(process.argv[2]);
const installed = fs.realpathSync(process.argv[3]);
const root = path.join(path.dirname(installed), 'extras');
const lock = JSON.parse(fs.readFileSync(new URL('../extras.lock.json', import.meta.url)));
const manifest = JSON.parse(fs.readFileSync(path.join(root, 'manifest.json')));
const sources = JSON.parse(fs.readFileSync(path.join(root, 'sources.json')));
const windows = process.platform === 'win32';
const expected = windows ? ['astgrep', 'fdfind', 'goawk', 'jqfull'] : ['astgrep', 'goawk'];
const cwd = fs.mkdtempSync(path.join(os.tmpdir(), 'runanvil extras test '));
const sample = '示例 file.py';
const fixtures = {
  [sample]: "value = print(42)\nother = 'print(42)'\n",
  'rows.csv': 'label,number\n"left,right",9\none,3\n',
  'data.json': '{"count":42,"items":[{"n":11},{"n":31}]}\n',
};
let count = 0;

function invoke(exe, args, status = 0, error) {
  const child = spawnSync(exe, args, { cwd, timeout: 20000, windowsHide: true, encoding: 'utf8' });
  assert.ifError(child.error);
  assert.equal(child.status, status, args.join(' ') + ' ' + child.stderr);
  if (error) assert.match(child.stderr, error);
  count++;
  return child.stdout;
}

function run(argv, status = 0, backend = argv[0], exe = installed) {
  const receipt = JSON.parse(invoke(exe, ['--root', cwd, 'exec', '--json', '--', ...argv], status));
  assert.equal(receipt.backend, backend);
  assert.equal(receipt.exitCode, status);
  assert.equal(receipt.termination, 'exited');
  assert.equal(receipt.captureComplete, true);
  assert.equal(receipt.stdoutTruncated, false);
  assert.equal(receipt.stderrTruncated, false);
  assert.equal(receipt.stderrText, '');
  assert.equal(receipt.stdoutText, Buffer.from(receipt.stdoutBase64, 'base64').toString());
  return receipt.stdoutText.trim();
}

function checkRegistry(exe, enabled) {
  const caps = JSON.parse(invoke(exe, ['capabilities']));
  const compact = JSON.parse(invoke(exe, ['capabilities', '--compact']));
  const names = Object.values(compact.registry.commandsByBackend).flat();
  const optional = caps.registry.commands.filter(command => command.optional && !command.installation);
  assert.deepEqual(optional.map(command => command.name).sort(), expected);
  assert.equal(manifest.platform, caps.platform.os + '-' + caps.platform.arch);
  assert.equal(sources.version, caps.version);
  for (const command of optional) {
    const { name, backend, available } = command;
    assert.equal(backend, name);
    assert.equal(available, enabled, name);
    assert.equal(names.includes(name), enabled, name);
    assert.equal(caps.components[name].configured, enabled);
    assert.equal(caps.components[name].testedVersion, lock.versions[name]);
    if (enabled) {
      assert.deepEqual(compact.registry.commandsByBackend[name], [name]);
      assert.equal(manifest[name].version, lock.versions[name]);
      assert.equal(sources.compatibility[name].platform, manifest.platform);
    } else {
      invoke(exe, ['exec', '--', name, '--version'], 125);
    }
  }
  assert.equal(run(['fd', '--glob', '*.py'], 0, windows ? 'fastsh' : 'fd', exe), sample);
  assert.equal(run(['jq', '-r', '.count', 'data.json'], 0, windows ? 'fastsh' : 'jq', exe), '42');
  assert.equal(run(['awk', 'NR == 1 { print $1 }', 'rows.csv'], 0, windows ? 'fastsh' : 'system', exe),
    'label,number');
  return caps.registry.commands.filter(command => !command.optional);
}

function checkInvalidExtra() {
  const dir = path.join(cwd, 'extras');
  const components = path.join(cwd, 'components');
  const prefix = ['--components', components];
  const header = { schemaVersion: 1, platform: manifest.platform };
  const name = windows ? 'goawk.exe' : 'goawk';
  const program = path.join(dir, name);
  const metadata = path.join(dir, 'manifest.json');
  const baseMetadata = path.join(components, 'manifest.json');
  fs.mkdirSync(components);
  fs.mkdirSync(dir);
  try {
    fs.writeFileSync(baseMetadata, JSON.stringify(header));
    fs.copyFileSync(path.join(root, name), program);
    fs.writeFileSync(metadata, JSON.stringify({ ...header, goawk: manifest.goawk }));
    assert.equal(invoke(base, [...prefix, 'exec', '--', 'goawk', '-version']).trim(), 'v' + lock.versions.goawk);
    fs.writeFileSync(metadata, JSON.stringify({
      ...header, goawk: { ...manifest.goawk, sha256: '0'.repeat(64) },
    }));
    invoke(base, [...prefix, 'capabilities'], 125, /component_invalid/);
    invoke(base, [...prefix, 'exec', '--', 'goawk', '-version'], 125, /component_invalid/);
    assert.equal(invoke(base, [...prefix, 'exec', '--', 'echo', 'ok']).trim(), 'ok');
  } finally {
    for (const file of [baseMetadata, metadata, program]) fs.rmSync(file, { force: true });
    fs.rmdirSync(components);
    fs.rmdirSync(dir);
  }
}

try {
  for (const [file, data] of Object.entries(fixtures)) fs.writeFileSync(path.join(cwd, file), data);
  assert.equal(manifest.schemaVersion, 1);
  assert.deepEqual(sources.assets, lock.platforms[manifest.platform]);
  assert.deepEqual(Object.keys(sources.assets).sort(), expected);
  assert.ok(fs.statSync(path.join(root, 'LICENSE')).size);
  for (const [key, entry] of Object.entries(lock.notices)) {
    if (expected.includes(key.split('-')[0])) {
      assert.deepEqual(sources.notices[key], entry);
      assert.ok(fs.statSync(path.join(root, 'licenses', key + '.txt')).size);
    }
  }
  assert.deepEqual(checkRegistry(base, false), checkRegistry(installed, true));

  assert.equal(run(['goawk', '-version']), 'v' + lock.versions.goawk);
  assert.equal(run(['goawk', '-i', 'csv', 'NR > 1 { n += $2 } END { print n }', 'rows.csv']), '12');
  assert.equal(run(['goawk', 'BEGIN { exit 7 }'], 7), '');

  assert.equal(run(['astgrep', '--version']), 'ast-grep ' + lock.versions.astgrep);
  const pattern = ['astgrep', 'run', '--json=stream', '-l', 'python', '-p'];
  const match = JSON.parse(run([...pattern, 'print($A)', sample]));
  assert.equal(match.text, 'print(42)');
  assert.equal(match.metaVariables.single.A.text, '42');
  assert.equal(match.range.start.line, 0);
  assert.equal(run([...pattern, 'print(0)', sample], 1), '');

  if (windows) {
    for (const license of ['LICENSE-MIT', 'LICENSE-APACHE']) {
      assert.ok(fs.statSync(path.join(root, 'licenses', 'fd.exe-' + license + '.txt')).size);
    }
    assert.equal(run(['fdfind', '--version']), 'fd ' + lock.versions.fdfind);
    assert.equal(run(['fdfind', '--no-require-git', '--glob', '*.py']), sample);
    assert.equal(run(['jqfull', '--version']), 'jq-' + lock.versions.jqfull);
    assert.equal(run(['jqfull', '.items | map(.n) | add', 'data.json']), '42');
    assert.equal(run(['jqfull', '-e', '.absent', 'data.json'], 1), 'null');
  } else if (process.platform === 'linux') {
    const sbom = JSON.parse(fs.readFileSync(path.join(root, 'licenses', 'ast-grep.cyclonedx.json')));
    assert.equal(sbom.bomFormat, 'CycloneDX');
    assert.ok(sbom.components.some(c => c.name === 'option-ext'
      && c.hashes.some(h => h.content === sources.notices['astgrep-option-ext'].sourceSha256)));
  }
  checkInvalidExtra();
  console.log('Extras archive checks passed: ' + count);
} finally {
  for (const file of Object.keys(fixtures)) fs.rmSync(path.join(cwd, file), { force: true });
  fs.rmdirSync(cwd);
}
