import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../mocks/node';
import { resetMockArtists } from '../../mocks/artists';
import { resetMockSession } from '../../mocks/handlers';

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

import Artists from './+page.svelte';

const problem = (status: number, detail: string) =>
  HttpResponse.json(
    { title: 'Error', status, detail },
    { status, headers: { 'Content-Type': 'application/problem+json' } }
  );

interface Seen {
  method: string;
  path: string;
  body: unknown;
  idempotencyKey: string | null;
}

/** Records every write request; the default mock handlers still answer. */
function recordWrites(): Seen[] {
  const seen: Seen[] = [];
  server.events.on('request:start', async ({ request }) => {
    if (request.method === 'GET') return;
    const text = await request.clone().text();
    seen.push({
      method: request.method,
      path: decodeURIComponent(new URL(request.url).pathname),
      body: text ? JSON.parse(text) : null,
      idempotencyKey: request.headers.get('Idempotency-Key')
    });
  });
  return seen;
}

const rowOf = (name: string) => within(screen.getByRole('row', { name }));
const dialogOf = (name: string | RegExp) => within(screen.getByRole('dialog', { name }));

describe('artists page', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
    resetMockArtists();
  });
  afterEach(() => {
    server.events.removeAllListeners();
    server.resetHandlers();
    server.close();
  });

  it('lists_artists_with_aliases_group_and_count', async () => {
    render(Artists);
    const rows = await screen.findAllByTestId('artist-row');
    expect(rows).toHaveLength(5);
    const lena = rowOf('Lena Muster');
    expect(lena.getByText('L. Muster')).toBeInTheDocument();
    expect(lena.getByText('jkl')).toBeInTheDocument();
    expect(lena.getByText('2')).toBeInTheDocument();
  });

  it('filters_by_letter_group', async () => {
    const user = userEvent.setup();
    render(Artists);
    await screen.findAllByTestId('artist-row');
    await user.click(screen.getByRole('button', { name: 'mno' }));
    await vi.waitFor(() => expect(screen.getAllByTestId('artist-row')).toHaveLength(1));
    expect(screen.getByRole('button', { name: 'mno' })).toHaveAttribute('aria-pressed', 'true');
    expect(screen.getByTestId('artist-row')).toHaveTextContent('Max Beispiel');
  });

  it('creates_artist_with_aliases', async () => {
    const seen = recordWrites();
    const user = userEvent.setup();
    render(Artists);
    await screen.findAllByTestId('artist-row');
    await user.click(screen.getByRole('button', { name: 'Künstler anlegen' }));
    const dlg = dialogOf('Künstler anlegen');
    await user.type(dlg.getByLabelText('Name'), 'Neue Band');
    await user.type(dlg.getByLabelText(/Aliasse/), 'NB, The New Band');
    await user.click(dlg.getByRole('button', { name: 'Anlegen' }));
    expect(await screen.findByRole('row', { name: 'Neue Band' })).toBeInTheDocument();
    expect(seen[0]).toMatchObject({
      method: 'POST',
      path: '/api/v1/artists',
      body: { name: 'Neue Band', aliases: ['NB', 'The New Band'] }
    });
    expect(seen[0]!.idempotencyKey).toBeTruthy();
  });

  it('shows_server_conflict_when_creating_duplicate', async () => {
    const user = userEvent.setup();
    render(Artists);
    await screen.findAllByTestId('artist-row');
    await user.click(screen.getByRole('button', { name: 'Künstler anlegen' }));
    const dlg = dialogOf('Künstler anlegen');
    await user.type(dlg.getByLabelText('Name'), 'lena muster');
    await user.click(dlg.getByRole('button', { name: 'Anlegen' }));
    expect(await dlg.findByRole('alert')).toHaveTextContent('kollidiert mit „Lena Muster“');
  });

  it.each([
    [true, 'Max Beispiel'],
    [false, undefined]
  ])('renames_artist_keep_alias_%s', async (keep, alias) => {
    const seen = recordWrites();
    const user = userEvent.setup();
    render(Artists);
    await screen.findAllByTestId('artist-row');
    await user.click(rowOf('Max Beispiel').getByRole('button', { name: 'Umbenennen' }));
    const dlg = dialogOf('Künstler umbenennen');
    const checkbox = dlg.getByRole('checkbox', { name: /Alten Namen als Alias/ });
    expect(checkbox).toBeChecked();
    if (!keep) await user.click(checkbox);
    const input = dlg.getByLabelText('Neuer Name');
    await user.clear(input);
    await user.type(input, 'Maximilian Beispiel');
    await user.click(dlg.getByRole('button', { name: 'Umbenennen' }));
    const row = await screen.findByRole('row', { name: 'Maximilian Beispiel' });
    expect(seen[0]).toMatchObject({
      method: 'PATCH',
      path: '/api/v1/artists/2',
      body: { name: 'Maximilian Beispiel', keep_old_name_as_alias: keep }
    });
    if (alias) expect(within(row).getByText(alias)).toBeInTheDocument();
    else expect(within(row).queryByText('Max Beispiel')).toBeNull();
  });

  it('adds_and_removes_alias', async () => {
    const seen = recordWrites();
    const user = userEvent.setup();
    render(Artists);
    await screen.findAllByTestId('artist-row');
    const lena = rowOf('Lena Muster');
    await user.type(lena.getByLabelText('Neuer Alias für Lena Muster'), 'Lenchen');
    await user.click(lena.getByRole('button', { name: 'Alias hinzufügen' }));
    expect(await lena.findByText('Lenchen')).toBeInTheDocument();
    await user.click(lena.getByRole('button', { name: 'Alias L. Muster entfernen' }));
    await vi.waitFor(() => expect(lena.queryByText('L. Muster')).toBeNull());
    expect(seen.map((s) => [s.method, s.path, s.body])).toEqual([
      ['POST', '/api/v1/artists/1/aliases', { alias: 'Lenchen' }],
      ['DELETE', '/api/v1/artists/1/aliases/L. Muster', null]
    ]);
  });

  it('shows_conflict_for_taken_alias', async () => {
    const user = userEvent.setup();
    render(Artists);
    await screen.findAllByTestId('artist-row');
    const lena = rowOf('Lena Muster');
    await user.type(lena.getByLabelText('Neuer Alias für Lena Muster'), 'Max B.');
    await user.click(lena.getByRole('button', { name: 'Alias hinzufügen' }));
    expect(await lena.findByRole('alert')).toHaveTextContent('Alias kollidiert mit „Max Beispiel“');
  });

  it('delete_is_only_enabled_without_videos', async () => {
    const seen = recordWrites();
    const user = userEvent.setup();
    render(Artists);
    await screen.findAllByTestId('artist-row');
    expect(rowOf('Lena Muster').getByRole('button', { name: 'Löschen' })).toBeDisabled();
    expect(rowOf('Zoë Leer').getByRole('button', { name: 'Löschen' })).toBeEnabled();
    await user.click(rowOf('Zoë Leer').getByRole('button', { name: 'Löschen' }));
    await user.click(dialogOf('Künstler löschen').getByRole('button', { name: 'Löschen' }));
    await vi.waitFor(() => expect(screen.queryByRole('row', { name: 'Zoë Leer' })).toBeNull());
    expect(seen[0]).toMatchObject({ method: 'DELETE', path: '/api/v1/artists/4' });
  });

  it('shows_conflict_when_delete_is_refused', async () => {
    server.use(http.delete('/api/v1/artists/:id', () => problem(409, 'Künstler hat noch Videos')));
    const user = userEvent.setup();
    render(Artists);
    await screen.findAllByTestId('artist-row');
    await user.click(rowOf('Zoë Leer').getByRole('button', { name: 'Löschen' }));
    const dlg = dialogOf('Künstler löschen');
    await user.click(dlg.getByRole('button', { name: 'Löschen' }));
    expect(await dlg.findByRole('alert')).toHaveTextContent('Künstler hat noch Videos');
    expect(screen.getByRole('row', { name: 'Zoë Leer' })).toBeInTheDocument();
  });

  it('merge_shows_folder_preview_and_sends_target', async () => {
    const seen = recordWrites();
    const user = userEvent.setup();
    render(Artists);
    await screen.findAllByTestId('artist-row');
    await user.click(rowOf('Max Beispiel').getByRole('button', { name: 'Zusammenführen' }));
    const dlg = dialogOf(/Max Beispiel.* zusammenführen/);
    expect(dlg.getByRole('button', { name: 'Zusammenführen' })).toBeEnabled();
    await user.type(dlg.getByRole('combobox'), 'lena');
    await user.click(await dlg.findByRole('option', { name: /Lena Muster/ }));
    const moves = await dlg.findByRole('list', { name: 'Ordnerverschiebungen' });
    expect(within(moves).getAllByRole('listitem')).toHaveLength(3);
    expect(moves).toHaveTextContent(
      'library/mno/Max Beispiel/Regen.mp4 → library/jkl/Lena Muster/Regen.mp4'
    );
    expect(moves).toHaveTextContent('Größe & Weite (live).mp4 → library/jkl/Lena Muster/Größe');
    expect(dlg.getByText('Vorschau; Kollisionen löst der Sorter.')).toBeInTheDocument();
    expect(seen).toEqual([]); // preview is read-only
    await user.click(dlg.getByRole('button', { name: 'Zusammenführen' }));
    await vi.waitFor(() => expect(screen.queryByRole('row', { name: 'Max Beispiel' })).toBeNull());
    expect(seen[0]).toMatchObject({
      method: 'POST',
      path: '/api/v1/artists/2/merge',
      body: { into_artist_id: 1 }
    });
    expect(seen[0]!.idempotencyKey).toBeTruthy();
    expect(rowOf('Lena Muster').getByText('5')).toBeInTheDocument();
  });

  it('merge_requires_a_target', async () => {
    const seen = recordWrites();
    const user = userEvent.setup();
    render(Artists);
    await screen.findAllByTestId('artist-row');
    await user.click(rowOf('Max Beispiel').getByRole('button', { name: 'Zusammenführen' }));
    const dlg = dialogOf(/Max Beispiel.* zusammenführen/);
    await user.click(dlg.getByRole('button', { name: 'Zusammenführen' }));
    expect(await dlg.findByRole('alert')).toHaveTextContent('Zielkünstler wählen');
    expect(seen).toEqual([]);
  });

  it('merge_conflict_is_shown_in_dialog', async () => {
    server.use(
      http.post('/api/v1/artists/:id/merge', () => problem(409, 'Sorter arbeitet gerade'))
    );
    const user = userEvent.setup();
    render(Artists);
    await screen.findAllByTestId('artist-row');
    await user.click(rowOf('Max Beispiel').getByRole('button', { name: 'Zusammenführen' }));
    const dlg = dialogOf(/Max Beispiel.* zusammenführen/);
    await user.type(dlg.getByRole('combobox'), 'lena');
    await user.click(await dlg.findByRole('option', { name: /Lena Muster/ }));
    await dlg.findByRole('list', { name: 'Ordnerverschiebungen' });
    await user.click(dlg.getByRole('button', { name: 'Zusammenführen' }));
    expect(await dlg.findByRole('alert')).toHaveTextContent('Sorter arbeitet gerade');
    expect(screen.getByRole('row', { name: 'Max Beispiel' })).toBeInTheDocument();
  });

  it('merge_preview_requests_hidden_videos_too', async () => {
    const reqs: URL[] = [];
    server.events.on('request:start', ({ request }) => reqs.push(new URL(request.url)));
    const user = userEvent.setup();
    render(Artists);
    await screen.findAllByTestId('artist-row');
    await user.click(rowOf('Max Beispiel').getByRole('button', { name: 'Zusammenführen' }));
    const dlg = dialogOf(/Max Beispiel.* zusammenführen/);
    await user.type(dlg.getByRole('combobox'), 'lena');
    await user.click(await dlg.findByRole('option', { name: /Lena Muster/ }));
    await dlg.findByRole('list', { name: 'Ordnerverschiebungen' });
    const preview = reqs.filter(
      (u) => u.pathname === '/api/v1/videos' && u.searchParams.get('artist_id') === '2'
    );
    expect(preview.length).toBeGreaterThan(0);
    for (const u of preview) expect(u.searchParams.get('include_hidden')).toBe('true');
  });

  it('truncates_merge_preview_with_notice', async () => {
    server.use(
      http.get('/api/v1/videos', ({ request }) => {
        if (new URL(request.url).searchParams.get('artist_id') !== '2') return undefined;
        return HttpResponse.json({
          items: [{ id: 1, stored_path: 'library/mno/Max Beispiel/A.mp4' }],
          total: 612,
          next_cursor: 'x'
        });
      })
    );
    const user = userEvent.setup();
    render(Artists);
    await screen.findAllByTestId('artist-row');
    await user.click(rowOf('Max Beispiel').getByRole('button', { name: 'Zusammenführen' }));
    const dlg = dialogOf(/Max Beispiel.* zusammenführen/);
    await user.type(dlg.getByRole('combobox'), 'lena');
    await user.click(await dlg.findByRole('option', { name: /Lena Muster/ }));
    expect(await dlg.findByText(/ersten 500 von 612 Videos/)).toBeInTheDocument();
  });
});
