// A local v1 JSON-RPC connection. One trusted root and one child per client.
import childProcess from 'node:child_process';
import { isAbsolute } from 'node:path';

const MAX_REQUEST = 64 * 1024;
const MAX_BATCH = 64;
const DEFAULT_OUTPUT = 64 * 1024;
const MAX_BATCH_OUTPUT = 2 * MAX_BATCH * DEFAULT_OUTPUT;
// Both streams may contain 1 MiB of JSON-escaped control characters and Base64.
const MAX_REPLY = 16 * 1024 * 1024;
const GRACE_MS = 3_000;
const FIELDS = new Set(['argv', 'script', 'cwd', 'timeoutMs', 'maxOutputBytes', 'outputFormat']);

export class RunAnvilError extends Error {
  constructor(code, message, sent = false, rpc) {
    super(message);
    this.name = 'RunAnvilError';
    this.code = code;
    this.sent = sent; // The server may have acted even if the reply was lost.
    if (rpc) {
      this.rpcCode = rpc.code;
      this.data = rpc.data;
    }
  }
}

function integer(value, min, max, name) {
  if (!Number.isSafeInteger(value) || value < min || value > max) {
    throw new RangeError(name + ' must be an integer in [' + min + ', ' + max + ']');
  }
  return value;
}

// A response can span arbitrary UTF-8 boundaries. Limit memory before decoding.
function frames(onFrame) {
  const decoder = new TextDecoder('utf-8', { fatal: true });
  let partial = Buffer.alloc(0);
  let used = 0;
  return bytes => {
    let offset = 0;
    while (offset < bytes.length) {
      const lf = bytes.indexOf(10, offset);
      const part = bytes.subarray(offset, lf < 0 ? bytes.length : lf);
      offset += part.length + 1;
      const size = used + part.length;
      if (size > MAX_REPLY) throw new Error('oversized reply');
      if (used || lf < 0) {
        if (size > partial.length) {
          const next = Buffer.allocUnsafe(Math.max(size, Math.min(MAX_REPLY, partial.length * 2)));
          partial.copy(next, 0, 0, used);
          partial = next;
        }
        part.copy(partial, used);
        if (lf < 0) {
          used = size;
          return;
        }
      }
      const frame = used ? partial.subarray(0, size) : part;
      used = 0;
      if (partial.length > MAX_REQUEST) partial = Buffer.alloc(0);
      onFrame(JSON.parse(decoder.decode(frame)));
    }
  };
}

function validateReceipt(value, format) {
  const stream = key => {
    const text = typeof value[key] === 'string';
    const bytes = typeof value[key + 'Base64'] === 'string';
    return typeof value[key + 'Truncated'] === 'boolean'
      && (format === 'compact' ? text !== bytes : bytes);
  };
  return value && ['exited', 'timedOut', 'cancelled'].includes(value.termination)
    && (value.exitCode === null || Number.isInteger(value.exitCode))
    && ['process', 'shell'].includes(value.exitCodeScope)
    && typeof value.captureComplete === 'boolean' && typeof value.backend === 'string'
    && stream('stdout') && stream('stderr');
}

function agentView(view) {
  if (view?.schemaVersion !== 1 || view.executionEnabled !== true || !Array.isArray(view.examples)) {
    throw new RunAnvilError('incompatible', 'runtime does not support agent examples', true);
  }
  return view;
}

/**
 * Open one local execution session. Call close() in finally, or use await using.
 * Paths must be absolute. Keep sessions separate across trust boundaries.
 */
