import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { http, HttpResponse } from 'msw';
import { server } from '../../mocks/node';
import { resetMockSession } from '../../mocks/handlers';
import * as d from '../../mocks/data';
import { ServicesState, upsertInstance } from './state.svelte';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$lib/api/client', async (orig) => {
  const m = await orig<typeof import('$lib/api/client')>();
  // Resolve fetch at call time so MSW can intercept it; jsdom needs an absolute base URL.
  return {
    ...m,
    api: m.createApi({
      baseUrl: `${location.origin}/api/v1`,
      fetch: (input, init) => globalThis.fetch(input, init)
    })
  };
});

const inst = d.services[0]!;

describe('ServicesState', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
  });
  afterEach(() => {
    server.resetHandlers();
    server.close();
  });

  it('load_sorts_by_service_then_instance', async () => {
    const s = new ServicesState();
    await s.load();
    expect(s.items.map((i) => i.service)).toEqual([...s.items.map((i) => i.service)].sort());
    expect(s.loaded).toBe(true);
  });

  it('heartbeat_adds_updates_and_marks_offline', async () => {
    const s = new ServicesState();
    await s.load();
    s.applyHeartbeat({ ...inst, instance: 'encoder@new', host: 'new' });
    expect(s.items.some((i) => i.instance === 'encoder@new')).toBe(true);
    s.applyHeartbeat({ ...inst, status: 'offline' });
    expect(s.items.find((i) => i.instance === inst.instance)?.status).toBe('offline');
    expect(s.items.filter((i) => i.instance === inst.instance)).toHaveLength(1);
  });

  it('pause_sets_pending_and_sends_idempotency_key', async () => {
    let key: string | null = null;
    server.use(
      http.post('/api/v1/services/:instance/pause', ({ request }) => {
        key = request.headers.get('Idempotency-Key');
        return HttpResponse.json(d.commandAccepted(), { status: 202 });
      })
    );
    const s = new ServicesState();
    await s.load();
    await s.pause(inst.instance);
    expect(key).toBeTruthy();
    expect(s.pending.has(inst.instance)).toBe(true);
    s.applyHeartbeat({ ...inst, paused: true });
    expect(s.pending.has(inst.instance)).toBe(false);
  });

  it('pause_error_sets_error_without_pending', async () => {
    server.use(
      http.post('/api/v1/services/:instance/pause', () =>
        HttpResponse.json(
          { title: 'Service Unavailable', status: 503, detail: 'NATS nicht erreichbar' },
          { status: 503, headers: { 'Content-Type': 'application/problem+json' } }
        )
      )
    );
    const s = new ServicesState();
    await s.pause(inst.instance);
    expect(s.error).toBe('NATS nicht erreichbar');
    expect(s.pending.size).toBe(0);
  });

  it('upsert_keeps_sorted', () => {
    const out = upsertInstance([inst], { ...inst, instance: 'analyzer@x', service: 'analyzer' });
    expect(out[0]?.service).toBe('analyzer');
  });
});
