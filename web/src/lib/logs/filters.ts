import type { LogEntry } from '#lib/api';
import type { paths } from '#lib/api/schema';
import type { Filter, LogLevelFilter } from '#lib/live';
import { defaultFilters, toSearch, type FilterSpec } from '#lib/url-state';

export { SERVICES } from '#lib/events/filters';

export const LOG_LEVELS = ['error', 'warn', 'info', 'debug', 'trace'] as const;

export interface LogFilters {
  service: string[];
  instance: string;
  level: '' | LogLevelFilter;
  from: string;
  to: string;
  q: string;
  video_id: number | null;
  correlation_id: string;
}

/** URL parameters are named exactly like the REST parameters of `GET /logs`. */
export const LOG_FILTER_SPEC: FilterSpec<LogFilters> = {
  service: { type: 'string[]' },
  instance: { type: 'string' },
  level: { type: 'enum', values: ['', ...LOG_LEVELS], default: '' },
  from: { type: 'datetime' },
  to: { type: 'datetime' },
  q: { type: 'string' },
  video_id: { type: 'number' },
  correlation_id: { type: 'string' }
};

type Query = NonNullable<paths['/logs']['get']['parameters']['query']>;

/** Query parameters for `GET /logs`; unset filters are omitted. */
export function toQuery(f: LogFilters): Query {
  const q: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(f)) {
    if (v === '' || v === null || (Array.isArray(v) && v.length === 0)) continue;
    q[k] = v;
  }
  return q as Query;
}

/** Subscription filter for channel `logs`; the time range is not sent to the server. */
export function toWsFilter(f: LogFilters): Filter {
  return {
    ...(f.service.length > 0 ? { services: f.service } : {}),
    ...(f.instance ? { instance: f.instance } : {}),
    ...(f.level ? { level: f.level } : {}),
    ...(f.q ? { q: f.q } : {}),
    ...(f.video_id !== null ? { video_ids: [f.video_id] } : {}),
    ...(f.correlation_id ? { correlation_ids: [f.correlation_id] } : {})
  };
}

/** Why live mode is unavailable for these filters (`null` = available). */
export function liveBlocker(f: LogFilters): string | null {
  return f.to ? 'Live ist mit Ende des Zeitraums nicht verfügbar.' : null;
}

/** Client-side check of what the subscription cannot express: only the lower time bound. */
export function matchesLive(e: LogEntry, f: LogFilters): boolean {
  return !f.from || Date.parse(e.ts) >= Date.parse(f.from);
}

/** Link to `/logs` with the given filters preset (single place for the URL format). */
export function logsHref(partial: Partial<LogFilters>): string {
  return `/logs${toSearch({ ...defaultFilters(LOG_FILTER_SPEC), ...partial }, LOG_FILTER_SPEC)}`;
}
