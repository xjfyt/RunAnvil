// Source checkout by default. Pass an extracted runanvil executable to test its sibling module.
import assert from 'node:assert/strict';
import { realpathSync } from 'node:fs';
import path from 'node:path';
import { pathToFileURL } from 'node:url';

const moduleUrl = process.argv[2]
  ? pathToFileURL(path.join(path.dirname(realpathSync(process.argv[2])), 'clients/node/git-status.mjs'))
  : new URL('../clients/node/git-status.mjs', import.meta.url);
const { summarizeGitStatus: summarize } = await import(moduleUrl);
const fields = (...paths) => Buffer.from(paths.join('\0') + '\0');
const empty = {
  total: 0, staged: 0, unstaged: 0, conflicts: 0, untracked: 0, ignored: 0,
  renamed: 0, copied: 0, truncated: false, entries: [],
};
assert.deepEqual(summarize(Buffer.alloc(0)), empty);

const ordinary = fields(
  'M  index', ' M submodule', 'MM both', 'T  type', ' T link', 'A  added',
  ' A intent', 'AM edited', 'AD gone', 'D  deleted', ' D removed', '?? dir/', '!! build/',
);
assert.deepEqual(summarize(ordinary, { limit: 3 }), {
  ...empty, total: 13, staged: 7, unstaged: 7, untracked: 1, ignored: 1, truncated: true,
  entries: [['M ', 'index'], [' M', 'submodule'], ['MM', 'both']],
});
const unmerged = ['DD', 'AU', 'UD', 'UA', 'DU', 'AA', 'UU'];
assert.deepEqual(summarize(fields(...unmerged.map(xy => xy + ' name')), { limit: 0 }), {
  ...empty, total: 7, conflicts: 7, truncated: true,
});

const moved = fields(
  'RM  new -> target \n', '?? old', 'C  copy', 'original',
  ' R next', 'previous', ' C cloned', 'from', '?? \ufeff中文\t"\\\r\n ',
);
const expected = {
  ...empty, total: 5, staged: 2, unstaged: 3, untracked: 1, renamed: 2, copied: 2,
  entries: [
    ['RM', ' new -> target \n', '?? old'], ['C ', 'copy', 'original'],
    [' R', 'next', 'previous'], [' C', 'cloned', 'from'], ['??', '\ufeff中文\t"\\\r\n '],
  ],
};
const padded = new Uint8Array(Buffer.concat([Buffer.from('X'), moved, Buffer.from('Y')]));
const original = padded.slice();
assert.deepEqual(summarize(padded.subarray(1, -1), { limit: 5 }), expected);
assert.deepEqual(padded, original);
assert.deepEqual(summarize(moved, { limit: 1 }), {
  ...expected, truncated: true, entries: expected.entries.slice(0, 1),
});

const binary = Buffer.concat([
  Buffer.from('R  '), Buffer.from([255, 0, 0xc3, 0x28, 0]), fields('?? \ufffd'),
]);
assert.deepEqual(summarize(binary).entries, [
  ['R ', { base64: '/w==' }, { base64: 'wyg=' }], ['??', '\ufffd'],
]);

// A valid preview must never hide a malformed tail.
for (const bad of [
  Buffer.from(' M unfinished'), Buffer.from('M '), Buffer.from('R  new\0unfinished'),
  fields('M  '), fields('C  copy'), fields(' R new', ''), fields('?? name', ''),
  fields('## main'), fields('1 .M N... 100644'), fields('M! name'), fields('   name'),
  fields('UM name'), fields(' M\tsecret'), Buffer.from([0xcd, 32, 32, 120, 0]),
]) {
  assert.throws(() => summarize(Buffer.concat([fields('?? ok'), bad]), { limit: 1 }), SyntaxError);
}
for (const input of ['?? a\0', {}, null, new ArrayBuffer(5)]) {
  assert.throws(() => summarize(input), TypeError);
}
for (const limit of [-1, 0.5, 1001, null, '1', Infinity, NaN]) {
  assert.throws(() => summarize(ordinary, { limit }), RangeError);
}
const large = Buffer.alloc(16 * 1024 * 1024 + 1, 97);
large.write('?? ', 1);
large[large.length - 1] = 0;
assert.deepEqual(summarize(large.subarray(1), { limit: 0 }), {
  ...empty, total: 1, untracked: 1, truncated: true,
});
assert.throws(() => summarize(large), RangeError);

const sample = fields(...Array.from({ length: 1000 }, (_, i) => ' M packages/module-' + i + '/src/index.ts'));
const preview = summarize(sample);
assert.equal(preview.entries.length, 20);
assert.equal(preview.total, 1000);
assert.equal(preview.unstaged, 1000);
assert.equal(preview.truncated, true);
assert.equal(summarize(sample, { limit: 1000 }).truncated, false);
const jsonBytes = Buffer.byteLength(JSON.stringify(preview));
assert.ok(jsonBytes < sample.length);
console.log('PASS git status summary (1000 records, %d raw bytes, %d JSON bytes)', sample.length, jsonBytes);
