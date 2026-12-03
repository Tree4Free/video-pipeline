import { render, screen, waitFor, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../mocks/node';
import { resetMockSession } from '../../mocks/handlers';
import * as d from '../../mocks/data';
import type { DeliveredMessage } from '#lib/live';

const h = vi.hoisted(() => ({
  handler: null as null | ((m: unknown) => void),
  status: 'open'
}));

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
vi.mock('#lib/live', () => ({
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

import { resetBackendInfo } from '#lib/backend-info';
import Services from './+page.svelte';

const send = (m: DeliveredMessage) => h.handler?.(m);
const encoder = d.services[0]!;

describe('services page', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
    resetBackendInfo();
    h.status = 'open';
  });
  afterEach(() => {
    server.resetHandlers();
    server.close();
  });

  it('non_pausable_instance_has_no_pause_button', async () => {
    render(Services);
    const row = await screen.findByRole('row', { name: 'catalog@nas-01' });
    expect(row).not.toHaveTextContent('Pausieren');
    expect(row).not.toHaveTextContent('Fortsetzen');
  });

  it('links_each_instance_to_its_logs', async () => {
    render(Services);
    const row = await screen.findByRole('row', { name: 'encoder@macmini' });
    expect(within(row).getByRole('link', { name: 'Logs' })).toHaveAttribute(
      'href',
      '/logs?instance=encoder%40macmini'
    );
  });

  it('renders_all_fields', async () => {
    render(Services);
    const row = await screen.findByRole('row', { name: 'encoder@macmini' });
    expect(row).toHaveTextContent('macmini');
    expect(row).toHaveTextContent('0.1.0');
    expect(row).toHaveTextContent('Profile: av1-svt-essential');
    expect(row).toHaveTextContent('2/3');
    expect(row).toHaveTextContent('online');
  });

  it('marks_offline_instances_with_text_and_style', async () => {
    render(Services);
    const row = await screen.findByRole('row', { name: 'hash-worker@nas-01 (offline)' });
    expect(row).toHaveClass('offline');
    expect(row).toHaveTextContent('offline');
    expect(screen.getByTestId('offline-count')).toHaveTextContent('1 offline');
    expect(within(row).getByRole('button', { name: 'Pausieren' })).toBeDisabled();
  });

  it('offline_heartbeat_marks_online_instance', async () => {
    render(Services);
    await screen.findByRole('row', { name: 'encoder@macmini' });
    send({
      type: 'heartbeat',
      subscription: 'services',
      instance: { ...encoder, status: 'offline' }
    });
    expect(
      await screen.findByRole('row', { name: 'encoder@macmini (offline)' })
    ).toBeInTheDocument();
    expect(screen.getByTestId('offline-count')).toHaveTextContent('2 offline');
  });

  it('pause_sends_idempotency_key_and_shows_pending', async () => {
    let key: string | null = null;
    server.use(
      http.post('/api/v1/services/:instance/pause', ({ request }) => {
        key = request.headers.get('Idempotency-Key');
        return HttpResponse.json(d.commandAccepted(), { status: 202 });
      })
    );
    const user = userEvent.setup();
    render(Services);
    const row = await screen.findByRole('row', { name: 'encoder@macmini' });
    await user.click(within(row).getByRole('button', { name: 'Pausieren' }));
    expect(await within(row).findByRole('button', { name: 'angefordert …' })).toBeDisabled();
    expect(key).toBeTruthy();
    send({ type: 'heartbeat', subscription: 'services', instance: { ...encoder, paused: true } });
    expect(await within(row).findByRole('button', { name: 'Fortsetzen' })).toBeEnabled();
  });

  it('pause_503_shows_alert', async () => {
    server.use(
      http.post('/api/v1/services/:instance/pause', () =>
        HttpResponse.json(
          { title: 'Service Unavailable', status: 503, detail: 'NATS nicht erreichbar' },
          { status: 503, headers: { 'Content-Type': 'application/problem+json' } }
        )
      )
    );
    const user = userEvent.setup();
    render(Services);
    const row = await screen.findByRole('row', { name: 'encoder@macmini' });
    await user.click(within(row).getByRole('button', { name: 'Pausieren' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('NATS nicht erreichbar');
  });

  it('shows_commit_per_instance_and_marks_differing_builds', async () => {
    render(Services);
    const same = await screen.findByRole('row', { name: 'catalog@nas-01' });
    expect(same).toHaveTextContent('abc123def456');
    expect(within(same).getByRole('link', { name: 'abc123def456' })).toHaveAttribute(
      'href',
      'https://github.com/Tree4Free/video-pipeline/commit/abc123def456'
    );
    expect(same).not.toHaveClass('differing');
    // dirty differs from the catalog only by `-dirty`: same build
    const dirty = screen.getByRole('row', { name: 'encoder@macmini' });
    expect(dirty).toHaveTextContent('abc123def456-dirty');
    expect(dirty).not.toHaveClass('differing');

    const other = await screen.findByRole('row', { name: 'hash-worker@nas-01 (offline)' });
    expect(other).toHaveTextContent('999999999999');
    await waitFor(() => expect(other).toHaveClass('differing'));
    expect(within(other).getByRole('img')).toHaveAccessibleName(
      'Anderer Build als der Catalog (abc123def456)'
    );
    expect(screen.getByTestId('build-mismatch')).toHaveTextContent(
      '1 Instanz mit abweichendem Build'
    );
  });

  it('instance_without_commit_shows_dash_and_is_not_flagged', async () => {
    render(Services);
    const row = await screen.findByRole('row', { name: 'sorter@nas-01' });
    expect(row).toHaveTextContent('–');
    expect(row).not.toHaveClass('differing');
  });

  it('no_mismatch_hint_when_health_is_unavailable', async () => {
    server.use(http.get('*/api/v1/health', () => HttpResponse.error()));
    render(Services);
    await screen.findByRole('row', { name: 'encoder@macmini' });
    expect(screen.queryByTestId('build-mismatch')).toBeNull();
    expect(screen.getByRole('row', { name: 'hash-worker@nas-01 (offline)' })).not.toHaveClass(
      'differing'
    );
  });

  it('shows_hint_when_live_connection_is_down', async () => {
    h.status = 'closed';
    render(Services);
    expect(await screen.findByText(/Live-Verbindung unterbrochen/)).toBeInTheDocument();
  });
});
