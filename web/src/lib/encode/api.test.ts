import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { http, HttpResponse } from 'msw';
import { server } from '../../mocks/node';
import { resetMockSession } from '../../mocks/handlers';
import * as d from '../../mocks/data';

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

import {
  loadProfileNames,
  policyFromConfig,
  previewEncodeRules,
  reencodeCandidates,
  retryEncodes,
  summarizeSelection,
  videosHref
} from './api';
import { filtersFromSelection, VIDEO_FILTER_SPEC } from '#lib/videos/filters';
import { parseFilters } from '#lib/url-state';

const acc = d.commandAccepted('vp.encode.select');
const problem = (status: number, detail: string) =>
  HttpResponse.json(
    { title: 'Error', status, detail },
    { status, headers: { 'Content-Type': 'application/problem+json' } }
  );

describe('encode api helpers', () => {
  beforeEach(() => {
    server.listen({ onUnhandledRequest: 'error' });
    resetMockSession(true);
  });
  afterEach(() => {
    server.resetHandlers();
    server.close();
  });

  it('summarize_groups_reasons_and_pluralizes', () => {
    expect(summarizeSelection({ items: [acc], skipped: [] })).toBe('1 Video übernommen');
    expect(
      summarizeSelection({
        items: [acc, acc, acc],
        skipped: [
          { video_id: 1, reason: 'reencode_not_confirmed' },
          { video_id: 2, reason: 'not_in_library' },
          { video_id: 3, reason: 'reencode_not_confirmed' }
        ]
      })
    ).toBe('3 Videos übernommen; 3 übersprungen: 2× bereits kodiert, 1× nicht in der Bibliothek');
  });

  it('reencode_candidates_returns_unconfirmed_ids', () => {
    expect(
      reencodeCandidates({
        items: [],
        skipped: [
          { video_id: 7, reason: 'reencode_not_confirmed' },
          { video_id: 8, reason: 'already_active' }
        ]
      })
    ).toEqual([7]);
  });

  it('profile_names_fall_back_to_defaults_and_empty_on_error', async () => {
    expect(await loadProfileNames()).toContain('av1-svt-essential');
    server.use(
      http.get('/api/v1/settings/encoder', () => HttpResponse.json({ nope: 1 }, { status: 500 }))
    );
    expect(await loadProfileNames()).toEqual([]);
  });

  it('profile_names_use_stored_config', async () => {
    server.use(
      http.get('/api/v1/settings/encoder', () =>
        HttpResponse.json({
          key: 'encoder',
          revision: 1,
          value: { profiles: { zeta: {} } },
          schema_ref: 'x',
          updated_at: d.videos[0]!.updated_at,
          updated_by: 'a',
          comment: null
        })
      )
    );
    expect(await loadProfileNames()).toContain('zeta');
  });

  it('retry_collects_409_instead_of_throwing', async () => {
    server.use(
      http.post('/api/v1/videos/2/jobs/retry', () => problem(409, 'läuft')),
      http.post('/api/v1/videos/1/jobs/retry', () => HttpResponse.json(acc, { status: 202 }))
    );
    expect(await retryEncodes([1, 2], 'p')).toEqual({
      ok: [1],
      failed: [{ id: 2, message: 'nicht wiederholbar' }]
    });
  });

  it('policy_from_config_reads_section_or_null', () => {
    const p = { mode: 'rules', min_size_mb: 1, min_bits_per_pixel: 0.1, skip_codecs: ['av1'] };
    expect(policyFromConfig({ encode_policy: p })).toEqual(p);
    expect(policyFromConfig({})).toBeNull();
    expect(policyFromConfig({ encode_policy: { ...p, mode: 'x' } })).toBeNull();
    expect(policyFromConfig({ encode_policy: { ...p, min_size_mb: '1' } })).toBeNull();
    expect(policyFromConfig({ encode_policy: { ...p, skip_codecs: [1] } })).toBeNull();
  });

  it('videos_href_round_trips_filter', () => {
    const filter = {
      status: ['STORED' as const],
      encode_status: ['NONE' as const],
      min_size_bytes: 1048576,
      exclude_codec: ['av1']
    };
    const href = videosHref(filter);
    expect(href.startsWith('/videos?')).toBe(true);
    const back = parseFilters(
      new URLSearchParams(href.slice('/videos?'.length)),
      VIDEO_FILTER_SPEC
    );
    expect(back).toEqual(filtersFromSelection(filter));
  });

  it('preview_without_draft_sends_no_query', async () => {
    let search = 'unset';
    server.use(
      http.get('/api/v1/encode/preview', ({ request }) => {
        search = new URL(request.url).search;
        return HttpResponse.json({
          source: 'stored',
          policy: { mode: 'rules', min_size_mb: 1024, min_bits_per_pixel: 0.05, skip_codecs: [] },
          count: 0,
          total_size_bytes: 0,
          filter: null
        });
      })
    );
    expect((await previewEncodeRules()).source).toBe('stored');
    expect(search).toBe('');
  });

  it('preview_with_draft_sends_all_fields', async () => {
    const res = await previewEncodeRules({
      mode: 'rules',
      min_size_mb: 100,
      min_bits_per_pixel: 0.2,
      skip_codecs: []
    });
    expect(res.source).toBe('draft');
    expect(res.policy.skip_codecs).toEqual([]);
    expect(res.count).toBe(1);
  });
});
