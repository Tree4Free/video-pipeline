import { api, unwrap } from '#lib/api';
import type { Schemas } from '#lib/api';
import { toApiQuery, type VideoFilters } from './filters';

export const PAGE_SIZE = 50;

export class VideoList {
  items: Schemas['VideoSummary'][] = $state([]);
  total: number | null = $state(null);
  nextCursor: string | null = $state(null);
  loading = $state(false);
  loaded = $state(false);
  error: string | null = $state(null);
  #seq = 0;
  #filters: VideoFilters | null = null;

  /** Drops the current list and loads the first page. */
  async reload(filters: VideoFilters): Promise<void> {
    this.#filters = filters;
    this.items = [];
    this.nextCursor = null;
    this.total = null;
    await this.#fetch(filters, null);
  }

  /** Replaces fields of a loaded row (live updates); no-op for unknown IDs. */
  patch(id: number, fields: Partial<Schemas['VideoSummary']>): void {
    this.items = this.items.map((v) => (v.id === id ? { ...v, ...fields } : v));
  }

  async loadMore(): Promise<void> {
    if (!this.nextCursor || this.loading || !this.#filters) return;
    await this.#fetch(this.#filters, this.nextCursor);
  }

  async #fetch(filters: VideoFilters, cursor: string | null): Promise<void> {
    const seq = ++this.#seq;
    this.loading = true;
    this.error = null;
    try {
      const page: Schemas['VideoPage'] = unwrap(
        await api.GET('/videos', {
          params: {
            query: { ...toApiQuery(filters), limit: PAGE_SIZE, ...(cursor ? { cursor } : {}) }
          }
        })
      );
      if (seq !== this.#seq) return; // superseded by a newer request
      const got = page.items ?? [];
      this.items = cursor ? [...this.items, ...got] : got;
      this.nextCursor = page.next_cursor;
      this.total = page.total ?? null;
    } catch (e) {
      if (seq !== this.#seq) return;
      this.error = e instanceof Error ? e.message : String(e);
    } finally {
      if (seq === this.#seq) {
        this.loading = false;
        this.loaded = true;
      }
    }
  }
}
