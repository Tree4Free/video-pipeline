import { render, screen, waitFor } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../mocks/node';
import { resetMockSession } from '../../mocks/handlers';
import * as d from '../../mocks/data';
import type { DeliveredMessage } from '#lib/live';

const h = vi.hoisted(() => ({
  url: new URL('http://localhost/logs'),
  goto: vi.fn(),
  handler: null as null | ((m: unknown) => void),
  subs: [] as unknown[],
  status: 'open'
}));

vi.mock('$app/navigation', () => ({ goto: h.goto }));
vi.mock('$app/state', () => ({
  page: {
    get url() {
      return h.url;
    }
  }
}));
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
vi.mock('#lib/live', () => ({
  live: {
    get status() {
      return h.status;
    },
    subscribe: (sub: unknown, handler: (m: unknown) => void) => {
      h.subs.push(sub);
      h.handler = handler;
      return () => {
        h.handler = null;
      };
    }
  }
}));

import Logs from './+page.svelte';

const requests: URL[] = [];
const logRequests = () => requests.filter((u) => u.pathname === '/api/v1/logs');
const lastRequest = () => logRequests().at(-1)!;
const send = (m: DeliveredMessage) => h.handler?.(m);
const fresh = (id: number) => ({ ...d.logs[0]!, id, message: `fresh ${id}` });
const count = () => screen.getByTestId('count');

