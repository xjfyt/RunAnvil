import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { createInterface } from 'node:readline';
import { setTimeout as sleep } from 'node:timers/promises';

const FRAME_LIMIT = 64 * 1024;
const WAIT_MS = 12_000;
const windows = process.platform === 'win32';

async function bounded(promise, label) {
  const controller = new AbortController();
  try {
    return await Promise.race([
      promise,
      sleep(WAIT_MS, undefined, { signal: controller.signal }).then(() => {
        throw new Error(label + ' exceeded the test deadline');
      }),
    ]);
  } finally {
    controller.abort();
  }
}

class Client {
  constructor(exe, root, protocol, enabled, scripts, fallback) {
    const args = ['--root', root, 'serve', protocol];
    if (enabled) args.push('--allow-execution');
    if (fallback) args.push('--allow-fallback');
    if (scripts && !windows) args.push('--allow-scripts');
    this.child = spawn(exe, args, { cwd: root, windowsHide: true });
    this.lines = createInterface({
      input: this.child.stdout,
      crlfDelay: Infinity,
    })[Symbol.asyncIterator]();
    this.stderr = '';
    this.inputError = null;
    this.child.stdin.on('error', error => {
      this.inputError = error;
    });
    this.child.stderr.setEncoding('utf8').on('data', text => {
      this.stderr = (this.stderr + text).slice(-4096);
    });
    this.exited = new Promise(resolve => {
      this.child.once('error', error => resolve({ error }));
      this.child.once('close', (code, signal) => resolve({ code, signal }));
    });
  }

  write(frame) {
    if (this.inputError) return Promise.reject(this.inputError);
    return bounded(new Promise((resolve, reject) => {
      this.child.stdin.write(frame, error => error ? reject(error) : resolve());
    }), 'writing a request');
  }

  send(method, id, params) {
    return this.write(JSON.stringify({ jsonrpc: '2.0', method, id, params }) + '\n');
  }

  async read() {
    const { value, done } = await bounded(this.lines.next(), 'reading a response');
    assert.ok(!done, 'stdout closed before a response. stderr=' + this.stderr);
    const response = JSON.parse(value);
    assert.equal(response.jsonrpc, '2.0');
    return response;
  }

  async request(method, id, params) {
    await this.send(method, id, params);
    const response = await this.read();
    assert.equal(response.id, id, 'response ID');
    return response;
  }

  async expectEnd() {
    const end = await bounded(this.lines.next(), 'waiting for stdout to close');
    assert.ok(end.done, 'unexpected response: ' + end.value);
    const status = await bounded(this.exited, 'waiting for the server to exit');
    assert.ifError(status.error);
    assert.equal(status.code, 0, this.stderr);
    assert.equal(status.signal, null);
  }

  async cleanup() {
    this.child.stdin.end();
    try {
      await bounded(this.exited, 'cleaning up the server');
    } catch {
      this.child.kill();
      await bounded(this.exited, 'terminating the test server');
    }
  }
}

async function waitDirectory(root, name) {
  const target = path.join(root, name);
  const deadline = performance.now() + WAIT_MS;
  do {
    try {
      if ((await fs.stat(target)).isDirectory()) return;
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
    }
    await sleep(20);
  } while (performance.now() < deadline);
  assert.fail('command did not create ' + name);
}

async function initializeMcp(client, version) {
  const response = await client.request('initialize', 'init', {
    protocolVersion: version,
    capabilities: {},
    clientInfo: { name: 'RunAnvil contract fixture', version: '1' },
  });
  assert.equal(response.result.protocolVersion, version);
  assert.equal(response.result.capabilities.tools.listChanged, false);
  assert.equal(response.result.serverInfo.name, 'RunAnvil');
  await client.send('notifications/initialized');
}

function receipt(response, expectError = false) {
  assert.equal(response.result.isError, expectError);
  assert.equal(response.result.content.length, 1);
  assert.equal(response.result.content[0].type, 'text');
  return JSON.parse(response.result.content[0].text);
}

