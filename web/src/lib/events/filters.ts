import type { Schemas } from '$lib/api';
import type { paths } from '$lib/api/schema';
import type { FilterSpec } from '$lib/url-state';

export const SERVICES: Schemas['ServiceName'][] = [
  'analyzer',
  'hash-worker',
  'matcher',
  'encoder',
  'sorter',
  'catalog',
  'download'
];

export const ORDERS = ['desc', 'asc'] as const;

export interface EventFilters {
  type: string[];
  service: string;
  source: string;
  video_id: number | null;
  correlation_id: string;
  from: string;
  to: string;
  q: string;
  order: string;
}

export const EVENT_FILTER_SPEC: FilterSpec<EventFilters> = {
  type: { type: 'string[]' },
  service: { type: 'string' },
  source: { type: 'string' },
  video_id: { type: 'number' },
  correlation_id: { type: 'string' },
  from: { type: 'datetime' },
  to: { type: 'datetime' },
  q: { type: 'string' },
  order: { type: 'enum', values: ORDERS, default: 'desc' }
};

type Query = NonNullable<paths['/events']['get']['parameters']['query']>;

/** Query parameters for `GET /events`; unset filters are omitted. */
export function toQuery(f: EventFilters): Query {
  const q: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(f)) {
    if (v === '' || v === null || (Array.isArray(v) && v.length === 0)) continue;
    if (k === 'order' && v === 'desc') continue;
    q[k] = v;
  }
  return q as Query;
}

/** `video/<id>` → id; anything else → null. */
export function videoIdOf(e: Schemas['EventEnvelope']): number | null {
  const m = /^video\/(\d+)$/.exec(e.subject ?? '');
  if (m) return Number(m[1]);
  const v = (e.data as Record<string, unknown>)?.video_id;
  return typeof v === 'number' ? v : null;
}

/** Why live mode is unavailable for these filters (`null` = available). */
export function liveBlocker(f: EventFilters): string | null {
  if (f.order === 'asc') return 'Live ist nur bei Sortierung „neueste zuerst“ verfügbar.';
  if (f.from || f.to) return 'Live ist mit Zeitraumfilter nicht verfügbar.';
  if (f.q) return 'Live ist mit Freitextfilter nicht verfügbar.';
  return null;
}

/** Client-side check of the filters the WS subscription cannot express (source, video, prefixes). */
export function matchesFilters(e: Schemas['EventEnvelope'], f: EventFilters): boolean {
  if (
    f.type.length > 0 &&
    !f.type.some((t) => (t.endsWith('*') ? e.type.startsWith(t.slice(0, -1)) : e.type === t))
  )
    return false;
  if (f.service && e.source.split('@')[0] !== f.service) return false;
  if (f.source && e.source !== f.source) return false;
  if (f.video_id !== null && videoIdOf(e) !== f.video_id) return false;
  if (f.correlation_id && e.correlation_id !== f.correlation_id) return false;
  return true;
}
