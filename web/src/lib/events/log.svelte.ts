import { api, unwrap } from '$lib/api';
import type { Schemas } from '$lib/api';
import { toQuery, type EventFilters } from './filters';

export const PAGE_SIZE = 100;

export class EventLog {
  items: Schemas['EventEnvelope'][] = $state([]);
  nextCursor: string | null = $state(null);
  loading = $state(false);
  loaded = $state(false);
  error: string | null = $state(null);
  #seq = 0;
  #filters: EventFilters | null = null;

  /** Drops the current list and loads the first page. */
  async load(filters: EventFilters): Promise<void> {
    this.#filters = filters;
    this.items = [];
    this.nextCursor = null;
    await this.#fetch(filters, null);
  }

  async more(): Promise<void> {
    if (!this.nextCursor || this.loading || !this.#filters) return;
    await this.#fetch(this.#filters, this.nextCursor);
  }

  /** Puts already-known events in front (live buffer); ids already listed are skipped. */
  prepend(events: Schemas['EventEnvelope'][]): void {
    const have = this.items.map((e) => e.id);
    this.items = [...events.filter((e) => !have.includes(e.id)), ...this.items];
  }

  async #fetch(filters: EventFilters, cursor: string | null): Promise<void> {
    const seq = ++this.#seq;
    this.loading = true;
    this.error = null;
    try {
      const page: Schemas['EventPage'] = unwrap(
        await api.GET('/events', {
          params: {
            query: { ...toQuery(filters), limit: PAGE_SIZE, ...(cursor ? { cursor } : {}) }
          }
        })
      );
      if (seq !== this.#seq) return;
      const got = page.items ?? [];
      this.items = cursor ? [...this.items, ...got] : got;
      this.nextCursor = page.next_cursor;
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
