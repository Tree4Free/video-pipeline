import { api, ApiError } from '#lib/api';
import type { Schemas } from '#lib/api';
import type { Issue } from './validate';

export type ConfigEntry = Schemas['ConfigEntry'];
export type ConfigRevision = NonNullable<Schemas['ConfigRevisionPage']['items']>[number];
type Key = Schemas['ConfigKey'];

/** `If-Match` value for a revision (`undefined` = first write, header omitted). */
const ifMatch = (revision: number | null) => (revision === null ? undefined : `"${revision}"`);

function fail(res: { error?: unknown; response: Response }): never {
  throw ApiError.fromResponse(res.response, res.error);
}

/** `null` when the key has no stored value yet (404): the UI shows the defaults. */
export async function getSettings(key: Key): Promise<ConfigEntry | null> {
  const res = await api.GET('/settings/{key}', { params: { path: { key } } });
  if (res.response.status === 404) return null;
  if (res.data === undefined) fail(res);
  return res.data;
}

export async function listSettings(): Promise<ConfigEntry[]> {
  const res = await api.GET('/settings');
  if (res.data === undefined) fail(res);
  return res.data.items;
}

export async function putSettings(
  key: Key,
  value: Record<string, unknown>,
  revision: number | null,
  comment?: string
): Promise<ConfigEntry> {
  const res = await api.PUT('/settings/{key}', {
    params: { path: { key }, header: { 'If-Match': ifMatch(revision) } },
    body: { value: value as never, ...(comment ? { comment } : {}) }
  });
  if (res.data === undefined) fail(res);
  return res.data;
}

export async function listHistory(key: Key, cursor?: string | null) {
  const res = await api.GET('/settings/{key}/history', {
    params: { path: { key }, query: { ...(cursor ? { cursor } : {}) } }
  });
  if (res.data === undefined) fail(res);
  return res.data;
}

export async function getRevision(key: Key, revision: number): Promise<ConfigEntry> {
  const res = await api.GET('/settings/{key}/history/{revision}', {
    params: { path: { key, revision } }
  });
  if (res.data === undefined) fail(res);
  return res.data;
}

export async function restoreRevision(
  key: Key,
  revision: number,
  current: number
): Promise<ConfigEntry> {
  const res = await api.POST('/settings/{key}/history/{revision}/restore', {
    params: { path: { key, revision }, header: { 'If-Match': `"${current}"` } }
  });
  if (res.data === undefined) fail(res);
  return res.data;
}

/** Field errors of a 400/422 problem document. */
export function issuesFrom(e: unknown): Issue[] {
  if (!(e instanceof ApiError)) return [];
  const errors = (e.problem as { errors?: Issue[] }).errors;
  return Array.isArray(errors) ? errors : [];
}

/** User-facing message; 503 (KV bucket / NATS unavailable) gets a friendly text. */
export function errorMessage(e: unknown): string {
  if (e instanceof ApiError && e.status === 503) {
    return 'Der Konfigurationsspeicher ist derzeit nicht erreichbar (503). Bitte später erneut versuchen.';
  }
  return e instanceof Error ? e.message : String(e);
}

export type SortTestResult = Schemas['SortTestResponse']['results'][number];
export type RecheckResult = Schemas['RecheckResult'];
export type RecheckThresholds = Schemas['RecheckThresholds'];

/** Live test of the sort rules; without `config` the stored sorter config applies. */
export async function testSortRules(
  names: string[],
  config?: Record<string, unknown>
): Promise<SortTestResult[]> {
  const res = await api.POST('/settings/sorter/test', {
    body: { names, ...(config ? { config: config as never } : {}) }
  });
  if (res.data === undefined) fail(res);
  return res.data.results;
}

/** What-if check of duplicate thresholds; nothing is stored. Missing values = current config. */
export async function recheckDuplicates(
  thresholds: RecheckThresholds,
  duplicateIds?: number[]
): Promise<RecheckResult> {
  const res = await api.POST('/duplicates/recheck', {
    body: {
      thresholds,
      ...(duplicateIds && duplicateIds.length > 0 ? { duplicate_ids: duplicateIds } : {})
    }
  });
  if (res.data === undefined) fail(res);
  return res.data;
}

/** Message for the tool panels; 503/504/404 get task-specific texts. */
export function toolErrorMessage(e: unknown): string {
  if (e instanceof ApiError) {
    if (e.status === 404) return 'Duplikat-Fall nicht gefunden (404).';
    if (e.status === 503) return 'Matcher nicht erreichbar (503). Bitte später erneut versuchen.';
    if (e.status === 504) {
      return 'Matcher hat nicht rechtzeitig geantwortet (504); weniger Paare wählen.';
    }
    if (e.status === 401) return 'Sitzung abgelaufen (401). Bitte erneut anmelden.';
  }
  return e instanceof Error ? e.message : String(e);
}
