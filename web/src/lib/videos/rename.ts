import { api, ApiError, idempotencyHeaders, unwrap } from '#lib/api';
import type { Schemas } from '#lib/api';
import { sortFailureLabel } from '#lib/labels';

/** `POST /videos/{id}/rename` (202, 400 invalid_name, 404, 409 not_in_library|unchanged|target_exists). */
export async function renameVideo(id: number, title: string): Promise<Schemas['CommandAccepted']> {
  return unwrap(
    await api.POST('/videos/{video_id}/rename', {
      params: { path: { video_id: id } },
      body: { title },
      headers: idempotencyHeaders()
    })
  );
}

const isKnownCode = (code: string): code is keyof typeof sortFailureLabel =>
  Object.hasOwn(sortFailureLabel, code);

/** German message for an error code from the API or a `sort.failed` event. */
export function failureMessage(
  code: string | undefined,
  detail?: unknown,
  status?: number
): string {
  const text = typeof detail === 'string' && detail !== '' ? detail : undefined;
  if (code !== undefined && isKnownCode(code)) return sortFailureLabel[code];
  if (status === 404) return 'Video nicht gefunden.';
  if (code !== undefined && code !== '') {
    return text ? `Fehler „${code}“: ${text}` : `Fehler „${code}“`;
  }
  return text ?? 'Unbekannter Fehler.';
}

/** Message for any thrown value; never `[object Object]`. */
export function errorMessage(e: unknown): string {
  if (e instanceof ApiError) return failureMessage(e.problem.code, e.problem.detail, e.status);
  if (e instanceof Error) return e.message;
  return 'Unbekannter Fehler.';
}

/** Message for the `data` of a `sort.failed` event (untrusted shape). */
export function sortFailedMessage(data: unknown): string {
  if (typeof data !== 'object' || data === null) return 'Unbekannter Fehler.';
  const { error, detail } = data as { error?: unknown; detail?: unknown };
  return typeof error === 'string' ? failureMessage(error, detail) : 'Unbekannter Fehler.';
}
