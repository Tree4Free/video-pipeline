import { SvelteSet } from 'svelte/reactivity';
import { api, unwrap } from '#lib/api';
import type { LogEntry, Schemas } from '#lib/api';
import { toQuery, type LogFilters } from './filters';

export const PAGE_SIZE = 100;
/** Upper bound of rows kept in the browser while live (also for the pause buffer). */
export const LIVE_MAX_ROWS = 1000;

export class LogList {
  items: LogEntry[] = $state([]);
  nextCursor: string | null = $state(null);
  loading = $state(false);
  loaded = $state(false);
  error: string | null = $state(null);
  /** Live entries received while paused. */
  pending: LogEntry[] = $state([]);
  /** Entries known to be missing (`logs_dropped`, buffer overflow). */
  missed = $state(0);
  /** Older rows were cut off at `LIVE_MAX_ROWS`. */
  trimmed = $state(false);
  #seq = 0;
  #filters: LogFilters | null = null;

  /** Drops the current list and loads the first page. */
  async load(filters: LogFilters): Promise<void> {
    this.#filters = filters;
    this.items = [];
    this.nextCursor = null;
    this.pending = [];
    this.missed = 0;
    this.trimmed = false;
    await this.#fetch(filters, null);
  }

  reload(): Promise<void> {
    return this.#filters ? this.load(this.#filters) : Promise.resolve();
  }

  async more(): Promise<void> {
    if (!this.nextCursor || this.loading || !this.#filters) return;
    await this.#fetch(this.#filters, this.nextCursor);
  }

  /** A live entry; ids already known are ignored. While paused it goes to the buffer. */
  receive(entry: LogEntry, paused: boolean): void {
    if (this.items.some((e) => e.id === entry.id) || this.pending.some((e) => e.id === entry.id))
      return;
    if (!paused) {
      this.#setItems([entry, ...this.items]);
      return;
    }
    const next = [entry, ...this.pending];
    if (next.length > LIVE_MAX_ROWS) {
      this.missed += next.length - LIVE_MAX_ROWS;
      next.length = LIVE_MAX_ROWS;
    }
    this.pending = next;
  }

  /** Shows the buffered entries in front. */
  flush(): void {
    const known = new SvelteSet(this.items.map((e) => e.id));
    this.#setItems([...this.pending.filter((e) => !known.has(e.id)), ...this.items]);
    this.pending = [];
  }

  noteDropped(count: number): void {
    this.missed += count;
  }

  #setItems(all: LogEntry[]): void {
    if (all.length > LIVE_MAX_ROWS) {
      all = all.slice(0, LIVE_MAX_ROWS);
      this.trimmed = true;
      this.nextCursor = null; // the cursor no longer matches the end of the list
    }
    this.items = all;
  }

  async #fetch(filters: LogFilters, cursor: string | null): Promise<void> {
    const seq = ++this.#seq;
    this.loading = true;
    this.error = null;
    try {
      const page: Schemas['LogPage'] = unwrap(
        await api.GET('/logs', {
          params: {
            query: { ...toQuery(filters), limit: PAGE_SIZE, ...(cursor ? { cursor } : {}) }
          }
        })
      );
      if (seq !== this.#seq) return;
      this.items = cursor ? [...this.items, ...page.items] : page.items;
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
