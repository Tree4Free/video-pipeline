import { render, screen, waitFor, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../../mocks/node';
import { resetMockArtists } from '../../../mocks/artists';
import { resetMockSession } from '../../../mocks/handlers';

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
vi.mock('$lib/live', () => ({ live: { subscribe: vi.fn(() => () => {}) } }));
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

import Prerun from './+page.svelte';
import { POLL_MS } from '$lib/artists/prerun.svelte';

const API = '/api/v1/artists';
const problem = (status: number, detail: string) =>
  HttpResponse.json(
    { title: 'Error', status, detail },
    { status, headers: { 'Content-Type': 'application/problem+json' } }
  );

interface Seen {
  method: string;
  path: string;
  body: unknown;
}
function recordWrites(): Seen[] {
  const seen: Seen[] = [];
  server.events.on('request:start', async ({ request }) => {
    if (request.method === 'GET') return;
    const text = await request.clone().text();
    seen.push({
      method: request.method,
      path: new URL(request.url).pathname,
      body: text ? JSON.parse(text) : null
    });
  });
  return seen;
}

const rowOf = (name: string) => within(screen.getByRole('row', { name }));
const action = (name: string, label: string) =>
  userEvent.click(within(screen.getByRole('group', { name: `Aktion ${name}` })).getByText(label));

/** Starts a scan in the mock and waits until the candidate table is shown. */
async function scanAndWait(): Promise<void> {
  await userEvent.click(await screen.findByRole('button', { name: 'Scan starten' }));
  // mock: two polls (2 s each) until `completed`; only the poll interval is faked
  await screen.findByText('Vorlauf läuft …');
  await vi.advanceTimersByTimeAsync(POLL_MS);
  await vi.advanceTimersByTimeAsync(POLL_MS);
  await vi.advanceTimersByTimeAsync(POLL_MS);
  await screen.findAllByTestId('candidate-row');
}

describe('prerun page', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
    resetMockArtists();
    sessionStorage.clear();
    vi.useFakeTimers({ toFake: ['setInterval', 'clearInterval'] });
  });
  afterEach(() => {
    vi.useRealTimers();
    server.events.removeAllListeners();
    server.resetHandlers();
    server.close();
  });

  it('shows_no_run_yet_on_404', async () => {
    render(Prerun);
    expect(await screen.findByText('Noch kein Vorlauf.')).toBeTruthy();
    expect(screen.queryByTestId('candidate-row')).toBeNull();
  });

  it('scan_polls_until_completed_and_shows_forecast', async () => {
    render(Prerun);
    await scanAndWait();
    expect(screen.getAllByTestId('candidate-row')).toHaveLength(15);
    const tiles = screen.getByRole('region', { name: 'Prognose' });
    expect(within(tiles).getByText('1.450')).toBeTruthy();
    expect(within(tiles).getByText('37')).toBeTruthy();
  });

  it('prefills_known_as_skip_and_similar_as_alias_suggestion', async () => {
    render(Prerun);
    await scanAndWait();
    const known = within(screen.getByRole('group', { name: 'Aktion Lena Muster' }));
    expect(known.getByText('Verwerfen').getAttribute('aria-pressed')).toBe('true');
    expect(rowOf('Lena Mustr').getByText(/\(Vorschlag\)/).textContent).toContain('Lena Muster');
  });

  it('forecast_follows_the_edits', async () => {
    render(Prerun);
    await scanAndWait();
    const tiles = screen.getByRole('region', { name: 'Prognose' });
    expect(within(tiles).getByText('37')).toBeTruthy();
    await action('Sonnenfeld', 'Verwerfen');
    expect(within(tiles).getByText('449')).toBeTruthy(); // 37 + 412
  });

  it('import_sends_exactly_the_edited_list', async () => {
    const seen = recordWrites();
    render(Prerun);
    await scanAndWait();
    seen.length = 0;
    const name = screen.getByLabelText('Name Nachtschicht');
    await userEvent.clear(name);
    await userEvent.type(name, '  Nachtschicht Live ');
    await action('Die Wellen', 'Verwerfen');
    await userEvent.click(screen.getByRole('button', { name: /Künstler importieren/ }));
    const dlg = within(screen.getByRole('dialog', { name: 'Import bestätigen' }));
    await userEvent.click(dlg.getByRole('button', { name: 'Importieren' }));
    await screen.findByText(/Import angenommen/);
    const post = seen.find((s) => s.path === `${API}/import`)!;
    const sent = (post.body as { artists: { name: string; alias_of?: number }[] }).artists;
    expect(sent).toContainEqual({ name: 'Nachtschicht Live' });
    expect(sent).toContainEqual({ name: 'Lena Mustr', alias_of: 1 });
    expect(sent).toContainEqual({ name: 'Max Beispeil', alias_of: 2 });
    expect(sent.some((a) => a.name === 'Die Wellen' || a.name === 'Lena Muster')).toBe(false);
  });

  it('bulk_actions_apply', async () => {
    render(Prerun);
    await scanAndWait();
    await action('Lena Muster', 'Import');
    await userEvent.click(screen.getByRole('button', { name: 'Alle bekannten verwerfen' }));
    const g = within(screen.getByRole('group', { name: 'Aktion Lena Muster' }));
    expect(g.getByText('Verwerfen').getAttribute('aria-pressed')).toBe('true');
    await action('Sonnenfeld', 'Verwerfen');
    await userEvent.click(
      screen.getByRole('button', { name: 'Alle ohne Ähnlichkeit importieren' })
    );
    const s = within(screen.getByRole('group', { name: 'Aktion Sonnenfeld' }));
    expect(s.getByText('Import').getAttribute('aria-pressed')).toBe('true');
  });

  it('import_400_is_shown_in_the_dialog', async () => {
    server.use(http.post(`${API}/import`, () => problem(400, 'Name ungültig')));
    render(Prerun);
    await scanAndWait();
    await userEvent.click(screen.getByRole('button', { name: /Künstler importieren/ }));
    const dlg = within(screen.getByRole('dialog', { name: 'Import bestätigen' }));
    await userEvent.click(dlg.getByRole('button', { name: 'Importieren' }));
    expect((await dlg.findByRole('alert')).textContent).toContain('Name ungültig');
  });

  it('import_503_is_shown_in_the_dialog', async () => {
    server.use(http.post(`${API}/import`, () => problem(503, 'NATS nicht erreichbar')));
    render(Prerun);
    await scanAndWait();
    await userEvent.click(screen.getByRole('button', { name: /Künstler importieren/ }));
    const dlg = within(screen.getByRole('dialog', { name: 'Import bestätigen' }));
    await userEvent.click(dlg.getByRole('button', { name: 'Importieren' }));
    expect((await dlg.findByRole('alert')).textContent).toContain('NATS nicht erreichbar');
  });

  it('409_adopts_the_running_status', async () => {
    server.use(
      http.get(`${API}/prerun`, () =>
        HttpResponse.json({
          status: 'running',
          command_id: '01JD7X3K9V5T2M8Q4R6W0YB901',
          candidates: []
        })
      ),
      http.post(`${API}/prerun`, () => problem(409, 'Vorlauf läuft bereits'))
    );
    render(Prerun);
    // the initial GET already reports `running`; the start button is disabled then
    expect(await screen.findByText('Vorlauf läuft …')).toBeTruthy();
    expect(
      (screen.getByRole('button', { name: 'Scan starten' }) as HTMLButtonElement).disabled
    ).toBe(true);
  });

  it('409_on_start_shows_message_and_status', async () => {
    let gets = 0;
    server.use(
      http.get(`${API}/prerun`, () =>
        ++gets === 1
          ? problem(404, 'Noch kein Vorlauf')
          : HttpResponse.json({ status: 'running', candidates: [] })
      ),
      http.post(`${API}/prerun`, () => problem(409, 'Vorlauf läuft bereits'))
    );
    render(Prerun);
    await userEvent.click(await screen.findByRole('button', { name: 'Scan starten' }));
    expect(await screen.findByText('Vorlauf läuft bereits.')).toBeTruthy();
    expect(await screen.findByText('Vorlauf läuft …')).toBeTruthy();
  });

  it('failed_run_is_shown_with_restart', async () => {
    server.use(
      http.get(`${API}/prerun`, () => HttpResponse.json({ status: 'failed', candidates: [] }))
    );
    render(Prerun);
    expect((await screen.findByRole('alert')).textContent).toContain('fehlgeschlagen');
    expect(
      (screen.getByRole('button', { name: 'Scan starten' }) as HTMLButtonElement).disabled
    ).toBe(false);
  });

  it('rescan_asks_for_confirmation', async () => {
    const seen = recordWrites();
    render(Prerun);
    await scanAndWait();
    seen.length = 0;
    await userEvent.click(screen.getByRole('button', { name: 'Scan starten' }));
    const dlg = within(screen.getByRole('dialog', { name: 'Scan erneut starten?' }));
    expect(seen).toHaveLength(0);
    await userEvent.click(dlg.getByRole('button', { name: 'Scan starten' }));
    await waitFor(() => expect(seen.some((s) => s.path === `${API}/prerun`)).toBe(true));
  });

  it('edits_survive_a_reload', async () => {
    const first = render(Prerun);
    await scanAndWait();
    await action('Nachtschicht', 'Verwerfen');
    first.unmount();
    render(Prerun);
    await screen.findAllByTestId('candidate-row');
    const g = within(screen.getByRole('group', { name: 'Aktion Nachtschicht' }));
    expect(g.getByText('Verwerfen').getAttribute('aria-pressed')).toBe('true');
  });
});
