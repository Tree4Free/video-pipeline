import { render, screen, waitFor, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../mocks/node';
import { resetMockSession } from '../../mocks/handlers';

const h = vi.hoisted(() => ({
  url: new URL('http://localhost/videos'),
  handler: null as null | ((m: unknown) => void)
}));

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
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
    status: 'open',
    subscribe: (_s: unknown, handler: (m: unknown) => void) => {
      h.handler = handler;
      return () => {
        h.handler = null;
      };
    }
  }
}));

import Videos from './+page.svelte';

const RENAME = '/api/v1/videos/:id/rename';
const bodies: { body: unknown; key: string | null }[] = [];
const BTN = 'Umbenennen: Lena Muster - Winterlied.mkv';

const problem = (status: number, code: string, detail = 'English detail') =>
  HttpResponse.json(
    { title: 'Error', status, detail, code },
    { status, headers: { 'Content-Type': 'application/problem+json' } }
  );

const dialog = () => within(screen.getByRole('dialog', { name: 'Video umbenennen' }));

async function openDialog(user: ReturnType<typeof userEvent.setup>) {
  render(Videos);
  await user.click(await screen.findByRole('button', { name: BTN }));
  return dialog();
}

describe('videos rename', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
    h.url = new URL('http://localhost/videos');
    bodies.length = 0;
    server.events.on('request:start', async ({ request }) => {
      if (request.method === 'POST' && new URL(request.url).pathname.endsWith('/rename')) {
        bodies.push({
          body: await request.clone().json(),
          key: request.headers.get('Idempotency-Key')
        });
      }
    });
    sessionStorage.clear();
  });
  afterEach(() => {
    vi.useRealTimers();
    server.events.removeAllListeners();
    server.resetHandlers();
    server.close();
  });

  it('shows_button_only_for_stored_videos_with_path', async () => {
    render(Videos);
    await screen.findByRole('link', { name: 'Lena Muster - Winterlied.mkv' });
    expect(screen.getAllByRole('button', { name: /^Umbenennen: / })).toHaveLength(2);
    expect(screen.getByRole('button', { name: BTN })).toBeInTheDocument();
    expect(
      screen.getByRole('button', { name: 'Umbenennen: Lena Muster - Frühling.mkv' })
    ).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: /Max Beispiel - Herbst/ })).toBeNull();
  });

  it('prefills_stem_shows_extension_and_preview', async () => {
    const d = await openDialog(userEvent.setup());
    expect(d.getByLabelText(/Dateiname/)).toHaveValue('Winterlied');
    expect(d.getByText('.mkv')).toBeInTheDocument();
    expect(
      d.getByText('library/jkl/Lena Muster/Winterlied.mkv', { selector: 'p code' })
    ).toBeInTheDocument();
    expect(d.getByRole('button', { name: 'Umbenennen' })).toBeDisabled();
  });

  it('validates_locally_with_german_messages', async () => {
    const user = userEvent.setup();
    const d = await openDialog(user);
    const input = d.getByLabelText(/Dateiname/);
    await user.clear(input);
    expect(d.getByText('Bitte einen Dateinamen eingeben.')).toBeInTheDocument();
    await user.type(input, 'a:b');
    expect(d.getByText(/Unzulässiges Zeichen „:“/)).toBeInTheDocument();
    expect(input).toHaveAttribute('aria-invalid', 'true');
    expect(d.getByRole('button', { name: 'Umbenennen' })).toBeDisabled();
    await user.clear(input);
    await user.type(input, ' x');
    expect(d.getByText(/nicht mit einem Punkt oder Leerzeichen/)).toBeInTheDocument();
    await user.clear(input);
    await user.type(input, 'Winterlied');
    expect(d.getByText('Der Name ist unverändert.', { selector: 'p' })).toBeInTheDocument();
  });

  it('submits_nfc_title_with_idempotency_key_and_applies_live_result', async () => {
    const user = userEvent.setup();
    const d = await openDialog(user);
    const input = d.getByLabelText(/Dateiname/);
    await user.clear(input);
    await user.type(input, 'Neu{Enter}');
    await waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0]!.body).toEqual({ title: 'Neu' });
    expect(bodies[0]!.key).toBeTruthy();
    expect(await screen.findByText('Umbenennung angefordert …')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: BTN })).toBeDisabled();
    h.handler?.({
      type: 'event',
      subscription: 'videos-rename',
      event: {
        type: 'library.moved',
        causation_id: '01JD7X3K9V5T2M8Q4R6WC00900',
        data: {
          video_id: '01JD7X3K9V5T2M8Q4R6WC04714',
          to: 'library/jkl/Lena Muster/Neu.mkv',
          reason: 'rename',
          title: 'Neu'
        }
      },
      video: { id: 4714, status: 'STORED' }
    });
    expect(await screen.findByText('Umbenannt in „Neu.mkv“')).toBeInTheDocument();
    expect(screen.getByText('Neu.mkv', { selector: '.meta' })).toBeInTheDocument();
  });

  it('shows_sort_failed_on_the_row', async () => {
    const user = userEvent.setup();
    const d = await openDialog(user);
    const input = d.getByLabelText(/Dateiname/);
    await user.clear(input);
    await user.type(input, 'Neu{Enter}');
    await screen.findByText('Umbenennung angefordert …');
    h.handler?.({
      type: 'event',
      subscription: 'videos-rename',
      event: {
        type: 'sort.failed',
        causation_id: '01JD7X3K9V5T2M8Q4R6WC00900',
        data: { video_id: 'x', error: 'target_exists', detail: 'English' }
      },
      video: { id: 4714, status: 'STORED' }
    });
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent(
      'Umbenennen fehlgeschlagen: Ein Video mit diesem Namen existiert bereits.'
    );
    expect(alert).not.toHaveTextContent('English');
  });

  it('keeps_dialog_open_with_german_error_on_409_target_exists', async () => {
    const user = userEvent.setup();
    const d = await openDialog(user);
    const input = d.getByLabelText(/Dateiname/);
    await user.clear(input);
    await user.type(input, 'frühling{Enter}');
    expect(await d.findByRole('alert')).toHaveTextContent(
      'Ein Video mit diesem Namen existiert bereits.'
    );
    expect(screen.getByRole('dialog', { name: 'Video umbenennen' })).toBeInTheDocument();
  });

  it.each([
    [404, undefined, 'Video nicht gefunden.'],
    [400, 'invalid_name', 'Der Dateiname ist unzulässig.'],
    [409, 'not_in_library', 'Das Video liegt nicht (mehr) in der Bibliothek.'],
    [409, 'unchanged', 'Der Name ist unverändert.']
  ])('maps_api_error_%s_%s', async (status, code, text) => {
    server.use(
      http.post(RENAME, () =>
        code
          ? problem(status, code)
          : HttpResponse.json(
              { title: 'Not Found', status },
              { status, headers: { 'Content-Type': 'application/problem+json' } }
            )
      )
    );
    const user = userEvent.setup();
    const d = await openDialog(user);
    const input = d.getByLabelText(/Dateiname/);
    await user.clear(input);
    await user.type(input, 'Neu{Enter}');
    expect(await d.findByRole('alert')).toHaveTextContent(text);
  });

  it('never_shows_object_object_for_a_bodyless_500', async () => {
    server.use(http.post(RENAME, () => new HttpResponse('boom', { status: 500 })));
    const user = userEvent.setup();
    const d = await openDialog(user);
    const input = d.getByLabelText(/Dateiname/);
    await user.clear(input);
    await user.type(input, 'Neu{Enter}');
    const alert = await d.findByRole('alert');
    expect(alert.textContent).not.toContain('[object Object]');
    expect(alert.textContent).not.toBe('');
  });

  it('shows_timeout_hint_with_links_after_30_seconds', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const user = userEvent.setup({ advanceTimers: (ms) => vi.advanceTimersByTime(ms) });
    const d = await openDialog(user);
    const input = d.getByLabelText(/Dateiname/);
    await user.clear(input);
    await user.type(input, 'Neu{Enter}');
    await screen.findByText('Umbenennung angefordert …');
    vi.advanceTimersByTime(30_000);
    const alert = await screen.findByRole('alert');
    expect(alert).toHaveTextContent('Keine Rückmeldung vom Sorter nach 30 s.');
    expect(within(alert).getByRole('link', { name: 'Dienste' })).toHaveAttribute(
      'href',
      '/services'
    );
    expect(within(alert).getByRole('link', { name: 'Logs' })).toHaveAttribute('href', '/logs');
  });

  it('escape_closes_and_returns_focus_to_the_button', async () => {
    const user = userEvent.setup();
    await openDialog(user);
    expect(screen.getByLabelText(/Dateiname/)).toHaveFocus();
    // jsdom does not turn Esc into a `cancel` event, so dispatch it like the browser does.
    screen
      .getByRole('dialog', { name: 'Video umbenennen' })
      .dispatchEvent(new Event('cancel', { cancelable: true }));
    await waitFor(() =>
      expect(screen.queryByRole('dialog', { name: 'Video umbenennen' })).toBeNull()
    );
    expect(screen.getByRole('button', { name: BTN })).toHaveFocus();
  });
});
