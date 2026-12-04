import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { ApiError } from '#lib/api';
import type { DeliveredMessage } from '#lib/live/types';
import { sortFailureLabel } from '#lib/labels';
import { errorMessage, failureMessage, sortFailedMessage } from './rename';
import { RENAME_TIMEOUT_MS, RenameTracker } from './rename.svelte';

const problem = (status: number, code?: string, detail?: string) =>
  new ApiError(status, {
    type: 'about:blank',
    title: 'Error',
    status,
    ...(code ? { code } : {}),
    ...(detail ? { detail } : {})
  });

describe('failureMessage', () => {
  it('maps_every_known_code_to_its_label_ignoring_server_detail', () => {
    for (const [code, label] of Object.entries(sortFailureLabel)) {
      expect(failureMessage(code, 'English detail')).toBe(label);
    }
  });
  it('handles_404_and_unknown_codes', () => {
    expect(failureMessage(undefined, 'x', 404)).toBe('Video nicht gefunden.');
    expect(failureMessage('weird', 'boom')).toBe('Fehler „weird“: boom');
    expect(failureMessage('weird')).toBe('Fehler „weird“');
    expect(failureMessage(undefined, 'nur Detail')).toBe('nur Detail');
    expect(failureMessage(undefined, 42)).toBe('Unbekannter Fehler.');
  });
});

describe('errorMessage', () => {
  it('formats_api_errors_errors_and_garbage', () => {
    expect(errorMessage(problem(409, 'target_exists', 'x'))).toBe(sortFailureLabel.target_exists);
    expect(errorMessage(problem(500, undefined, 'Kaputt'))).toBe('Kaputt');
    expect(errorMessage(new Error('netz'))).toBe('netz');
    expect(errorMessage({ foo: 1 })).toBe('Unbekannter Fehler.');
    expect(errorMessage(undefined)).toBe('Unbekannter Fehler.');
  });
});

describe('sortFailedMessage', () => {
  it('reads_strings_only', () => {
    expect(sortFailedMessage({ error: 'target_exists' })).toBe(sortFailureLabel.target_exists);
    expect(sortFailedMessage({ error: 42 })).toBe('Unbekannter Fehler.');
    expect(sortFailedMessage(null)).toBe('Unbekannter Fehler.');
  });
});

const accepted = (id = 'CMD1') => ({
  command_id: id,
  subject: 'vp.library.rename',
  accepted_at: ''
});
const ev = (
  type: string,
  data: Record<string, unknown>,
  cause: string | null,
  videoId?: number
): DeliveredMessage =>
  ({
    type: 'event',
    subscription: 's',
    event: { type, causation_id: cause, data },
    ...(videoId ? { video: { id: videoId, status: 'STORED' } } : {})
  }) as unknown as DeliveredMessage;

describe('RenameTracker', () => {
  let t: RenameTracker;
  beforeEach(() => {
    vi.useFakeTimers();
    t = new RenameTracker();
  });
  afterEach(() => {
    t.dispose();
    vi.useRealTimers();
  });

  it('completes_via_causation_id_and_returns_patch', () => {
    t.start(1, accepted(), 'Neu', 'mkv');
    expect(t.entries[1]?.state).toBe('pending');
    const patch = t.apply(
      ev('library.moved', { to: 'library/a/b/Neu.mkv', reason: 'rename', title: 'Neu' }, 'CMD1')
    );
    expect(patch).toEqual({ videoId: 1, storedPath: 'library/a/b/Neu.mkv', title: 'Neu' });
    expect(t.entries[1]).toMatchObject({ state: 'done', message: 'Umbenannt in „Neu.mkv“' });
  });

  it('fails_on_sort_failed', () => {
    t.start(1, accepted(), 'Neu', 'mkv');
    t.apply(ev('sort.failed', { error: 'target_exists' }, 'CMD1'));
    expect(t.entries[1]).toMatchObject({
      state: 'failed',
      message: `Umbenennen fehlgeschlagen: ${sortFailureLabel.target_exists}`
    });
  });

  it('ignores_foreign_events_and_duplicates', () => {
    t.start(1, accepted(), 'Neu', 'mkv');
    expect(t.apply(ev('sort.failed', { error: 'x' }, 'OTHER'))).toBeNull();
    expect(t.entries[1]?.state).toBe('pending');
    t.apply(ev('sort.failed', { error: 'target_exists' }, 'CMD1'));
    const before = t.entries[1];
    t.apply(ev('library.moved', { to: 'p/Neu.mkv', reason: 'rename' }, 'CMD1'));
    expect(t.entries[1]).toEqual(before);
  });

  it('matches_by_projected_video_id', () => {
    t.start(7, accepted(), 'Neu', 'mkv');
    t.apply(ev('library.moved', { to: 'p/Neu.mkv', reason: 'rename' }, null, 7));
    expect(t.entries[7]?.state).toBe('done');
  });

  it('times_out_and_late_result_overrides', () => {
    t.start(1, accepted(), 'Neu', 'mkv');
    vi.advanceTimersByTime(RENAME_TIMEOUT_MS);
    expect(t.entries[1]).toMatchObject({
      state: 'timeout',
      message: 'Keine Rückmeldung vom Sorter nach 30 s.'
    });
    t.apply(ev('library.moved', { to: 'p/Neu.mkv', reason: 'rename' }, 'CMD1'));
    expect(t.entries[1]?.state).toBe('done');
  });

  it('other_move_reason_patches_without_finishing', () => {
    t.start(1, accepted(), 'Neu', 'mkv');
    const patch = t.apply(
      ev('library.moved', { to: 'x/y.mkv', reason: 'artist_renamed' }, null, 1)
    );
    expect(patch).toEqual({ videoId: 1, storedPath: 'x/y.mkv' });
    expect(t.entries[1]?.state).toBe('pending');
  });

  it('dispose_clears_timers', () => {
    t.start(1, accepted(), 'Neu', 'mkv');
    t.dispose();
    vi.advanceTimersByTime(RENAME_TIMEOUT_MS * 2);
    expect(t.entries[1]?.state).toBe('pending');
  });
});
