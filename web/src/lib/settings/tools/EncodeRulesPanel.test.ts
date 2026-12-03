import { render, screen, waitFor, within } from '@testing-library/svelte';
import userEvent from '@testing-library/user-event';
import { http, HttpResponse } from 'msw';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { server } from '../../../mocks/node';
import { resetMockSession } from '../../../mocks/handlers';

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

import EncodeRulesPanel from './EncodeRulesPanel.svelte';

const policy = (over: Record<string, unknown> = {}) => ({
  mode: 'rules',
  min_size_mb: 100,
  min_bits_per_pixel: 0.05,
  skip_codecs: ['av1'],
  ...over
});
const ctx = (
  over: Record<string, unknown> = {},
  flags: { valid?: boolean; dirty?: boolean } = {}
) => ({
  key: 'analyzer',
  draft: {},
  merged: { encode_policy: policy(over) },
  valid: true,
  dirty: false,
  ...flags
});

let urls: URL[] = [];
let posts: { body: unknown; key: string | null }[] = [];

describe('EncodeRulesPanel', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
    urls = [];
    posts = [];
    server.events.on('request:start', async ({ request }) => {
      const url = new URL(request.url);
      if (request.method === 'GET' && url.pathname.endsWith('/encode/preview')) urls.push(url);
      if (request.method === 'POST') {
        posts.push({
          body: await request.clone().json(),
          key: request.headers.get('Idempotency-Key')
        });
      }
    });
  });
  afterEach(() => {
    server.events.removeAllListeners();
    server.resetHandlers();
    server.close();
  });

  it('sends_draft_values_as_query', async () => {
    render(EncodeRulesPanel, ctx({ skip_codecs: ['av1', 'hevc'], min_bits_per_pixel: 0.1 }));
    await screen.findByTestId('encode-rules-summary');
    const p = urls[0]!.searchParams;
    expect(p.get('mode')).toBe('rules');
    expect(p.get('min_size_mb')).toBe('100');
    expect(p.get('min_bits_per_pixel')).toBe('0.1');
    expect(p.getAll('skip_codecs')).toEqual(['av1', 'hevc']);
    expect(screen.getByTestId('encode-rules-sent')).toHaveTextContent('min_size_mb = 100');
  });

  it('sends_empty_skip_codecs_as_empty_value', async () => {
    render(EncodeRulesPanel, ctx({ skip_codecs: [] }));
    await screen.findByTestId('encode-rules-summary');
    expect(urls[0]!.search).toContain('skip_codecs=');
    expect(urls[0]!.searchParams.getAll('skip_codecs')).toEqual(['']);
  });

  it('shows_count_size_and_link', async () => {
    render(EncodeRulesPanel, ctx());
    const summary = await screen.findByTestId('encode-rules-summary');
    expect(summary).toHaveTextContent(/1 Video, .*(nicht kodiert, Regeln erfüllt)/);
    const href = within(summary)
      .getByRole('link', { name: 'Treffer anzeigen' })
      .getAttribute('href')!;
    expect(href).toMatch(/^\/videos\?/);
    expect(href).toContain('encode_status=NONE');
    expect(href).toContain('exclude_codec=av1');
  });

  it('confirm_posts_filter_once_with_idempotency_key', async () => {
    render(EncodeRulesPanel, ctx());
    await screen.findByTestId('encode-rules-summary');
    const user = userEvent.setup();
    await user.click(screen.getByRole('button', { name: 'Regeln auf Bestand anwenden' }));
    await user.click(await screen.findByRole('button', { name: '1 Video einreihen' }));
    expect(await screen.findByRole('status')).toHaveTextContent('1 Video übernommen');
    expect(posts).toHaveLength(1);
    expect(posts[0]!.key).toBeTruthy();
    expect(posts[0]!.body).toMatchObject({
      action: 'queue',
      filter: {
        status: ['STORED', 'UNORGANIZED'],
        encode_status: ['NONE'],
        exclude_codec: ['av1'],
        min_size_bytes: 100 * 1_048_576
      }
    });
  });

  it('cancel_sends_no_post', async () => {
    render(EncodeRulesPanel, ctx());
    await screen.findByTestId('encode-rules-summary');
    const user = userEvent.setup();
    await user.click(screen.getByRole('button', { name: 'Regeln auf Bestand anwenden' }));
    await user.click(await screen.findByRole('button', { name: 'Abbrechen' }));
    expect(posts).toHaveLength(0);
  });

  it('dirty_blocks_apply', async () => {
    render(EncodeRulesPanel, ctx({}, { dirty: true }));
    await screen.findByTestId('encode-rules-summary');
    expect(screen.getByRole('button', { name: 'Regeln auf Bestand anwenden' })).toBeDisabled();
    expect(screen.getByText(/Erst speichern/)).toBeInTheDocument();
  });

  it('stale_preview_blocks_apply', async () => {
    const { rerender } = render(EncodeRulesPanel, ctx());
    await screen.findByTestId('encode-rules-summary');
    await rerender(ctx({ min_size_mb: 5 }));
    await waitFor(() => expect(screen.getByRole('status')).toHaveTextContent(/Vorschau veraltet/));
    expect(screen.getByRole('button', { name: 'Regeln auf Bestand anwenden' })).toBeDisabled();
    await userEvent.setup().click(screen.getByRole('button', { name: 'Vorschau' }));
    await waitFor(() =>
      expect(screen.getByRole('button', { name: 'Regeln auf Bestand anwenden' })).toBeEnabled()
    );
    expect(urls).toHaveLength(2);
  });

  it('mode_off_shows_hint_instead_of_apply', async () => {
    render(EncodeRulesPanel, ctx({ mode: 'off' }));
    expect(await screen.findByTestId('encode-rules-off')).toHaveTextContent('mode: off');
    expect(screen.queryByRole('button', { name: 'Regeln auf Bestand anwenden' })).toBeNull();
  });

  it('invalid_draft_sends_no_preview', async () => {
    render(EncodeRulesPanel, ctx({}, { valid: false }));
    expect(screen.getByRole('button', { name: 'Vorschau' })).toBeDisabled();
    expect(urls).toHaveLength(0);
  });

  it('missing_policy_sends_no_preview', () => {
    render(EncodeRulesPanel, { ...ctx(), merged: {} });
    expect(screen.getByRole('button', { name: 'Vorschau' })).toBeDisabled();
    expect(urls).toHaveLength(0);
  });

  it('too_many_hits_block_apply', async () => {
    server.use(
      http.get('/api/v1/encode/preview', () =>
        HttpResponse.json({
          source: 'draft',
          policy: policy(),
          count: 10_001,
          total_size_bytes: 1,
          filter: { encode_status: ['NONE'] }
        })
      )
    );
    render(EncodeRulesPanel, ctx());
    await screen.findByTestId('encode-rules-summary');
    expect(screen.getByRole('button', { name: 'Regeln auf Bestand anwenden' })).toBeDisabled();
    expect(screen.getByText(/Mehr als 10\.000 Treffer/)).toBeInTheDocument();
  });

  it('preview_503_shows_alert', async () => {
    server.use(
      http.get('/api/v1/encode/preview', () =>
        HttpResponse.json(
          { title: 'Service Unavailable', status: 503, detail: 'x' },
          { status: 503, headers: { 'Content-Type': 'application/problem+json' } }
        )
      )
    );
    render(EncodeRulesPanel, ctx());
    expect(await screen.findByRole('alert')).toHaveTextContent('503');
  });
});
