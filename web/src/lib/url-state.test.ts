import { describe, expect, it } from 'vitest';
import {
  countActive,
  defaultFilters,
  fromLocalInput,
  parseFilters,
  toLocalInput,
  toSearch,
  type FilterSpec
} from './url-state';

interface F {
  s: string;
  a: string[];
  n: number | null;
  b: boolean | null;
  e: string;
  d: string;
}
const spec: FilterSpec<F> = {
  s: { type: 'string' },
  a: { type: 'string[]' },
  n: { type: 'number' },
  b: { type: 'boolean' },
  e: { type: 'enum', values: ['x', 'y'], default: 'x' },
  d: { type: 'date' }
};
const url = (q: string) => new URL(`http://h/p${q}`);

describe('url-state', () => {
  it('round_trips_all_field_types', () => {
    const f: F = { s: 'a b&c', a: ['A', 'B'], n: 3.5, b: false, e: 'y', d: '2026-11-01' };
    const search = toSearch(f, spec);
    expect(search).toBe('?s=a+b%26c&a=A&a=B&n=3.5&b=false&e=y&d=2026-11-01');
    expect(parseFilters(url(search), spec)).toEqual(f);
  });

  it('omits_empty_values_and_defaults', () => {
    expect(toSearch(defaultFilters(spec), spec)).toBe('');
    expect(toSearch({ ...defaultFilters(spec), e: 'x', s: '' }, spec)).toBe('');
  });

  it('ignores_invalid_values', () => {
    const f = parseFilters(url('?n=abc&b=maybe&e=zzz&d=2026-13-99&d2=1&unknown=1'), spec);
    expect(f).toEqual(defaultFilters(spec));
    expect(parseFilters(url('?d=11.11.2026'), spec).d).toBe('');
  });

  it('keeps_repeated_params_deduplicated', () => {
    expect(parseFilters(url('?a=A&a=B&a=A&a='), spec).a).toEqual(['A', 'B']);
  });

  it('counts_active_fields', () => {
    const f = { ...defaultFilters(spec), a: ['A'], b: true };
    expect(countActive(f, spec)).toBe(2);
    expect(countActive(f, spec, ['n', 'b'])).toBe(1);
  });

  it('round_trips_datetime_normalised_to_utc', () => {
    const dspec: FilterSpec<{ t: string }> = { t: { type: 'datetime' } };
    const f = parseFilters(url('?t=2026-11-01T10:00:00%2B01:00'), dspec);
    expect(f.t).toBe('2026-11-01T09:00:00.000Z');
    expect(parseFilters(url(toSearch(f, dspec)), dspec)).toEqual(f);
    expect(parseFilters(url('?t=gestern'), dspec).t).toBe('');
    expect(toSearch({ t: '' }, dspec)).toBe('');
  });

  it('converts_local_input_and_utc_both_ways', () => {
    const iso = fromLocalInput('2026-11-01T10:30');
    expect(iso).toBe(new Date(2026, 10, 1, 10, 30).toISOString());
    expect(toLocalInput(iso)).toBe('2026-11-01T10:30');
    expect(fromLocalInput('')).toBe('');
    expect(fromLocalInput('nonsense')).toBe('');
    expect(toLocalInput('nonsense')).toBe('');
  });
});
