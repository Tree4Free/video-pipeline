import { api, unwrap } from '#lib/api';
import { previewEncodeRules, type EncodePreview } from '#lib/encode/api';
import type { EncodeProgress, EventEnvelope, Schemas } from '#lib/api';

export type Dashboard = Schemas['Dashboard'];
export type DashboardWindow = '1h' | '24h' | '7d' | '30d';

/** Event types that end an encode (see schemas/catalog.json). */
const ENCODE_END = new Set(['encode.completed', 'encode.failed']);
export const RELOAD_DEBOUNCE_MS = 2000;

/** Replaces the entry with the same `video_id`, or appends. Returns a new array. */
export function upsertEncode(list: EncodeProgress[], p: EncodeProgress): EncodeProgress[] {
  const i = list.findIndex((e) => e.video_id === p.video_id);
  if (i < 0) return [...list, p];
  return list.map((e, j) => (j === i ? p : e));
}

export function removeEncode(list: EncodeProgress[], videoId: number): EncodeProgress[] {
  return list.filter((e) => e.video_id !== videoId);
}

/** Extracts `video_id` from an event: `data.video_id` or subject `video/<id>`. */
export function eventVideoId(env: EventEnvelope): number | null {
  const d = env.data as { video_id?: unknown } | null | undefined;
  if (d && typeof d.video_id === 'number') return d.video_id;
  const m = /^video\/(\d+)$/.exec(env.subject ?? '');
  return m ? Number(m[1]) : null;
}

export class DashboardState {
  data: Dashboard | null = $state(null);
  error: string | null = $state(null);
  /** Stored encode rules applied to the library; `null` if unavailable. */
  preview: EncodePreview | null = $state(null);
  window: DashboardWindow = $state('24h');

  #timer: ReturnType<typeof setTimeout> | undefined;

  async load(): Promise<void> {
    const [dash, prev] = await Promise.allSettled([
      api.GET('/dashboard', { params: { query: { window: this.window } } }),
      previewEncodeRules()
    ]);
    this.preview = prev.status === 'fulfilled' ? prev.value : null;
    try {
      if (dash.status === 'rejected') throw dash.reason;
      this.data = unwrap(dash.value);
      this.error = null;
    } catch (e) {
      this.error = e instanceof Error ? e.message : String(e);
    }
  }

  applyProgress(p: EncodeProgress): void {
    if (!this.data) return;
    this.data = { ...this.data, active_encodes: upsertEncode(this.data.active_encodes, p) };
  }

  applyEvent(env: EventEnvelope): void {
    if (ENCODE_END.has(env.type) && this.data) {
      const id = eventVideoId(env);
      if (id != null) {
        this.data = { ...this.data, active_encodes: removeEncode(this.data.active_encodes, id) };
      }
    }
    if (env.type.startsWith('video.') || env.type.startsWith('encode.')) this.scheduleReload();
  }

  /** Debounced reload so queues and figures catch up after a burst of events. */
  scheduleReload(): void {
    clearTimeout(this.#timer);
    this.#timer = setTimeout(() => void this.load(), RELOAD_DEBOUNCE_MS);
  }

  dispose(): void {
    clearTimeout(this.#timer);
  }
}
