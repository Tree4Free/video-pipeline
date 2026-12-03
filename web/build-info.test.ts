import { describe, expect, it } from 'vitest';
import { resolveCommit, type Run } from './build-info';

const SHA = 'abc123def4567890abc123def4567890abc123de';
const noGit: Run = () => {
  throw new Error('git missing');
};
const git =
  (dirtyOut: string): Run =>
  (_cmd, args) =>
    args[0] === 'rev-parse' ? 'abc123def456' : dirtyOut;

describe('resolveCommit', () => {
  it('env_is_shortened_to_12_chars', () => {
    expect(resolveCommit({ VP_GIT_COMMIT: SHA }, noGit)).toEqual({
      commit: 'abc123def456',
      dirty: false
    });
  });
  it('env_dirty_suffix_is_detected', () => {
    expect(resolveCommit({ VP_GIT_COMMIT: `${SHA}-dirty` }, noGit)).toEqual({
      commit: 'abc123def456',
      dirty: true
    });
  });
  it('invalid_env_is_ignored_and_falls_back_to_git', () => {
    expect(resolveCommit({ VP_GIT_COMMIT: '$(rm -rf /)' }, git(''))).toEqual({
      commit: 'abc123def456',
      dirty: false
    });
  });
  it('git_clean_and_dirty', () => {
    expect(resolveCommit({}, git(''))).toEqual({ commit: 'abc123def456', dirty: false });
    expect(resolveCommit({ VP_GIT_COMMIT: '  ' }, git(' M web/x.ts'))).toEqual({
      commit: 'abc123def456',
      dirty: true
    });
  });
  it('git_missing_gives_unknown', () => {
    expect(resolveCommit({}, noGit)).toEqual({ commit: 'unknown', dirty: false });
  });
  it('git_garbage_output_gives_unknown', () => {
    expect(resolveCommit({}, () => 'not a sha')).toEqual({ commit: 'unknown', dirty: false });
  });
  it('status_failure_is_treated_as_clean', () => {
    const run: Run = (_c, args) => {
      if (args[0] === 'rev-parse') return 'abc123def456';
      throw new Error('boom');
    };
    expect(resolveCommit({}, run)).toEqual({ commit: 'abc123def456', dirty: false });
  });
});
