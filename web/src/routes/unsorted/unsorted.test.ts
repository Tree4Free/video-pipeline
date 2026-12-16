import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../mocks/node';
import { resetMockArtists } from '../../mocks/artists';
import { resetMockSession } from '../../mocks/handlers';

const h = vi.hoisted(() => ({ handler: null as null | ((m: unknown) => void) }));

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
    status: 'open',
    subscribe: (_s: unknown, handler: (m: unknown) => void) => {
      h.handler = handler;
      return () => {
        h.handler = null;
      };
    }
  }
}));

import Unsorted from './+page.svelte';

const problem = (status: number, detail: string) =>
  HttpResponse.json(
    { title: 'Error', status, detail },
    { status, headers: { 'Content-Type': 'application/problem+json' } }
  );

/** Records JSON bodies of POSTs to `path` while delegating to the default mock handler. */
function capture(path: string): unknown[] {
  const bodies: unknown[] = [];
  server.events.on('request:start', async ({ request }) => {
    if (request.method === 'POST' && new URL(request.url).pathname === path) {
      bodies.push(await request.clone().json());
    }
  });
  return bodies;
}

const ULID = '01JD7X3K9V5T2M8Q4R6WC04806';
const rowOf = (name: string) => screen.getByRole('listitem', { name });

describe('unsorted page', () => {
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

  it('shows_bulk_suggestion_and_confirms_all_video_ids', async () => {
    const bodies = capture('/api/v1/unsorted/suggestions/confirm');
    const user = userEvent.setup();
    render(Unsorted);
    const card = await screen.findByRole('article', { name: 'Lena Muster' });
    expect(card).toHaveTextContent('3 Videos passen zu Lena Muster');
    await user.click(within(card).getByRole('button', { name: 'Alle bestätigen' }));
    await vi.waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0]).toEqual({ video_ids: [4801, 4802, 4803] });
    expect(await screen.findAllByText('Zuordnung angefordert …')).toHaveLength(3);
  });

  it('confirms_only_selected_videos', async () => {
    const bodies = capture('/api/v1/unsorted/suggestions/confirm');
    const user = userEvent.setup();
    render(Unsorted);
    const card = await screen.findByRole('article', { name: 'Lena Muster' });
    await user.click(within(card).getByRole('button', { name: 'Videos anzeigen' }));
    await user.click(within(card).getByRole('checkbox', { name: /Sommerregen/ }));
    await user.click(within(card).getByRole('button', { name: '2 bestätigen' }));
    await vi.waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0]).toEqual({ video_ids: [4801, 4803] });
  });

  it('shows_service_error_when_confirm_fails', async () => {
    server.use(
      http.post('/api/v1/unsorted/suggestions/confirm', () =>
        problem(503, 'Sorter nicht erreichbar')
      )
    );
    const user = userEvent.setup();
    render(Unsorted);
    const card = await screen.findByRole('article', { name: 'Lena Muster' });
    await user.click(within(card).getByRole('button', { name: 'Alle bestätigen' }));
    expect(await within(card).findByRole('alert')).toHaveTextContent('Sorter nicht erreichbar');
    expect(within(card).getByRole('button', { name: 'Alle bestätigen' })).toBeEnabled();
  });

  it('assigns_existing_artist_with_corrected_title', async () => {
    const bodies = capture('/api/v1/unsorted/4805/assign');
    const user = userEvent.setup();
    render(Unsorted);
    await screen.findAllByTestId('unsorted-row');
    const row = within(rowOf('Mitschnitt 2026-11-20.ts'));
    const title = row.getByLabelText(/Dateiname/);
    expect(title).toHaveValue('Mitschnitt 2026-11-20');
    expect(row.getByText('.ts')).toBeInTheDocument();
    await user.clear(title);
    await user.type(title, 'Livemitschnitt');
    await user.type(row.getByRole('combobox'), 'max');
    await user.click(await row.findByRole('option', { name: /Max Beispiel/ }));
    expect(row.getByText('library/mno/Max Beispiel/Livemitschnitt.ts')).toBeInTheDocument();
    await user.click(row.getByRole('button', { name: 'Zuordnen' }));
    await vi.waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0]).toEqual({ artist_id: 2, title: 'Livemitschnitt', strict_name: true });
    expect(await row.findByText('Zuordnung angefordert …')).toBeInTheDocument();
  });

  it('assigns_new_artist_by_name', async () => {
    const bodies = capture('/api/v1/unsorted/4806/assign');
    const user = userEvent.setup();
    render(Unsorted);
    await screen.findAllByTestId('unsorted-row');
    const row = within(rowOf('clip_final_v2.avi'));
    expect(row.getByRole('button', { name: 'Zuordnen' })).toBeDisabled();
    await user.type(row.getByRole('combobox'), 'Brandneu');
    await user.click(await row.findByRole('option', { name: /Neuer Künstler „Brandneu“/ }));
    expect(row.getByText(/Gruppe wird beim Anlegen bestimmt/)).toBeInTheDocument();
    await user.click(row.getByRole('button', { name: 'Zuordnen' }));
    await vi.waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0]).toEqual({
      artist_name: 'Brandneu',
      title: 'clip_final_v2',
      strict_name: true
    });
  });

  it('files_video_without_artist', async () => {
    const bodies = capture('/api/v1/unsorted/4806/assign');
    const user = userEvent.setup();
    render(Unsorted);
    await screen.findAllByTestId('unsorted-row');
    const row = within(rowOf('clip_final_v2.avi'));
    // No artist needs to be picked for this button.
    expect(row.getByRole('button', { name: 'Zuordnen' })).toBeDisabled();
    expect(row.getByRole('button', { name: 'Ohne Künstler' })).toBeEnabled();
    await user.click(row.getByRole('button', { name: 'Ohne Künstler' }));
    await vi.waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0]).toEqual({ no_artist: true, title: 'clip_final_v2', strict_name: true });
    expect(await row.findByText('Zuordnung angefordert …')).toBeInTheDocument();
  });

  it('shows_conflict_and_keeps_row_editable', async () => {
    server.use(
      http.post('/api/v1/unsorted/:id/assign', () => problem(409, 'Zielpfad existiert bereits'))
    );
    const user = userEvent.setup();
    render(Unsorted);
    await screen.findAllByTestId('unsorted-row');
    const row = within(rowOf('clip_final_v2.avi'));
    await user.type(row.getByRole('combobox'), 'lena');
    await user.click(await row.findByRole('option', { name: /Lena Muster/ }));
    await user.click(row.getByRole('button', { name: 'Zuordnen' }));
    expect(await row.findByRole('alert')).toHaveTextContent('Zielpfad existiert bereits');
    expect(row.getByRole('button', { name: 'Zuordnen' })).toBeEnabled();
  });

  it('removes_video_on_sort_completed_event', async () => {
    render(Unsorted);
    await screen.findAllByTestId('unsorted-row');
    expect(screen.getAllByTestId('unsorted-row')).toHaveLength(6);
    h.handler?.({
      type: 'event',
      subscription: 'unsorted',
      event: { type: 'sort.completed', data: { video_id: ULID } },
      video: { id: 4806, status: 'STORED' }
    });
    await vi.waitFor(() => expect(screen.getAllByTestId('unsorted-row')).toHaveLength(5));
    expect(screen.queryByText('clip_final_v2.avi')).toBeNull();
  });

  it('ignores_sort_completed_with_only_a_ulid_video_id', async () => {
    render(Unsorted);
    await screen.findAllByTestId('unsorted-row');
    h.handler?.({
      type: 'event',
      subscription: 'unsorted',
      event: { type: 'sort.completed', data: { video_id: ULID } }
    });
    expect(screen.getAllByTestId('unsorted-row')).toHaveLength(6);
  });

  it('prefills_filename_from_stored_path_and_shows_extension', async () => {
    render(Unsorted);
    await screen.findAllByTestId('unsorted-row');
    const row = within(rowOf('Lena Muster - Frühlingslied.mkv'));
    expect(row.getByLabelText(/Dateiname/)).toHaveValue('Lena Muster - Frühlingslied');
    expect(row.getByText('.mkv')).toBeInTheDocument();
  });

  it('invalid_name_disables_assign_with_german_message', async () => {
    const user = userEvent.setup();
    render(Unsorted);
    await screen.findAllByTestId('unsorted-row');
    const row = within(rowOf('clip_final_v2.avi'));
    await user.type(row.getByRole('combobox'), 'lena');
    await user.click(await row.findByRole('option', { name: /Lena Muster/ }));
    const name = row.getByLabelText(/Dateiname/);
    await user.clear(name);
    await user.type(name, 'a:b');
    expect(row.getByRole('button', { name: 'Zuordnen' })).toBeDisabled();
    expect(row.getByText(/Unzulässiges Zeichen „:“/)).toBeInTheDocument();
    expect(name).toHaveAttribute('aria-invalid', 'true');
  });

  it('maps_400_invalid_name_to_german_message', async () => {
    server.use(
      http.post('/api/v1/unsorted/:id/assign', () =>
        HttpResponse.json(
          { title: 'Bad Request', status: 400, detail: 'Invalid file name', code: 'invalid_name' },
          { status: 400, headers: { 'Content-Type': 'application/problem+json' } }
        )
      )
    );
    const user = userEvent.setup();
    render(Unsorted);
    await screen.findAllByTestId('unsorted-row');
    const row = within(rowOf('clip_final_v2.avi'));
    await user.type(row.getByRole('combobox'), 'lena');
    await user.click(await row.findByRole('option', { name: /Lena Muster/ }));
    await user.click(row.getByRole('button', { name: 'Zuordnen' }));
    expect(await row.findByRole('alert')).toHaveTextContent('Der Dateiname ist unzulässig.');
  });

  it('shows_sort_failed_on_row_and_makes_it_editable_again', async () => {
    server.use(
      http.post('/api/v1/unsorted/:id/assign', () =>
        HttpResponse.json(
          {
            command_id: '01JD7X3K9V5T2M8Q4R6WCMD001',
            subject: 'vp.sort.assign',
            accepted_at: new Date().toISOString()
          },
          { status: 202 }
        )
      )
    );
    const user = userEvent.setup();
    render(Unsorted);
    await screen.findAllByTestId('unsorted-row');
    const row = within(rowOf('clip_final_v2.avi'));
    await user.type(row.getByRole('combobox'), 'lena');
    await user.click(await row.findByRole('option', { name: /Lena Muster/ }));
    await user.click(row.getByRole('button', { name: 'Zuordnen' }));
    expect(await row.findByText('Zuordnung angefordert …')).toBeInTheDocument();
    h.handler?.({
      type: 'event',
      subscription: 'unsorted',
      event: {
        type: 'sort.failed',
        causation_id: '01JD7X3K9V5T2M8Q4R6WCMD001',
        data: { video_id: ULID, error: 'target_exists', detail: 'English detail' }
      },
      video: { id: 4806, status: 'UNORGANIZED' }
    });
    expect(await row.findByRole('alert')).toHaveTextContent(
      'Ein Video mit diesem Namen existiert bereits.'
    );
    expect(row.queryByText(/English detail/)).toBeNull();
    expect(row.getByRole('button', { name: 'Zuordnen' })).toBeEnabled();
  });

  it('empty_state', async () => {
    server.use(
      http.get('/api/v1/unsorted', () =>
        HttpResponse.json({ items: [], total: 0, next_cursor: null })
      ),
      http.get('/api/v1/unsorted/suggestions', () => HttpResponse.json({ items: [] }))
    );
    render(Unsorted);
    expect(await screen.findByText('Keine unsortierten Videos.')).toBeInTheDocument();
  });
});
