import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../../mocks/node';
import { resetMockDuplicates, resetMockSession } from '../../../mocks/handlers';
import * as d from '../../../mocks/data';

const h = vi.hoisted(() => ({ id: '1' }));

vi.mock('$app/navigation', () => ({ goto: vi.fn() }));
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

interface Captured {
  body: unknown;
  key: string | null;
}

function captureResolve(): Captured[] {
  const calls: Captured[] = [];
  server.use(
    http.post('/api/v1/duplicates/:id/resolve', async ({ request }) => {
      calls.push({ body: await request.json(), key: request.headers.get('Idempotency-Key') });
      return HttpResponse.json(d.commandAccepted(), { status: 202 });
    })
  );
  return calls;
}

const problem = (status: number, detail: string) =>
  HttpResponse.json(
    { title: 'Fehler', status, detail },
    { status, headers: { 'Content-Type': 'application/problem+json' } }
  );

describe('duplicate detail', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
    resetMockDuplicates();
    h.id = '1';
  });
  afterEach(() => {
    server.resetHandlers();
    server.close();
  });

  it('shows_each_criterion_with_both_values_and_winner_as_text', async () => {
    render(Detail);
    const table = await screen.findByTestId('criteria');
    const rows = within(table).getAllByRole('row').slice(1);
    expect(rows).toHaveLength(5);
    const resolution = within(table).getByRole('row', { name: 'Auflösung' });
    expect(resolution).toHaveTextContent('1920×1080');
    expect(resolution).toHaveTextContent('1280×720');
    expect(resolution).toHaveTextContent('✔ Neu');
    expect(within(table).getByRole('row', { name: 'Dauer' })).toHaveTextContent('＝ gleich');
    expect(screen.getByTestId('verdict')).toHaveTextContent('Neu ist besser');
    expect(screen.getByTestId('thresholds')).toHaveTextContent('Distanz-Toleranz');
  });

  it('renders_thumbnail_pairs_with_matching_t', async () => {
    render(Detail);
    const segments = await screen.findAllByTestId('segment');
    expect(segments).toHaveLength(2);
    const imgs = within(segments[0]!).getAllByRole('img');
    expect(imgs[0]).toHaveAttribute('src', '/api/v1/videos/4712/thumbnail?t=12&width=320');
    expect(imgs[1]).toHaveAttribute('src', '/api/v1/videos/4711/thumbnail?t=12.5&width=320');
    const second = within(segments[1]!).getAllByRole('img');
    expect(second[0]).toHaveAttribute('src', expect.stringContaining('t=95&'));
    expect(second[1]).toHaveAttribute('src', expect.stringContaining('t=96&'));
  });

  it('criteria_with_unknown_names_do_not_crash', async () => {
    server.use(
      http.get('/api/v1/duplicates/:id', () => {
        const base = d.duplicateDetails[0]!;
        const item = { new_value: 1, existing_value: 2, winner: 'bogus' };
        return HttpResponse.json({
          ...base,
          comparison: {
            new_is_better: true,
            criteria: [
              { ...item, name: undefined },
              { ...item, name: undefined },
              { ...item, name: 'mystery' }
            ]
          }
        });
      })
    );
    render(Detail);
    const table = await screen.findByTestId('criteria');
    expect(within(table).getAllByRole('row').slice(1)).toHaveLength(3);
  });

  it('comparison_null_shows_hint', async () => {
    h.id = '3';
    render(Detail);
    expect(await screen.findByText('Kein Vergleich verfügbar.')).toBeInTheDocument();
    expect(screen.queryByTestId('criteria')).toBeNull();
  });

  it.each([
    ['Neue Datei übernehmen', 'replace'],
    ['Neue Datei verwerfen', 'discard'],
    ['Kein Duplikat', 'not_duplicate'],
    ['Später entscheiden', 'defer']
  ])('%s sends %s only after confirmation', async (label, action) => {
    const calls = captureResolve();
    const user = userEvent.setup();
    render(Detail);
    await user.click(await screen.findByRole('button', { name: label }));
    expect(calls).toHaveLength(0);
    const dialog = screen.getByRole('dialog', { name: label });
    await user.type(within(dialog).getByLabelText(/Notiz/), 'weil');
    await user.click(within(dialog).getByRole('button', { name: 'Abbrechen' }).nextElementSibling!);
    await vi.waitFor(() => expect(calls).toHaveLength(1));
    expect(calls[0]!.body).toEqual({ action, note: 'weil' });
    expect(calls[0]!.key).toBeTruthy();
    expect(await screen.findByRole('status')).toHaveTextContent('Entscheidung gesendet');
  });

  it('cancel_sends_nothing', async () => {
    const calls = captureResolve();
    const user = userEvent.setup();
    render(Detail);
    await user.click(await screen.findByRole('button', { name: 'Neue Datei verwerfen' }));
    await user.click(
      within(screen.getByRole('dialog', { name: 'Neue Datei verwerfen' })).getByRole('button', {
        name: 'Abbrechen'
      })
    );
    expect(calls).toHaveLength(0);
    await vi.waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
  });

  it('409_is_shown', async () => {
    server.use(
      http.post('/api/v1/duplicates/:id/resolve', () => problem(409, 'Fall bereits entschieden'))
    );
    const user = userEvent.setup();
    render(Detail);
    await user.click(await screen.findByRole('button', { name: 'Kein Duplikat' }));
    const dialog = screen.getByRole('dialog', { name: 'Kein Duplikat' });
    await user.click(within(dialog).getAllByRole('button')[1]!);
    expect(await screen.findByRole('alert')).toHaveTextContent('Fall wurde bereits entschieden');
  });

  it('503_is_shown', async () => {
    server.use(
      http.post('/api/v1/duplicates/:id/resolve', () => problem(503, 'NATS nicht erreichbar'))
    );
    const user = userEvent.setup();
    render(Detail);
    await user.click(await screen.findByRole('button', { name: 'Später entscheiden' }));
    const dialog = screen.getByRole('dialog', { name: 'Später entscheiden' });
    await user.click(within(dialog).getAllByRole('button')[1]!);
    expect(await screen.findByRole('alert')).toHaveTextContent('NATS nicht erreichbar');
  });

  it('resolved_case_has_no_actions', async () => {
    server.use(
      http.get('/api/v1/duplicates/:id', () =>
        HttpResponse.json({
          ...d.duplicateDetails[0]!,
          status: 'REPLACED',
          resolved_by: 'admin',
          resolved_at: '2026-11-23T20:00:00Z'
        })
      )
    );
    render(Detail);
    expect(await screen.findByText('ersetzt')).toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Neue Datei übernehmen' })).toBeNull();
    expect(screen.getByText(/entschieden von admin/)).toBeInTheDocument();
  });
});
