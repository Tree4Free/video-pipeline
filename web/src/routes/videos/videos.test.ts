import { render, screen, waitFor } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../mocks/node';
import { resetMockSession } from '../../mocks/handlers';
import * as d from '../../mocks/data';

const h = vi.hoisted(() => ({ url: new URL('http://localhost/videos'), goto: vi.fn() }));

vi.mock('$app/navigation', () => ({ goto: h.goto }));
vi.mock('$app/state', () => ({
  page: {
    get url() {
      return h.url;
    }
  }
}));
vi.mock('$lib/api/client', async (orig) => {
  const m = await orig<typeof import('$lib/api/client')>();
  return {
    ...m,
    api: m.createApi({
      baseUrl: `${location.origin}/api/v1`,
      fetch: (input, init) => globalThis.fetch(input, init)
    })
  };
});

import Videos from './+page.svelte';

const requests: URL[] = [];
const lastVideoRequest = () => requests.filter((u) => u.pathname === '/api/v1/videos').at(-1)!;

describe('videos page', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
    h.url = new URL('http://localhost/videos');
    h.goto.mockReset();
    requests.length = 0;
    server.events.on('request:start', ({ request }) => requests.push(new URL(request.url)));
    sessionStorage.clear();
  });
  afterEach(() => {
    server.events.removeAllListeners();
    server.resetHandlers();
    server.close();
  });

  it('renders_rows_with_links_and_total', async () => {
    render(Videos);
    const link = await screen.findByRole('link', { name: 'Lena Muster - Winterlied.mkv' });
    expect(link).toHaveAttribute('href', '/videos/4714');
    expect(screen.getByTestId('total')).toHaveTextContent(
      `${d.videos.length} von ${d.videos.length}`
    );
    expect(screen.getByText('▲ hängt')).toBeInTheDocument();
  });

  it('url_filters_are_applied_to_request_on_load', async () => {
    h.url = new URL(
      'http://localhost/videos?q=lena&status=HASHED&status=STORED&min_height=720&hdr=true&created_from=2026-11-01&sort=name&origin=manual'
    );
    render(Videos);
    await screen.findByText(/Keine Videos|Videos$/);
    const u = lastVideoRequest();
    expect(u.searchParams.get('q')).toBe('lena');
    expect(u.searchParams.getAll('status')).toEqual(['HASHED', 'STORED']);
    expect(u.searchParams.get('min_height')).toBe('720');
    expect(u.searchParams.get('hdr')).toBe('true');
    expect(u.searchParams.get('created_from')).toBe('2026-11-01T00:00:00Z');
    expect(u.searchParams.get('origin')).toBe('manual');
    expect(u.searchParams.get('sort')).toBe('-created_at'); // invalid `sort` falls back to default
    expect(screen.getByLabelText('Suche')).toHaveValue('lena');
    expect(screen.getByRole('checkbox', { name: 'HASHED' })).toBeChecked();
    expect(screen.getByText('Weitere Filter (4)')).toBeInTheDocument();
  });

  it('changing_a_filter_updates_url_and_resets_list', async () => {
    const user = userEvent.setup();
    render(Videos);
    await screen.findByRole('link', { name: 'Unbekannt - Clip.avi' });
    await user.click(screen.getByRole('checkbox', { name: 'HASHED' }));
    await waitFor(() =>
      expect(h.goto).toHaveBeenCalledWith('/videos?status=HASHED', {
        replaceState: true,
        keepFocus: true,
        noScroll: true
      })
    );
    await waitFor(() =>
      expect(lastVideoRequest().searchParams.getAll('status')).toEqual(['HASHED'])
    );
    expect(
      await screen.findByRole('link', { name: 'Max Beispiel - Nachtfahrt.mp4' })
    ).toBeVisible();
    expect(screen.queryByRole('link', { name: 'Unbekannt - Clip.avi' })).toBeNull();
  });

  it('search_text_is_debounced_into_the_url', async () => {
    const user = userEvent.setup();
    render(Videos);
    await screen.findByRole('link', { name: 'Unbekannt - Clip.avi' });
    await user.type(screen.getByLabelText('Suche'), 'regen');
    expect(h.goto).not.toHaveBeenCalled();
    await waitFor(() => expect(h.goto).toHaveBeenCalledWith('/videos?q=regen', expect.anything()));
    expect(await screen.findAllByRole('link', { name: /Regen/ })).toHaveLength(2);
    expect(screen.queryByRole('link', { name: 'Unbekannt - Clip.avi' })).toBeNull();
  });

  it('load_more_appends_next_page', async () => {
    const second = { ...d.videos[0]!, id: 9001, original_name: 'Seite zwei.mkv' };
    server.use(
      http.get('/api/v1/videos', ({ request }) => {
        const cursor = new URL(request.url).searchParams.get('cursor');
        return HttpResponse.json(
          cursor
            ? { items: [second], next_cursor: null, total: 2 }
            : { items: [d.videos[1]!], next_cursor: 'c1', total: 2 }
        );
      })
    );
    const user = userEvent.setup();
    render(Videos);
    await screen.findByRole('link', { name: 'Max Beispiel - Nachtfahrt.mp4' });
    await user.click(screen.getByRole('button', { name: 'Mehr laden' }));
    expect(await screen.findByRole('link', { name: 'Seite zwei.mkv' })).toBeVisible();
    expect(screen.getByRole('link', { name: 'Max Beispiel - Nachtfahrt.mp4' })).toBeVisible();
    expect(lastVideoRequest().searchParams.get('cursor')).toBe('c1');
    expect(screen.queryByRole('button', { name: 'Mehr laden' })).toBeNull();
  });

  it('shows_empty_state', async () => {
    server.use(
      http.get('/api/v1/videos', () => HttpResponse.json({ items: [], next_cursor: null }))
    );
    render(Videos);
    expect(await screen.findByText('Keine Videos gefunden.')).toBeInTheDocument();
  });

  it('shows_400_message_as_alert', async () => {
    server.use(
      http.get('/api/v1/videos', () =>
        HttpResponse.json(
          { title: 'Bad Request', status: 400, detail: 'min_height muss ≥ 0 sein' },
          { status: 400, headers: { 'Content-Type': 'application/problem+json' } }
        )
      )
    );
    render(Videos);
    expect(await screen.findByRole('alert')).toHaveTextContent('min_height muss ≥ 0 sein');
  });

  it('reset_clears_all_filters', async () => {
    h.url = new URL('http://localhost/videos?status=HASHED');
    const user = userEvent.setup();
    render(Videos);
    await screen.findByRole('link', { name: 'Max Beispiel - Nachtfahrt.mp4' });
    await user.click(screen.getByRole('button', { name: 'Zurücksetzen' }));
    await waitFor(() => expect(h.goto).toHaveBeenCalledWith('/videos', expect.anything()));
    expect(await screen.findByRole('link', { name: 'Unbekannt - Clip.avi' })).toBeVisible();
  });
});
