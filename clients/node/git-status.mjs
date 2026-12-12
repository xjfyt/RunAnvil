// Pure conversion of complete git status --porcelain=v1 -z stdout.
import { Buffer, isUtf8 } from 'node:buffer';

const MAX_BYTES = 16 * 1024 * 1024;
const UNMERGED = new Set(['DD', 'AU', 'UD', 'UA', 'DU', 'AA', 'UU']);
const TRACKED = /^(?:[MTARC][ MTD]| [AMTDRC]|D )$/;

function endOfPath(bytes, start) {
  const end = bytes.indexOf(0, start);
  if (end <= start) throw new SyntaxError('Expected a nonempty NUL-terminated path at byte ' + start);
  return end;
}

function pathValue(bytes, start, end) {
  const path = bytes.subarray(start, end);
  return isUtf8(path) ? path.toString('utf8') : { base64: path.toString('base64') };
}

/**
 * Count all status records, retaining at most limit tuples [XY, path, originalPath?].
 * The caller must check Git's exit status and capture completeness before calling.
 */
export function summarizeGitStatus(bytes, { limit = 20 } = {}) {
  if (!(bytes instanceof Uint8Array)) throw new TypeError('Expected a Buffer or Uint8Array');
  if (bytes.byteLength > MAX_BYTES) throw new RangeError('Git status input exceeds 16 MiB');
  if (!Number.isSafeInteger(limit) || limit < 0 || limit > 1000) {
    throw new RangeError('limit must be an integer in [0, 1000]');
  }
  const input = Buffer.from(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const result = {
    total: 0, staged: 0, unstaged: 0, conflicts: 0, untracked: 0, ignored: 0,
    renamed: 0, copied: 0, truncated: false, entries: [],
  };
  let offset = 0;
  while (offset < input.length) {
    // latin1 preserves high bits, so malformed status bytes cannot alias ASCII.
    const xy = input.toString('latin1', offset, offset + 2);
    if (input[offset + 2] !== 32) throw new SyntaxError('Expected XY and a space at byte ' + offset);
    if (xy === '??') result.untracked++;
    else if (xy === '!!') result.ignored++;
    else if (UNMERGED.has(xy)) result.conflicts++;
    else if (TRACKED.test(xy)) {
      if (xy[0] !== ' ') result.staged++;
      if (xy[1] !== ' ') result.unstaged++;
    } else {
      throw new SyntaxError('Invalid porcelain v1 status at byte ' + offset);
    }

    // -z puts the destination first. The second field is a bare path, even
    // when it starts with what looks like another record's XY prefix.
    const path = offset + 3;
    const end = endOfPath(input, path);
    const renamed = xy.includes('R');
    const copied = xy.includes('C');
    if (renamed) result.renamed++;
    if (copied) result.copied++;
    const from = end + 1;
    offset = renamed || copied ? endOfPath(input, from) + 1 : from;
    if (result.total < limit) {
      const entry = [xy, pathValue(input, path, end)];
      if (offset > from) entry.push(pathValue(input, from, offset - 1));
      result.entries.push(entry);
    }
    result.total++;
  }
  result.truncated = result.total > limit;
  return result;
}
