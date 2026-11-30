import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../mocks/node';
import { resetMockArtists } from '../../mocks/artists';
import { resetMockSession } from '../../mocks/handlers';

const h = vi.hoisted(() => ({ handler: null as null | ((m: unknown) => void) }));

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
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
    const title = row.getByLabelText('Titel');
    await user.clear(title);
    await user.type(title, 'Livemitschnitt');
    await user.type(row.getByRole('combobox'), 'max');
    await user.click(await row.findByRole('option', { name: /Max Beispiel/ }));
    expect(row.getByText('library/mno/Max Beispiel/Livemitschnitt.ts')).toBeInTheDocument();
    await user.click(row.getByRole('button', { name: 'Zuordnen' }));
    await vi.waitFor(() => expect(bodies).toHaveLength(1));
    expect(bodies[0]).toEqual({ artist_id: 2, title: 'Livemitschnitt' });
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
    expect(bodies[0]).toEqual({ artist_name: 'Brandneu', title: 'clip_final_v2' });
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
      event: { type: 'sort.completed', data: { video_id: 4806 } }
    });
    await vi.waitFor(() => expect(screen.getAllByTestId('unsorted-row')).toHaveLength(5));
    expect(screen.queryByText('clip_final_v2.avi')).toBeNull();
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
