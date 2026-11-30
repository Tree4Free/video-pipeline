import type { JsonObject, JsonValue } from './schemas';

const isObject = (v: JsonValue): v is JsonObject =>
  typeof v === 'object' && v !== null && !Array.isArray(v);

/**
 * Port of `vp_common::config::merge_defaults`: objects are merged recursively,
 * everything else (arrays, scalars, `null`) replaces the default.
 */
export function mergeDefaults(defaults: JsonValue, overrides: JsonValue): JsonValue {
  if (isObject(defaults) && isObject(overrides)) {
    const out: JsonObject = { ...defaults };
    for (const [k, ov] of Object.entries(overrides)) {
      out[k] = k in defaults ? mergeDefaults(defaults[k], ov) : ov;
    }
    return out;
  }
  return overrides;
}

/** Split a JSON Pointer into unescaped segments (`''` → `[]`). */
export function parsePointer(pointer: string): string[] {
  if (pointer === '') return [];
  return pointer
    .slice(1)
    .split('/')
    .map((s) => s.replace(/~1/g, '/').replace(/~0/g, '~'));
}

export function joinPointer(base: string, key: string): string {
  return `${base}/${key.replace(/~/g, '~0').replace(/\//g, '~1')}`;
}

export function getAt(value: JsonValue, pointer: string): JsonValue {
  let cur = value;
  for (const seg of parsePointer(pointer)) {
    if (!isObject(cur) && !Array.isArray(cur)) return undefined;
    cur = (cur as Record<string, JsonValue>)[seg];
  }
  return cur;
}

export function hasAt(value: JsonValue, pointer: string): boolean {
  const segs = parsePointer(pointer);
  let cur = value;
  for (const seg of segs) {
    if (!isObject(cur) || !(seg in cur)) return false;
    cur = cur[seg];
  }
  return true;
}

/** Immutable set; creates intermediate objects. Pointer `''` replaces the whole value. */
export function setAt(value: JsonObject, pointer: string, next: JsonValue): JsonObject {
  const segs = parsePointer(pointer);
  if (segs.length === 0) return isObject(next) ? next : value;
  const [head = '', ...rest] = segs;
  const child = isObject(value[head]) ? (value[head] as JsonObject) : {};
  return {
    ...value,
    [head]: rest.length === 0 ? next : setAt(child, `/${rest.join('/')}`, next)
  };
}

/** Immutable removal; empty parent objects are pruned so only real overrides remain. */
export function removeAt(value: JsonObject, pointer: string): JsonObject {
  const segs = parsePointer(pointer);
  if (segs.length === 0) return {};
  const [head = '', ...rest] = segs;
  if (!(head in value)) return value;
  const out = { ...value };
  if (rest.length === 0) {
    delete out[head];
    return out;
  }
  const child = out[head];
  if (!isObject(child)) return value;
  const pruned = removeAt(child, `/${rest.join('/')}`);
  if (Object.keys(pruned).length === 0) delete out[head];
  else out[head] = pruned;
  return out;
}
