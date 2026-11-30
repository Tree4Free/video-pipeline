import { describe, expect, it } from 'vitest';
import { defaultFilters, parseFilters, toSearch } from '#lib/url-state';
import {
  EVENT_FILTER_SPEC as SPEC,
  liveBlocker,
  matchesFilters,
  toQuery,
  videoIdOf,
  type EventFilters
} from './filters';

const f = (over: Partial<EventFilters> = {}): EventFilters => ({
  ...defaultFilters<EventFilters>(SPEC),
  ...over
});
const ev = {
  id: 'E',
  type: 'encode.completed',
  version: 1,
  source: 'encoder@mac',
  time: '2026-11-23T17:00:00Z',
  subject: 'video/7',
  correlation_id: 'C',
  causation_id: null,
  data: {}
};

describe('event filters', () => {
  it('defaults_produce_empty_query_and_url', () => {
    expect(toQuery(f())).toEqual({});
    expect(toSearch(f(), SPEC)).toBe('');
  });

  it('spec_round_trips_through_url_and_query', () => {
    const all = f({
      type: ['encode.*', 'video.hashed'],
      service: 'encoder',
      source: 'encoder@mac',
      video_id: 7,
      correlation_id: 'C',
      from: '2026-11-01T00:00:00.000Z',
      to: '2026-11-02T00:00:00.000Z',
      q: 'x y',
      order: 'asc'
    });
    expect(parseFilters(new URL(`http://h/events${toSearch(all, SPEC)}`), SPEC)).toEqual(all);
    expect(toQuery(all)).toEqual({
      type: ['encode.*', 'video.hashed'],
      service: 'encoder',
      source: 'encoder@mac',
      video_id: 7,
      correlation_id: 'C',
      from: '2026-11-01T00:00:00.000Z',
      to: '2026-11-02T00:00:00.000Z',
      q: 'x y',
      order: 'asc'
    });
  });

  it('video_id_comes_from_subject_or_payload', () => {
    expect(videoIdOf(ev)).toBe(7);
    expect(videoIdOf({ ...ev, subject: null, data: { video_id: 9 } as never })).toBe(9);
    expect(videoIdOf({ ...ev, subject: 'artist/3' })).toBeNull();
  });

  it('live_blockers', () => {
    expect(liveBlocker(f())).toBeNull();
    expect(liveBlocker(f({ from: '2026-11-01T00:00:00.000Z' }))).toMatch(/Zeitraum/);
    expect(liveBlocker(f({ q: 'x' }))).toMatch(/Freitext/);
    expect(liveBlocker(f({ order: 'asc' }))).toMatch(/neueste/);
  });

  it('matches_prefix_service_video_and_correlation', () => {
    expect(matchesFilters(ev, f({ type: ['encode.*'] }))).toBe(true);
    expect(matchesFilters(ev, f({ type: ['video.*'] }))).toBe(false);
    expect(matchesFilters(ev, f({ service: 'encoder', video_id: 7, correlation_id: 'C' }))).toBe(
      true
    );
    expect(matchesFilters(ev, f({ service: 'analyzer' }))).toBe(false);
    expect(matchesFilters(ev, f({ source: 'encoder@other' }))).toBe(false);
    expect(matchesFilters(ev, f({ video_id: 8 }))).toBe(false);
  });
});