describe('logs page', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
    h.url = new URL('http://localhost/logs');
    h.goto.mockReset();
    h.subs.length = 0;
    h.handler = null;
    h.status = 'open';
    requests.length = 0;
    server.events.on('request:start', ({ request }) => requests.push(new URL(request.url)));
  });
  afterEach(() => {
    server.events.removeAllListeners();
    server.resetHandlers();
    server.close();
  });

  it('renders_entries_of_all_services_with_video_links', async () => {
    render(Logs);
    await waitFor(() => expect(count()).toHaveTextContent(`${d.logs.length} Einträge geladen`));
    for (const i of ['analyzer@nas-01', 'encoder@macmini', 'sorter@nas-01', 'catalog@nas-01'])
      expect(screen.getAllByText(i).length).toBeGreaterThan(0);
    expect(screen.getAllByText('hash-worker@macmini').length).toBeGreaterThan(0);
    const links = screen.getAllByRole('link', { name: 'Video #4711' });
    expect(links[0]).toHaveAttribute('href', '/videos/4711');
    expect(lastRequest().searchParams.get('limit')).toBe('100');
    // entries without a video have no link
    const row = screen.getByText('catalog started').closest('tr')!;
    expect(row.querySelector('a')).toBeNull();
  });

  it('expanding_shows_target_fields_and_correlation_filter', async () => {
    const user = userEvent.setup();
    render(Logs);
    await waitFor(() => expect(count()).toBeInTheDocument());
    const toggle = screen.getByRole('button', { name: 'Details zu Eintrag 11' });
    expect(toggle).toHaveAttribute('aria-expanded', 'false');
    expect(screen.queryByText('vp_encoder::job')).not.toBeInTheDocument();
    await user.click(toggle);
    expect(toggle).toHaveAttribute('aria-expanded', 'true');
    expect(screen.getByText('vp_encoder::job')).toBeInTheDocument();
    expect(screen.getByText('exit_code')).toBeInTheDocument();
    await user.click(screen.getByRole('button', { name: 'Nach Korrelation filtern' }));
    await waitFor(() =>
      expect(lastRequest().searchParams.get('correlation_id')).toBe(d.logs[1]!.correlation_id)
    );
  });

  it('url_filters_are_applied_to_request_and_restored', async () => {
    h.url = new URL(
      'http://localhost/logs?service=encoder&service=analyzer&instance=encoder%40macmini&level=warn&from=2026-11-23T17:00:00Z&to=2026-11-23T20:00:00Z&q=x&video_id=4711&correlation_id=C1'
    );
    render(Logs);
    await waitFor(() => expect(logRequests().length).toBeGreaterThan(0));
    const p = lastRequest().searchParams;
    expect(p.getAll('service')).toEqual(['encoder', 'analyzer']);
    expect(p.get('instance')).toBe('encoder@macmini');
    expect(p.get('level')).toBe('warn');
    expect(p.get('from')).toBe('2026-11-23T17:00:00.000Z');
    expect(p.get('to')).toBe('2026-11-23T20:00:00.000Z');
    expect(p.get('q')).toBe('x');
    expect(p.get('video_id')).toBe('4711');
    expect(p.get('correlation_id')).toBe('C1');
    expect(screen.getByRole('checkbox', { name: 'encoder' })).toBeChecked();
    expect(screen.getByRole('checkbox', { name: 'analyzer' })).toBeChecked();
    expect(screen.getByRole('checkbox', { name: 'sorter' })).not.toBeChecked();
    expect(screen.getByLabelText('Level ab')).toHaveValue('warn');
    expect(screen.getByLabelText('Instanz')).toHaveValue('encoder@macmini');
    expect(screen.getByLabelText('Video-ID')).toHaveValue('4711');
  });

  it('filter_change_updates_url_and_resets_without_cursor', async () => {
    const user = userEvent.setup();
    server.use(
      http.get('/api/v1/logs', ({ request }) => {
        const cursor = new URL(request.url).searchParams.get('cursor');
        return HttpResponse.json(
          cursor
            ? { items: d.logs.slice(2, 3), next_cursor: null }
            : { items: d.logs.slice(0, 2), next_cursor: 'c2' }
        );
      })
    );
    render(Logs);
    await waitFor(() => expect(count()).toHaveTextContent('2 Einträge'));
    await user.click(screen.getByRole('button', { name: 'Mehr laden' }));
    await waitFor(() => expect(count()).toHaveTextContent('3 Einträge'));
    expect(lastRequest().searchParams.get('cursor')).toBe('c2');
    await user.click(screen.getByRole('checkbox', { name: 'encoder' }));
    await user.click(screen.getByRole('checkbox', { name: 'sorter' }));
    await waitFor(() => expect(count()).toHaveTextContent('2 Einträge'));
    expect(lastRequest().searchParams.get('cursor')).toBeNull();
    expect(lastRequest().searchParams.getAll('service')).toEqual(['encoder', 'sorter']);
    await waitFor(() => expect(h.goto).toHaveBeenCalled());
    expect(h.goto.mock.calls.at(-1)![0]).toBe('/logs?service=encoder&service=sorter');
  });

  it('mock_filters_level_and_text', async () => {
    h.url = new URL('http://localhost/logs?level=error&q=ffprobe');
    render(Logs);
    await waitFor(() => expect(count()).toHaveTextContent('1 Einträge'));
  });

  it('live_subscription_maps_filters', async () => {
    h.url = new URL('http://localhost/logs?service=encoder&level=info&video_id=4711');
    const user = userEvent.setup();
    render(Logs);
    await waitFor(() => expect(count()).toBeInTheDocument());
    await user.click(screen.getByRole('checkbox', { name: 'Live' }));
    await waitFor(() => expect(h.subs.length).toBeGreaterThan(0));
    expect(h.subs.at(-1)).toEqual({
      id: 'logs',
      channels: ['logs'],
      filter: { services: ['encoder'], level: 'info', video_ids: [4711] }
    });
  });

  it('live_entries_appear_on_top_without_duplicates', async () => {
    const user = userEvent.setup();
    render(Logs);
    await waitFor(() => expect(count()).toBeInTheDocument());
    const before = d.logs.length;
    await user.click(screen.getByRole('checkbox', { name: 'Live' }));
    await waitFor(() => expect(h.handler).not.toBeNull());
    send({ type: 'log', subscription: 'logs', log: fresh(100) });
    send({ type: 'log', subscription: 'logs', log: fresh(100) });
    await waitFor(() => expect(count()).toHaveTextContent(`${before + 1} Einträge`));
    const rows = screen.getAllByRole('row');
    expect(rows[1]).toHaveTextContent('fresh 100');
  });

  it('pause_buffers_and_resume_shows', async () => {
    const user = userEvent.setup();
    render(Logs);
    await waitFor(() => expect(count()).toBeInTheDocument());
    const before = d.logs.length;
    await user.click(screen.getByRole('checkbox', { name: 'Live' }));
    await user.click(await screen.findByRole('button', { name: 'Pausieren' }));
    send({ type: 'log', subscription: 'logs', log: fresh(101) });
    send({ type: 'log', subscription: 'logs', log: fresh(102) });
    expect(await screen.findByRole('button', { name: '2 neue Einträge anzeigen' })).toBeVisible();
    expect(count()).toHaveTextContent(`${before} Einträge`);
    await user.click(screen.getByRole('button', { name: 'Fortsetzen' }));
    await waitFor(() => expect(count()).toHaveTextContent(`${before + 2} Einträge`));
    expect(screen.queryByRole('button', { name: /neue Einträge/ })).not.toBeInTheDocument();
  });

  it('logs_dropped_shows_notice_and_reload_fetches_first_page', async () => {
    const user = userEvent.setup();
    render(Logs);
    await waitFor(() => expect(count()).toBeInTheDocument());
    await user.click(screen.getByRole('checkbox', { name: 'Live' }));
    await waitFor(() => expect(h.handler).not.toBeNull());
    const n = logRequests().length;
    send({ type: 'logs_dropped', subscription: 'logs', count: 42 });
    expect(await screen.findByText(/42 Einträge übersprungen/)).toBeVisible();
    await user.click(screen.getByRole('button', { name: 'Neu laden' }));
    await waitFor(() => expect(logRequests().length).toBe(n + 1));
    expect(lastRequest().searchParams.get('cursor')).toBeNull();
    expect(screen.queryByText(/übersprungen/)).not.toBeInTheDocument();
  });

  it('live_is_disabled_with_range_end', async () => {
    h.url = new URL('http://localhost/logs?to=2026-11-23T20:00:00Z');
    render(Logs);
    await waitFor(() => expect(count()).toBeInTheDocument());
    expect(screen.getByRole('checkbox', { name: 'Live' })).toBeDisabled();
  });

  it('shows_empty_state', async () => {
    h.url = new URL('http://localhost/logs?q=gibtesnicht');
    render(Logs);
    expect(await screen.findByText('Keine Logs gefunden.')).toBeInTheDocument();
  });

  it('shows_error_for_500', async () => {
    server.use(
      http.get('/api/v1/logs', () =>
        HttpResponse.json(
          { title: 'Error', status: 500, detail: 'kaputt' },
          { status: 500, headers: { 'Content-Type': 'application/problem+json' } }
        )
      )
    );
    render(Logs);
    expect(await screen.findByRole('alert')).toHaveTextContent('kaputt');
  });
});
