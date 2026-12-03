import { describe, expect, it } from 'vitest';
import { commitStatus, parseCommit } from './build-info';

describe('commitStatus', () => {
  it('same', () => expect(commitStatus('abc123def456', 'abc123def456')).toBe('same'));
  it('same_ignoring_dirty', () => {
    expect(commitStatus('abc123def456-dirty', 'abc123def456')).toBe('same');
    expect(commitStatus('abc123def456', 'abc123def456-dirty')).toBe('same');
  });
  it('same_for_short_prefix', () => expect(commitStatus('abc123d', 'abc123def456')).toBe('same'));
  it('different', () => expect(commitStatus('abc123def456', '111111111111')).toBe('different'));
  it('different_when_only_one_is_dirty', () =>
    expect(commitStatus('abc123def456-dirty', '111111111111')).toBe('different'));
  it('unknown_when_either_side_is_unknown_or_missing', () => {
    expect(commitStatus('unknown', 'abc123def456')).toBe('unknown');
    expect(commitStatus('abc123def456', 'unknown')).toBe('unknown');
    expect(commitStatus(undefined, 'abc123def456')).toBe('unknown');
    expect(commitStatus('abc123def456', null)).toBe('unknown');
    expect(commitStatus('', '')).toBe('unknown');
  });
});

describe('parseCommit', () => {
  it('splits_dirty_suffix', () => {
    expect(parseCommit('abc123def456-dirty')).toMatchObject({
      commit: 'abc123def456',
      dirty: true
    });
    expect(parseCommit('abc123def456')).toMatchObject({ commit: 'abc123def456', dirty: false });
    expect(parseCommit('unknown').url).toBeNull();
  });
});
