/**
 * RFC 4122 / RFC 9562 UUID v4.
 *
 * `crypto.randomUUID` only exists in secure contexts (HTTPS or localhost), but the UI is
 * served over plain HTTP on the LAN. `crypto.getRandomValues` is available everywhere, so
 * use it as a fallback. Checked at call time (not cached) so tests can stub either path.
 */
export function uuidV4(): string {
  if (typeof globalThis.crypto?.randomUUID === 'function') {
    return globalThis.crypto.randomUUID();
  }
  const b = globalThis.crypto.getRandomValues(new Uint8Array(16));
  b[6] = ((b[6] ?? 0) & 0x0f) | 0x40; // version 4
  b[8] = ((b[8] ?? 0) & 0x3f) | 0x80; // variant 10xx
  const h = Array.from(b, (x) => x.toString(16).padStart(2, '0'));
  return `${h.slice(0, 4).join('')}-${h.slice(4, 6).join('')}-${h.slice(6, 8).join('')}-${h.slice(8, 10).join('')}-${h.slice(10).join('')}`;
}
