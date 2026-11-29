// Filter state <-> URL query string. Reusable by every list area (videos, event log, ...).

export type FieldSpec =
  | { type: 'string' }
  /** Repeated parameter (`?status=A&status=B`). */
  | { type: 'string[]' }
  | { type: 'number' }
  /** `true`/`false`; `null` = not set. */
  | { type: 'boolean' }
  | { type: 'enum'; values: readonly string[]; default: string }
  /** Calendar date `YYYY-MM-DD`. */
  | { type: 'date' };

export type FilterSpec<T> = { [K in keyof T]: FieldSpec };

const DATE_RE = /^\d{4}-\d{2}-\d{2}$/;

/** Value of a field that is not set. */
export function emptyValue(f: FieldSpec): unknown {
  switch (f.type) {
    case 'string':
    case 'date':
      return '';
    case 'string[]':
      return [];
    case 'enum':
      return f.default;
    default:
      return null;
  }
}

export function defaultFilters<T>(spec: FilterSpec<T>): T {
  const out: Record<string, unknown> = {};
  for (const [k, f] of Object.entries<FieldSpec>(spec as Record<string, FieldSpec>)) {
    out[k] = emptyValue(f);
  }
  return out as T;
}

function parseField(f: FieldSpec, params: URLSearchParams, key: string): unknown {
  const all = params.getAll(key);
  const first = all[0];
  switch (f.type) {
    case 'string':
      return first?.trim() ?? '';
    case 'string[]':
      return [...new Set(all.map((v) => v.trim()).filter(Boolean))];
    case 'number': {
      if (first === undefined || first.trim() === '') return null;
      const n = Number(first);
      return Number.isFinite(n) ? n : null;
    }
    case 'boolean':
      return first === 'true' ? true : first === 'false' ? false : null;
    case 'enum':
      return first !== undefined && f.values.includes(first) ? first : f.default;
    case 'date':
      return first !== undefined && DATE_RE.test(first) && !Number.isNaN(Date.parse(first))
        ? first
        : '';
  }
}

/** Invalid or unknown values are ignored and fall back to the empty value. */
export function parseFilters<T>(url: URL | URLSearchParams, spec: FilterSpec<T>): T {
  const params = url instanceof URL ? url.searchParams : url;
  const out: Record<string, unknown> = {};
  for (const [k, f] of Object.entries<FieldSpec>(spec as Record<string, FieldSpec>)) {
    out[k] = parseField(f, params, k);
  }
  return out as T;
}

/** `?a=1&b=2` in spec order; empty values and defaults are omitted. Empty result → `''`. */
export function toSearch<T>(filters: T, spec: FilterSpec<T>): string {
  const params = new URLSearchParams();
  for (const [k, f] of Object.entries<FieldSpec>(spec as Record<string, FieldSpec>)) {
    const v = (filters as Record<string, unknown>)[k];
    switch (f.type) {
      case 'string':
      case 'date':
        if (typeof v === 'string' && v !== '') params.set(k, v);
        break;
      case 'string[]':
        if (Array.isArray(v)) for (const x of v) if (x !== '') params.append(k, String(x));
        break;
      case 'number':
        if (typeof v === 'number' && Number.isFinite(v)) params.set(k, String(v));
        break;
      case 'boolean':
        if (typeof v === 'boolean') params.set(k, String(v));
        break;
      case 'enum':
        if (typeof v === 'string' && v !== f.default) params.set(k, v);
        break;
    }
  }
  const s = params.toString();
  return s ? `?${s}` : '';
}

/** Number of fields that differ from their empty value. */
export function countActive<T>(filters: T, spec: FilterSpec<T>, keys?: (keyof T)[]): number {
  let n = 0;
  for (const k of keys ?? (Object.keys(spec as object) as (keyof T)[])) {
    const v = filters[k];
    const empty = emptyValue(spec[k]);
    if (Array.isArray(v) ? v.length > 0 : v !== empty) n += 1;
  }
  return n;
}
