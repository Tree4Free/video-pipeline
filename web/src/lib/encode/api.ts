import { api, ApiError, idempotencyHeaders, unwrap } from '#lib/api';
import type {
  EncodeSelectionFilter,
  EncodeSelectionRequest,
  EncodeSelectionResult,
  Schemas
} from '#lib/api';
import { encodeSkipReasonLabel } from '#lib/labels';
import { getSettings } from '#lib/settings/api';
import { configDef } from '#lib/settings/schemas';
import { mergeDefaults } from '#lib/settings/merge';
import type { JsonObject } from '#lib/settings/schemas';
import { filtersFromSelection, VIDEO_FILTER_SPEC } from '#lib/videos/filters';
import { toSearch } from '#lib/url-state';

export type EncodePreview = Schemas['EncodePreview'];
export type EncodePolicy = EncodePreview['policy'];

/** Largest selection `POST /videos/encode` accepts by filter (larger ones get `400`). */
export const MAX_FILTER_SELECTION = 10_000;

/**
 * `GET /encode/preview`: without `draft` the stored rules, with `draft` the unsaved ones.
 * An empty `skip_codecs` is sent as `['']` (`skip_codecs=`) because openapi-fetch drops empty arrays.
 */
export async function previewEncodeRules(draft?: EncodePolicy): Promise<EncodePreview> {
  const query = draft
    ? { ...draft, skip_codecs: draft.skip_codecs.length > 0 ? draft.skip_codecs : [''] }
    : undefined;
  return unwrap(await api.GET('/encode/preview', { params: { query } }));
}

/** `encode_policy` of a merged analyzer config; `null` if missing or malformed. */
export function policyFromConfig(merged: JsonObject): EncodePolicy | null {
  const p = merged.encode_policy as Record<string, unknown> | undefined;
  if (!p || typeof p !== 'object') return null;
  const { mode, min_size_mb, min_bits_per_pixel, skip_codecs } = p;
  if (
    (mode !== 'off' && mode !== 'rules') ||
    typeof min_size_mb !== 'number' ||
    typeof min_bits_per_pixel !== 'number' ||
    !Array.isArray(skip_codecs) ||
    !skip_codecs.every((c) => typeof c === 'string')
  ) {
    return null;
  }
  return { mode, min_size_mb, min_bits_per_pixel, skip_codecs: skip_codecs as string[] };
}

/** List URL for the videos matched by a preview `filter`. */
export const videosHref = (filter: EncodeSelectionFilter): string =>
  `/videos${toSearch(filtersFromSelection(filter), VIDEO_FILTER_SPEC)}`;

/** `POST /videos/encode` (design doc 6.8); skipped videos are part of the 202 result. */
export async function selectForEncoding(
  req: EncodeSelectionRequest
): Promise<EncodeSelectionResult> {
  return unwrap(await api.POST('/videos/encode', { headers: idempotencyHeaders(), body: req }));
}

const plural = (n: number, one: string, many: string) => `${n} ${n === 1 ? one : many}`;

/** e.g. “3 Videos übernommen; 2 übersprungen: 1× bereits kodiert, 1× nicht gefunden”. */
export function summarizeSelection(res: EncodeSelectionResult): string {
  const taken = `${plural(res.items.length, 'Video', 'Videos')} übernommen`;
  if (res.skipped.length === 0) return taken;
  const counts = new Map<string, number>();
  for (const s of res.skipped) {
    counts.set(s.reason, (counts.get(s.reason) ?? 0) + 1);
  }
  const reasons = [...counts].map(
    ([r, n]) => `${n}× ${encodeSkipReasonLabel[r as keyof typeof encodeSkipReasonLabel] ?? r}`
  );
  return `${taken}; ${res.skipped.length} übersprungen: ${reasons.join(', ')}`;
}

/** Videos that need an explicit confirmation before they are encoded again. */
export const reencodeCandidates = (res: EncodeSelectionResult): number[] =>
  res.skipped.filter((s) => s.reason === 'reencode_not_confirmed').map((s) => s.video_id);

/** Profile names from the stored (or default) encoder config; `[]` on any error. */
export async function loadProfileNames(): Promise<string[]> {
  try {
    const def = configDef('encoder');
    const stored = await getSettings('encoder');
    const merged = mergeDefaults((def?.defaults ?? {}) as never, (stored?.value ?? {}) as never);
    const profiles = (merged as { profiles?: Record<string, unknown> } | null)?.profiles ?? {};
    return Object.keys(profiles).sort();
  } catch {
    return [];
  }
}

export interface RetryOutcome {
  ok: number[];
  failed: { id: number; message: string }[];
}

/** One `POST /videos/{id}/jobs/retry` per video; failures are collected, not thrown. */
export async function retryEncodes(ids: number[], profile?: string): Promise<RetryOutcome> {
  const out: RetryOutcome = { ok: [], failed: [] };
  for (const id of ids) {
    try {
      unwrap(
        await api.POST('/videos/{video_id}/jobs/retry', {
          params: { path: { video_id: id } },
          headers: idempotencyHeaders(),
          body: profile ? { profile } : {}
        })
      );
      out.ok.push(id);
    } catch (e) {
      const message =
        e instanceof ApiError && e.status === 409
          ? 'nicht wiederholbar'
          : e instanceof Error
            ? e.message
            : String(e);
      out.failed.push({ id, message });
    }
  }
  return out;
}
