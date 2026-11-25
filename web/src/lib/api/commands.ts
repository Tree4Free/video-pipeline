import { ApiError } from './errors';

/** Header für Command-Endpunkte (Zustellung „mindestens einmal“, siehe openapi.yaml). */
export function idempotencyHeaders(): { 'Idempotency-Key': string } {
  return { 'Idempotency-Key': crypto.randomUUID() };
}

/** Liefert `data` oder wirft `ApiError`. */
export function unwrap<T>(res: { data?: T; error?: unknown; response: Response }): T {
  if (res.data !== undefined && res.response.ok) return res.data;
  throw ApiError.fromResponse(res.response, res.error);
}
