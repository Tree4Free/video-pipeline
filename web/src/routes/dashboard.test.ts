import { render, screen, waitFor, within } from '@testing-library/svelte';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../mocks/node';
import { resetMockSession } from '../mocks/handlers';
import * as d from '../mocks/data';
import type { DeliveredMessage } from '$lib/live';

const h = vi.hoisted(() => ({
  handler: null as null | ((m: unknown) => void),
  status: 'open'
}));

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
vi.mock('$lib/live', () => ({
  live: {
    get status() {
      return h.status;
    },
    subscribe: (_sub: unknown, handler: (m: unknown) => void) => {
      h.handler = handler;
      return () => {
        h.handler = null;
      };
    }
  }
}));

import Dashboard from './+page.svelte';

const send = (m: DeliveredMessage) => h.handler?.(m);

describe('dashboard page', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
    h.status = 'open';
  });
  afterEach(() => {
    server.resetHandlers();
    server.close();
  });

  it('renders_queues_encodes_and_figures', async () => {
    render(Dashboard);
    expect(await screen.findByText('Lena Muster - Sommerlied.mkv')).toBeInTheDocument();
    expect(screen.getByText('ENCODE_QUEUED')).toBeInTheDocument();
    expect(screen.getByText('8 min 32 s')).toBeInTheDocument();
    expect(screen.getByText('Eingesparter Speicher')).toBeInTheDocument();
    expect(screen.getByText('3,0 %')).toBeInTheDocument();
    expect(screen.getByRole('link', { name: '2' })).toHaveAttribute('href', '/duplicates');
  });

  it('progress_message_updates_bar_without_reload', async () => {
    render(Dashboard);
    await screen.findByText('Lena Muster - Sommerlied.mkv');
    send({
      type: 'progress',
      subscription: 'dashboard',
      event_type: 'encode.progress',
      progress: { ...d.progress, percent: 77, eta_s: 30 }
    });
    const bar = await screen.findByRole('progressbar');
    await waitFor(() => expect(bar).toHaveValue(77));
    expect(screen.getByText('30 s')).toBeInTheDocument();
  });

  it('encode_completed_removes_encode', async () => {
    render(Dashboard);
    await screen.findByText('Lena Muster - Sommerlied.mkv');
    send({
      type: 'event',
      subscription: 'dashboard',
      event: {
        ...d.eventPage.items![0]!,
        type: 'encode.completed',
        data: { video_id: 4711 } as never
      }
    });
    expect(await screen.findByText('Keine laufenden Encodes')).toBeInTheDocument();
  });

  it('empty_state', async () => {
    server.use(
      http.get('/api/v1/dashboard', () => HttpResponse.json({ ...d.dashboard, active_encodes: [] }))
    );
    render(Dashboard);
    expect(await screen.findByText('Keine laufenden Encodes')).toBeInTheDocument();
  });

  it('error_is_alert', async () => {
    resetMockSession(false);
    render(Dashboard);
    expect(await screen.findByRole('alert')).toHaveTextContent('Anmeldung erforderlich');
  });

  it('shows_hint_when_live_connection_is_down', async () => {
    h.status = 'reconnecting';
    render(Dashboard);
    const section = await screen.findByText(/Live-Verbindung unterbrochen/);
    expect(section).toBeInTheDocument();
    expect(within(document.body).queryAllByRole('alert')).toHaveLength(0);
  });
});
