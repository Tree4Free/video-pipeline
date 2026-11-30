import { api, ApiError, idempotencyHeaders, unwrap } from '$lib/api';
import type { Schemas } from '$lib/api';

export type Artist = Schemas['Artist'];
export type UnsortedItem = Schemas['UnsortedItem'];
export type SuggestionGroup = Schemas['SuggestionGroup'];

/** Letter groups on the phone keypad (design doc 7.1) plus `0-9`. */
export const ARTIST_GROUPS = ['abc', 'def', 'ghi', 'jkl', 'mno', 'pqrs', 'tuv', 'wxyz', '0-9'];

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
      params: { query: { artist_id: artistId, limit: MERGE_PREVIEW_LIMIT } }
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

export type AssignTarget = { artistId: number } | { artistName: string };

export async function assignUnsorted(
  videoId: number,
  target: AssignTarget,
  title: string
): Promise<void> {
  const body: Schemas['SortAssignRequest'] =
    'artistId' in target
      ? { artist_id: target.artistId, title }
      : { artist_name: target.artistName, title };
  unwrap(
    await api.POST('/unsorted/{video_id}/assign', {
      params: { path: { video_id: videoId } },
      body,
      headers: idempotencyHeaders()
    })
  );
}
