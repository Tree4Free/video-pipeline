import { SvelteMap } from 'svelte/reactivity';
import type { Schemas } from '#lib/api';
import type { DeliveredMessage } from '#lib/live/types';
import { sortFailedMessage } from './rename';

export const RENAME_TIMEOUT_MS = 30_000;

export type RenameEntry = {
  state: 'pending' | 'done' | 'failed' | 'timeout';
  commandId: string;
  title: string;
  ext: string;
  message: string | null;
};

export type RenamePatch = { videoId: number; storedPath: string; title?: string };

/**
 * Tracks pending renames of the videos list. Events carry the video ULID in `data.video_id`, so
 * they are matched by `causation_id` (= command ID of the 202 answer) or the projected `video.id`.
 */
export class RenameTracker {
  entries: Record<number, RenameEntry> = $state({});
  #timers = new SvelteMap<number, ReturnType<typeof setTimeout>>();

  start(videoId: number, accepted: Schemas['CommandAccepted'], title: string, ext: string): void {
    this.#clear(videoId);
    this.entries[videoId] = {
      state: 'pending',
      commandId: accepted.command_id,
      title,
      ext,
      message: null
    };
    this.#timers.set(
      videoId,
      setTimeout(() => this.#timeout(videoId), RENAME_TIMEOUT_MS)
    );
  }

  /** Handles a live message; returns fields to patch into the list row, if any. */
  apply(m: DeliveredMessage): RenamePatch | null {
    if (m.type !== 'event') return null;
    const { type, causation_id: cause, data } = m.event;
    if (type !== 'library.moved' && type !== 'sort.failed') return null;
    const videoId = this.#find(cause, m.video?.id);
    if (videoId === null) return null;
    const entry = this.entries[videoId];
    const d = (data ?? {}) as { to?: unknown; title?: unknown; reason?: unknown };
    if (type === 'sort.failed') {
      if (!entry || (entry.state !== 'pending' && entry.state !== 'timeout')) return null;
      this.#finish(videoId, 'failed', `Umbenennen fehlgeschlagen: ${sortFailedMessage(data)}`);
      return null;
    }
    if (typeof d.to !== 'string') return null;
    const patch: RenamePatch = {
      videoId,
      storedPath: d.to,
      ...(typeof d.title === 'string' ? { title: d.title } : {})
    };
    if (
      d.reason === 'rename' &&
      entry &&
      (entry.state === 'pending' || entry.state === 'timeout')
    ) {
      this.#finish(videoId, 'done', `Umbenannt in „${entry.title}.${entry.ext}“`);
    }
    return patch;
  }

  dispose(): void {
    for (const t of this.#timers.values()) clearTimeout(t);
    this.#timers.clear();
  }

  #find(cause: string | null | undefined, videoId: number | undefined): number | null {
    if (cause) {
      for (const [id, e] of Object.entries(this.entries)) {
        if (e.commandId === cause) return Number(id);
      }
    }
    return videoId ?? null;
  }

  #clear(videoId: number): void {
    const t = this.#timers.get(videoId);
    if (t) clearTimeout(t);
    this.#timers.delete(videoId);
  }

  #finish(videoId: number, state: 'done' | 'failed', message: string): void {
    this.#clear(videoId);
    const e = this.entries[videoId];
    if (e) this.entries[videoId] = { ...e, state, message };
  }

  #timeout(videoId: number): void {
    this.#timers.delete(videoId);
    const e = this.entries[videoId];
    if (e?.state === 'pending') {
      this.entries[videoId] = {
        ...e,
        state: 'timeout',
        message: `Keine Rückmeldung vom Sorter nach ${RENAME_TIMEOUT_MS / 1000} s.`
      };
    }
  }
}
