import createClient, { type Middleware } from 'openapi-fetch';
import { goto } from '$app/navigation';
import type { paths } from './schema';
import { onUnauthorized } from '../session-events';

const PUBLIC_PATHS = ['/auth/login', '/auth/session'];

const authMiddleware: Middleware = {
  onResponse({ response, schemaPath }) {
    if (response.status === 401 && !PUBLIC_PATHS.includes(schemaPath)) {
      onUnauthorized(goto);
    }
    return undefined;
  }
};

export function createApi(opts: { baseUrl?: string; fetch?: typeof fetch } = {}) {
  const client = createClient<paths>({
    baseUrl: opts.baseUrl ?? '/api/v1',
    credentials: 'same-origin',
    ...(opts.fetch ? { fetch: opts.fetch } : {})
  });
  client.use(authMiddleware);
  return client;
}

export const api = createApi();
