import { render, screen, waitFor, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../mocks/node';
import { resetMockSession } from '../../mocks/handlers';
import * as d from '../../mocks/data';
import type { DeliveredMessage } from '$lib/live';

const h = vi.hoisted(() => ({
  url: new URL('http://localhost/events'),
  goto: vi.fn(),
  handler: null as null | ((m: unknown) => void),
  subs: [] as unknown[]
}));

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
vi.mock('$lib/live', () => ({
  live: {
    status: 'open',
    subscribe: (sub: unknown, handler: (m: unknown) => void) => {
      h.subs.push(sub);
      h.handler = handler;
      return () => {
        h.handler = null;
      };
    }
  }
}));

import Events from './+page.svelte';

const requests: URL[] = [];
const eventRequests = () => requests.filter((u) => u.pathname === '/api/v1/events');
const lastEventRequest = () => eventRequests().at(-1)!;
const send = (m: DeliveredMessage) => h.handler?.(m);

describe('event log page', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
    h.url = new URL('http://localhost/events');
    h.goto.mockReset();
    h.subs.length = 0;
    requests.length = 0;
    server.events.on('request:start', ({ request }) => requests.push(new URL(request.url)));
  });
  afterEach(() => {
    server.events.removeAllListeners();
    server.resetHandlers();
    server.close();
  });

  it('renders_events_with_video_links', async () => {
    render(Events);
    await waitFor(() => expect(screen.getByTestId('count')).toHaveTextContent('Events geladen'));
    expect(screen.getAllByRole('link', { name: /^Video #\d+$/ }).length).toBeGreaterThan(0);
    expect(lastEventRequest().searchParams.get('limit')).toBe('100');
  });

  it('url_filters_are_applied_to_request_and_restored', async () => {
    h.url = new URL(
      'http://localhost/events?type=encode.*&type=video.hashed&service=analyzer&source=analyzer%40nas-01&video_id=4711&correlation_id=C1&from=2026-11-23T17:00:00Z&to=2026-11-23T18:00:00Z&q=x&order=asc&event=E1'
    );
    render(Events);
    await waitFor(() => expect(eventRequests().length).toBeGreaterThan(0));
    const p = lastEventRequest().searchParams;
    expect(p.getAll('type')).toEqual(['encode.*', 'video.hashed']);
    expect(p.get('service')).toBe('analyzer');
    expect(p.get('source')).toBe('analyzer@nas-01');
    expect(p.get('video_id')).toBe('4711');
    expect(p.get('correlation_id')).toBe('C1');
    expect(p.get('from')).toBe('2026-11-23T17:00:00.000Z');
    expect(p.get('to')).toBe('2026-11-23T18:00:00.000Z');
    expect(p.get('q')).toBe('x');
    expect(p.get('order')).toBe('asc');
    expect(screen.getByLabelText('Service')).toHaveValue('analyzer');
    expect(screen.getByLabelText('Video-ID')).toHaveValue('4711');
    expect(screen.getByRole('complementary', { name: 'Event-Details' })).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Typ encode.* entfernen' })).toBeInTheDocument();
  });

  it('type_prefix_is_sent_and_url_is_updated', async () => {
    const user = userEvent.setup();
    render(Events);
    await waitFor(() => expect(screen.getByTestId('count')).toBeInTheDocument());
    await user.type(screen.getByLabelText('Typ'), 'encode.*{Enter}');
    await waitFor(() =>
      expect(lastEventRequest().searchParams.getAll('type')).toEqual(['encode.*'])
    );
    await waitFor(() => expect(h.goto).toHaveBeenCalled());
    expect(h.goto.mock.calls.at(-1)![0]).toBe('/events?type=encode.*');
    // all mock hits are encode.*
    await waitFor(() =>
      expect(screen.getByTestId('count')).toHaveTextContent(
        `${d.allEvents.filter((e) => e.type.startsWith('encode.')).length} Events`
      )
    );
  });

  it('load_more_appends_and_filter_change_resets', async () => {
    const user = userEvent.setup();
    server.use(
      http.get('/api/v1/events', ({ request }) => {
        const cursor = new URL(request.url).searchParams.get('cursor');
        return HttpResponse.json(
          cursor
            ? { items: d.allEvents.slice(2, 3), next_cursor: null }
            : { items: d.allEvents.slice(0, 2), next_cursor: 'c2' }
        );
      })
    );
    render(Events);
    await waitFor(() => expect(screen.getByTestId('count')).toHaveTextContent('2 Events'));
    await user.click(screen.getByRole('button', { name: 'Mehr laden' }));
    await waitFor(() => expect(screen.getByTestId('count')).toHaveTextContent('3 Events'));
    expect(lastEventRequest().searchParams.get('cursor')).toBe('c2');
    expect(screen.queryByRole('button', { name: 'Mehr laden' })).not.toBeInTheDocument();
    // a filter change starts over without cursor
    await user.selectOptions(screen.getByLabelText('Service'), 'analyzer');
    await waitFor(() => expect(screen.getByTestId('count')).toHaveTextContent('2 Events'));
    expect(lastEventRequest().searchParams.get('cursor')).toBeNull();
    expect(lastEventRequest().searchParams.get('service')).toBe('analyzer');
  });

  it('shows_error_for_invalid_pattern_400', async () => {
    h.url = new URL('http://localhost/events?type=en*code');
    render(Events);
    expect(await screen.findByRole('alert')).toHaveTextContent('Ungültiges Typ-Muster');
  });

  it('detail_shows_data_links_and_jumps_to_cause', async () => {
    const user = userEvent.setup();
    const probed = d.allEvents.find((e) => e.type === 'video.probed')!;
    const cause = d.allEvents.find((e) => e.id === probed.causation_id)!;
    render(Events);
    await waitFor(() => expect(screen.getByTestId('count')).toBeInTheDocument());
    // first video.probed row (same order as the mock data)
    const rows = screen.getAllByRole('button', { name: 'video.probed' });
    await user.click(rows[0]!);
    const panel = await screen.findByRole('complementary', { name: 'Event-Details' });
    await within(panel).findByText(/matroska/);
    expect(within(panel).getByRole('link', { name: /Zum Video #/ })).toHaveAttribute(
      'href',
      expect.stringMatching(/^\/videos\/\d+$/)
    );
    await user.click(within(panel).getByRole('button', { name: 'Ursache anzeigen' }));
    await waitFor(() =>
      expect(within(panel).getByText(cause.type, { exact: false })).toBeVisible()
    );
    expect(h.goto.mock.calls.at(-1)![0]).toContain('event=');
    // causation chain: sets the correlation filter
    await user.click(within(panel).getByRole('button', { name: 'Kausalkette anzeigen' }));
    await waitFor(() =>
      expect(lastEventRequest().searchParams.get('correlation_id')).toBe(cause.correlation_id)
    );
  });

  it('detail_handles_404', async () => {
    h.url = new URL('http://localhost/events?event=01JDNOTEXISTS00000000000000');
    render(Events);
    expect(await screen.findByText('Event nicht gefunden.')).toBeInTheDocument();
  });

  it('live_buffers_new_events_until_click', async () => {
    const user = userEvent.setup();
    render(Events);
    await waitFor(() => expect(screen.getByTestId('count')).toBeInTheDocument());
    const before = d.allEvents.length;
    await user.click(screen.getByRole('checkbox', { name: 'Live' }));
    await waitFor(() => expect(h.handler).not.toBeNull());
    const fresh = { ...d.allEvents[0]!, id: '01JDZZZZZZZZZZZZZZZZZZZZZZ', type: 'video.new' };
    send({ type: 'event', subscription: 'event-log', event: fresh });
    send({ type: 'event', subscription: 'event-log', event: fresh }); // duplicate
    expect(screen.getByTestId('count')).toHaveTextContent(`${before} Events`);
    await user.click(await screen.findByRole('button', { name: '1 neue Events anzeigen' }));
    expect(screen.getByTestId('count')).toHaveTextContent(`${before + 1} Events`);
    expect(screen.queryByRole('button', { name: /neue Events/ })).not.toBeInTheDocument();
  });

  it('live_is_disabled_with_range_or_text_filter', async () => {
    h.url = new URL('http://localhost/events?q=matroska');
    render(Events);
    await waitFor(() => expect(screen.getByTestId('count')).toBeInTheDocument());
    expect(screen.getByRole('checkbox', { name: 'Live' })).toBeDisabled();
  });

  it('live_subscription_maps_filters', async () => {
    h.url = new URL(
      'http://localhost/events?type=video.hashed&service=hash-worker&correlation_id=C1'
    );
    const user = userEvent.setup();
    render(Events);
    await screen.findByText('Keine Events gefunden.');
    await user.click(screen.getByRole('checkbox', { name: 'Live' }));
    await waitFor(() => expect(h.subs.length).toBeGreaterThan(0));
    expect(h.subs.at(-1)).toEqual({
      id: 'event-log',
      channels: ['events'],
      filter: { event_types: ['video.hashed'], services: ['hash-worker'], correlation_ids: ['C1'] }
    });
  });
});
