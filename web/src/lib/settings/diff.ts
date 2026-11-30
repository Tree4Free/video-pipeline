import type { JsonValue } from './schemas';

export interface Change {
  pointer: string;
  kind: 'added' | 'removed' | 'changed';
  before?: JsonValue;
  after?: JsonValue;
}

const isObject = (v: JsonValue): v is Record<string, JsonValue> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);

const esc = (k: string) => k.replace(/~/g, '~0').replace(/\//g, '~1');

function equal(a: JsonValue, b: JsonValue): boolean {
  if (a === b) return true;
  if (Array.isArray(a) && Array.isArray(b)) {
    return a.length === b.length && a.every((x, i) => equal(x, b[i]));
  }
  if (isObject(a) && isObject(b)) {
    const ka = Object.keys(a);
    return ka.length === Object.keys(b).length && ka.every((k) => k in b && equal(a[k], b[k]));
  }
  return false;
}

/** Changed paths between two config values; objects recursively, arrays as a whole. */
export function diffJson(a: JsonValue, b: JsonValue, pointer = ''): Change[] {
  if (isObject(a) && isObject(b)) {
    const out: Change[] = [];
    const keys = [...new Set([...Object.keys(a), ...Object.keys(b)])].sort();
    for (const k of keys) {
      const p = `${pointer}/${esc(k)}`;
      if (!(k in a)) out.push({ pointer: p, kind: 'added', after: b[k] });
      else if (!(k in b)) out.push({ pointer: p, kind: 'removed', before: a[k] });
      else out.push(...diffJson(a[k], b[k], p));
    }
    return out;
  }
  return equal(a, b) ? [] : [{ pointer, kind: 'changed', before: a, after: b }];
}
