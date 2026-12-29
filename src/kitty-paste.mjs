// Checks that a TUI input field shows a typed text as one input, also when the TUI folded the paste into placeholders.

const IGNORED = /[\s│┃>›❯]/g;
// A long paste can display several adjacent placeholders followed by a plain tail.
// agy shows `[Pasted text #1 +12 lines]`; mcode shows `[paste #1 +24 lines]` and `[paste #1 2048 chars]`.
const PASTED_CHUNK = /^\s*\[(?:Pasted\s+text|paste)\s+#\d+\s+(?:(\d+)\s+chars?|\+(\d+)\s+lines?)\]/;
const PASTE_CHUNK_LIMIT = 2048;

export const collapse = (text) => text.replace(IGNORED, '');

// Whether the field lines (`zone`) show `text` as one input: the complete text, its end under an `↑ N more lines` head,
// or paste placeholders whose line or character counts fit the text, followed by a plain tail that ends the text.
export function typedAsOne(text, zone) {
  const flat = collapse(text);
  const joined = collapse(zone.join(''));
  if (!joined) return false;
  if (flat === joined) return true;
  if (/^↑\s*\d+\s+more\s+lines?$/.test(zone[0] ?? '')) {
    const tail = collapse(zone.slice(1).join(''));
    return Boolean(tail) && flat.endsWith(tail);
  }

  let rest = zone.join('\n');
  let chunks = 0, chars = 0, lines = 0;
  let token;
  while ((token = PASTED_CHUNK.exec(rest))) {
    const count = Number(token[1] ?? token[2]);
    if (!Number.isSafeInteger(count) || count < 1) return false;
    if (token[1]) chars += count;
    else lines += count;
    chunks++;
    rest = rest.slice(token[0].length);
  }
  if (!chunks) return false;
  const tail = collapse(rest);
  const raw = rest.replaceAll('\n', ''); // Screen wraps do not add characters to the paste.
  if (lines) {
    const tailLines = tail ? rest.trim().split('\n').length : 0;
    return raw.length <= PASTE_CHUNK_LIMIT && flat.endsWith(tail)
      && Math.abs(lines + tailLines - text.split('\n').length) <= chunks;
  }

  // The counter can be UTF-16 code units, Go runes, or UTF-8 bytes. Slice at a boundary in the same unit.
  const points = [...text];
  const byteOffsets = new Map([[0, 0]]);
  let bytes = 0, offset = 0;
  for (const point of points) {
    bytes += Buffer.byteLength(point);
    offset += point.length;
    byteOffsets.set(bytes, offset);
  }
  const tailPoints = [...raw].length, tailBytes = Buffer.byteLength(raw);
  for (let n = Math.max(0, chars - chunks); n <= chars + chunks && n <= bytes; n++) {
    const byteOffset = byteOffsets.get(n);
    if ((n <= text.length && chars + raw.length + chunks >= text.length && collapse(text.slice(n)) === tail)
      || (n <= points.length && chars + tailPoints + chunks >= points.length && collapse(points.slice(n).join('')) === tail)
      || (byteOffset !== undefined && chars + tailBytes + chunks >= bytes && collapse(text.slice(byteOffset)) === tail)) return true;
  }
  return false;
}
