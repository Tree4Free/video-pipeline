import { render, screen, waitFor, within } from '@testing-library/svelte';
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
    const hidden = ['REJECTED', 'DISCARDED', 'REPLACED'];
    const visible = d.videos.filter((v) => !hidden.includes(v.status)).length;
    expect(visible).toBeLessThan(d.videos.length);
    expect(screen.getByTestId('total')).toHaveTextContent(`${visible} von ${visible}`);
    expect(screen.getByText('▲ hängt')).toBeInTheDocument();
  });

  it('hides_rejected_discarded_replaced_unless_switched_on', async () => {
    const user = userEvent.setup();
    render(Videos);
    await screen.findByRole('link', { name: 'Unbekannt - Clip.avi' });
    expect(lastVideoRequest().searchParams.has('include_hidden')).toBe(false);
    const hint = 'Verworfene, abgewiesene und ersetzte Videos sind ausgeblendet.';
    expect(screen.getByText(hint)).toBeInTheDocument();

    await user.click(
      screen.getByRole('checkbox', { name: 'Verworfene, abgewiesene und ersetzte anzeigen' })
    );
    await waitFor(() =>
      expect(h.goto).toHaveBeenCalledWith('/videos?include_hidden=true', {
        replace: true,
        reset: false
      })
    );
    await waitFor(() => expect(lastVideoRequest().searchParams.get('include_hidden')).toBe('true'));
    await waitFor(() => expect(screen.queryByText(hint)).toBeNull());
  });

  it('hint_is_gone_when_a_status_is_chosen_and_state_comes_from_the_url', async () => {
    h.url = new URL('http://localhost/videos?include_hidden=true');
    const { unmount } = render(Videos);
    await screen.findByRole('link', { name: 'Unbekannt - Clip.avi' });
    expect(lastVideoRequest().searchParams.get('include_hidden')).toBe('true');
    expect(
      screen.getByRole('checkbox', { name: 'Verworfene, abgewiesene und ersetzte anzeigen' })
    ).toBeChecked();
    unmount();

    h.url = new URL('http://localhost/videos?status=REJECTED');
    render(Videos);
    await waitFor(() =>
      expect(lastVideoRequest().searchParams.getAll('status')).toEqual(['REJECTED'])
    );
    expect(lastVideoRequest().searchParams.has('include_hidden')).toBe(false);
    expect(screen.queryByTestId('hidden-hint')).toBeNull();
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
      expect(h.goto).toHaveBeenCalledWith('/videos?status=HASHED', { replace: true, reset: false })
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

  describe('encode selection', () => {
    type Body = Record<string, unknown>;
    const posts: { body: Body; key: string | null }[] = [];
    const encodePost = (result?: (b: Body) => unknown) =>
      http.post('/api/v1/videos/encode', async ({ request }) => {
        const body = (await request.json()) as Body;
        posts.push({ body, key: request.headers.get('Idempotency-Key') });
        return HttpResponse.json((result ? result(body) : { items: [], skipped: [] }) as never, {
          status: 202
        });
      });
    const pick = (name: string) =>
      screen.findByRole('checkbox', { name: `Auswählen: ${name}` }).then((c) => c);
    const toolbar = () => screen.getByRole('toolbar', { name: 'Auswahl' });
    const accepted = { command_id: d.commandAccepted().command_id } as never;

    beforeEach(() => {
      posts.length = 0;
    });

    it('encode_filters_land_in_url_and_request', async () => {
      h.url = new URL(
        'http://localhost/videos?encode_status=NONE&encode_status=FAILED&min_size_bytes=1048576&exclude_codec=av1&codec=h264&max_bits_per_pixel=0.3'
      );
      render(Videos);
      await screen.findByText(/Videos$/);
      const u = lastVideoRequest();
      expect(u.searchParams.getAll('encode_status')).toEqual(['NONE', 'FAILED']);
      expect(u.searchParams.get('min_size_bytes')).toBe('1048576');
      expect(u.searchParams.getAll('exclude_codec')).toEqual(['av1']);
      expect(u.searchParams.getAll('codec')).toEqual(['h264']);
      expect(u.searchParams.get('max_bits_per_pixel')).toBe('0.3');
      expect(screen.getByRole('checkbox', { name: 'nicht kodiert' })).toBeChecked();
      expect(screen.getByLabelText('Größe min (MiB)')).toHaveValue(1);
    });

    it('size_codec_and_bpp_inputs_update_url', async () => {
      const user = userEvent.setup();
      render(Videos);
      await screen.findByRole('link', { name: 'Unbekannt - Clip.avi' });
      await user.click(screen.getByText('Weitere Filter'));
      await user.type(screen.getByLabelText('Größe min (MiB)'), '2');
      await user.type(screen.getByLabelText('Codec ausschließen'), 'AV1, hevc');
      await user.tab();
      await user.type(screen.getByLabelText('Bits pro Pixel max'), '0.5');
      await waitFor(() =>
        expect(h.goto).toHaveBeenLastCalledWith(
          '/videos?min_size_bytes=2097152&exclude_codec=av1&exclude_codec=hevc&max_bits_per_pixel=0.5',
          expect.anything()
        )
      );
    });

    it('shows_encode_status_badge_with_reason', async () => {
      render(Videos);
      await screen.findByRole('link', { name: 'Lena Muster - Frühling.mkv' });
      const row = screen.getByRole('link', { name: 'Lena Muster - Frühling.mkv' }).closest('tr')!;
      expect(within(row).getByText('fehlgeschlagen')).toHaveAttribute(
        'title',
        'Encoder-Prozess beendet (Exit 1)'
      );
      expect(screen.getByRole('columnheader', { name: 'Encoding' })).toBeVisible();
    });

    it('no_toolbar_without_selection', async () => {
      render(Videos);
      await screen.findByRole('link', { name: 'Unbekannt - Clip.avi' });
      expect(screen.queryByRole('toolbar')).toBeNull();
    });

    it('queue_with_profile_sends_ids_and_idempotency_key', async () => {
      server.use(encodePost((b) => ({ items: [accepted], skipped: [], b })));
      const user = userEvent.setup();
      render(Videos);
      await user.click(await pick('Unbekannt - Clip.avi'));
      expect(screen.getByTestId('selected')).toHaveTextContent('1 ausgewählt');
      await waitFor(() =>
        expect(within(toolbar()).getByRole('option', { name: 'hevc-x265' })).toBeInTheDocument()
      );
      await user.selectOptions(within(toolbar()).getByLabelText('Profil'), 'hevc-x265');
      await user.click(within(toolbar()).getByRole('button', { name: 'Kodieren' }));
      expect(await screen.findByRole('status')).toHaveTextContent('1 Video übernommen');
      expect(posts[0]!.body).toEqual({
        action: 'queue',
        confirm_reencode: false,
        profile: 'hevc-x265',
        video_ids: [4713]
      });
      expect(posts[0]!.key).toBeTruthy();
      expect(screen.queryByRole('toolbar')).toBeNull(); // selection cleared
    });

    it('all_matches_sends_filter_without_sort', async () => {
      h.url = new URL('http://localhost/videos?encode_status=NONE&sort=size_bytes');
      server.use(
        http.get('/api/v1/videos', () =>
          HttpResponse.json({ items: [d.videos[1]!], next_cursor: 'c', total: 120 })
        ),
        encodePost()
      );
      const user = userEvent.setup();
      render(Videos);
      await user.click(await screen.findByRole('checkbox', { name: 'Alle sichtbaren auswählen' }));
      await user.click(screen.getByRole('button', { name: 'Alle 120 Treffer auswählen' }));
      expect(screen.getByTestId('selected')).toHaveTextContent('ca. 120 ausgewählt');
      await user.click(within(toolbar()).getByRole('button', { name: 'Kodieren' }));
      await waitFor(() => expect(posts).toHaveLength(1));
      expect(posts[0]!.body).toEqual({
        action: 'queue',
        confirm_reencode: false,
        filter: { encode_status: ['NONE'] }
      });
    });

    it('reencode_confirmation_sends_second_call_with_exact_ids', async () => {
      server.use(
        encodePost((b) =>
          b.confirm_reencode
            ? { items: [accepted], skipped: [] }
            : {
                items: [accepted],
                skipped: [{ video_id: 4714, reason: 'reencode_not_confirmed' }]
              }
        )
      );
      const user = userEvent.setup();
      render(Videos);
      await user.click(await pick('Lena Muster - Winterlied.mkv'));
      await user.click(await pick('Unbekannt - Clip.avi'));
      await user.click(within(toolbar()).getByRole('button', { name: 'Kodieren' }));
      const dlg = await screen.findByRole('dialog', { name: 'Erneut kodieren?' });
      expect(dlg).toHaveTextContent('1 Videos sind bereits kodiert');
      expect(screen.getByRole('status')).toHaveTextContent('1× bereits kodiert');
      await user.click(within(dlg).getByRole('button', { name: 'Erneut kodieren' }));
      await waitFor(() => expect(posts).toHaveLength(2));
      expect(posts[1]!.body).toEqual({
        action: 'queue',
        confirm_reencode: true,
        video_ids: [4714]
      });
    });

    it('reencode_cancel_sends_nothing_more', async () => {
      server.use(
        encodePost(() => ({
          items: [],
          skipped: [{ video_id: 4714, reason: 'reencode_not_confirmed' }]
        }))
      );
      const user = userEvent.setup();
      render(Videos);
      await user.click(await pick('Lena Muster - Winterlied.mkv'));
      await user.click(within(toolbar()).getByRole('button', { name: 'Kodieren' }));
      const dlg = await screen.findByRole('dialog', { name: 'Erneut kodieren?' });
      await user.click(within(dlg).getByRole('button', { name: 'Abbrechen' }));
      await waitFor(() => expect(dlg).not.toHaveAttribute('open'));
      expect(posts).toHaveLength(1);
    });

    it('exclude_and_include_send_actions_and_reload', async () => {
      const user = userEvent.setup();
      render(Videos);
      const status = async () =>
        (await screen.findByRole('link', { name: 'Unbekannt - Clip.avi' })).closest('tr')!;
      expect(within(await status()).getByText('nicht kodiert')).toBeVisible();
      await user.click(await pick('Unbekannt - Clip.avi'));
      await user.click(within(toolbar()).getByRole('button', { name: 'Nicht kodieren' }));
      await waitFor(async () =>
        expect(within(await status()).getByText('ausgeschlossen')).toBeVisible()
      );
      await user.click(await pick('Unbekannt - Clip.avi'));
      await user.click(within(toolbar()).getByRole('button', { name: 'Wieder zulassen' }));
      await waitFor(async () =>
        expect(within(await status()).getByText('nicht kodiert')).toBeVisible()
      );
    });

    it('retry_only_for_failed_videos', async () => {
      const retried: string[] = [];
      server.use(
        http.post('/api/v1/videos/:id/jobs/retry', ({ params }) => {
          retried.push(String(params.id));
          return HttpResponse.json(accepted, { status: 202 });
        })
      );
      const user = userEvent.setup();
      render(Videos);
      await user.click(await pick('Unbekannt - Clip.avi'));
      expect(screen.queryByRole('button', { name: 'Erneut versuchen' })).toBeNull();
      await user.click(await pick('Lena Muster - Frühling.mkv'));
      await user.click(screen.getByRole('button', { name: 'Erneut versuchen' }));
      await waitFor(() => expect(retried).toEqual(['4721']));
    });

    it.each([
      [400, 'mehr als 10000 Treffer'],
      [503, 'NATS nicht erreichbar']
    ])('error_%i_is_shown_as_alert', async (status, detail) => {
      server.use(
        http.post('/api/v1/videos/encode', () =>
          HttpResponse.json(
            { title: 'Error', status, detail },
            { status, headers: { 'Content-Type': 'application/problem+json' } }
          )
        )
      );
      const user = userEvent.setup();
      render(Videos);
      await user.click(await pick('Unbekannt - Clip.avi'));
      await user.click(within(toolbar()).getByRole('button', { name: 'Kodieren' }));
      expect(await screen.findByRole('alert')).toHaveTextContent(detail);
      expect(within(toolbar()).getByRole('button', { name: 'Kodieren' })).toBeEnabled();
    });

    it('selection_is_cleared_when_filters_change', async () => {
      const user = userEvent.setup();
      render(Videos);
      await user.click(await pick('Unbekannt - Clip.avi'));
      expect(screen.getByRole('toolbar')).toBeVisible();
      await user.click(screen.getByRole('checkbox', { name: 'ausgeschlossen' }));
      await waitFor(() => expect(screen.queryByRole('toolbar')).toBeNull());
    });
  });
});