export async function openRunAnvil({
  executable, root, allowScripts = false, allowFallback = false, concurrency = 4, maxQueue = 32,
  startupTimeoutMs = 10_000, agent = false,
}) {
  if (!isAbsolute(executable) || !isAbsolute(root)) throw new TypeError('absolute paths required');
  if (typeof agent !== 'boolean') throw new TypeError('agent must be boolean');
  if (typeof allowFallback !== 'boolean') throw new TypeError('allowFallback must be boolean');
  if (typeof allowScripts !== 'boolean') throw new TypeError('allowScripts must be boolean');
  integer(concurrency, 1, 4, 'concurrency');
  integer(maxQueue, 0, 256, 'maxQueue');
  integer(startupTimeoutMs, 1, 300_000, 'startupTimeoutMs');

  const args = ['--root', root, 'serve', 'stdio', '--allow-execution'];
  if (allowFallback) args.push('--allow-fallback');
  if (allowScripts && process.platform !== 'win32') args.push('--allow-scripts');
  const proc = childProcess.spawn(executable, args, {
    cwd: root, windowsHide: true, shell: false, stdio: ['pipe', 'pipe', 'ignore'],
  });
  const pending = new Map();
  const waiting = [];
  const closed = Promise.withResolvers();
  let id = 0;
  let maxBytes = MAX_REQUEST;
  let blocked = false;
  let stopped = false;
  let forced = false;
  let killTimer;

  function clean(job) {
    clearTimeout(job.timer);
    job.signal?.removeEventListener('abort', job.abort);
  }

  function stop(code, reason) {
    if (stopped) return;
    stopped = true;
    for (const job of [...pending.values(), ...waiting]) {
      clean(job);
      job.reject(new RunAnvilError(code, reason, pending.has(job.id)));
    }
    pending.clear();
    waiting.length = 0;
    proc.stdin.end();
    killTimer = setTimeout(() => {
      forced = true;
      proc.kill('SIGKILL');
      proc.stdin.destroy();
      proc.stdout.destroy();
    }, GRACE_MS);
  }

  function pump() {
    while (!stopped && !blocked && waiting.length) {
      const job = waiting[0];
      if (job.method !== 'cancel' && pending.size >= concurrency) return;
      if (performance.now() >= job.expires) {
        job.expire();
        continue;
      }
      waiting.shift();
      pending.set(job.id, job);
      try {
        blocked = !proc.stdin.write(job.frame);
      } catch {
        stop('disconnected', 'cannot write to runtime');
      }
    }
  }

  function checkSession(signal) {
    if (stopped) throw new RunAnvilError('closed', 'client is closed');
    if (signal?.aborted) throw new RunAnvilError('aborted', 'request aborted');
  }

  function encode(method, params) {
    const frame = JSON.stringify({ jsonrpc: '2.0', id: ++id, method, params });
    if (Buffer.byteLength(frame) > maxBytes) throw new RunAnvilError('frame_too_large', 'request exceeds frame limit');
    return { id, format: params.outputFormat, frame: frame + '\n' };
  }

  function request(method, params, deadlineMs, signal, prepared) {
    checkSession(signal);
    const queued = method === 'execute' || method === 'capabilities';
    if (queued && (blocked || pending.size >= concurrency) && waiting.length >= maxQueue) {
      throw new RunAnvilError('queue_full', 'client queue is full');
    }
    const job = {
      ...Promise.withResolvers(), ...(prepared ?? encode(method, params)),
      method, signal, expires: performance.now() + deadlineMs,
    };
    function cancel(code) {
      if (!queued) {
        stop(code, method + ' deadline exceeded');
        return;
      }
      clean(job);
      const sent = pending.has(job.id);
      const action = method === 'execute' ? 'execution' : 'discovery';
      job.reject(new RunAnvilError(code, action + ' ' + code, sent));
      if (!sent) {
        waiting.splice(waiting.indexOf(job), 1);
        return;
      }
      // Keep the original slot until the terminal receipt arrives. A cancel
      // acknowledgement only confirms the server received the cancellation.
      job.timer = setTimeout(() => stop('disconnected', action + ' did not settle'), GRACE_MS);
      if (method === 'capabilities') return; // Discovery has no cancellable child.
      request('cancel', { requestId: job.id }, GRACE_MS)
        .catch(() => stop('disconnected', 'cancellation failed'));
    }
    job.expire = () => cancel('deadline_exceeded');
    job.abort = () => cancel('aborted');
    signal?.addEventListener('abort', job.abort, { once: true });
    job.timer = setTimeout(job.expire, deadlineMs);
    if (method === 'cancel') waiting.unshift(job);
    else waiting.push(job);
    pump();
    return job.promise;
  }

  const receive = frames(reply => {
    if (stopped) return;
    const job = pending.get(reply?.id);
    const { result, error } = reply;
    if (!job || reply.jsonrpc !== '2.0' || (result === undefined) === (error === undefined)
      || (error !== undefined && (!Number.isInteger(error?.code) || typeof error.message !== 'string'))
      || (!error && job.method === 'execute' && !validateReceipt(result, job.format))
      || (!error && job.method === 'cancel' && typeof result?.cancelled !== 'boolean')) {
      throw new Error('invalid response');
    }
    clean(job);
    pending.delete(job.id);
    if (error) job.reject(new RunAnvilError('rpc_error', error.message, true, error));
    else job.resolve(result);
    pump();
  });
  proc.stdout.on('data', chunk => {
    if (stopped) return;
    try { receive(chunk); } catch { stop('protocol_error', 'invalid JSON-RPC reply'); }
  });
  proc.stdin.on('drain', () => { blocked = false; pump(); });
  for (const emitter of [proc, proc.stdin, proc.stdout]) {
    emitter.on('error', error => stop('disconnected', error.message));
  }
  proc.stdout.on('end', () => stop('disconnected', 'runtime ended the connection'));
  proc.once('close', (code, signal) => {
    stop('disconnected', 'runtime exited');
    clearTimeout(killTimer);
    closed.resolve({ code, signal, forced });
  });
  const close = () => {
    stop('closed', 'client closed');
    return closed.promise;
  };

  let init, agentSnapshot;
  try {
    const params = { protocolVersion: 1 };
    if (agent) params.agent = true;
    init = await request('initialize', params, startupTimeoutMs);
    const caps = init?.capabilities;
    if (init?.protocolVersion !== 1 || init.serverInfo?.name !== 'RunAnvil'
      || (allowFallback && caps?.runtime?.fallbackEnabled !== true)
      || caps?.executionEnabled !== true || !Array.isArray(caps.outputFormats)
      || !caps.outputFormats.includes('compact') || !Number.isSafeInteger(caps.maxConcurrentRequests)
      || caps.maxConcurrentRequests < 1 || !Number.isSafeInteger(caps.maxRequestBytes)
      || caps.maxRequestBytes < 128 || (allowScripts && !(caps.scriptsEnabled
        ?? (process.platform === 'win32' && caps.runtime?.components?.fastsh?.configured)))) {
      throw new RunAnvilError('incompatible', 'runtime does not support the requested session');
    }
    concurrency = Math.min(concurrency, caps.maxConcurrentRequests);
    maxBytes = Math.min(maxBytes, caps.maxRequestBytes);
    // Older servers ignore agent and send their full registry. Keep live discovery there.
    if (agent && caps.runtime?.examples !== undefined) {
      const { schemaVersion, examples, exit1, limits } = caps.runtime;
      agentSnapshot = structuredClone(agentView({
        schemaVersion, examples, exit1, limits, executionEnabled: caps.executionEnabled,
      }));
    }
    if (stopped) throw new RunAnvilError('disconnected', 'runtime ended during startup');
  } catch (error) {
    await close();
    throw error;
  }

  function prepare(params) {
    if (!params || Object.keys(params).some(key => !FIELDS.has(key))) throw new TypeError('invalid execute parameters');
    const options = { outputFormat: 'compact', ...params };
    if ((options.script === undefined) === (options.argv === undefined)) throw new TypeError('pass argv or script');
    if (options.script !== undefined) {
      if (!allowScripts) throw new RunAnvilError('scripts_disabled', 'open with allowScripts: true');
      if (typeof options.script !== 'string') throw new TypeError('expected script string');
    } else {
      if (!Array.isArray(options.argv) || options.argv.length > 512) throw new TypeError('invalid argv');
      options.argv = [...options.argv];
      if (options.argv.some(arg => typeof arg !== 'string')) throw new TypeError('expected string arguments');
    }
    if (options.cwd !== undefined && typeof options.cwd !== 'string') throw new TypeError('expected cwd string');
    if (options.maxOutputBytes !== undefined) integer(options.maxOutputBytes, 0, 1_048_576, 'maxOutputBytes');
    if (!['compact', 'full'].includes(options.outputFormat)) throw new TypeError('invalid output format');
    const budget = integer(options.timeoutMs ?? 60_000, 1, 300_000, 'timeoutMs');
    return { options, budget };
  }

  async function execute(params, { signal, deadlineMs } = {}) {
    if (signal !== undefined && !(signal instanceof AbortSignal)) throw new TypeError('expected AbortSignal');
    const { options, budget } = prepare(params);
    const deadline = integer(deadlineMs ?? budget + 5_000, 1, 600_000, 'deadlineMs');
    return request('execute', options, deadline, signal);
  }

  // Independent work only. Reserve IDs and freeze each wire frame before the first
  // write, so later mutations or local validation errors cannot split a batch.
  async function executeMany(requests, { signal, deadlineMs, concurrency: width = concurrency } = {}) {
    if (!Array.isArray(requests)) throw new TypeError('expected an array of requests');
    if (signal !== undefined && !(signal instanceof AbortSignal)) throw new TypeError('expected AbortSignal');
    const count = integer(requests.length, 0, MAX_BATCH, 'batch size');
    const workers = Math.min(count, concurrency, integer(width, 1, 4, 'concurrency'));
    const expires = deadlineMs === undefined ? null : performance.now() + integer(deadlineMs, 1, 600_000, 'deadlineMs');
    let output = 0;
    const jobs = Array.from({ length: count }, (_, index) => {
      const { options, budget } = prepare(requests[index]);
      options.maxOutputBytes ??= DEFAULT_OUTPUT;
      output += 2 * options.maxOutputBytes;
      if (output > MAX_BATCH_OUTPUT) throw new RangeError('batch output budget exceeds 8 MiB');
      return { prepared: encode('execute', options), budget };
    });
    let next = 0, expired = false;
    const results = new Array(count);
    async function worker() {
      while (next < count) {
        const index = next++;
        const { prepared, budget } = jobs[index];
        try {
          const remaining = expires === null ? budget + 5_000 : expires - performance.now();
          if (expired || remaining <= 0) throw new RunAnvilError('deadline_exceeded', 'batch deadline exceeded');
          const value = await request('execute', null, remaining, signal, prepared);
          results[index] = { status: 'fulfilled', value };
        } catch (reason) {
          if (expires !== null && reason.code === 'deadline_exceeded') expired = true;
          results[index] = { status: 'rejected', reason };
        }
      }
    }
    await Promise.all(Array.from({ length: workers }, worker));
    return results;
  }

  async function agentCapabilities({ signal, deadlineMs = 10_000 } = {}) {
    if (signal !== undefined && !(signal instanceof AbortSignal)) throw new TypeError('expected AbortSignal');
    integer(deadlineMs, 1, 600_000, 'deadlineMs');
    if (agentSnapshot) {
      checkSession(signal);
      return structuredClone(agentSnapshot);
    }
    return agentView(await request('capabilities', { agent: true }, deadlineMs, signal));
  }
  return {
    pid: proc.pid, serverInfo: init.serverInfo, capabilities: init.capabilities,
    agentCapabilities, execute, executeMany, close, closed: closed.promise, [Symbol.asyncDispose]: close,
  };
}
