import { describe, expect, it } from 'vitest';
import { diffJson } from './diff';

describe('diffJson', () => {
  it('reports_changed_added_removed', () => {
    const a = { x: 1, y: { z: 1 }, gone: true };
    const b = { x: 2, y: { z: 1, n: 5 }, fresh: 'a' };
    expect(diffJson(a, b)).toEqual([
      { pointer: '/fresh', kind: 'added', after: 'a' },
      { pointer: '/gone', kind: 'removed', before: true },
      { pointer: '/x', kind: 'changed', before: 1, after: 2 },
      { pointer: '/y/n', kind: 'added', after: 5 }
    ]);
  });
  it('arrays_are_compared_as_a_whole', () => {
    expect(diffJson({ l: [1, 2] }, { l: [1, 3] })).toEqual([
      { pointer: '/l', kind: 'changed', before: [1, 2], after: [1, 3] }
    ]);
    expect(diffJson({ l: [1, 2] }, { l: [1, 2] })).toEqual([]);
  });
  it('escapes_pointer_segments', () => {
    expect(diffJson({}, { 'a/b': 1 })[0]?.pointer).toBe('/a~1b');
  });
  it('equal_values_yield_no_changes', () => {
    expect(diffJson({ a: { b: [1] } }, { a: { b: [1] } })).toEqual([]);
  });
});
