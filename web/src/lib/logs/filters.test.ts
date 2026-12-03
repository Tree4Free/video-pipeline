import { describe, expect, it } from 'vitest';
import type { LogEntry } from '#lib/api';
import { defaultFilters, parseFilters, toSearch } from '#lib/url-state';
import {
  LOG_FILTER_SPEC as SPEC,
  liveBlocker,
  logsHref,
  matchesLive,
  toQuery,
  toWsFilter,
  type LogFilters
} from './filters';

const full: LogFilters = {
  service: ['encoder', 'analyzer'],
  instance: 'encoder@macmini',
  level: 'warn',
  from: '2026-11-23T17:00:00.000Z',
  to: '2026-11-23T18:00:00.000Z',
  q: 'svt av1',
  video_id: 4711,
  correlation_id: '01JD7X3K9V5T2M8Q4R6WC04711'
};

describe('log filters', () => {
  it('url_roundtrip_keeps_all_fields', () => {
    const s = toSearch(full, SPEC);
    expect(s).toContain('service=encoder&service=analyzer');
    expect(parseFilters<LogFilters>(new URLSearchParams(s), SPEC)).toEqual(full);
  });

  it('invalid_level_falls_back_to_empty', () => {
    const f = parseFilters<LogFilters>(new URLSearchParams('level=fatal'), SPEC);
    expect(f.level).toBe('');
  });

  it('to_query_omits_empty_values', () => {
    expect(toQuery(defaultFilters<LogFilters>(SPEC))).toEqual({});
    expect(toQuery({ ...defaultFilters<LogFilters>(SPEC), level: 'info', video_id: 0 })).toEqual({
      level: 'info',
      video_id: 0
    });
    expect(toQuery(full)).toMatchObject({ service: ['encoder', 'analyzer'], video_id: 4711 });
  });

  it('ws_filter_maps_names_and_drops_time_range', () => {
    expect(toWsFilter(full)).toEqual({
      services: ['encoder', 'analyzer'],
      instance: 'encoder@macmini',
      level: 'warn',
      q: 'svt av1',
      video_ids: [4711],
      correlation_ids: ['01JD7X3K9V5T2M8Q4R6WC04711']
    });
    expect(toWsFilter(defaultFilters<LogFilters>(SPEC))).toEqual({});
  });

  it('live_is_blocked_only_by_to', () => {
    const d = defaultFilters<LogFilters>(SPEC);
    expect(liveBlocker(d)).toBeNull();
    expect(liveBlocker({ ...d, from: full.from })).toBeNull();
    expect(liveBlocker({ ...d, to: full.to })).not.toBeNull();
  });

  it('matches_live_checks_lower_bound', () => {
    const e = { ts: '2026-11-23T17:30:00.000Z' } as LogEntry;
    const d = defaultFilters<LogFilters>(SPEC);
    expect(matchesLive(e, d)).toBe(true);
    expect(matchesLive(e, { ...d, from: '2026-11-23T17:00:00.000Z' })).toBe(true);
    expect(matchesLive(e, { ...d, from: '2026-11-23T18:00:00.000Z' })).toBe(false);
  });

  it('logs_href_builds_deep_link', () => {
    expect(logsHref({ instance: 'encoder@macmini' })).toBe('/logs?instance=encoder%40macmini');
    expect(logsHref({})).toBe('/logs');
  });
});
