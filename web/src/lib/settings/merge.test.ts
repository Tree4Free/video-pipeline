import { describe, expect, it } from 'vitest';
import { getAt, hasAt, mergeDefaults, removeAt, setAt } from './merge';

// Mirrors the cases of `vp_common::config::merge_defaults`.
describe('mergeDefaults', () => {
  it('merges_objects_recursively', () => {
    expect(mergeDefaults({ a: { x: 1, y: 2 }, b: 1 }, { a: { y: 3 } })).toEqual({
      a: { x: 1, y: 3 },
      b: 1
    });
  });
  it('replaces_arrays_and_scalars', () => {
    expect(mergeDefaults({ a: [1, 2], b: 1 }, { a: [3], b: 2 })).toEqual({ a: [3], b: 2 });
  });
  it('null_replaces_default', () => {
    expect(mergeDefaults({ a: { x: 1 } }, { a: null })).toEqual({ a: null });
  });
  it('keeps_unknown_override_keys', () => {
    expect(mergeDefaults({ a: 1 }, { z: 9 })).toEqual({ a: 1, z: 9 });
  });
  it('empty_override_yields_defaults', () => {
    expect(mergeDefaults({ a: { x: 1 } }, {})).toEqual({ a: { x: 1 } });
  });
  it('does_not_mutate_inputs', () => {
    const d = { a: { x: 1 } };
    mergeDefaults(d, { a: { x: 2 } });
    expect(d).toEqual({ a: { x: 1 } });
  });
});

describe('pointer helpers', () => {
  it('get_has_set', () => {
    const v = { a: { b: 1 } };
    expect(getAt(v, '/a/b')).toBe(1);
    expect(hasAt(v, '/a/b')).toBe(true);
    expect(hasAt(v, '/a/c')).toBe(false);
    expect(setAt(v, '/a/c', 2)).toEqual({ a: { b: 1, c: 2 } });
    expect(setAt({}, '/x/y', 1)).toEqual({ x: { y: 1 } });
    expect(v).toEqual({ a: { b: 1 } });
  });
  it('remove_prunes_empty_parents', () => {
    expect(removeAt({ a: { b: 1 }, c: 1 }, '/a/b')).toEqual({ c: 1 });
    expect(removeAt({ a: { b: 1, d: 2 } }, '/a/b')).toEqual({ a: { d: 2 } });
    expect(removeAt({ a: 1 }, '/nope/x')).toEqual({ a: 1 });
  });
});
