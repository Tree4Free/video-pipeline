import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../mocks/node';
import { resetMockRejectsTrash, resetMockSession } from '../../mocks/handlers';
import { commandAccepted, services } from '../../mocks/data';

const h = vi.hoisted(() => ({ handler: null as null | ((m: unknown) => void) }));

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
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

import Trash from './+page.svelte';

interface Seen {
  method: string;
  path: string;
  key: string | null;
  body: unknown;
}
const seen: Seen[] = [];
const posts = () => seen.filter((s) => s.method === 'POST');

const conflict = () =>
  HttpResponse.json(
    { title: 'Conflict', status: 409, detail: 'x' },
    { status: 409, headers: { 'Content-Type': 'application/problem+json' } }
  );

/** The mock sorter is paused; purge tests start from a running one. */
const sorter = (over: Partial<(typeof services)[number]> = {}) => ({
  ...services.find((s) => s.service === 'sorter')!,
  status: 'online' as const,
  paused: false,
  ...over
});

/** 202 without removing the entry: the sorter has not confirmed yet. */
const acceptedButKept = () => HttpResponse.json(commandAccepted('vp.trash.purge'), { status: 202 });

async function purgeRow(user: ReturnType<typeof userEvent.setup>, name: string) {
  await user.click(
    within(screen.getByRole('row', { name })).getByRole('button', { name: 'Endgültig löschen' })
  );
  await user.click(
    within(screen.getByRole('dialog')).getByRole('button', { name: 'Endgültig löschen' })
  );
}

