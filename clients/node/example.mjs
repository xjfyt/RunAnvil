// Usage: node clients/node/example.mjs <runanvil executable> <trusted directory>
import path from 'node:path';
import { openRunAnvil } from './runanvil.mjs';

const [, , exe, dir] = process.argv;
if (!exe || !dir) throw new Error('provide a runtime and a trusted working directory');
await using client = await openRunAnvil({ executable: path.resolve(exe), root: path.resolve(dir) });

const results = await Promise.all([
  client.execute({ argv: ['echo', 'hello world'] }),
  client.execute({ argv: ['ripgrep', '--version'], maxOutputBytes: 4096 }, { deadlineMs: 5000 }),
]);
for (const row of results) {
  if (row.exitCode !== 0 || row.termination !== 'exited' || row.stdoutTruncated || !row.captureComplete) {
    throw new Error('command did not return a complete result: ' + JSON.stringify(row));
  }
  process.stdout.write(row.stdout ?? Buffer.from(row.stdoutBase64, 'base64'));
}
