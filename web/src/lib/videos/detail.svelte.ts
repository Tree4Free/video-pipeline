import { api, ApiError, idempotencyHeaders, unwrap } from '#lib/api';
import type { EncodeProgress, EventEnvelope, Schemas } from '#lib/api';
import type { DeliveredMessage } from '#lib/live';
import { byTime } from '#lib/events/causality';
import { selectForEncoding, summarizeSelection } from '#lib/encode/api';

export const EVENT_PAGE_SIZE = 500;
export const EVENT_CAP = 2000;

/**
 * States with a possibly running or waiting job (design doc 10). Terminal states
 * show no cancel button. The server decides (409), the UI only hides the button
 * where cancelling is certainly pointless.
 */
export const CANCELLABLE: readonly Schemas['VideoStatus'][] = [
  'HASH_QUEUED',
  'ENCODE_QUEUED',
  'ENCODING'
];

export const REASON_MAX = 500;

export const isCancellable = (
  v: Pick<Schemas['VideoDetail'], 'status' | 'stalled'> &
    Partial<Pick<Schemas['VideoDetail'], 'encode_status'>>
): boolean =>
  CANCELLABLE.includes(v.status) ||
  v.encode_status === 'QUEUED' ||
  v.encode_status === 'ENCODING' ||
  v.stalled === true;

/** Library videos (`STORED`, `UNORGANIZED`) can be selected for encoding. */
export const isLibraryVideo = (v: Pick<Schemas['VideoDetail'], 'status'>): boolean =>
  v.status === 'STORED' || v.status === 'UNORGANIZED';

const msg = (e: unknown) => (e instanceof Error ? e.message : String(e));

export class VideoDetailState {
  video: Schemas['VideoDetail'] | null = $state(null);
  events: EventEnvelope[] = $state([]);
  eventsTruncated = $state(false);
  loaded = $state(false);
  notFound = $state(false);
  error: string | null = $state(null);
  progress: EncodeProgress | null = $state(null);
  /** Retry accepted; waits for the next event. */
  retryRequested = $state(false);
  retryMessage: string | null = $state(null);
  retryError: string | null = $state(null);
  /** Cancel accepted; waits for the next event. */
  cancelRequested = $state(false);
  cancelMessage: string | null = $state(null);
  cancelError: string | null = $state(null);
  /** Encode selection accepted; waits for the next event. */
  encodeRequested = $state(false);
  encodeMessage: string | null = $state(null);
  encodeError: string | null = $state(null);
  readonly id: number;

  constructor(id: number) {
    this.id = id;
  }

  async load(): Promise<void> {
    if (!Number.isInteger(this.id) || this.id < 0) {
      this.notFound = true;
      this.loaded = true;
      return;
    }
    try {
      this.video = unwrap(
        await api.GET('/videos/{video_id}', { params: { path: { video_id: this.id } } })
      );
      this.error = null;
      this.notFound = false;
    } catch (e) {
      if (e instanceof ApiError && e.status === 404) this.notFound = true;
      else this.error = msg(e);
      this.loaded = true;
      return;
    }
    await this.loadEvents();
    this.loaded = true;
  }

  /** Follows `next_cursor` up to `EVENT_CAP` events. */
  async loadEvents(): Promise<void> {
    const all: EventEnvelope[] = [];
    let cursor: string | null = null;
    try {
      do {
        const page: Schemas['EventPage'] = unwrap(
          await api.GET('/videos/{video_id}/events', {
            params: {
              path: { video_id: this.id },
              query: { limit: EVENT_PAGE_SIZE, ...(cursor ? { cursor } : {}) }
            }
          })
        );
        all.push(...(page.items ?? []));
        cursor = page.next_cursor;
      } while (cursor && all.length < EVENT_CAP);
      this.eventsTruncated = cursor !== null;
      this.events = all.slice(0, EVENT_CAP).sort(byTime);
    } catch (e) {
      this.error = msg(e);
    }
  }

  async reloadVideo(): Promise<void> {
    try {
      this.video = unwrap(
        await api.GET('/videos/{video_id}', { params: { path: { video_id: this.id } } })
      );
    } catch (e) {
      this.error = msg(e);
    }
  }

  applyLive(m: DeliveredMessage): void {
    if (m.type === 'event') {
      const ev = m.event;
      if (!this.events.some((e) => e.id === ev.id)) {
        this.events = [...this.events, ev].sort(byTime);
      }
      this.retryRequested = false;
      this.cancelRequested = false;
      this.encodeRequested = false;
      if (m.video?.status_changed || m.video?.encode_status_changed) void this.reloadVideo();
    } else if (m.type === 'progress') {
      if (m.progress.video_id === this.id) this.progress = m.progress;
    }
  }

  async encodeAction(
    action: 'queue' | 'exclude' | 'include',
    opts: { profile?: string; confirmReencode?: boolean } = {}
  ): Promise<void> {
    this.encodeError = null;
    this.encodeMessage = null;
    try {
      const res = await selectForEncoding({
        action,
        confirm_reencode: opts.confirmReencode ?? false,
        ...(opts.profile ? { profile: opts.profile } : {}),
        video_ids: [this.id]
      });
      this.encodeMessage = summarizeSelection(res);
      if (action === 'queue' && res.items.length > 0) this.encodeRequested = true;
      await this.reloadVideo();
    } catch (e) {
      this.encodeError = msg(e);
    }
  }

  async retry(): Promise<void> {
    this.retryError = null;
    this.retryMessage = null;
    try {
      unwrap(
        await api.POST('/videos/{video_id}/jobs/retry', {
          params: { path: { video_id: this.id } },
          headers: idempotencyHeaders(),
          body: {}
        })
      );
      this.retryRequested = true;
      this.retryMessage = 'Wiederholung angefordert – warte auf das nächste Event.';
    } catch (e) {
      if (e instanceof ApiError && e.status === 409) {
        this.retryError = `Bereits in Bearbeitung oder nicht wiederholbar: ${e.message}`;
      } else {
        this.retryError = msg(e);
      }
    }
  }

  async cancel(reason?: string): Promise<void> {
    this.cancelError = null;
    this.cancelMessage = null;
    const trimmed = reason?.trim();
    try {
      unwrap(
        await api.POST('/videos/{video_id}/jobs/cancel', {
          params: { path: { video_id: this.id } },
          headers: idempotencyHeaders(),
          body: trimmed ? { reason: trimmed.slice(0, REASON_MAX) } : {}
        })
      );
      this.cancelRequested = true;
      this.cancelMessage = 'Abbruch angefordert – warte auf das nächste Event.';
    } catch (e) {
      if (e instanceof ApiError && e.status === 409) {
        this.cancelError = 'Es läuft kein Job, der abgebrochen werden kann.';
      } else {
        this.cancelError = msg(e);
      }
    }
  }
}