async function tests(exe, fixtures) {
  let passed = 0;
  async function scenario(label, protocol, enabled, body, { scripts = false, fallback = false } = {}) {
    const root = path.join(fixtures, label);
    await fs.mkdir(root);
    const client = new Client(exe, root, protocol, enabled, scripts, fallback);
    try {
      await body(client, root);
      console.log('PASS ' + label);
      passed++;
    } finally {
      await client.cleanup();
    }
  }

  await scenario('stdio framing and discovery default', 'stdio', false, async client => {
    await client.write('invalid JSON\n' + 'x'.repeat(FRAME_LIMIT + 1) + '\n');
    for (const code of [-32700, -32600]) {
      const reply = await client.read();
      assert.equal(reply.id, null);
      assert.equal(reply.error.code, code);
    }
    const init = await client.request('initialize', 1, { protocolVersion: 1 });
    assert.equal(init.result.protocolVersion, 1);
    assert.equal(init.result.capabilities.executionEnabled, false);
    assert.equal(init.result.capabilities.scriptsEnabled, false);
    const caps = await client.request('capabilities', 2);
    assert.deepEqual(init.result.capabilities, caps.result);
    assert.equal(caps.result.maxRequestBytes, FRAME_LIMIT);
    assert.deepEqual(caps.result.outputFormats, ['full', 'compact']);
    if (windows) assert.equal(caps.result.runtime.components.fastsh.configured, true);
    const grouped = (await client.request('capabilities', 10, { compact: true })).result;
    assert.deepEqual(grouped.runtime.registry.commandsByBackend.ripgrep, windows ? ['ripgrep', 'files'] : ['ripgrep', 'rg', 'files']);
    assert.equal(grouped.executionEnabled, false);
    assert.equal(grouped.scriptsEnabled, false);
    if (!windows) assert.deepEqual(grouped.runtime.registry.dialects, ['argv']);
    assert.equal((await client.request('capabilities', 11, { compact: 'true' })).error.code, -32602);
    const short = (await client.request('capabilities', 12, { agent: true })).result;
    assert.equal(short.executionEnabled, false);
    assert.equal(short.runtime, undefined);
    assert.deepEqual(short.exit1, { files: 'noMatch', ripgrep: 'noMatch', diff: 'different' });
    for (const args of [{ agent: 'true' }, { agent: true, compact: true }, { agent: true, script: true }]) {
      assert.equal((await client.request('capabilities', 13, args)).error.code, -32602);
    }
    assert.deepEqual((await client.request('capabilities', 14, { agent: false })).result, caps.result);
    assert.ok(JSON.stringify(grouped).length < JSON.stringify(caps.result).length / 3);
    const disabled = await client.request('execute', 3, { argv: ['echo', 'blocked'] });
    assert.equal(disabled.error.code, -32003);

    // Complete invalid JSON still receives a parse error when EOF terminates its frame.
    await client.write('{"jsonrpc":');
    client.child.stdin.end();
    assert.equal((await client.read()).error.code, -32700);
    await client.expectEnd();
  });

  await scenario('stdio agent handshake preserves session limits and authorization', 'stdio', false, async client => {
    for (const agent of ['true', 1, null]) {
      assert.equal((await client.request('initialize', 1, { protocolVersion: 1, agent })).error.code, -32602);
    }
    const reply = await client.request('initialize', 2, { protocolVersion: 1, agent: true });
    const { runtime, ...session } = reply.result.capabilities;
    const { runtime: full, ...expected } = (await client.request('capabilities', 3)).result;
    assert.deepEqual(session, expected);
    assert.equal(session.executionEnabled, false);
    assert.equal(session.scriptsEnabled, false);
    assert.equal(runtime.fallbackEnabled, false);
    assert.equal(runtime.components, undefined);
    assert.equal(runtime.registry, undefined);
    assert.ok(full.registry.commands.length > 6);
    assert.ok(Buffer.byteLength(JSON.stringify(reply)) < 1024);
    assert.equal((await client.request('execute', 4, { argv: ['echo', 'blocked'] })).error.code, -32003);
  });

  await scenario('copy agent examples directly into argv', 'stdio', true, async (client, root) => {
    const init = await client.request('initialize', 'init', { protocolVersion: 1, agent: true });
    const { runtime, executionEnabled, scriptsEnabled } = init.result.capabilities;
    assert.equal(executionEnabled, true);
    assert.equal(scriptsEnabled, windows);
    const view = (await client.request('capabilities', 'examples', { agent: true })).result;
    assert.equal(view.executionEnabled, true);
    const { executionEnabled: _, ...examples } = view;
    assert.deepEqual(runtime, { ...examples, fallbackEnabled: true });
    assert.equal(view.examples.length, 6);
    assert.ok(Buffer.byteLength(JSON.stringify(view)) < 512);
    await fs.mkdir(path.join(root, 'src'));
    await fs.writeFile(path.join(root, 'src/main.rs'), '// TODO\n'.repeat(30));
    await fs.writeFile(path.join(root, 'build.log'), 'ok\n'.repeat(8));
    await fs.writeFile(path.join(root, 'old.rs'), 'const N: i32 = 1;\n');
    await fs.writeFile(path.join(root, 'new.rs'), 'const N: i32 = 2;\n');
    for (const example of view.examples) {
      const name = example.argv[0];
      const result = (await client.request('execute', name, example)).result;
      assert.equal(result.termination, 'exited', name);
      assert.equal(result.exitCode, name === 'diff' ? 1 : 0, name);
      assert.equal(result.exitMeaning, name === 'diff' ? 'different' : undefined);
      assert.ok(result.captureComplete && !result.stdoutTruncated && result.stdoutText, name);
    }
  }, { fallback: true });

  await scenario('stdio compact output and byte budgets', 'stdio', true, async (client, root) => {
    const caps = (await client.request('capabilities', 'caps')).result;
    assert.equal(caps.scriptsEnabled, windows);
    if (!windows) {
      assert.deepEqual(caps.runtime.registry.dialects, ['argv']);
      const blocked = await client.request('execute', 'script', { script: 'mkdir unexpected' });
      assert.equal(blocked.error.code, -32003);
      await assert.rejects(fs.access(path.join(root, 'unexpected')), { code: 'ENOENT' });
    }
    const args = { argv: ['echo', '汉字'.repeat(1024)] };
    const full = (await client.request('execute', 1, args)).result;
    const compact = (await client.request('execute', 2, { ...args, outputFormat: 'compact' })).result;
    assert.equal(full.stdoutText, args.argv[1] + '\n');
    assert.equal(full.stdoutBase64, Buffer.from(full.stdoutText).toString('base64'));
    assert.equal(compact.stdout, full.stdoutText);
    assert.equal(compact.stdoutText, undefined);
    assert.equal(compact.stdoutBase64, undefined);
    assert.equal(compact.stderr, '');
    assert.equal(compact.exitCode, 0);
    const wire = result => Buffer.byteLength(JSON.stringify(result));
    assert.ok(wire(compact) < wire(full) / 2);
    console.log('receipt bytes full=' + wire(full) + ' compact=' + wire(compact));

    const request = (id, options) => client.request('execute', id, { ...args, outputFormat: 'compact', ...options });
    const partial = (await request(3, { maxOutputBytes: 1 })).result;
    assert.equal(partial.stdout, undefined);
    assert.equal(partial.stdoutBase64, Buffer.from(args.argv[1]).subarray(0, 1).toString('base64'));
    assert.equal(partial.stdoutTruncated, true);
    assert.equal(partial.captureComplete, true);
    const silent = (await request(4, { maxOutputBytes: 0 })).result;
    assert.equal(silent.stdout, '');
    assert.equal(silent.stdoutTruncated, true);
    assert.equal(silent.stderrTruncated, false);
    assert.equal((await request(5, { outputFormat: 'typo' })).error.code, -32602);
    assert.deepEqual((await request(6, { outputFormat: 'full' })).result, full);

    const bytes = Buffer.from([0xff, 0x00, 0x0a]);
    await fs.writeFile(path.join(root, 'binary.dat'), bytes);
    const binary = (await request(7, { argv: ['cat', 'binary.dat'] })).result;
    assert.equal(binary.stdoutBase64, bytes.toString('base64'));
    assert.equal(binary.stdout, undefined);
    assert.equal(binary.captureComplete, true);
    const timeout = (await request(8, { argv: ['sleep', '30'], timeoutMs: 100 })).result;
    assert.equal(timeout.termination, 'timedOut');
    assert.equal(timeout.captureComplete, false);
    assert.equal((await request(9, { argv: ['false'] })).result.exitCode, 1);
  });

  await scenario('MCP opt-in routes only before launch', 'mcp', true, async (client, root) => {
    await initializeMcp(client, '2025-11-25');
    const run = async (id, argv, failed = false) => receipt(await client.request('tools/call', id, {
      name: 'runanvil_run', arguments: { argv },
    }), failed);
    const absent = await run(2, ['omnidiff', '--json', 'a', 'b'], true);
    assert.equal(absent.code, 'component_unavailable');
    assert.equal(absent.executionState, 'notStarted');
    assert.equal(absent.phase, 'selection');
    await fs.writeFile(path.join(root, 'a'), 'one\n');
    await fs.writeFile(path.join(root, 'b'), 'two\n');
    const page = await run(6, ['files', '--sort', 'path', '--limit', '1']);
    assert.equal(page.filesHasMore, true);
    assert.equal(page.stdout, 'a\n');
    assert.equal(page.stdoutTruncated, false);
    const diff = await run(3, ['omnidiff', 'a', 'b']);
    assert.equal(diff.exitCode, 1);
    assert.equal(diff.fallback.selected, 'diff');
    assert.equal(diff.backend, windows ? 'fastsh' : 'system');
    const missing = await run(4, ['cat', 'missing']);
    assert.notEqual(missing.exitCode, 0);
    assert.equal(missing.fallback, undefined);
    const error = await run(5, ['files', '..'], true);
    assert.equal(error.phase, 'validation');
  }, { fallback: true });

  await scenario('MCP discovery default', 'mcp', false, async client => {
    await initializeMcp(client, '2025-11-25');
    const list = await client.request('tools/list', 1);
    assert.deepEqual(list.result.tools.map(tool => tool.name), ['runanvil_capabilities']);
    assert.equal(list.result.tools[0].inputSchema.properties.agent.type, 'boolean');
    const short = receipt(await client.request('tools/call', 'agent', {
      name: 'runanvil_capabilities', arguments: { agent: true },
    }));
    assert.equal(short.executionEnabled, false);
    assert.equal(short.examples.length, 6);
    assert.ok(Buffer.byteLength(JSON.stringify(short)) < 512);
    const caps = receipt(await client.request('tools/call', 2, { name: 'runanvil_capabilities' }));
    assert.equal(caps.executionEnabled, false);
    const compact = receipt(await client.request('tools/call', 4, {
      name: 'runanvil_capabilities', arguments: { compact: true },
    }));
    assert.ok(compact.runtime.registry.commandsByBackend.ripgrep.includes('ripgrep'));
    assert.equal(compact.runtime.registry.commands, undefined);
    assert.equal(compact.executionEnabled, false);
    const blocked = receipt(await client.request('tools/call', 3, {
      name: 'runanvil_run',
      arguments: { argv: ['echo', 'blocked'] },
    }), true);
    assert.equal(blocked.code, 'EXECUTION_DISABLED');
  });

  await scenario('MCP opt-in and byte preservation', 'mcp', true, async (client, root) => {
    await initializeMcp(client, '2025-06-18');
    const list = await client.request('tools/list', 1);
    assert.deepEqual(list.result.tools.map(tool => tool.name), ['runanvil_capabilities', 'runanvil_run']);
    const schema = list.result.tools[1].inputSchema;
    assert.equal('script' in schema.properties, windows);
    if (!windows) {
      assert.deepEqual(schema.required, ['argv']);
      const blocked = receipt(await client.request('tools/call', 'blocked', {
        name: 'runanvil_run',
        arguments: { script: 'mkdir unexpected' },
      }), true);
      assert.equal(blocked.code, 'SCRIPTS_DISABLED');
      await assert.rejects(fs.access(path.join(root, 'unexpected')), { code: 'ENOENT' });
    }
    const result = receipt(await client.request('tools/call', 2, {
      name: 'runanvil_run',
      arguments: { argv: ['echo', '中文输出'] },
    }));
    assert.equal(result.stdout, '中文输出\n');
    assert.equal(result.exitCode, 0);
    assert.equal(result.captureComplete, true);

    const bytes = Buffer.from([0xff, 0xf0, 0x00, 0x0a]);
    await fs.writeFile(path.join(root, 'bytes.bin'), bytes);
    const binary = receipt(await client.request('tools/call', 3, {
      name: 'runanvil_run',
      arguments: { argv: ['cat', 'bytes.bin'] },
    }));
    assert.equal(binary.exitCodeScope, 'process');
    assert.equal(binary.backend, windows ? 'coreutils' : 'system');
    assert.equal(binary.stdoutBase64, bytes.toString('base64'));
    assert.equal(binary.stdout, undefined);
  });

  if (!windows) {
    await scenario('stdio trusted shell', 'stdio', true, async client => {
      const init = await client.request('initialize', 1, { protocolVersion: 1 });
      assert.equal(init.result.capabilities.scriptsEnabled, true);
      const caps = (await client.request('capabilities', 2, { compact: true })).result;
      assert.equal(caps.scriptsEnabled, true);
      assert.deepEqual(caps.runtime.registry.dialects, ['argv', 'posix']);
      const command = { script: 'printf "ok"; printf "details" >&2; exit 19' };
      const result = (await client.request('execute', 3, { ...command, outputFormat: 'compact' })).result;
      assert.equal(result.stdout, 'ok');
      assert.equal(result.stderr, 'details');
      assert.equal(result.exitCodeScope, 'shell');
      assert.equal(result.exitCode, 19);
      assert.equal(result.backend, 'sh');
      assert.equal((await client.request('execute', 4, { ...command, argv: ['true'] })).error.code, -32602);
      const partial = (await client.request('execute', 5, { script: 'printf "ready"; sleep 30', timeoutMs: 1000 })).result;
      assert.equal(partial.termination, 'timedOut');
      assert.equal(partial.captureComplete, false);
      assert.equal(partial.stdoutText, 'ready');
    }, { scripts: true });

    await scenario('MCP trusted shell', 'mcp', true, async client => {
      await initializeMcp(client, '2025-11-25');
      const tool = (await client.request('tools/list', 1)).result.tools[1];
      assert.equal(tool.inputSchema.properties.script.type, 'string');
      assert.deepEqual(tool.inputSchema.oneOf, [{ required: ['argv'] }, { required: ['script'] }]);
      const caps = receipt(await client.request('tools/call', 2, { name: 'runanvil_capabilities' }));
      assert.equal(caps.scriptsEnabled, true);
      const result = receipt(await client.request('tools/call', 3, {
        name: 'runanvil_run',
        arguments: { script: "printf 'match\\nother\\n' | rg --no-config -n match" },
      }));
      assert.equal(result.backend, 'sh');
      assert.equal(result.stdout, '1:match\n');
    }, { scripts: true });
  }

  const blocking = (suffix = '') => ({ script: 'mkdir started' + suffix + '; sleep 30; mkdir late' + suffix });

  await scenario('stdio cancellation and active ID rejection', 'stdio', true, async (client, root) => {
    await client.send('execute', 'job', blocking());
    await waitDirectory(root, 'started');
    await client.send('ping', 'job');
    const duplicate = await client.read();
    assert.equal(duplicate.id, null);
    assert.equal(duplicate.error.code, -32600);
    await client.send('cancel', 'stop', { requestId: 'job' });
    const responses = new Map();
    for (let index = 0; index < 2; index++) {
      const response = await client.read();
      responses.set(response.id, response.result);
    }
    assert.equal(responses.get('stop').cancelled, true);
    assert.equal(responses.get('job').termination, 'cancelled');
    assert.equal(responses.get('job').backend, windows ? 'fastsh' : 'sh');
    await assert.rejects(fs.access(path.join(root, 'late')), { code: 'ENOENT' });
  }, { scripts: true });

  await scenario('MCP cancellation with no late reply', 'mcp', true, async (client, root) => {
    await initializeMcp(client, '2025-11-25');
    await client.send('tools/call', 1, {
      name: 'runanvil_run',
      arguments: blocking(),
    });
    await waitDirectory(root, 'started');
    await client.send('notifications/cancelled', undefined, { requestId: 1 });

    // The cancelled ID only becomes available once the worker settles.
    const deadline = performance.now() + WAIT_MS;
    let reply;
    do {
      await client.send('tools/list', 1);
      reply = await client.read();
      if (reply.id === 1) break;
      assert.equal(reply.id, null);
      assert.equal(reply.error.code, -32600);
      await sleep(20);
    } while (performance.now() < deadline);
    assert.equal(reply.id, 1, 'cancelled worker did not settle');
    assert.ok(Array.isArray(reply.result.tools), 'cancelled invocation sent an unexpected result');
    assert.ok((await client.request('ping', 2)).result);
    client.child.stdin.end();
    await client.expectEnd();
    await assert.rejects(fs.access(path.join(root, 'late')), { code: 'ENOENT' });
  }, { scripts: true });

  await scenario('bounded concurrency and EOF cleanup', 'stdio', true, async (client, root) => {
    const caps = await client.request('capabilities', 'limits');
    const limit = caps.result.maxConcurrentRequests;
    assert.equal(limit, 4);
    for (let index = 0; index < limit; index++) {
      await client.send('execute', index, blocking('-' + index));
    }
    await Promise.all(Array.from({ length: limit }, (_, index) => waitDirectory(root, 'started-' + index)));
    const rejected = await client.request('execute', 'over-capacity', { argv: ['true'] });
    assert.equal(rejected.error.code, -32004);
    client.child.stdin.end();
    await client.expectEnd();
    for (let index = 0; index < limit; index++) {
      await assert.rejects(fs.access(path.join(root, 'late-' + index)), { code: 'ENOENT' });
    }
  }, { scripts: true });

  await scenario('server exits when client abandons stdout', 'stdio', false, async client => {
    client.child.stdout.pause();
    const exited = new Promise(resolve => client.child.once('exit', code => resolve(code)));
    // Fill the bounded response queue and OS pipe, then abandon the read end.
    const frames = Array.from({ length: 512 }, (_, id) =>
      JSON.stringify({ jsonrpc: '2.0', id, method: 'capabilities' }) + '\n');
    client.child.stdin.end(frames.join(''));
    try {
      assert.equal(await bounded(exited, 'unread stdout shutdown'), 125);
    } finally {
      client.child.stdout.resume();
    }
  });
  return passed;
}

async function main() {
  assert.equal(process.argv.length, 3, 'Usage: node scripts/test-protocol.mjs <staged/runanvil.exe>');
  const exe = await fs.realpath(path.resolve(process.argv[2]));
  assert.ok((await fs.stat(exe)).isFile(), 'expected a staged executable');
  const tempRoot = await fs.realpath(os.tmpdir());
  const fixtures = await fs.mkdtemp(path.join(tempRoot, 'runanvil-protocol-'));
  try {
    const passed = await tests(exe, fixtures);
    console.log('PASS=' + passed + ' FAIL=0');
  } finally {
    const resolved = await fs.realpath(fixtures);
    assert.equal(path.dirname(resolved), tempRoot);
    assert.ok(path.basename(resolved).startsWith('runanvil-protocol-'));
    await fs.rm(resolved, { recursive: true });
  }
}

main().catch(error => {
  console.error(error);
  process.exitCode = 1;
});
