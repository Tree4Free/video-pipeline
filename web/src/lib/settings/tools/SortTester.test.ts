import { fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../../mocks/node';
import { resetMockSession } from '../../../mocks/handlers';

vi.mock('$app/navigation', () => ({ goto: vi.fn(), beforeNavigate: vi.fn() }));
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

import SortTester from './SortTester.svelte';

const ctx = (over: Record<string, unknown> = {}) => ({
  key: 'sorter',
  draft: { unorganized_dir: 'Rest' },
  merged: {},
  valid: true,
  dirty: true,
  ...over
});

let bodies: unknown[] = [];

describe('SortTester', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
    bodies = [];
    localStorage.clear();
    server.events.on('request:start', async ({ request }) => {
      if (request.method === 'POST') bodies.push(await request.clone().json());
    });
  });
  afterEach(() => {
    server.events.removeAllListeners();
    server.resetHandlers();
    server.close();
    vi.restoreAllMocks();
  });

  const type = async (text: string) => {
    const user = userEvent.setup();
    await user.type(screen.getByLabelText(/Beispielnamen/), text);
    return user;
  };

  it('saved_state_sends_no_config', async () => {
    render(SortTester, ctx());
    const user = await type('Lena Muster - Sommerlied.mp4');
    await user.click(screen.getByRole('button', { name: 'Testen' }));
    await screen.findByTestId('sort-results');
    expect(bodies).toEqual([{ names: ['Lena Muster - Sommerlied.mp4'] }]);
  });

  it('draft_sends_exactly_the_override', async () => {
    render(SortTester, ctx());
    const user = await type('clip.avi');
    await user.click(screen.getByLabelText('aktueller Entwurf'));
    await user.click(screen.getByRole('button', { name: 'Testen' }));
    const table = await screen.findByTestId('sort-results');
    expect(bodies).toEqual([{ names: ['clip.avi'], config: { unorganized_dir: 'Rest' } }]);
    expect(table).toHaveTextContent('Rest/clip.avi');
  });

  it('invalid_draft_is_not_selectable', () => {
    render(SortTester, ctx({ valid: false }));
    expect(screen.getByLabelText('aktueller Entwurf')).toBeDisabled();
    expect(screen.getByText(/Entwurf ungültig/)).toBeInTheDocument();
  });

  it('shows_rule_artist_new_alias_title_group_and_path', async () => {
    render(SortTester, ctx());
    const user = await type('Lena Muster - Sommerlied.mp4{Enter}Neuer Act - Song.mp4');
    await user.click(screen.getByRole('button', { name: 'Testen' }));
    const rows = within(await screen.findByTestId('sort-results')).getAllByRole('row');
    expect(rows[1]).toHaveTextContent('Künstlerliste');
    expect(rows[1]).toHaveTextContent('Sommerlied');
    expect(rows[1]).toHaveTextContent('library/jkl/Lena Muster/Sommerlied.mp4');
    expect(rows[2]).toHaveTextContent('Trennzeichen');
    expect(rows[2]).toHaveTextContent('neu');
  });

  it('ignores_empty_lines_and_limits_to_200', async () => {
    render(SortTester, ctx());
    const box = screen.getByLabelText(/Beispielnamen/);
    await fireEvent.input(box, { target: { value: 'a.mp4\n\n  \nb.mp4' } });
    expect(screen.getByTestId('sort-count')).toHaveTextContent('2 / 200');
    await fireEvent.input(box, {
      target: { value: Array.from({ length: 201 }, (_, i) => 'n' + i).join('\n') }
    });
    expect(screen.getByTestId('sort-count')).toHaveTextContent('201 / 200');
    expect(screen.getByRole('button', { name: 'Testen' })).toBeDisabled();
  });

  it('shows_400_and_422_and_401', async () => {
    const respond = (status: number, body: object) =>
      server.use(
        http.post('/api/v1/settings/sorter/test', () =>
          HttpResponse.json(body, {
            status,
            headers: { 'Content-Type': 'application/problem+json' }
          })
        )
      );
    render(SortTester, ctx());
    const user = await type('x.mp4');
    const run = () => user.click(screen.getByRole('button', { name: 'Testen' }));

    respond(400, { title: 'Bad Request', status: 400, detail: 'names darf nicht leer sein' });
    await run();
    expect(await screen.findByRole('alert')).toHaveTextContent('names darf nicht leer sein');

    respond(422, {
      title: 'Validation failed',
      status: 422,
      errors: [{ pointer: '/separators', message: 'zu kurz' }]
    });
    await run();
    expect(await screen.findByTestId('sort-issues')).toHaveTextContent('/separators: zu kurz');

    respond(401, { title: 'Unauthorized', status: 401, detail: 'Anmeldung erforderlich' });
    await run();
    await waitFor(() => expect(screen.getByRole('alert')).toHaveTextContent(/401|Anmeldung/));
  });

  it('works_without_local_storage_and_remembers_names_otherwise', async () => {
    vi.spyOn(Storage.prototype, 'getItem').mockImplementation(() => {
      throw new Error('blocked');
    });
    vi.spyOn(Storage.prototype, 'setItem').mockImplementation(() => {
      throw new Error('blocked');
    });
    render(SortTester, ctx());
    const user = await type('a - b.mp4');
    await user.click(screen.getByRole('button', { name: 'Testen' }));
    await screen.findByTestId('sort-results');
  });

  it('restores_last_names', () => {
    localStorage.setItem('vp.sortTest.names', 'zuletzt.mp4');
    render(SortTester, ctx());
    expect(screen.getByLabelText(/Beispielnamen/)).toHaveValue('zuletzt.mp4');
  });
});
