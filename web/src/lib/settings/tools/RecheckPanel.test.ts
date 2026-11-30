import { render, screen, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../../mocks/node';
import { resetMockSession } from '../../../mocks/handlers';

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

import RecheckPanel from './RecheckPanel.svelte';

const ctx = (key: string, merged: Record<string, unknown>) => ({
  key,
  draft: {},
  merged,
  valid: true,
  dirty: true
});
const hash = (distance: number) =>
  ctx('hash-service', {
    matching: { distance_tolerance: distance, quality_tolerance: 50, candidate_min_hits: 8 },
    other: 1
  });

let bodies: unknown[] = [];

describe('RecheckPanel', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
    bodies = [];
    server.events.on('request:start', async ({ request }) => {
      if (request.method === 'POST') bodies.push(await request.clone().json());
    });
  });
  afterEach(() => {
    server.events.removeAllListeners();
    server.resetHandlers();
    server.close();
  });

  const run = async () => {
    const user = userEvent.setup();
    await user.click(screen.getByRole('button', { name: 'Erneut prüfen' }));
    return user;
  };

  it('sends_only_hash_service_thresholds', async () => {
    render(RecheckPanel, hash(25));
    expect(screen.getByTestId('recheck-sent')).toHaveTextContent('distance_tolerance = 25');
    await run();
    await screen.findByTestId('recheck-summary');
    expect(bodies).toEqual([
      { thresholds: { distance_tolerance: 25, quality_tolerance: 50, candidate_min_hits: 8 } }
    ]);
  });

  it('sends_only_analyzer_thresholds_and_omits_missing_values', async () => {
    render(RecheckPanel, ctx('analyzer', { duplicate_decision: { match_percent_duplicate: 90 } }));
    await run();
    await screen.findByTestId('recheck-summary');
    expect(bodies).toEqual([{ thresholds: { match_percent_duplicate: 90 } }]);
  });

  it('sends_duplicate_ids', async () => {
    render(RecheckPanel, hash(25));
    const user = userEvent.setup();
    await user.type(screen.getByLabelText(/Duplikat-IDs/), '1, 2');
    await user.click(screen.getByRole('button', { name: 'Erneut prüfen' }));
    await screen.findByTestId('recheck-summary');
    expect((bodies[0] as { duplicate_ids: number[] }).duplicate_ids).toEqual([1, 2]);
  });

  it('rejects_invalid_ids_client_side', async () => {
    render(RecheckPanel, hash(25));
    await userEvent.setup().type(screen.getByLabelText(/Duplikat-IDs/), 'x');
    expect(screen.getByRole('button', { name: 'Erneut prüfen' })).toBeDisabled();
  });

  it('shows_all_four_change_kinds_and_filters', async () => {
    server.use(
      http.post('/api/v1/duplicates/recheck', () =>
        HttpResponse.json({
          thresholds: {
            distance_tolerance: 25,
            quality_tolerance: 50,
            match_percent_duplicate: 80,
            match_percent_partial: 80,
            candidate_min_hits: 8
          },
          truncated: true,
          pairs: (['unchanged', 'changed', 'dropped', 'added'] as const).map((change, i) => ({
            ...(change === 'added' ? {} : { duplicate_id: i + 1 }),
            video_id: 'A' + i,
            other_video_id: 'B' + i,
            change,
            ...(change === 'added'
              ? {}
              : {
                  before: { match_type: 'perceptual', query_match_pct: 97.5, target_match_pct: 96 }
                }),
            ...(change === 'dropped'
              ? {}
              : { after: { match_type: 'partial', query_match_pct: 40, target_match_pct: 90 } })
          }))
        })
      )
    );
    render(RecheckPanel, hash(25));
    const user = await run();
    const table = await screen.findByTestId('recheck-results');
    for (const c of ['unverändert', 'geändert', 'entfällt', 'neu']) {
      expect(within(table).getAllByText(c).length).toBeGreaterThan(0);
    }
    expect(within(table).getAllByRole('row')).toHaveLength(5);
    expect(table).toHaveTextContent('97,5');
    expect(screen.getByRole('status')).toHaveTextContent('Nur die ersten 100 Videos');
    await user.click(screen.getByRole('button', { name: 'entfällt: 1' }));
    expect(within(table).getAllByRole('row')).toHaveLength(2);
  });

  it('mock_returns_dropped_below_20_and_added_above_40', async () => {
    const { unmount } = render(RecheckPanel, hash(10));
    await run();
    expect(await screen.findByRole('button', { name: /entfällt: [1-9]/ })).toBeInTheDocument();
    unmount();
    render(RecheckPanel, hash(50));
    await run();
    expect(await screen.findByRole('button', { name: 'neu: 1' })).toBeInTheDocument();
  });

  it.each([
    [400, 'Schwellwert ungültig', /Schwellwert ungültig/],
    [404, 'x', /Duplikat-Fall nicht gefunden/],
    [503, 'x', /Matcher nicht erreichbar/],
    [504, 'x', /nicht rechtzeitig/]
  ])('shows_status_%i', async (status, detail, text) => {
    server.use(
      http.post('/api/v1/duplicates/recheck', () =>
        HttpResponse.json(
          { title: 't', status, detail },
          { status, headers: { 'Content-Type': 'application/problem+json' } }
        )
      )
    );
    render(RecheckPanel, hash(25));
    await run();
    expect(await screen.findByRole('alert')).toHaveTextContent(text);
  });
});
