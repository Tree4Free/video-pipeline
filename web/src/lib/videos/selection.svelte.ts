import { SvelteSet } from 'svelte/reactivity';
import type { EncodeSelectionRequest } from '#lib/api';
import { toSelectionFilter, type VideoFilters } from './filters';

/** Limits of `POST /videos/encode` (openapi.yaml). */
export const MAX_IDS = 1000;
export const MAX_FILTER = 10_000;

/** Multi-select state of the video list: explicit IDs or “all matches” of the current filter. */
export class VideoSelection {
  ids = new SvelteSet<number>();
  allMatching = $state(false);

  toggle(id: number): void {
    this.allMatching = false;
    if (this.ids.has(id)) this.ids.delete(id);
    else this.ids.add(id);
  }

  /** Header checkbox: (de)select all visible items. */
  setVisible(items: { id: number }[], on: boolean): void {
    this.allMatching = false;
    for (const v of items) {
      if (on) this.ids.add(v.id);
      else this.ids.delete(v.id);
    }
  }

  selectAllMatching(): void {
    this.allMatching = true;
  }

  clear(): void {
    this.ids.clear();
    this.allMatching = false;
  }

  count(total: number | null): number {
    return this.allMatching ? (total ?? this.ids.size) : this.ids.size;
  }

  /** Selection part of a `POST /videos/encode` request. */
  target(filters: VideoFilters): Pick<EncodeSelectionRequest, 'video_ids' | 'filter'> {
    return this.allMatching ? { filter: toSelectionFilter(filters) } : { video_ids: [...this.ids] };
  }

  tooLarge(total: number | null): boolean {
    return this.allMatching ? (total ?? 0) > MAX_FILTER : this.ids.size > MAX_IDS;
  }
}
