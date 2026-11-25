import { goto } from '$app/navigation';
import { api, ApiError, unwrap } from './api';
import type { SessionInfo } from './api/types';
import { setSessionClearHandler } from './session-events';

export { safeNext } from './session-events';

export const session: { user: SessionInfo | null; loaded: boolean } = $state({
  user: null,
  loaded: false
});

setSessionClearHandler(() => {
  session.user = null;
});

export async function loadSession(): Promise<SessionInfo | null> {
  const res = await api.GET('/auth/session');
  session.user = res.response.status === 401 ? null : unwrap(res);
  session.loaded = true;
  return session.user;
}

export async function login(username: string, password: string): Promise<void> {
  const res = await api.POST('/auth/login', { body: { username, password } });
  session.user = unwrap(res);
  session.loaded = true;
}

export async function logout(): Promise<void> {
  const { live } = await import('./live');
  try {
    const res = await api.POST('/auth/logout');
    if (!res.response.ok && res.response.status !== 401) {
      throw ApiError.fromResponse(res.response, res.error);
    }
  } finally {
    live.close();
    session.user = null;
    await goto('/login');
  }
}
