import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { http, HttpResponse, delay } from 'msw';
import { server } from '../../mocks/node';
import { resetMockSession } from '../../mocks/handlers';
import type { LogEntry } from '#lib/api';
import { defaultFilters } from '#lib/url-state';
import { LOG_FILTER_SPEC, type LogFilters } from './filters';
import { LIVE_MAX_ROWS, LogList } from './list.svelte';

vi.mock('#lib/api/client', async (orig) => {
  const m = await orig<typeof import('#lib/api/client')>();
  return {
    ...m,
    api: m.createApi({
      baseUrl: `${location.origin}/api/v1`,
      fetch: (input, init) => globalThis.fetch(input, init)
    })
  };
});

const filters = () => defaultFilters<LogFilters>(LOG_FILTER_SPEC);
const entry = (id: number): LogEntry => ({
  id,
  ts: '2026-11-23T19:00:00.000Z',
  service: 'encoder',
  instance: 'encoder@macmini',
  level: 'INFO',
  target: 't',
  message: `m${id}`,
  fields: {},
  correlation_id: null,
  video_id: null
});

describe('LogList', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
  });
  afterEach(() => {
    server.resetHandlers();
    server.close();
  });

  it('receive_ignores_duplicates_and_prepends', () => {
    const l = new LogList();
    l.receive(entry(1), false);
    l.receive(entry(1), false);
    l.receive(entry(2), false);
    expect(l.items.map((e) => e.id)).toEqual([2, 1]);
  });

  it('paused_entries_are_buffered_and_flushed_in_front', () => {
    const l = new LogList();
    l.receive(entry(1), false);
    l.receive(entry(2), true);
    l.receive(entry(3), true);
    l.receive(entry(3), true);
    expect(l.items.map((e) => e.id)).toEqual([1]);
    expect(l.pending.map((e) => e.id)).toEqual([3, 2]);
    l.flush();
    expect(l.items.map((e) => e.id)).toEqual([3, 2, 1]);
    expect(l.pending).toEqual([]);
  });

  it('pending_overflow_counts_as_missed', () => {
    const l = new LogList();
    for (let i = 1; i <= LIVE_MAX_ROWS + 5; i++) l.receive(entry(i), true);
    expect(l.pending).toHaveLength(LIVE_MAX_ROWS);
    expect(l.missed).toBe(5);
  });

  it('more_than_max_rows_trims_and_drops_cursor', () => {
    const l = new LogList();
    l.nextCursor = 'c';
    for (let i = 1; i <= LIVE_MAX_ROWS; i++) l.receive(entry(i), false);
    expect(l.trimmed).toBe(false);
    expect(l.nextCursor).toBe('c');
    l.receive(entry(LIVE_MAX_ROWS + 1), false);
    expect(l.items).toHaveLength(LIVE_MAX_ROWS);
    expect(l.items[0]!.id).toBe(LIVE_MAX_ROWS + 1);
    expect(l.trimmed).toBe(true);
    expect(l.nextCursor).toBeNull();
  });

  it('note_dropped_sums_up', () => {
    const l = new LogList();
    l.noteDropped(3);
    l.noteDropped(4);
    expect(l.missed).toBe(7);
  });

  it('stale_response_is_discarded_after_new_load', async () => {
    server.use(
      http.get('/api/v1/logs', async ({ request }) => {
        const slow = new URL(request.url).searchParams.get('instance') === 'slow';
        if (slow) await delay(60);
        return HttpResponse.json({ items: [entry(slow ? 1 : 2)], next_cursor: null });
      })
    );
    const l = new LogList();
    const first = l.load({ ...filters(), instance: 'slow' });
    await l.load(filters());
    await first;
    expect(l.items.map((e) => e.id)).toEqual([2]);
  });
});
