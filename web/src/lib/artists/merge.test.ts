import { describe, expect, it } from 'vitest';
import { previewMerge } from './merge';

const target = { name: 'Lena Muster', group: 'jkl' };

describe('previewMerge', () => {
  it('moves_into_target_group_and_folder', () => {
    const r = previewMerge([{ id: 1, stored_path: 'library/mno/Max Beispiel/Regen.mkv' }], target);
    expect(r.moves).toEqual([
      {
        videoId: 1,
        from: 'library/mno/Max Beispiel/Regen.mkv',
        to: 'library/jkl/Lena Muster/Regen.mkv'
      }
    ]);
    expect(r.skipped).toBe(0);
  });

  it('keeps_umlauts_and_spaces_in_names', () => {
    const r = previewMerge(
      [{ id: 2, stored_path: 'library/0-9/3 Doors/Größe & Weite (live).mp4' }],
      { name: 'Ärzte Öl', group: 'abc' }
    );
    expect(r.moves[0]!.to).toBe('library/abc/Ärzte Öl/Größe & Weite (live).mp4');
  });

  it('skips_videos_without_stored_path', () => {
    const r = previewMerge(
      [{ id: 3, stored_path: null }, { id: 4 }, { id: 5, stored_path: 'library/mno/Max/Clip.mkv' }],
      target
    );
    expect(r.skipped).toBe(2);
    expect(r.moves.map((m) => m.videoId)).toEqual([5]);
  });

  it('omits_videos_already_at_target', () => {
    const r = previewMerge([{ id: 6, stored_path: 'library/jkl/Lena Muster/A.mkv' }], target);
    expect(r.moves).toEqual([]);
  });
});
