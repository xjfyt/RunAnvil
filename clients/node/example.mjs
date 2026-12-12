// Usage: node clients/node/example.mjs <runanvil executable> <trusted directory>
import path from 'node:path';
import { openRunAnvil } from './runanvil.mjs';

const [, , exe, dir] = process.argv;
if (!exe || !dir) throw new Error('provide a runtime and a trusted working directory');
await using client = await openRunAnvil({ executable: path.resolve(exe), root: path.resolve(dir) });

const results = await client.executeMany([
  { argv: ['echo', 'hello world'] },
  { argv: ['ripgrep', '--version'], maxOutputBytes: 4096 },
], { deadlineMs: 5000 });
for (const [index, result] of results.entries()) {
  if (result.status === 'rejected') {
    console.error('request failed', index, result.reason.code, { sent: result.reason.sent });
    process.exitCode = 1;
    continue;
  }
  const row = result.value;
  if (row.exitCode !== 0 || row.termination !== 'exited' || row.stdoutTruncated || row.stderrTruncated || !row.captureComplete) {
    console.error('command did not return a complete result', index, row.termination, row.exitCode);
    process.exitCode = 1;
    continue;
  }
  process.stdout.write(row.stdout ?? Buffer.from(row.stdoutBase64, 'base64'));
}
