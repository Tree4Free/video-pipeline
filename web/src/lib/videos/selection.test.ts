import { describe, expect, it } from 'vitest';
import { parseFilters } from '#lib/url-state';
import { VIDEO_FILTER_SPEC, type VideoFilters } from './filters';
import { MAX_FILTER, MAX_IDS, VideoSelection } from './selection.svelte';

const filters = parseFilters<VideoFilters>(
  new URLSearchParams('?encode_status=NONE&sort=size_bytes'),
  VIDEO_FILTER_SPEC
);

describe('VideoSelection', () => {
  it('toggle_and_target_use_ids', () => {
    const s = new VideoSelection();
    s.toggle(1);
    s.toggle(2);
    s.toggle(1);
    expect(s.count(10)).toBe(1);
    expect(s.target(filters)).toEqual({ video_ids: [2] });
  });

  it('set_visible_selects_and_deselects_all', () => {
    const s = new VideoSelection();
    s.setVisible([{ id: 1 }, { id: 2 }], true);
    expect(s.count(null)).toBe(2);
    s.setVisible([{ id: 1 }, { id: 2 }], false);
    expect(s.count(null)).toBe(0);
  });

  it('all_matching_targets_filter_without_sort', () => {
    const s = new VideoSelection();
    s.toggle(1);
    s.selectAllMatching();
    expect(s.count(120)).toBe(120);
    expect(s.target(filters)).toEqual({ filter: { encode_status: ['NONE'] } });
    s.toggle(5);
    expect(s.allMatching).toBe(false);
  });

  it('clear_resets_everything', () => {
    const s = new VideoSelection();
    s.toggle(1);
    s.selectAllMatching();
    s.clear();
    expect(s.count(5)).toBe(0);
    expect(s.allMatching).toBe(false);
  });

  it('limits', () => {
    const s = new VideoSelection();
    for (let i = 0; i <= MAX_IDS; i++) s.toggle(i);
    expect(s.tooLarge(null)).toBe(true);
    s.clear();
    s.selectAllMatching();
    expect(s.tooLarge(MAX_FILTER)).toBe(false);
    expect(s.tooLarge(MAX_FILTER + 1)).toBe(true);
  });
});
