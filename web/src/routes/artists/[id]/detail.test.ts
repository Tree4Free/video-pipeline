import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../../mocks/node';
import { resetMockArtists } from '../../../mocks/artists';
import { resetMockSession } from '../../../mocks/handlers';

const h = vi.hoisted(() => ({ id: '1', goto: vi.fn() }));

vi.mock('$app/navigation', () => ({ goto: h.goto }));
vi.mock('$app/state', () => ({
  page: {
    get params() {
      return { id: h.id };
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

import Detail from './+page.svelte';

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

const dialogOf = (name: string | RegExp) => within(screen.getByRole('dialog', { name }));
const aliasList = () => within(screen.getByRole('list', { name: 'Aliasse' }));

async function open(id: number): Promise<void> {
  h.id = String(id);
  render(Detail);
  await screen.findByRole('heading', { level: 1 });
}

describe('artist settings page', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
    resetMockArtists();
    h.goto.mockReset();
  });
  afterEach(() => {
    server.events.removeAllListeners();
    server.resetHandlers();
    server.close();
  });

  it('shows_name_properties_and_aliases', async () => {
    await open(2);
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Max Beispiel');
    expect(screen.getByText('mno')).toBeInTheDocument();
    expect(screen.getByText('Import')).toBeInTheDocument();
    expect(screen.getByRole('link', { name: '3' })).toHaveAttribute('href', '/videos?artist_id=2');
    expect(aliasList().getByText('Max B.')).toBeInTheDocument();
    expect(screen.getByLabelText('Künstlername')).toHaveValue('Max Beispiel');
  });

  it('shows_error_for_unknown_artist', async () => {
    h.id = '999';
    render(Detail);
    expect(await screen.findByRole('alert')).toHaveTextContent('Künstler nicht gefunden');
  });

  it('save_is_disabled_until_the_name_changes', async () => {
    const user = userEvent.setup();
    await open(2);
    const save = screen.getByRole('button', { name: 'Namen speichern' });
    expect(save).toBeDisabled();
    expect(screen.queryByRole('checkbox')).toBeNull();
    await user.type(screen.getByLabelText('Künstlername'), 'x');
    expect(save).toBeEnabled();
  });

  it.each([
    [true, 'Max Beispiel'],
    [false, undefined]
  ])('renames_artist_keep_alias_%s', async (keep, alias) => {
    const seen = recordWrites();
    const user = userEvent.setup();
    await open(2);
    const input = screen.getByLabelText('Künstlername');
    await user.clear(input);
    await user.type(input, 'Maximilian Beispiel');
    const checkbox = screen.getByRole('checkbox', { name: /Alten Namen als Alias/ });
    expect(checkbox).toBeChecked();
    if (!keep) await user.click(checkbox);
    await user.click(screen.getByRole('button', { name: 'Namen speichern' }));
    expect(await screen.findByRole('status')).toHaveTextContent('Gespeichert');
    expect(screen.getByRole('heading', { level: 1 })).toHaveTextContent('Maximilian Beispiel');
    expect(seen[0]).toMatchObject({
      method: 'PATCH',
      path: '/api/v1/artists/2',
      body: { name: 'Maximilian Beispiel', keep_old_name_as_alias: keep }
    });
    expect(seen[0]!.idempotencyKey).toBeTruthy();
    if (alias) expect(aliasList().getByText(alias)).toBeInTheDocument();
    else expect(aliasList().queryByText('Max Beispiel')).toBeNull();
  });

  it('shows_conflict_when_renaming_to_a_taken_name', async () => {
    const user = userEvent.setup();
    await open(2);
    const input = screen.getByLabelText('Künstlername');
    await user.clear(input);
    await user.type(input, 'lena m.');
    await user.click(screen.getByRole('button', { name: 'Namen speichern' }));
    expect(await screen.findByRole('alert')).toHaveTextContent('kollidiert mit „Lena Muster“');
  });

  it('adds_several_aliases_and_removes_one', async () => {
    const seen = recordWrites();
    const user = userEvent.setup();
    await open(1);
    await user.type(screen.getByLabelText(/Neue Aliasse/), 'Lenchen, LM');
    await user.click(screen.getByRole('button', { name: 'Alias hinzufügen' }));
    expect(await aliasList().findByText('LM')).toBeInTheDocument();
    expect(aliasList().getByText('Lenchen')).toBeInTheDocument();
    expect(screen.getByLabelText(/Neue Aliasse/)).toHaveValue('');
    await user.click(aliasList().getByRole('button', { name: 'Alias L. Muster entfernen' }));
    await vi.waitFor(() => expect(aliasList().queryByText('L. Muster')).toBeNull());
    expect(seen.map((s) => [s.method, s.path, s.body])).toEqual([
      ['POST', '/api/v1/artists/1/aliases', { alias: 'Lenchen' }],
      ['POST', '/api/v1/artists/1/aliases', { alias: 'LM' }],
      ['DELETE', '/api/v1/artists/1/aliases/L. Muster', null]
    ]);
    for (const s of seen) expect(s.idempotencyKey).toBeTruthy();
  });

  it('keeps_remaining_aliases_in_the_input_after_a_conflict', async () => {
    const user = userEvent.setup();
    await open(1);
    await user.type(screen.getByLabelText(/Neue Aliasse/), 'Lenchen, Max B., LM');
    await user.click(screen.getByRole('button', { name: 'Alias hinzufügen' }));
    expect(await screen.findByRole('alert')).toHaveTextContent(
      'Alias kollidiert mit „Max Beispiel“'
    );
    expect(aliasList().getByText('Lenchen')).toBeInTheDocument();
    expect(screen.getByLabelText(/Neue Aliasse/)).toHaveValue('Max B., LM');
  });

  it('delete_is_only_enabled_without_videos', async () => {
    await open(1);
    expect(screen.getByRole('button', { name: 'Löschen' })).toBeDisabled();
  });

  it('deletes_artist_and_returns_to_the_list', async () => {
    const seen = recordWrites();
    const user = userEvent.setup();
    await open(4);
    await user.click(screen.getByRole('button', { name: 'Löschen' }));
    await user.click(dialogOf('Künstler löschen').getByRole('button', { name: 'Löschen' }));
    await vi.waitFor(() => expect(h.goto).toHaveBeenCalledWith('/artists'));
    expect(seen[0]).toMatchObject({ method: 'DELETE', path: '/api/v1/artists/4' });
  });

  it('shows_conflict_when_delete_is_refused', async () => {
    server.use(http.delete('/api/v1/artists/:id', () => problem(409, 'Künstler hat noch Videos')));
    const user = userEvent.setup();
    await open(4);
    await user.click(screen.getByRole('button', { name: 'Löschen' }));
    const dlg = dialogOf('Künstler löschen');
    await user.click(dlg.getByRole('button', { name: 'Löschen' }));
    expect(await dlg.findByRole('alert')).toHaveTextContent('Künstler hat noch Videos');
    expect(h.goto).not.toHaveBeenCalled();
  });

  it('merge_shows_folder_preview_and_opens_the_target', async () => {
    const seen = recordWrites();
    const user = userEvent.setup();
    await open(2);
    await user.click(screen.getByRole('button', { name: 'Zusammenführen' }));
    const dlg = dialogOf(/Max Beispiel.* zusammenführen/);
    await user.type(dlg.getByRole('combobox'), 'lena');
    await user.click(await dlg.findByRole('option', { name: /Lena Muster/ }));
    const moves = await dlg.findByRole('list', { name: 'Ordnerverschiebungen' });
    expect(within(moves).getAllByRole('listitem')).toHaveLength(3);
    expect(moves).toHaveTextContent(
      'library/mno/Max Beispiel/Regen.mp4 → library/jkl/Lena Muster/Regen.mp4'
    );
    expect(seen).toEqual([]); // preview is read-only
    await user.click(dlg.getByRole('button', { name: 'Zusammenführen' }));
    await vi.waitFor(() => expect(h.goto).toHaveBeenCalledWith('/artists/1'));
    expect(seen[0]).toMatchObject({
      method: 'POST',
      path: '/api/v1/artists/2/merge',
      body: { into_artist_id: 1 }
    });
    expect(seen[0]!.idempotencyKey).toBeTruthy();
  });

  it('merge_requires_a_target', async () => {
    const seen = recordWrites();
    const user = userEvent.setup();
    await open(2);
    await user.click(screen.getByRole('button', { name: 'Zusammenführen' }));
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
    await open(2);
    await user.click(screen.getByRole('button', { name: 'Zusammenführen' }));
    const dlg = dialogOf(/Max Beispiel.* zusammenführen/);
    await user.type(dlg.getByRole('combobox'), 'lena');
    await user.click(await dlg.findByRole('option', { name: /Lena Muster/ }));
    await dlg.findByRole('list', { name: 'Ordnerverschiebungen' });
    await user.click(dlg.getByRole('button', { name: 'Zusammenführen' }));
    expect(await dlg.findByRole('alert')).toHaveTextContent('Sorter arbeitet gerade');
    expect(h.goto).not.toHaveBeenCalled();
  });

  it('merge_preview_requests_hidden_videos_too', async () => {
    const reqs: URL[] = [];
    server.events.on('request:start', ({ request }) => reqs.push(new URL(request.url)));
    const user = userEvent.setup();
    await open(2);
    await user.click(screen.getByRole('button', { name: 'Zusammenführen' }));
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
    await open(2);
    await user.click(screen.getByRole('button', { name: 'Zusammenführen' }));
    const dlg = dialogOf(/Max Beispiel.* zusammenführen/);
    await user.type(dlg.getByRole('combobox'), 'lena');
    await user.click(await dlg.findByRole('option', { name: /Lena Muster/ }));
    expect(await dlg.findByText(/ersten 500 von 612 Videos/)).toBeInTheDocument();
  });
});
