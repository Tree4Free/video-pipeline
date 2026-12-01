import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { http, HttpResponse } from 'msw';

const gotoMock = vi.fn();
vi.mock('$app/navigation', () => ({ goto: (...a: unknown[]) => gotoMock(...a) }));

import { server } from '../../mocks/node';
import { resetMockSession } from '../../mocks/handlers';
import { setSessionClearHandler } from '../session-events';
import { ApiError, createApi, idempotencyHeaders, unwrap } from '.';

const V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

// fetch erst beim Aufruf auflösen, damit MSW (server.listen) es abfangen kann
const api = createApi({
  baseUrl: `${location.origin}/api/v1`,
  fetch: (input, init) => globalThis.fetch(input, init)
});

beforeAll(() => server.listen({ onUnhandledRequest: 'error' }));
afterEach(() => server.resetHandlers());
afterAll(() => server.close());
beforeEach(() => {
  resetMockSession(false);
  gotoMock.mockReset();
  history.replaceState(null, '', '/');
});

describe('api client', () => {
  it('login_then_session_returns_user', async () => {
    const login = unwrap(
      await api.POST('/auth/login', { body: { username: 'alice', password: 'mock' } })
    );
    expect(login.username).toBe('alice');
    const session = unwrap(await api.GET('/auth/session'));
    expect(session.username).toBe('admin');
  });

  it('unauthorized_triggers_session_clear_and_redirect', async () => {
    const clear = vi.fn();
    setSessionClearHandler(clear);
    history.replaceState(null, '', '/videos');
    const res = await api.GET('/dashboard');
    expect(res.response.status).toBe(401);
    expect(clear).toHaveBeenCalledOnce();
    expect(gotoMock).toHaveBeenCalledWith('/login?next=%2Fvideos');
  });

  it('login_and_session_401_do_not_redirect', async () => {
    await api.POST('/auth/login', { body: { username: 'a', password: 'falsch' } });
    await api.GET('/auth/session');
    expect(gotoMock).not.toHaveBeenCalled();
  });

  it('problem_json_becomes_api_error', async () => {
    const res = await api.POST('/auth/login', { body: { username: 'a', password: 'falsch' } });
    let caught: unknown;
    try {
      unwrap(res);
    } catch (e) {
      caught = e;
    }
    expect(caught).toBeInstanceOf(ApiError);
    expect((caught as ApiError).status).toBe(401);
    expect((caught as ApiError).problem.title).toBe('Unauthorized');
  });

  it('command_sends_idempotency_key', async () => {
    resetMockSession(true);
    let key: string | null = null;
    server.use(
      http.post('*/api/v1/videos/:id/jobs/retry', ({ request }) => {
        key = request.headers.get('Idempotency-Key');
        return HttpResponse.json(
          {
            command_id: '01JD7X3K9V5T2M8Q4R6W0YBNCA',
            subject: 'vp.job.retry',
            accepted_at: '2026-01-01T00:00:00Z'
          },
          { status: 202 }
        );
      })
    );
    const res = await api.POST('/videos/{video_id}/jobs/retry', {
      params: { path: { video_id: 1 }, header: idempotencyHeaders() },
      body: {}
    });
    expect(unwrap(res).subject).toBe('vp.job.retry');
    expect(key).toMatch(V4);
  });

  it('idempotency_key_without_random_uuid', () => {
    // insecure context (plain HTTP): crypto.randomUUID is undefined
    vi.stubGlobal('crypto', {
      getRandomValues: globalThis.crypto.getRandomValues.bind(globalThis.crypto)
    });
    try {
      expect(idempotencyHeaders()['Idempotency-Key']).toMatch(V4);
    } finally {
      vi.unstubAllGlobals();
    }
  });
});
