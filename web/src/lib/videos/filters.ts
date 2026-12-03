import type { Schemas } from '#lib/api';
import type { FilterSpec } from '#lib/url-state';

export const VIDEO_STATUSES: Schemas['VideoStatus'][] = [
  'DISCOVERED',
  'INGESTED',
  'PROBED',
  'HASH_QUEUED',
  'HASHED',
  'DUPLICATE',
  'SORT_QUEUED',
  'ENCODE_QUEUED',
  'ENCODING',
  'VERIFIED',
  'STORED',
  'UNORGANIZED',
  'REJECTED',
  'DISCARDED',
  'REPLACED'
];

export const SORTS = [
  'created_at',
  '-created_at',
  'updated_at',
  '-updated_at',
  'original_name',
  '-original_name',
  'size_bytes',
  '-size_bytes',
  'duration_s',
  '-duration_s'
] as const;

/** sessionStorage key: last list search, so the detail page can link back. */
export const SEARCH_KEY = 'vp.videos.search';

export const ORIGINS = ['manual', 'download'] as const;

export interface VideoFilters {
  q: string;
  status: string[];
  stalled: boolean | null;
  origin: string;
  artist_id: number | null;
  video_codec: string;
  src_video_codec: string;
  encode_profile: string;
  encoded_on: string;
  min_height: number | null;
  max_height: number | null;
  min_duration_s: number | null;
  max_duration_s: number | null;
  hdr: boolean | null;
  has_warnings: boolean | null;
  created_from: string;
  created_to: string;
  sort: string;
}

export const VIDEO_FILTER_SPEC: FilterSpec<VideoFilters> = {
  q: { type: 'string' },
  status: { type: 'string[]' },
  stalled: { type: 'boolean' },
  origin: { type: 'enum', values: ORIGINS, default: '' },
  artist_id: { type: 'number' },
  video_codec: { type: 'string' },
  src_video_codec: { type: 'string' },
  encode_profile: { type: 'string' },
  encoded_on: { type: 'string' },
  min_height: { type: 'number' },
  max_height: { type: 'number' },
  min_duration_s: { type: 'number' },
  max_duration_s: { type: 'number' },
  hdr: { type: 'boolean' },
  has_warnings: { type: 'boolean' },
  created_from: { type: 'date' },
  created_to: { type: 'date' },
  sort: { type: 'enum', values: SORTS, default: '-created_at' }
};

/** Filters shown in the collapsible “Weitere Filter” section. */
export const ADVANCED_KEYS: (keyof VideoFilters)[] = [
  'origin',
  'artist_id',
  'video_codec',
  'src_video_codec',
  'encode_profile',
  'encoded_on',
  'min_height',
  'max_height',
  'min_duration_s',
  'max_duration_s',
  'hdr',
  'has_warnings',
  'created_from',
  'created_to'
];

/** Query parameters for `GET /videos`; unset filters are omitted. */
export function toApiQuery(f: VideoFilters) {
  const q: Record<string, unknown> = {};
  const set = (k: string, v: unknown) => {
    if (v !== '' && v !== null && !(Array.isArray(v) && v.length === 0)) q[k] = v;
  };
  for (const k of Object.keys(f) as (keyof VideoFilters)[]) {
    if (k === 'created_from') set(k, f[k] && `${f[k]}T00:00:00Z`);
    else if (k === 'created_to') set(k, f[k] && `${f[k]}T23:59:59Z`);
    else set(k, f[k]);
  }
  return q as NonNullable<import('#lib/api/schema').paths['/videos']['get']['parameters']['query']>;
}
