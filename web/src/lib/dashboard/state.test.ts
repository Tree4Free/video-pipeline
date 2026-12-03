import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../mocks/node';
import { resetMockSession } from '../../mocks/handlers';
import * as d from '../../mocks/data';
import type { EventEnvelope } from '#lib/api';
import { DashboardState, RELOAD_DEBOUNCE_MS, removeEncode, upsertEncode } from './state.svelte';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('#lib/api/client', async (orig) => {
  const m = await orig<typeof import('#lib/api/client')>();
  // Resolve fetch at call time so MSW can intercept it; jsdom needs an absolute base URL.
  return {
    ...m,
    api: m.createApi({
      baseUrl: `${location.origin}/api/v1`,
      fetch: (input, init) => globalThis.fetch(input, init)
    })
  };
});

const enc = (id: number, percent = 1) => ({ ...d.progress, video_id: id, percent });
const env = (type: string, videoId = 4711): EventEnvelope => ({
  ...d.eventPage.items![0]!,
  type,
  subject: `video/${videoId}`,
  data: { video_id: videoId } as never
});

describe('encode list helpers', () => {
  it('upsert_replaces_or_appends', () => {
    const list = [enc(1), enc(2)];
    expect(upsertEncode(list, enc(2, 50)).map((e) => e.percent)).toEqual([1, 50]);
    expect(upsertEncode(list, enc(3))).toHaveLength(3);
    expect(list).toHaveLength(2);
  });
  it('remove_drops_matching', () => {
    expect(removeEncode([enc(1), enc(2)], 1).map((e) => e.video_id)).toEqual([2]);
    expect(removeEncode([enc(1)], 9)).toHaveLength(1);
  });
});

describe('DashboardState', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
  });
  afterEach(() => {
    server.resetHandlers();
    server.close();
    vi.useRealTimers();
  });

  it('load_fills_data', async () => {
    const s = new DashboardState();
    await s.load();
    expect(s.data?.active_encodes).toHaveLength(1);
  });

  it('load_fills_preview', async () => {
    const s = new DashboardState();
    await s.load();
    expect(s.preview?.source).toBe('stored');
  });

  it('preview_failure_keeps_dashboard_without_error', async () => {
    const { http, HttpResponse } = await import('msw');
    server.use(http.get('/api/v1/encode/preview', () => new HttpResponse(null, { status: 500 })));
    const s = new DashboardState();
    await s.load();
    expect(s.preview).toBeNull();
    expect(s.error).toBeNull();
    expect(s.data).not.toBeNull();
  });

  it('progress_updates_bar', async () => {
    const s = new DashboardState();
    await s.load();
    s.applyProgress({ ...d.progress, percent: 80 });
    expect(s.data?.active_encodes[0]?.percent).toBe(80);
  });

  it('encode_completed_removes_and_reloads_debounced', async () => {
    const s = new DashboardState();
    await s.load();
    let calls = 0;
    const { http, HttpResponse } = await import('msw');
    server.use(
      http.get('/api/v1/dashboard', () => {
        calls += 1;
        return HttpResponse.json({ ...d.dashboard, active_encodes: [] });
      })
    );
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    s.applyEvent(env('encode.completed'));
    s.applyEvent(env('video.stored'));
    expect(s.data?.active_encodes).toHaveLength(0);
    expect(calls).toBe(0);
    await vi.advanceTimersByTimeAsync(RELOAD_DEBOUNCE_MS + 50);
    vi.useRealTimers();
    await vi.waitFor(() => expect(calls).toBe(1));
    s.dispose();
  });

  it('unrelated_event_does_not_reload', async () => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    const s = new DashboardState();
    s.applyEvent(env('config.changed'));
    await vi.advanceTimersByTimeAsync(RELOAD_DEBOUNCE_MS * 2);
    expect(s.data).toBeNull();
  });

  it('load_error_sets_error', async () => {
    resetMockSession(false);
    const s = new DashboardState();
    await s.load();
    expect(s.error).toBeTruthy();
  });
});
