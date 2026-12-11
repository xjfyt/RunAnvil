import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import fs from 'node:fs/promises';
import os from 'node:os';
import path from 'node:path';
import { createInterface } from 'node:readline';
import { setTimeout as sleep } from 'node:timers/promises';

const FRAME_LIMIT = 64 * 1024;
const WAIT_MS = 12_000;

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
  constructor(exe, root, protocol, enabled) {
    const args = ['--root', root, 'serve', protocol];
    if (enabled) args.push('--allow-execution');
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
  async function scenario(label, protocol, enabled, body) {
    const root = path.join(fixtures, label);
    await fs.mkdir(root);
    const client = new Client(exe, root, protocol, enabled);
    try {
      await body(client, root);
      console.log('PASS ' + label);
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
    const caps = await client.request('capabilities', 2);
    assert.equal(caps.result.maxRequestBytes, FRAME_LIMIT);
    assert.equal(caps.result.runtime.components.fastsh.configured, true);
    const disabled = await client.request('execute', 3, { argv: ['echo', 'blocked'] });
    assert.equal(disabled.error.code, -32003);

    // Complete invalid JSON still receives a parse error when EOF terminates its frame.
    await client.write('{"jsonrpc":');
    client.child.stdin.end();
    assert.equal((await client.read()).error.code, -32700);
    await client.expectEnd();
  });

  await scenario('MCP discovery default', 'mcp', false, async client => {
    await initializeMcp(client, '2025-11-25');
    const list = await client.request('tools/list', 1);
    assert.deepEqual(list.result.tools.map(tool => tool.name), ['runanvil_capabilities']);
    const caps = receipt(await client.request('tools/call', 2, { name: 'runanvil_capabilities' }));
    assert.equal(caps.executionEnabled, false);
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
    assert.equal(binary.backend, 'coreutils');
    assert.equal(binary.stdoutBase64, bytes.toString('base64'));
    assert.equal(binary.stdout, undefined);
  });

  const blockingScript = 'mkdir started; sleep 30; mkdir late';

  await scenario('stdio cancellation and active ID rejection', 'stdio', true, async (client, root) => {
    await client.send('execute', 'job', { script: blockingScript });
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
    await assert.rejects(fs.access(path.join(root, 'late')), { code: 'ENOENT' });
  });

  await scenario('MCP cancellation with no late reply', 'mcp', true, async (client, root) => {
    await initializeMcp(client, '2025-11-25');
    await client.send('tools/call', 1, {
      name: 'runanvil_run',
      arguments: { script: blockingScript },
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
  });

  await scenario('bounded concurrency and EOF cleanup', 'stdio', true, async (client, root) => {
    const caps = await client.request('capabilities', 'limits');
    const limit = caps.result.maxConcurrentRequests;
    assert.equal(limit, 4);
    for (let index = 0; index < limit; index++) {
      await client.send('execute', index, {
        script: 'mkdir started-' + index + '; sleep 30; mkdir late-' + index,
      });
    }
    await Promise.all(Array.from({ length: limit }, (_, index) => waitDirectory(root, 'started-' + index)));
    const rejected = await client.request('execute', 'over-capacity', { argv: ['true'] });
    assert.equal(rejected.error.code, -32004);
    client.child.stdin.end();
    await client.expectEnd();
    for (let index = 0; index < limit; index++) {
      await assert.rejects(fs.access(path.join(root, 'late-' + index)), { code: 'ENOENT' });
    }
  });
}

async function main() {
  assert.equal(process.argv.length, 3, 'Usage: node scripts/test-protocol.mjs <staged/runanvil.exe>');
  const exe = await fs.realpath(path.resolve(process.argv[2]));
  assert.ok((await fs.stat(exe)).isFile(), 'expected a staged executable');
  const tempRoot = await fs.realpath(os.tmpdir());
  const fixtures = await fs.mkdtemp(path.join(tempRoot, 'runanvil-protocol-'));
  try {
    await tests(exe, fixtures);
    console.log('PASS=6 FAIL=0');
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
