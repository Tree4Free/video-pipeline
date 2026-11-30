import { render, screen, waitFor, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../../mocks/node';
import { resetMockSession } from '../../../mocks/handlers';
import * as d from '../../../mocks/data';
import type { DeliveredMessage } from '#lib/live';

const h = vi.hoisted(() => ({
  handler: null as null | ((m: unknown) => void),
  sub: null as unknown,
  status: 'open'
}));

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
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
      h.sub = sub;
      h.handler = handler;
      return () => {
        h.handler = null;
      };
    }
  }
}));

import Detail from './+page.svelte';

const send = (m: DeliveredMessage) => h.handler?.(m);
const show = (id: number | string) => render(Detail, { props: { data: { id: String(id) } } });
const problem = (status: number, detail: string) =>
  HttpResponse.json(
    { title: 'Error', status, detail },
    { status, headers: { 'Content-Type': 'application/problem+json' } }
  );

describe('video detail page', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
    h.status = 'open';
    h.handler = null;
    sessionStorage.clear();
  });
  afterEach(() => {
    server.resetHandlers();
    server.close();
  });

  it('renders_source_result_and_header', async () => {
    show(4714);
    expect(
      await screen.findByRole('heading', { name: 'Lena Muster - Winterlied.mkv' })
    ).toBeVisible();
    const src = screen.getByRole('region', { name: 'Quelle' });
    expect(src).toHaveTextContent('h264');
    expect(src).toHaveTextContent('1920×1080');
    const res = screen.getByRole('region', { name: 'Ergebnis' });
    expect(res).toHaveTextContent('av1');
    expect(res).toHaveTextContent('av1-svt-essential');
    expect(res).toHaveTextContent('library/jkl/Lena Muster/Winterlied.mkv');
    expect(screen.getByRole('img', { name: 'Vorschaubild' })).toHaveAttribute(
      'src',
      '/api/v1/videos/4714/thumbnail'
    );
  });

  it('links_back_to_list_with_remembered_filters', async () => {
    sessionStorage.setItem('vp.videos.search', '?status=STORED');
    show(4714);
    expect(await screen.findByRole('link', { name: '← Zur Liste' })).toHaveAttribute(
      'href',
      '/videos?status=STORED'
    );
  });

  it('shows_replacement_links_and_warnings', async () => {
    show(4716);
    expect(await screen.findByRole('link', { name: 'Video #4715' })).toHaveAttribute(
      'href',
      '/videos/4715'
    );
    expect(show(4713) && (await screen.findByText('Keine Tonspur gefunden'))).toBeVisible();
  });

  it('unknown_id_shows_404', async () => {
    show(999999);
    expect(await screen.findByRole('alert')).toHaveTextContent('existiert nicht');
  });

  it('timeline_indents_effects_under_their_cause', async () => {
    show(4714);
    const list = await screen.findByRole('list', { name: 'Event-Zeitleiste' });
    const rows = within(list).getAllByRole('listitem');
    const depth = (type: string) =>
      Number(rows.find((r) => r.textContent?.includes(type))!.getAttribute('data-depth'));
    expect(depth('video.discovered')).toBe(0);
    expect(depth('video.probed')).toBe(1);
    expect(depth('match.completed')).toBe(3);
    expect(depth('encode.requested')).toBe(5);
    // the branch hangs under `match.completed`, i.e. at the same depth as `video.unique`
    expect(depth('video.note')).toBe(depth('video.unique'));
    expect(rows[0]).toHaveTextContent('analyzer@nas-01');
  });

  it('clicking_an_event_highlights_its_chain', async () => {
    const user = userEvent.setup();
    show(4714);
    const list = await screen.findByRole('list', { name: 'Event-Zeitleiste' });
    await user.click(within(list).getByRole('button', { name: 'video.unique' }));
    const state = (type: string) =>
      within(list)
        .getAllByRole('listitem')
        .find((r) => r.textContent?.includes(type))!
        .getAttribute('data-highlight');
    expect(state('video.unique')).toBe('selected');
    expect(state('video.discovered')).toBe('related');
    expect(state('encode.requested')).toBe('related');
    expect(state('video.note')).toBe('dim');
    await user.click(within(list).getByRole('button', { name: 'video.unique' }));
    expect(state('video.note')).toBe('none');
  });

  it('follows_event_pages_until_cursor_is_null', async () => {
    const all = d.videoEvents(4714);
    const cursors: (string | null)[] = [];
    server.use(
      http.get('/api/v1/videos/4714/events', ({ request }) => {
        const c = new URL(request.url).searchParams.get('cursor');
        cursors.push(c);
        return HttpResponse.json(
          c
            ? { items: all.slice(3), next_cursor: null }
            : { items: all.slice(0, 3), next_cursor: 'p2' }
        );
      })
    );
    show(4714);
    await screen.findByText('encode.requested');
    expect(cursors).toEqual([null, 'p2']);
  });

  it('no_retry_button_unless_stalled', async () => {
    show(4714);
    await screen.findByRole('heading', { name: 'Lena Muster - Winterlied.mkv' });
    expect(screen.queryByRole('button', { name: 'Erneut versuchen' })).toBeNull();
  });

  it('retry_202_sends_idempotency_key_and_locks_until_next_event', async () => {
    let key: string | null = null;
    server.use(
      http.post('/api/v1/videos/4715/jobs/retry', ({ request }) => {
        key = request.headers.get('Idempotency-Key');
        return HttpResponse.json(d.commandAccepted(), { status: 202 });
      })
    );
    const user = userEvent.setup();
    show(4715);
    await user.click(await screen.findByRole('button', { name: 'Erneut versuchen' }));
    expect(await screen.findByRole('button', { name: 'angefordert …' })).toBeDisabled();
    expect(key).toBeTruthy();
    send({
      type: 'event',
      subscription: 'video-4715',
      event: { ...d.videoEvents(4715)[0]!, id: '01JD7X3K9V5T2M8Q4R6W0YZZZZ' }
    });
    expect(await screen.findByRole('button', { name: 'Erneut versuchen' })).toBeEnabled();
  });

  it.each([
    [409, 'schon aktiv', 'Bereits in Bearbeitung'],
    [503, 'NATS nicht erreichbar', 'NATS nicht erreichbar'],
    [404, 'weg', 'weg'],
    [400, 'ungültig', 'ungültig']
  ])('retry_%i_is_shown_as_alert', async (status, detail, shown) => {
    server.use(http.post('/api/v1/videos/4715/jobs/retry', () => problem(status, detail)));
    const user = userEvent.setup();
    show(4715);
    await user.click(await screen.findByRole('button', { name: 'Erneut versuchen' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(shown);
    expect(screen.getByRole('button', { name: 'Erneut versuchen' })).toBeEnabled();
  });

  it('live_event_appears_in_timeline_and_subscription_is_filtered', async () => {
    show(4714);
    await screen.findByText('encode.requested');
    expect(h.sub).toMatchObject({
      channels: ['events', 'progress'],
      filter: { correlation_ids: [d.videos.find((v) => v.id === 4714)!.correlation_id] }
    });
    const last = d.videoEvents(4714).at(-3)!;
    send({
      type: 'event',
      subscription: 'video-4714',
      event: {
        ...last,
        id: '01JD7X3K9V5T2M8Q4R6W0YZZZZ',
        type: 'encode.completed',
        time: '2026-11-23T18:00:00Z',
        causation_id: last.id
      }
    });
    expect(await screen.findByText('encode.completed')).toBeVisible();
  });

  it('status_change_reloads_video', async () => {
    let status = 'HASHED';
    server.use(
      http.get('/api/v1/videos/4712', () =>
        HttpResponse.json({ ...d.videoDetail(4712)!, status } as never)
      )
    );
    show(4712);
    expect(await screen.findByText('HASHED')).toBeVisible();
    status = 'ENCODE_QUEUED';
    send({
      type: 'event',
      subscription: 'video-4712',
      event: { ...d.videoEvents(4712)[0]!, id: '01JD7X3K9V5T2M8Q4R6W0YZZZY' },
      video: { id: 4712, status, status_changed: true }
    });
    expect(await screen.findByText('ENCODE_QUEUED')).toBeVisible();
  });

  it('progress_is_shown_while_encoding', async () => {
    show(4711);
    await screen.findByRole('heading', { name: 'Lena Muster - Sommerlied.mkv' });
    send({
      type: 'progress',
      subscription: 'video-4711',
      event_type: 'encode.progress',
      progress: { ...d.progress, percent: 61 }
    });
    expect(await screen.findByLabelText('Encoding-Fortschritt')).toHaveValue(61);
  });

  describe('cancel job', () => {
    const pageButton = () =>
      screen.getAllByRole('button', { name: 'Abbrechen' }).find((b) => !b.closest('dialog'))!;

    it.each([
      [4711, true], // ENCODING
      [4715, true], // ENCODE_QUEUED + stalled
      [4712, false], // HASHED
      [4714, false] // STORED
    ])('cancel_button_visibility_video_%i', async (id, visible) => {
      show(id);
      await screen.findByRole('heading', { level: 1 });
      expect(!!screen.queryByRole('button', { name: 'Abbrechen' })).toBe(visible);
    });

    it('cancel_button_visible_for_stalled_video_in_any_state', async () => {
      server.use(
        http.get('/api/v1/videos/4712', () =>
          HttpResponse.json({ ...d.videoDetail(4712)!, stalled: true } as never)
        )
      );
      show(4712);
      expect(await screen.findByRole('button', { name: 'Abbrechen' })).toBeVisible();
    });

    it('dismissing_the_dialog_sends_nothing', async () => {
      const calls: string[] = [];
      server.use(
        http.post('/api/v1/videos/4711/jobs/cancel', ({ request }) => {
          calls.push(request.url);
          return HttpResponse.json(d.commandAccepted(), { status: 202 });
        })
      );
      const user = userEvent.setup();
      show(4711);
      await screen.findByRole('heading', { level: 1 });
      await user.click(pageButton());
      const dlg = await screen.findByRole('dialog', { name: 'Job abbrechen?' });
      await user.click(within(dlg).getByRole('button', { name: 'Abbrechen' }));
      await waitFor(() => expect(dlg).not.toHaveAttribute('open'));
      expect(calls).toEqual([]);
    });

    it('confirm_sends_idempotency_key_and_reason_then_locks_until_next_event', async () => {
      let key: string | null = null;
      let body: unknown;
      server.use(
        http.post('/api/v1/videos/4711/jobs/cancel', async ({ request }) => {
          key = request.headers.get('Idempotency-Key');
          body = await request.json();
          return HttpResponse.json(d.commandAccepted(), { status: 202 });
        })
      );
      const user = userEvent.setup();
      show(4711);
      await screen.findByRole('heading', { level: 1 });
      await user.click(pageButton());
      const dlg = await screen.findByRole('dialog', { name: 'Job abbrechen?' });
      await user.type(within(dlg).getByLabelText(/Grund/), 'falsches Profil');
      await user.click(within(dlg).getByRole('button', { name: 'Job abbrechen' }));
      expect(await screen.findByText(/Abbruch angefordert – warte/)).toBeVisible();
      expect(key).toBeTruthy();
      expect(body).toEqual({ reason: 'falsches Profil' });
      expect(screen.getByRole('button', { name: 'Abbruch angefordert …' })).toBeDisabled();
      send({
        type: 'event',
        subscription: 'video-4711',
        event: { ...d.videoEvents(4711)[0]!, id: '01JD7X3K9V5T2M8Q4R6W0YZZZZ' }
      });
      expect(await screen.findByRole('button', { name: 'Abbrechen' })).toBeEnabled();
    });

    it('empty_reason_is_omitted', async () => {
      let body: unknown;
      server.use(
        http.post('/api/v1/videos/4711/jobs/cancel', async ({ request }) => {
          body = await request.json();
          return HttpResponse.json(d.commandAccepted(), { status: 202 });
        })
      );
      const user = userEvent.setup();
      show(4711);
      await screen.findByRole('heading', { level: 1 });
      await user.click(pageButton());
      const dlg = await screen.findByRole('dialog', { name: 'Job abbrechen?' });
      await user.click(within(dlg).getByRole('button', { name: 'Job abbrechen' }));
      await screen.findByText(/Abbruch angefordert – warte/);
      expect(body).toEqual({});
    });

    it.each([
      [409, 'schon fertig', 'Es läuft kein Job'],
      [503, 'NATS nicht erreichbar', 'NATS nicht erreichbar']
    ])('cancel_%i_is_shown_as_alert', async (status, detail, shown) => {
      server.use(http.post('/api/v1/videos/4711/jobs/cancel', () => problem(status, detail)));
      const user = userEvent.setup();
      show(4711);
      await screen.findByRole('heading', { level: 1 });
      await user.click(pageButton());
      const dlg = await screen.findByRole('dialog', { name: 'Job abbrechen?' });
      await user.click(within(dlg).getByRole('button', { name: 'Job abbrechen' }));
      expect(await screen.findByRole('alert')).toHaveTextContent(shown);
      expect(pageButton()).toBeEnabled();
    });
  });
});
