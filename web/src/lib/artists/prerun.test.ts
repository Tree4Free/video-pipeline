import { describe, expect, it } from 'vitest';
import { forecast, toImportRequest, toRow, type CandidateRow } from './prerun.svelte';

const row = (over: Partial<CandidateRow> = {}): CandidateRow => ({
  name: 'A',
  edited: 'A',
  action: 'import',
  aliasOf: null,
  suggested: false,
  file_count: 1,
  examples: [],
  known: false,
  similar_to: [],
  ...over
});

describe('toRow', () => {
  it('skips_known_candidates', () => {
    const r = toRow({ name: 'Lena', file_count: 3, known: true });
    expect(r.action).toBe('skip');
  });
  it('suggests_alias_for_similar_candidates', () => {
    const r = toRow({
      name: 'Lena M',
      file_count: 3,
      known: false,
      similar_to: [{ id: 1, name: 'Lena' }]
    });
    expect(r).toMatchObject({ action: 'alias', aliasOf: { id: 1 }, suggested: true });
  });
  it('imports_plain_candidates', () => {
    expect(toRow({ name: 'X', file_count: 1, known: false })).toMatchObject({
      action: 'import',
      aliasOf: null
    });
  });
});

describe('toImportRequest', () => {
  it('trims_names_omits_skipped_and_sets_alias_of', () => {
    const plan = toImportRequest([
      row({ name: 'a', edited: '  Alpha ' }),
      row({ name: 'b', edited: 'Beta', action: 'alias', aliasOf: { id: 7, name: 'B' } }),
      row({ name: 'c', edited: 'Gamma', action: 'skip' })
    ]);
    expect(plan.request).toEqual({ artists: [{ name: 'Alpha' }, { name: 'Beta', alias_of: 7 }] });
    expect(plan.merged).toEqual([]);
    expect(plan.invalid).toEqual([]);
  });
  it('merges_duplicates_ignoring_case_and_keeps_alias_of', () => {
    const plan = toImportRequest([
      row({ name: 'a', edited: 'Alpha' }),
      row({ name: 'b', edited: ' alpha ', action: 'alias', aliasOf: { id: 2, name: 'X' } })
    ]);
    expect(plan.request.artists).toEqual([{ name: 'Alpha', alias_of: 2 }]);
    expect(plan.merged).toEqual(['alpha']);
  });
  it('reports_empty_names_and_alias_without_target', () => {
    const plan = toImportRequest([
      row({ name: 'a', edited: '   ' }),
      row({ name: 'b', edited: 'B', action: 'alias' })
    ]);
    expect(plan.invalid).toEqual(['a', 'b']);
    expect(plan.request.artists).toEqual([]);
  });
});

describe('forecast', () => {
  it('follows_the_edits', () => {
    const rows = [
      row({ file_count: 10 }),
      row({ file_count: 4, action: 'skip' }),
      row({ file_count: 5, action: 'skip', known: true })
    ];
    expect(forecast(rows, 20)).toEqual({ importFiles: 10, skipFiles: 9, unorganized: 24 });
  });
});
