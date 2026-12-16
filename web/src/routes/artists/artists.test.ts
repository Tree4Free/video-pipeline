import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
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

  it('links_each_artist_to_its_settings_page', async () => {
    render(Artists);
    await screen.findAllByTestId('artist-row');
    const lena = rowOf('Lena Muster');
    expect(lena.getByRole('link', { name: 'Lena Muster' })).toHaveAttribute('href', '/artists/1');
    expect(lena.getByRole('link', { name: 'Einstellungen für Lena Muster' })).toHaveAttribute(
      'href',
      '/artists/1'
    );
    expect(lena.queryByRole('button', { name: /entfernen/ })).toBeNull();
  });
});
