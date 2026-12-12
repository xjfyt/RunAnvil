import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const MAX_PROCESS_OUTPUT = 8 * 1024 * 1024;
const PROCESS_TIMEOUT_MS = 15000;
const TEMP_PREFIX = 'runanvil-staged-';
const decoder = new TextDecoder('utf-8', { fatal: true, ignoreBOM: true });

function tryDecode(bytes) {
  try {
    return decoder.decode(bytes);
  } catch {
    return null;
  }
}

function bufferFor(value) {
  return typeof value === 'string' ? Buffer.from(value, 'utf8')
    : 'utf8' in value ? Buffer.from(value.utf8, 'utf8')
      : fromBase64(value.base64);
}

function fromBase64(value) {
  assert.equal(typeof value, 'string');
  const bytes = Buffer.from(value, 'base64');
  assert.equal(bytes.toString('base64'), value, 'base64 must be canonical');
  return bytes;
}

function fixturePath(root, portablePath) {
  const parts = portablePath.split('/');
  assert.ok(parts.every(part => part !== '' && part !== '.' && part !== '..' && !/[\\:]/.test(part)),
    'fixture path must stay relative');
  return path.join(root, ...parts);
}

async function writeFixture(root, files) {
  for (const [relativePath, data] of Object.entries(files)) {
    const filename = fixturePath(root, relativePath);
    await fs.mkdir(path.dirname(filename), { recursive: true });
    await fs.writeFile(filename, bufferFor(data));
  }
}

async function listFiles(root) {
  const names = [];
  for (const item of await fs.readdir(root, { recursive: true, withFileTypes: true })) {
    assert.ok(item.isDirectory() || item.isFile(), 'fixture contains an unexpected file type');
    if (item.isFile()) {
      names.push(path.relative(root, path.join(item.parentPath, item.name)).split(path.sep).join('/'));
    }
  }
  return names.sort();
}

async function checkFiles(root, files) {
  const expectedPaths = Object.keys(files).sort();
  assert.deepEqual(await listFiles(root), expectedPaths, 'fixture file inventory');
  for (const portablePath of expectedPaths) {
    assert.deepEqual(await fs.readFile(fixturePath(root, portablePath)), bufferFor(files[portablePath]),
      portablePath);
  }
}

function invoke(exe, args, cwd, label, input) {
  const child = spawnSync(exe, args, {
    cwd,
    input,
    windowsHide: true,
    timeout: PROCESS_TIMEOUT_MS,
    maxBuffer: MAX_PROCESS_OUTPUT,
  });
  assert.ifError(child.error);
  assert.equal(child.signal, null, label + ': CLI was terminated by a signal');
  return child;
}

function checkReceipt(stdout, expected, label) {
  const receipt = JSON.parse(tryDecode(stdout));
  const output = fromBase64(receipt.stdoutBase64);
  const errors = fromBase64(receipt.stderrBase64);
  assert.equal(receipt.stdoutText, tryDecode(output), 'stdout UTF-8 projection');
  assert.equal(receipt.stderrText, tryDecode(errors), 'stderr UTF-8 projection');
  assert.equal(receipt.exitCode, Object.hasOwn(expected, 'exitCode') ? expected.exitCode : expected.cliExit);
  assert.equal(receipt.backend, expected.backend);
  assert.equal(receipt.exitCodeScope, expected.backend === 'fastsh' ? 'shell' : 'process');
  assert.equal(receipt.termination, expected.termination ?? 'exited');
  assert.equal(receipt.stdoutTruncated, expected.stdoutTruncated ?? false);
  assert.equal(receipt.stderrTruncated, false);
  assert.equal(receipt.captureComplete, expected.captureComplete ?? true);
  if (Object.hasOwn(expected, 'stdout')) {
    assert.deepEqual(output, bufferFor(expected.stdout), label + ': stdout bytes');
  }
  if (Object.hasOwn(expected, 'stdoutContains')) {
    assert.ok(receipt.stdoutText?.includes(expected.stdoutContains),
      'stdout missing expected fragment: ' + receipt.stdoutText);
  }
  if (Object.hasOwn(expected, 'stdoutPattern')) {
    assert.match(receipt.stdoutText, new RegExp(expected.stdoutPattern));
  }
  if (Object.hasOwn(expected, 'stderrContains')) {
    assert.ok(receipt.stderrText?.includes(expected.stderrContains),
      'stderr missing expected fragment: ' + receipt.stderrText);
  } else {
    assert.deepEqual(errors, Buffer.alloc(0), 'stderr must be empty');
  }
}

