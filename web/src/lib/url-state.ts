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
  | { type: 'date' }
  /** ISO-8601 instant, normalised to UTC (`toISOString()`). */
  | { type: 'datetime' };

export type FilterSpec<T> = { [K in keyof T]: FieldSpec };

const DATE_RE = /^\d{4}-\d{2}-\d{2}$/;

/** Value of a field that is not set. */
export function emptyValue(f: FieldSpec): unknown {
  switch (f.type) {
    case 'string':
    case 'date':
    case 'datetime':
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

function parseField(f: FieldSpec, params: ReadableParams, key: string): unknown {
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
    case 'datetime': {
      const t = first === undefined ? NaN : Date.parse(first);
      return Number.isNaN(t) ? '' : new Date(t).toISOString();
    }
  }
}

/** Read-only subset shared by `URLSearchParams` and SvelteKit's `ReadonlyURLSearchParams`. */
type ReadableParams = Pick<URLSearchParams, 'getAll'>;

/** Invalid or unknown values are ignored and fall back to the empty value. */
export function parseFilters<T>(
  url: { searchParams: ReadableParams } | ReadableParams,
  spec: FilterSpec<T>
): T {
  const params = 'searchParams' in url ? url.searchParams : url;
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
      case 'datetime':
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

const pad = (n: number) => String(n).padStart(2, '0');

/** ISO instant → value for `<input type="datetime-local">` (local time, minute precision). */
export function toLocalInput(iso: string): string {
  const t = Date.parse(iso);
  if (Number.isNaN(t)) return '';
  const d = new Date(t);
  return `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}T${pad(d.getHours())}:${pad(d.getMinutes())}`;
}

/** Value of `<input type="datetime-local">` (local time) → ISO instant in UTC; invalid/empty → `''`. */
export function fromLocalInput(value: string): string {
  if (!/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}(:\d{2})?$/.test(value)) return '';
  const t = new Date(value).getTime(); // no offset → interpreted as local time
  return Number.isNaN(t) ? '' : new Date(t).toISOString();
}
