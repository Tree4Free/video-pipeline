import { render, screen } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../mocks/node';
import { resetMockDuplicates, resetMockSession } from '../../mocks/handlers';
import * as d from '../../mocks/data';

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

import Duplicates from './+page.svelte';

describe('duplicates list', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
    resetMockDuplicates();
  });
  afterEach(() => {
    server.resetHandlers();
    server.close();
  });

  it('renders_open_cases', async () => {
    render(Duplicates);
    const rows = await screen.findAllByTestId('duplicate-row');
    expect(rows).toHaveLength(3);
    expect(rows[0]).toHaveTextContent('97,5 % / 96,1 %');
    expect(rows[0]).toHaveTextContent('Neu ist besser');
    expect(rows[1]).toHaveTextContent('Bestand ist besser');
    expect(rows[0]!.querySelector('a')).toHaveAttribute('href', '/duplicates/1');
  });

  it('filters_by_match_type', async () => {
    const user = userEvent.setup();
    render(Duplicates);
    await screen.findAllByTestId('duplicate-row');
    await user.selectOptions(screen.getByLabelText('Art'), 'partial');
    await vi.waitFor(() => expect(screen.getAllByTestId('duplicate-row')).toHaveLength(1));
    expect(screen.getByTestId('duplicate-row')).toHaveTextContent('Ausschnitt');
  });

  it('empty_state', async () => {
    server.use(
      http.get('/api/v1/duplicates', () =>
        HttpResponse.json({ items: [], total: 0, next_cursor: null })
      )
    );
    render(Duplicates);
    expect(await screen.findByText('Keine Duplikat-Fälle.')).toBeInTheDocument();
  });

  it('load_more_appends_next_page', async () => {
    const cursors: (string | null)[] = [];
    server.use(
      http.get('/api/v1/duplicates', ({ request }) => {
        const cursor = new URL(request.url).searchParams.get('cursor');
        cursors.push(cursor);
        const [first, second] = d.duplicatePage.items!;
        return HttpResponse.json(
          cursor
            ? { items: [second], total: 2, next_cursor: null }
            : { items: [first], total: 2, next_cursor: 'c1' }
        );
      })
    );
    const user = userEvent.setup();
    render(Duplicates);
    await screen.findAllByTestId('duplicate-row');
    await user.click(screen.getByRole('button', { name: 'Mehr laden' }));
    await vi.waitFor(() => expect(screen.getAllByTestId('duplicate-row')).toHaveLength(2));
    expect(cursors).toEqual([null, 'c1']);
    expect(screen.queryByRole('button', { name: 'Mehr laden' })).toBeNull();
  });
});