async function checkVector(exe, components, baseDirectory, fixtures, vector, aliases) {
  const root = fixturePath(baseDirectory, vector.id);
  await fs.mkdir(root);
  await writeFixture(root, fixtures);
  for (const dir of vector.emptyDirectories ?? []) {
    await fs.mkdir(fixturePath(root, dir));
  }

  const args = ['--components', components, '--root', root, vector.argv ? 'exec' : 'run', '--json'];
  const input = Object.hasOwn(vector, 'stdin') ? bufferFor(vector.stdin) : undefined;
  if (input !== undefined) args.push('--stdin');
  if (Object.hasOwn(vector, 'cwd')) args.push('--cwd', vector.cwd);
  if (Object.hasOwn(vector, 'maxOutputBytes')) args.push('--max-output-bytes', String(vector.maxOutputBytes));
  if (Object.hasOwn(vector, 'timeoutMs')) args.push('--timeout-ms', String(vector.timeoutMs));
  args.push('--', ...(vector.argv ?? [vector.script]));

  const child = invoke(exe, args, root, vector.id, input);
  const expected = vector.requiresAlias && !aliases.includes(vector.requiresAlias)
    ? vector.expectedWithoutAlias : vector.expected;
  assert.equal(child.status, expected.cliExit,
    ('CLI exit status. stderr=' + tryDecode(child.stderr) + ', stdout=' + tryDecode(child.stdout))
      .slice(0, 1400));
  if (expected.backend === null) {
    assert.deepEqual(child.stdout, Buffer.alloc(0), 'CLI failure stdout must be empty');
    assert.ok(tryDecode(child.stderr)?.includes(expected.stderrContains),
      'CLI failure missing diagnostic: ' + tryDecode(child.stderr));
  } else {
    assert.deepEqual(child.stderr, Buffer.alloc(0), 'CLI stderr must be empty when using --json');
    checkReceipt(child.stdout, expected, vector.id);
  }

  const files = { ...fixtures, ...expected.files };
  for (const [name, data] of Object.entries(files)) {
    if (data === null) delete files[name];
  }
  await checkFiles(root, files);
  for (const [name, exists] of Object.entries(expected.directories ?? {})) {
    const resolved = fixturePath(root, name);
    if (exists) assert.ok((await fs.stat(resolved)).isDirectory());
    else await assert.rejects(fs.stat(resolved), { code: 'ENOENT' });
  }
  for (const [link, original] of Object.entries(expected.hardLinks ?? {})) {
    const file = await fs.stat(fixturePath(root, original), { bigint: true });
    const alias = await fs.stat(fixturePath(root, link), { bigint: true });
    assert.equal(alias.dev, file.dev);
    assert.equal(alias.ino, file.ino);
    assert.ok(file.nlink > 1n);
  }
}

function checkRegistry(caps, components, root, cases) {
  const { commands, aliases } = caps.registry;
  const names = commands.map(command => command.name);
  assert.equal(new Set(names).size, names.length, 'duplicate registered command');
  assert.ok(aliases.some(alias => alias.name === '[' && alias.command === 'test'
    && alias.requiresClosingBracket));
  const listed = invoke(path.join(components, 'coreutils.exe'), ['--list'], root, 'coreutils');
  assert.equal(listed.status, 0, tryDecode(listed.stderr));
  const selectors = tryDecode(listed.stdout).trim().split(/\r?\n/);
  const registered = commands.filter(command => command.backend === 'coreutils')
    .map(command => command.name);
  // The install manager is never an executable command in the registry.
  assert.ok(!names.includes('coreutils-manager'));
  assert.deepEqual([...registered, '['].sort(), selectors.filter(name => name !== 'coreutils-manager').sort());
  const covered = new Set(cases.filter(test => !test.requiresAlias).map(test => test.argv?.[0]));
  for (const { name, backend } of commands) {
    if (['coreutils', 'fastsh'].includes(backend)) {
      assert.ok(covered.has(name), 'missing staged CLI vector for ' + name);
    }
  }
}

async function main() {
  assert.equal(process.argv.length, 3, '用法 node scripts/test-staged.mjs <runanvil.exe>');
  const exe = path.resolve(process.argv[2]);
  const components = path.join(path.dirname(exe), 'components');
  assert.ok((await fs.stat(exe)).isFile(), 'staged executable must exist');
  const manifest = JSON.parse(await fs.readFile(path.join(components, 'manifest.json'), 'utf8'));
  const contract = JSON.parse(await fs.readFile(fileURLToPath(new URL(
    '../contracts/cli-v1/vectors.json', import.meta.url)), 'utf8'));
  assert.equal(contract.schemaVersion, 1);
  const tempParent = await fs.realpath(os.tmpdir());
  const tempRoot = await fs.mkdtemp(path.join(tempParent, TEMP_PREFIX));
  try {
    const probe = invoke(exe, ['--root', tempRoot, 'capabilities'], tempRoot, 'capabilities');
    assert.equal(probe.status, 0, tryDecode(probe.stderr));
    const caps = JSON.parse(tryDecode(probe.stdout));
    assert.equal(caps.schemaVersion, 1);
    assert.equal(caps.platform.os, 'windows');
    assert.ok(['x86_64', 'aarch64'].includes(caps.platform.arch));
    assert.equal(manifest.platform, 'windows-' + caps.platform.arch);
    assert.equal(caps.rootConfigured, true);
    assert.equal(caps.osSandbox, false);
    assert.equal(caps.components.coreutils.configured, true);
    assert.equal(caps.components.fastsh.configured, true);
    const aliases = caps.components.coreutils.shellAliases;
    assert.deepEqual([...aliases].sort(), [...(manifest.coreutilsAliases ?? [])].sort());
    assert.deepEqual(caps.registry.dialects, ['argv', 'posix-subset']);
    checkRegistry(caps, components, tempRoot, contract.cases);

    const caseIds = new Set();
    const failures = [];
    for (const vector of contract.cases) {
      assert.ok(!caseIds.has(vector.id), 'duplicate case ID: ' + vector.id);
      caseIds.add(vector.id);
      try {
        await checkVector(exe, components, tempRoot, contract.files, vector, aliases);
        console.log('PASS ' + vector.id);
      } catch (error) {
        console.error('FAIL ' + vector.id + ': ' + error.message);
        failures.push(vector.id);
      }
    }
    console.log('PASS=' + (contract.cases.length - failures.length) + ' FAIL=' + failures.length);
    assert.deepEqual(failures, [], 'failed staged CLI contracts');
  } finally {
    const cleanup = await fs.realpath(tempRoot);
    assert.equal(path.dirname(cleanup), tempParent, 'temporary fixture escaped its parent');
    assert.ok(path.basename(cleanup).startsWith(TEMP_PREFIX), 'unexpected fixture directory');
    await fs.rm(cleanup, { recursive: true, force: true });
  }
}

main().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
