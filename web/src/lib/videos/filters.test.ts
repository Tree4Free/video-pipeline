import { describe, expect, it } from 'vitest';
import { parseFilters, toSearch } from '#lib/url-state';
import {
  VIDEO_FILTER_SPEC as SPEC,
  filtersFromSelection,
  toApiQuery,
  toSelectionFilter,
  type VideoFilters
} from './filters';

const parse = (qs: string) => parseFilters<VideoFilters>(new URLSearchParams(qs), SPEC);

describe('encode filters', () => {
  it('roundtrips_url_for_new_fields', () => {
    const qs =
      '?encode_status=NONE&encode_status=FAILED&min_size_bytes=1048576&max_size_bytes=5000&codec=h264&codec=hevc&exclude_codec=av1&min_bits_per_pixel=0.1&max_bits_per_pixel=0.5';
    const f = parse(qs);
    expect(f.encode_status).toEqual(['NONE', 'FAILED']);
    expect(f.min_size_bytes).toBe(1048576);
    expect(f.codec).toEqual(['h264', 'hevc']);
    expect(f.max_bits_per_pixel).toBe(0.5);
    expect(toSearch(f, SPEC)).toBe(qs);
  });

  it('api_query_uses_api_names', () => {
    const q = toApiQuery(parse('?encode_status=DONE&exclude_codec=av1&min_size_bytes=10'));
    expect(q).toMatchObject({
      encode_status: ['DONE'],
      exclude_codec: ['av1'],
      min_size_bytes: 10
    });
  });

  it('selection_filter_omits_sort_and_empty_and_converts_dates', () => {
    const f = parse('?status=STORED&sort=size_bytes&created_from=2026-11-01&created_to=2026-11-02');
    expect(toSelectionFilter(f)).toEqual({
      status: ['STORED'],
      created_from: '2026-11-01T00:00:00Z',
      created_to: '2026-11-02T23:59:59Z'
    });
  });

  it('filters_from_selection_builds_list_url', () => {
    const f = filtersFromSelection({
      encode_status: ['NONE'],
      min_size_bytes: 1000,
      exclude_codec: ['av1'],
      created_from: '2026-11-01T00:00:00Z'
    });
    expect(toSearch(f, SPEC)).toBe(
      '?encode_status=NONE&min_size_bytes=1000&exclude_codec=av1&created_from=2026-11-01'
    );
    expect(toSelectionFilter(f)).toMatchObject({ encode_status: ['NONE'], min_size_bytes: 1000 });
  });
});
