import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../mocks/node';
import { resetMockRejectsTrash, resetMockSession } from '../../mocks/handlers';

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

import Rejects from './+page.svelte';

interface Seen {
  method: string;
  path: string;
  key: string | null;
}
const seen: Seen[] = [];
const posts = () => seen.filter((s) => s.method === 'POST');

describe('rejects page', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
    resetMockRejectsTrash();
    seen.length = 0;
    server.events.on('request:start', ({ request }) =>
      seen.push({
        method: request.method,
        path: new URL(request.url).pathname,
        key: request.headers.get('Idempotency-Key')
      })
    );
  });
  afterEach(() => {
    server.events.removeAllListeners();
    server.resetHandlers();
    server.close();
  });

  it('lists_open_rejects_with_german_reason', async () => {
    render(Rejects);
    const rows = await screen.findAllByTestId('reject-row');
    expect(rows).toHaveLength(2);
    expect(rows[0]).toHaveTextContent('kaputt.mkv');
    expect(rows[0]).toHaveTextContent('Analyse fehlgeschlagen');
    expect(rows[1]).toHaveTextContent('zu kurz');
  });

  it('expands_detail', async () => {
    const user = userEvent.setup();
    render(Rejects);
    await screen.findAllByTestId('reject-row');
    expect(screen.queryByTestId('reject-detail')).toBeNull();
    await user.click(screen.getByRole('button', { name: 'Details zu Reject 1' }));
    expect(screen.getByTestId('reject-detail')).toHaveTextContent('ffprobe: Invalid data found');
    expect(screen.getByTestId('reject-detail')).toHaveTextContent('01JD7X3K9V5T2M8Q4R6W0YB801');
  });

  it('resolved_rejects_are_greyed_out_without_actions', async () => {
    const user = userEvent.setup();
    render(Rejects);
    await screen.findAllByTestId('reject-row');
    await user.selectOptions(screen.getByLabelText('Status'), 'any');
    await vi.waitFor(() => expect(screen.getAllByTestId('reject-row')).toHaveLength(3));
    const resolved = screen.getByRole('row', { name: 'Reject 3' });
    expect(resolved).toHaveClass('resolved');
    expect(within(resolved).queryByRole('button', { name: 'Erneut versuchen' })).toBeNull();
    expect(within(resolved).queryByRole('button', { name: 'In den Papierkorb' })).toBeNull();
    expect(resolved).toHaveTextContent('erneut versucht');
  });

  it('retry_sends_command_with_idempotency_key_and_marks_requested', async () => {
    const user = userEvent.setup();
    render(Rejects);
    await screen.findAllByTestId('reject-row');
    await user.click(
      within(screen.getByRole('row', { name: 'Reject 1' })).getByRole('button', {
        name: 'Erneut versuchen'
      })
    );
    await screen.findByText('angefordert');
    const p = posts();
    expect(p).toHaveLength(1);
    expect(p[0]!.path).toBe('/api/v1/rejects/1/retry');
    expect(p[0]!.key).toBeTruthy();
    // The delayed reload drops the now-resolved reject from the open list.
    await vi.waitFor(() => expect(screen.getAllByTestId('reject-row')).toHaveLength(1), {
      timeout: 3000
    });
  });

  it('retry_409_shows_already_processed', async () => {
    server.use(
      http.post('/api/v1/rejects/1/retry', () =>
        HttpResponse.json(
          { title: 'Conflict', status: 409, detail: 'bereits bearbeitet' },
          { status: 409, headers: { 'Content-Type': 'application/problem+json' } }
        )
      )
    );
    const user = userEvent.setup();
    render(Rejects);
    await screen.findAllByTestId('reject-row');
    await user.click(
      within(screen.getByRole('row', { name: 'Reject 1' })).getByRole('button', {
        name: 'Erneut versuchen'
      })
    );
    expect(await screen.findByRole('status')).toHaveTextContent('bereits bearbeitet');
  });

  it('retry_503_shows_error', async () => {
    server.use(
      http.post('/api/v1/rejects/1/retry', () =>
        HttpResponse.json(
          { title: 'Service Unavailable', status: 503, detail: 'NATS nicht erreichbar' },
          { status: 503, headers: { 'Content-Type': 'application/problem+json' } }
        )
      )
    );
    const user = userEvent.setup();
    render(Rejects);
    await screen.findAllByTestId('reject-row');
    await user.click(
      within(screen.getByRole('row', { name: 'Reject 1' })).getByRole('button', {
        name: 'Erneut versuchen'
      })
    );
    expect(await screen.findByRole('alert')).toHaveTextContent('NATS nicht erreichbar');
  });

  it('trash_requires_confirmation_and_cancel_sends_nothing', async () => {
    const user = userEvent.setup();
    render(Rejects);
    await screen.findAllByTestId('reject-row');
    await user.click(
      within(screen.getByRole('row', { name: 'Reject 1' })).getByRole('button', {
        name: 'In den Papierkorb'
      })
    );
    const dialog = screen.getByRole('dialog', { name: 'In den Papierkorb verschieben?' });
    expect(dialog).toHaveTextContent('rejected/');
    await user.click(within(dialog).getByRole('button', { name: 'Abbrechen' }));
    expect(posts()).toHaveLength(0);
  });

  it('trash_confirmed_sends_command', async () => {
    const user = userEvent.setup();
    render(Rejects);
    await screen.findAllByTestId('reject-row');
    await user.click(
      within(screen.getByRole('row', { name: 'Reject 1' })).getByRole('button', {
        name: 'In den Papierkorb'
      })
    );
    const dialog = screen.getByRole('dialog', { name: 'In den Papierkorb verschieben?' });
    await user.click(within(dialog).getByRole('button', { name: 'In den Papierkorb' }));
    await screen.findByText('angefordert');
    expect(posts().map((p) => p.path)).toEqual(['/api/v1/rejects/1/trash']);
    expect(posts()[0]!.key).toBeTruthy();
  });

  it('trash_409_shows_notice', async () => {
    server.use(
      http.post('/api/v1/rejects/1/trash', () =>
        HttpResponse.json(
          { title: 'Conflict', status: 409, detail: 'x' },
          { status: 409, headers: { 'Content-Type': 'application/problem+json' } }
        )
      )
    );
    const user = userEvent.setup();
    render(Rejects);
    await screen.findAllByTestId('reject-row');
    await user.click(
      within(screen.getByRole('row', { name: 'Reject 1' })).getByRole('button', {
        name: 'In den Papierkorb'
      })
    );
    await user.click(
      within(screen.getByRole('dialog')).getByRole('button', { name: 'In den Papierkorb' })
    );
    expect(await screen.findByRole('status')).toHaveTextContent('bereits bearbeitet');
  });

  it('empty_state', async () => {
    server.use(
      http.get('/api/v1/rejects', () =>
        HttpResponse.json({ items: [], total: 0, next_cursor: null })
      )
    );
    render(Rejects);
    expect(await screen.findByText('Keine Rejects.')).toBeInTheDocument();
  });
});
