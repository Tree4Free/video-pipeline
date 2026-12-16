import { api, ApiError, idempotencyHeaders, unwrap } from '#lib/api';
import type { Schemas } from '#lib/api';

export type Artist = Schemas['Artist'];
export type UnsortedItem = Schemas['UnsortedItem'];
export type SuggestionGroup = Schemas['SuggestionGroup'];

/** Letter groups on the phone keypad (design doc 7.1) plus `0-9`. */
export const ARTIST_GROUPS = ['abc', 'def', 'ghi', 'jkl', 'mno', 'pqrs', 'tuv', 'wxyz', '0-9'];

/** UI labels for how an artist entered the list. */
export const ARTIST_SOURCE_LABELS: Record<Artist['source'], string> = {
  separator: 'Trenner',
  import: 'Import',
  manual: 'manuell'
};

/** `GET /artists/{id}`. */
export async function getArtist(id: number): Promise<Artist> {
  return unwrap(await api.GET('/artists/{artist_id}', { params: { path: { artist_id: id } } }));
}

export async function searchArtists(q: string, limit = 10): Promise<Artist[]> {
  const res = unwrap(await api.GET('/artists', { params: { query: { q, limit } } }));
  return res.items ?? [];
}

export async function createArtist(name: string, aliases: string[]): Promise<Artist> {
  return unwrap(
    await api.POST('/artists', {
      body: { name, ...(aliases.length > 0 ? { aliases } : {}) },
      headers: idempotencyHeaders()
    })
  );
}

export async function renameArtist(
  id: number,
  name: string,
  keepOldNameAsAlias: boolean
): Promise<Artist> {
  return unwrap(
    await api.PATCH('/artists/{artist_id}', {
      params: { path: { artist_id: id } },
      body: { name, keep_old_name_as_alias: keepOldNameAsAlias },
      headers: idempotencyHeaders()
    })
  );
}

export async function addAlias(id: number, alias: string): Promise<Artist> {
  return unwrap(
    await api.POST('/artists/{artist_id}/aliases', {
      params: { path: { artist_id: id } },
      body: { alias },
      headers: idempotencyHeaders()
    })
  );
}

export async function removeAlias(id: number, alias: string): Promise<Artist> {
  return unwrap(
    await api.DELETE('/artists/{artist_id}/aliases/{alias}', {
      params: { path: { artist_id: id, alias } },
      headers: idempotencyHeaders()
    })
  );
}

/** `DELETE /artists/{id}` answers 204 without a body, so `unwrap` does not apply. */
export async function deleteArtist(id: number): Promise<void> {
  const res = await api.DELETE('/artists/{artist_id}', {
    params: { path: { artist_id: id } },
    headers: idempotencyHeaders()
  });
  if (!res.response.ok) throw ApiError.fromResponse(res.response, res.error);
}

export async function mergeArtist(id: number, intoArtistId: number): Promise<Artist> {
  return unwrap(
    await api.POST('/artists/{artist_id}/merge', {
      params: { path: { artist_id: id } },
      body: { into_artist_id: intoArtistId },
      headers: idempotencyHeaders()
    })
  );
}

export const MERGE_PREVIEW_LIMIT = 500;

/** Videos of an artist for the merge preview: at most 500, `total` tells whether more exist. */
export async function loadArtistVideos(
  artistId: number
): Promise<{ items: Schemas['VideoSummary'][]; total: number }> {
  const res = unwrap(
    await api.GET('/videos', {
      params: { query: { artist_id: artistId, limit: MERGE_PREVIEW_LIMIT, include_hidden: true } }
    })
  );
  const items = res.items ?? [];
  return { items, total: res.total ?? items.length };
}

export async function confirmSuggestions(videoIds: number[]): Promise<void> {
  unwrap(
    await api.POST('/unsorted/suggestions/confirm', {
      body: { video_ids: videoIds },
      headers: idempotencyHeaders()
    })
  );
}

/** `noArtist`: file the video without an artist (sorter folder `no_artist_dir`). */
export type AssignTarget = { artistId: number } | { artistName: string } | { noArtist: true };

export async function assignUnsorted(
  videoId: number,
  target: AssignTarget,
  title: string,
  opts: { strictName?: boolean } = {}
): Promise<Schemas['CommandAccepted']> {
  const strict = opts.strictName ? { strict_name: true } : {};
  const body: Schemas['SortAssignRequest'] =
    'artistId' in target
      ? { artist_id: target.artistId, title, ...strict }
      : 'artistName' in target
        ? { artist_name: target.artistName, title, ...strict }
        : { no_artist: true, title, ...strict };
  return unwrap(
    await api.POST('/unsorted/{video_id}/assign', {
      params: { path: { video_id: videoId } },
      body,
      headers: idempotencyHeaders()
    })
  );
}

export type PrerunResult = Schemas['PrerunResult'];
export type ArtistImportRequest = Schemas['ArtistImportRequest'];

/** `POST /artists/prerun` (202, 400, 401, 409 = already running, 503). */
export async function startPrerun(): Promise<Schemas['CommandAccepted']> {
  return unwrap(await api.POST('/artists/prerun', { headers: idempotencyHeaders() }));
}

/** `GET /artists/prerun`; 404 means "no run yet" and yields `null`. */
export async function getPrerun(): Promise<PrerunResult | null> {
  const res = await api.GET('/artists/prerun');
  if (res.response.status === 404) return null;
  return unwrap(res);
}

/** `POST /artists/import` (202, 400, 401, 503). */
export async function importArtists(
  artists: ArtistImportRequest['artists']
): Promise<Schemas['CommandAccepted']> {
  return unwrap(
    await api.POST('/artists/import', { body: { artists }, headers: idempotencyHeaders() })
  );
}