describe('trash page', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
    resetMockRejectsTrash();
    server.use(http.get('/api/v1/services', () => HttpResponse.json({ items: [sorter()] })));
    seen.length = 0;
    server.events.on('request:start', async ({ request }) => {
      const body =
        request.method === 'POST'
          ? await request
              .clone()
              .json()
              .catch(() => null)
          : null;
      seen.push({
        method: request.method,
        path: new URL(request.url).pathname,
        key: request.headers.get('Idempotency-Key'),
        body
      });
    });
  });
  afterEach(() => {
    server.events.removeAllListeners();
    server.resetHandlers();
    server.close();
  });

  it('shows_summary_and_entries', async () => {
    render(Trash);
    const rows = await screen.findAllByTestId('trash-row');
    expect(rows).toHaveLength(3);
    expect(rows[0]).toHaveTextContent('Ersetzt');
    expect(rows[0]).toHaveTextContent('1,4 GiB');
    const summary = await screen.findByTestId('trash-summary');
    expect(summary).toHaveTextContent('3 Einträge');
    expect(summary).toHaveTextContent('9,5 GiB');
    expect(screen.getByText(/Verworfenes Duplikat: 1/)).toBeInTheDocument();
  });

  it('restore_sends_command_without_dialog_and_reloads', async () => {
    const user = userEvent.setup();
    render(Trash);
    await screen.findAllByTestId('trash-row');
    await user.click(
      within(screen.getByRole('row', { name: 'Eintrag 1' })).getByRole('button', {
        name: 'Wiederherstellen'
      })
    );
    await vi.waitFor(() => expect(screen.getAllByTestId('trash-row')).toHaveLength(2));
    expect(posts().map((p) => p.path)).toEqual(['/api/v1/trash/1/restore']);
    expect(posts()[0]!.key).toBeTruthy();
    expect(screen.queryByRole('dialog')).toBeNull();
  });

  it('restore_409_shows_notice', async () => {
    server.use(http.post('/api/v1/trash/1/restore', conflict));
    const user = userEvent.setup();
    render(Trash);
    await screen.findAllByTestId('trash-row');
    await user.click(
      within(screen.getByRole('row', { name: 'Eintrag 1' })).getByRole('button', {
        name: 'Wiederherstellen'
      })
    );
    expect(await screen.findByRole('status')).toHaveTextContent('Ziel ist belegt');
  });

  it('single_purge_dialog_shows_size_and_cancel_sends_nothing', async () => {
    const user = userEvent.setup();
    render(Trash);
    await screen.findAllByTestId('trash-row');
    await user.click(
      within(screen.getByRole('row', { name: 'Eintrag 2' })).getByRole('button', {
        name: 'Endgültig löschen'
      })
    );
    const dialog = screen.getByRole('dialog', { name: 'Endgültig löschen?' });
    expect(dialog).toHaveTextContent('Original Sommerlied.mkv');
    expect(dialog).toHaveTextContent('7,8 GiB');
    expect(dialog).toHaveTextContent('nicht rückgängig');
    await user.click(within(dialog).getByRole('button', { name: 'Abbrechen' }));
    expect(posts()).toHaveLength(0);
    expect(screen.getAllByTestId('trash-row')).toHaveLength(3);
  });

  it('single_purge_confirmed_sends_confirm_true', async () => {
    const user = userEvent.setup();
    render(Trash);
    await screen.findAllByTestId('trash-row');
    await user.click(
      within(screen.getByRole('row', { name: 'Eintrag 2' })).getByRole('button', {
        name: 'Endgültig löschen'
      })
    );
    await user.click(
      within(screen.getByRole('dialog')).getByRole('button', { name: 'Endgültig löschen' })
    );
    await vi.waitFor(() => expect(screen.getAllByTestId('trash-row')).toHaveLength(2));
    expect(posts()).toHaveLength(1);
    expect(posts()[0]).toMatchObject({
      path: '/api/v1/trash/2/purge',
      body: { confirm: true }
    });
    expect(posts()[0]!.key).toBeTruthy();
  });

  it('purge_all_requires_typed_word_and_shows_total_size', async () => {
    const user = userEvent.setup();
    render(Trash);
    await screen.findAllByTestId('trash-row');
    await user.click(screen.getByRole('button', { name: 'Alle endgültig löschen' }));
    const dialog = screen.getByRole('dialog', { name: 'Papierkorb leeren?' });
    expect(dialog).toHaveTextContent('3 Einträge');
    expect(dialog).toHaveTextContent('9,5 GiB');
    const confirm = within(dialog).getByRole('button', { name: 'Endgültig löschen' });
    expect(confirm).toBeDisabled();
    await user.type(within(dialog).getByLabelText(/Zum Bestätigen/), 'LÖSCHEN');
    expect(confirm).toBeEnabled();
    await user.click(confirm);
    expect(await screen.findByText('Der Papierkorb ist leer.')).toBeInTheDocument();
    expect(posts()).toHaveLength(1);
    expect(posts()[0]).toMatchObject({
      path: '/api/v1/trash/purge',
      body: { confirm: true, expected_count: 3 }
    });
    expect(posts()[0]!.key).toBeTruthy();
  });

  it('purge_all_cancel_sends_nothing', async () => {
    const user = userEvent.setup();
    render(Trash);
    await screen.findAllByTestId('trash-row');
    await user.click(screen.getByRole('button', { name: 'Alle endgültig löschen' }));
    await user.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Abbrechen' }));
    expect(posts()).toHaveLength(0);
  });

  it('purge_all_409_reloads_and_shows_message', async () => {
    let calls = 0;
    server.use(
      http.post('/api/v1/trash/purge', () => {
        calls += 1;
        return conflict();
      })
    );
    const user = userEvent.setup();
    render(Trash);
    await screen.findAllByTestId('trash-row');
    const listCalls = () => seen.filter((s) => s.method === 'GET' && s.path === '/api/v1/trash');
    const before = listCalls().length;
    await user.click(screen.getByRole('button', { name: 'Alle endgültig löschen' }));
    await user.type(screen.getByLabelText(/Zum Bestätigen/), 'LÖSCHEN');
    await user.click(
      within(screen.getByRole('dialog')).getByRole('button', { name: 'Endgültig löschen' })
    );
    expect(await screen.findByRole('status')).toHaveTextContent(
      'Papierkorb hat sich geändert – bitte erneut prüfen.'
    );
    expect(calls).toBe(1);
    await vi.waitFor(() => expect(listCalls().length).toBe(before + 1));
    expect(screen.queryByRole('dialog', { hidden: false, name: 'Papierkorb leeren?' })).toBeNull();
  });

  it('purge_503_shows_error', async () => {
    server.use(
      http.post('/api/v1/trash/1/purge', () =>
        HttpResponse.json(
          { title: 'Service Unavailable', status: 503, detail: 'NATS nicht erreichbar' },
          { status: 503, headers: { 'Content-Type': 'application/problem+json' } }
        )
      )
    );
    const user = userEvent.setup();
    render(Trash);
    await screen.findAllByTestId('trash-row');
    await user.click(
      within(screen.getByRole('row', { name: 'Eintrag 1' })).getByRole('button', {
        name: 'Endgültig löschen'
      })
    );
    await user.click(
      within(screen.getByRole('dialog')).getByRole('button', { name: 'Endgültig löschen' })
    );
    expect(await screen.findByRole('alert')).toHaveTextContent('NATS nicht erreichbar');
  });

  it('empty_trash_disables_purge_all', async () => {
    server.use(
      http.get('/api/v1/trash', () =>
        HttpResponse.json({ items: [], total: 0, total_size_bytes: 0, next_cursor: null })
      ),
      http.get('/api/v1/trash/summary', () =>
        HttpResponse.json({ count: 0, total_size_bytes: 0, oldest_added_at: null, by_kind: [] })
      )
    );
    render(Trash);
    expect(await screen.findByText('Der Papierkorb ist leer.')).toBeInTheDocument();
    expect(screen.getByRole('button', { name: 'Alle endgültig löschen' })).toBeDisabled();
  });

  it('single_purge_request_carries_trash_id_in_path', async () => {
    const user = userEvent.setup();
    render(Trash);
    await screen.findAllByTestId('trash-row');
    await purgeRow(user, 'Eintrag 3');
    await vi.waitFor(() => expect(posts()).toHaveLength(1));
    expect(posts()[0]).toMatchObject({ path: '/api/v1/trash/3/purge', body: { confirm: true } });
    expect(posts()[0]!.key).toBeTruthy();
  });

  it('purge_all_request_body', async () => {
    const user = userEvent.setup();
    render(Trash);
    await screen.findAllByTestId('trash-row');
    const count = (await screen.findByTestId('trash-summary')).querySelector('strong')!.textContent;
    await user.click(screen.getByRole('button', { name: 'Alle endgültig löschen' }));
    await user.type(screen.getByLabelText(/Zum Bestätigen/), 'LÖSCHEN');
    await user.click(
      within(screen.getByRole('dialog')).getByRole('button', { name: 'Endgültig löschen' })
    );
    await vi.waitFor(() => expect(posts()).toHaveLength(1));
    expect(posts()[0]!.body).toEqual({ confirm: true, expected_count: Number(count) });
  });

  it('purge_pending_then_confirmed_clears', async () => {
    server.use(http.post('/api/v1/trash/2/purge', acceptedButKept));
    const user = userEvent.setup();
    render(Trash);
    await screen.findAllByTestId('trash-row');
    await purgeRow(user, 'Eintrag 2');
    const row = screen.getByRole('row', { name: 'Eintrag 2' });
    expect(await within(row).findByText('Löschen angefordert …')).toBeInTheDocument();
    expect(within(row).getByRole('button', { name: 'Endgültig löschen' })).toBeDisabled();
    expect(screen.getByTestId('purge-pending')).toBeInTheDocument();
    expect(screen.queryByRole('alert')).toBeNull();
    // The sorter confirms: the entry is gone on the next (live-triggered) reload.
    server.use(
      http.get('/api/v1/trash', () =>
        HttpResponse.json({ items: [], total: 0, total_size_bytes: 0, next_cursor: null })
      ),
      http.get('/api/v1/trash/summary', () =>
        HttpResponse.json({ count: 0, total_size_bytes: 0, oldest_added_at: null, by_kind: [] })
      )
    );
    h.handler?.({});
    expect(await screen.findByText('Der Papierkorb ist leer.')).toBeInTheDocument();
    expect(screen.queryByTestId('purge-pending')).toBeNull();
    expect(screen.queryByRole('alert')).toBeNull();
  });

  it('purge_not_confirmed_shows_error_after_timeout', async () => {
    server.use(http.post('/api/v1/trash/2/purge', acceptedButKept));
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
    try {
      const user = userEvent.setup({ delay: null });
      render(Trash);
      await screen.findAllByTestId('trash-row');
      await purgeRow(user, 'Eintrag 2');
      expect(await screen.findByTestId('purge-pending')).toBeInTheDocument();
      expect(screen.queryByRole('alert')).toBeNull();
      await vi.advanceTimersByTimeAsync(30_000);
      const alert = await screen.findByRole('alert');
      expect(alert).toHaveTextContent('nicht bestätigt');
      expect(within(alert).getByRole('link', { name: 'Dienste' })).toHaveAttribute(
        'href',
        '/services'
      );
      expect(within(alert).getByRole('link', { name: 'Logs' })).toHaveAttribute('href', '/logs');
      expect(screen.queryByTestId('purge-pending')).toBeNull();
      const row = screen.getByRole('row', { name: 'Eintrag 2' });
      expect(within(row).getByRole('button', { name: 'Endgültig löschen' })).toBeEnabled();
    } finally {
      vi.useRealTimers();
    }
  });

  it.each([
    ['offline', { status: 'offline' as const }, 'Sorter ist offline'],
    ['paused', { paused: true }, 'Sorter ist pausiert'],
    [
      'degraded',
      { status: 'degraded' as const, status_detail: 'Consumer trash.purge beendet' },
      'Sorter ist eingeschränkt: Consumer trash.purge beendet'
    ]
  ])('purge_with_sorter_%s_shows_error', async (_n, over, text) => {
    server.use(
      http.post('/api/v1/trash/2/purge', acceptedButKept),
      http.get('/api/v1/services', () => HttpResponse.json({ items: [sorter(over)] }))
    );
    const user = userEvent.setup();
    render(Trash);
    await screen.findAllByTestId('trash-row');
    await purgeRow(user, 'Eintrag 2');
    expect(await screen.findByRole('alert')).toHaveTextContent(text);
    expect(screen.getByTestId('purge-pending')).toBeInTheDocument();
  });
});
