// Beispieldaten, typisiert gegen den OpenAPI-Vertrag. Die Bereichs-Issues (#42–#47) erweitern sie.
import type { Schemas } from '../lib/api/types';

const now = '2026-11-23T19:44:12Z';
export const ulid = (n: number) =>
  `01JD7X3K9V5T2M8Q4R6W0YB${String(n).padStart(3, '0')}`.slice(0, 26);

export const session: Schemas['SessionInfo'] = {
  username: 'admin',
  expires_at: '2026-12-23T19:44:12Z'
};

export const progress: Schemas['EncodeProgress'] = {
  video_id: 4711,
  original_name: 'Lena Muster - Sommerlied.mkv',
  profile: 'av1-svt-essential',
  instance: 'encoder@macmini',
  percent: 42.5,
  fps: 38.2,
  speed: 1.27,
  eta_s: 512,
  started_at: '2026-11-23T19:30:00Z'
};

export const dashboard: Schemas['Dashboard'] = {
  generated_at: now,
  window: '24h',
  queues: [
    { status: 'HASH_QUEUED', count: 3, oldest_since: '2026-11-23T19:00:00Z' },
    { status: 'SORT_QUEUED', count: 12, oldest_since: '2026-11-23T18:10:00Z' }
  ],
  encode_queues: [
    { encode_status: 'QUEUED', count: 2, oldest_since: '2026-11-23T18:30:00Z' },
    { encode_status: 'ENCODING', count: 1, oldest_since: '2026-11-23T19:30:00Z' }
  ],
  active_encodes: [progress],
  throughput: {
    videos_stored: 27,
    bytes_in: 48_000_000_000,
    seconds_encoded: 54_000,
    videos_per_hour: 1.1
  },
  storage_saved_bytes: 21_000_000_000,
  error_rate: 0.03,
  stalled_count: 0,
  open_duplicates: 2,
  open_rejects: 1,
  unsorted_count: 4
};

/** Catalog build of the mock backend (`GET /health`); `services` below mostly match it. */
export const BACKEND_COMMIT = 'abc123def456';

export const services: Schemas['ServiceInstance'][] = [
  {
    instance: 'encoder@macmini',
    service: 'encoder',
    host: 'macmini',
    version: '0.1.0',
    commit: 'abc123def456-dirty',
    status: 'online',
    status_detail: null,
    paused: false,
    pausable: true,
    last_heartbeat_at: now,
    capabilities: {
      platform: 'aarch64-apple-darwin',
      profiles: ['av1-svt-essential'],
      parallel_jobs: 3
    },
    load: { active_jobs: 2, max_jobs: 3 }
  },
  {
    instance: 'analyzer@nas-01',
    service: 'analyzer',
    host: 'nas-01',
    version: '0.1.0',
    commit: 'abc123def456',
    status: 'degraded',
    status_detail: 'SMB-Freigabe nicht erreichbar',
    paused: false,
    pausable: true,
    last_heartbeat_at: now
  },
  {
    instance: 'hash-worker@nas-01',
    service: 'hash-worker',
    host: 'nas-01',
    version: '0.1.0',
    commit: '999999999999',
    status: 'offline',
    status_detail: 'Heartbeat ausgeblieben',
    paused: false,
    pausable: true,
    last_heartbeat_at: '2026-11-23T18:55:00Z',
    started_at: '2026-11-22T08:00:00Z'
  },
  {
    instance: 'sorter@nas-01',
    service: 'sorter',
    host: 'nas-01',
    version: '0.1.0',
    status: 'online',
    status_detail: null,
    paused: true,
    pausable: true,
    last_heartbeat_at: now,
    started_at: '2026-11-22T08:00:00Z',
    load: { active_jobs: 0, max_jobs: 1 }
  },
  {
    instance: 'catalog@nas-01',
    service: 'catalog',
    host: 'nas-01',
    version: '0.1.0',
    commit: 'abc123def456',
    status: 'online',
    status_detail: null,
    paused: false,
    pausable: false,
    last_heartbeat_at: now,
    started_at: '2026-11-22T08:00:00Z'
  }
];

const video = (
  id: number,
  name: string,
  status: Schemas['VideoStatus']
): Schemas['VideoSummary'] => ({
  id,
  correlation_id: `01JD7X3K9V5T2M8Q4R6WC${String(id).padStart(5, '0')}`, // 26 chars, unique per video
  original_name: name,
  status,
  encode_status: 'NONE',
  created_at: '2026-11-23T18:00:00Z',
  updated_at: now
});

export const videos: Schemas['VideoSummary'][] = [
  video(4711, 'Lena Muster - Sommerlied.mkv', 'ENCODING'),
  video(4712, 'Max Beispiel - Nachtfahrt.mp4', 'HASHED'),
  {
    ...video(4713, 'Unbekannt - Clip.avi', 'UNORGANIZED'),
    video_codec: 'h264',
    size_bytes: 800_000_000,
    bits_per_pixel: 0.21
  },
  {
    ...video(4714, 'Lena Muster - Winterlied.mkv', 'STORED'),
    artist: { id: 1, name: 'Lena Muster' },
    stored_path: 'library/jkl/Lena Muster/Winterlied.mkv',
    duration_s: 215,
    width: 1920,
    height: 1080,
    encode_status: 'DONE',
    video_codec: 'av1',
    size_bytes: 310_000_000,
    src_size_bytes: 1_200_000_000,
    bits_per_pixel: 0.12
  },
  { ...video(4715, 'Max Beispiel - Regen.mp4', 'ENCODE_QUEUED'), stalled: true },
  video(4716, 'Max Beispiel - Regen (besser).mp4', 'DUPLICATE'),
  video(4717, 'defekt.mkv', 'REJECTED'),
  video(4718, 'Lena Muster - Sommerlied (alt).mkv', 'REPLACED'),
  video(4719, 'Max Beispiel - Sonnenuntergang.mkv', 'HASH_QUEUED'),
  video(4720, 'Unbekannt - Mitschnitt.ts', 'PROBED'),
  {
    ...video(4721, 'Lena Muster - Frühling.mkv', 'STORED'),
    artist: { id: 1, name: 'Lena Muster' },
    stored_path: 'library/jkl/Lena Muster/Frühling.mkv',
    encode_status: 'FAILED',
    encode_detail: 'Encoder-Prozess beendet (Exit 1)',
    video_codec: 'hevc',
    size_bytes: 2_400_000_000,
    bits_per_pixel: 0.35
  },
  {
    ...video(4722, 'Max Beispiel - Herbst.mp4', 'STORED'),
    encode_status: 'EXCLUDED',
    video_codec: 'h264',
    size_bytes: 150_000_000,
    bits_per_pixel: 0.05
  },
  {
    ...video(4723, 'Max Beispiel - Schnee.mkv', 'UNORGANIZED'),
    encode_status: 'SKIPPED',
    encode_detail: 'Quelle ist bereits effizient kodiert (av1)',
    video_codec: 'av1',
    size_bytes: 90_000_000,
    bits_per_pixel: 0.04
  }
];

const page = { next_cursor: null };

export const videoPage: Schemas['VideoPage'] = { ...page, total: videos.length, items: videos };

const probe = (width: number, height: number, codec: string, mb: number): Schemas['ProbeInfo'] => ({
  container: 'matroska',
  video_codec: codec,
  audio_codecs: ['aac'],
  size_bytes: mb * 1_000_000,
  bitrate: 8_000_000,
  width,
  height,
  fps: 25,
  bit_depth: 8,
  hdr: null,
  duration_s: 215
});

const thresholds = {
  distance_tolerance: 8,
  quality_tolerance: 0.1,
  match_percent_duplicate: 90,
  match_percent_partial: 30,
  candidate_min_hits: 3
};

export const duplicateDetails: Schemas['DuplicateDetail'][] = [
  {
    id: 1,
    status: 'OPEN',
    match_type: 'perceptual',
    query_match_pct: 97.5,
    target_match_pct: 96.1,
    new_is_better: true,
    new_video: videos[1]!,
    existing_video: videos[0]!,
    detected_at: now,
    new_source: probe(1920, 1080, 'h264', 900),
    existing_source: probe(1280, 720, 'h264', 400),
    comparison: {
      new_is_better: true,
      criteria: [
        {
          name: 'resolution',
          new_value: '1920×1080',
          existing_value: '1280×720',
          weight: 4,
          winner: 'new'
        },
        { name: 'duration', new_value: 215, existing_value: 215, weight: 1, winner: 'equal' },
        { name: 'bit_depth_hdr', new_value: 8, existing_value: 8, weight: 2, winner: 'equal' },
        {
          name: 'effective_quality',
          new_value: 0.82,
          existing_value: 0.64,
          weight: 3,
          winner: 'new'
        },
        {
          name: 'audio',
          new_value: 'aac 2.0',
          existing_value: 'aac 2.0',
          weight: 1,
          winner: 'equal'
        }
      ]
    },
    thresholds,
    matched_segments: [
      { new_t_s: 12, existing_t_s: 12.5, distance: 3 },
      { new_t_s: 95, existing_t_s: 96, distance: 5 }
    ]
  },
  {
    id: 2,
    status: 'OPEN',
    match_type: 'partial',
    query_match_pct: 42,
    target_match_pct: 18.5,
    new_is_better: false,
    new_video: videos[2]!,
    existing_video: videos[0]!,
    detected_at: now,
    new_source: probe(854, 480, 'mpeg4', 120),
    existing_source: probe(1280, 720, 'h264', 400),
    comparison: {
      new_is_better: false,
      criteria: [
        {
          name: 'resolution',
          new_value: '854×480',
          existing_value: '1280×720',
          weight: 4,
          winner: 'existing'
        },
        { name: 'duration', new_value: 90, existing_value: 215, weight: 1, winner: 'existing' }
      ]
    },
    thresholds,
    matched_segments: [{ new_t_s: 30, existing_t_s: 140, distance: 6 }]
  },
  {
    id: 3,
    status: 'OPEN',
    match_type: 'exact',
    query_match_pct: 100,
    target_match_pct: 100,
    new_is_better: null,
    new_video: videos[2]!,
    existing_video: videos[1]!,
    detected_at: now,
    new_source: probe(1280, 720, 'h264', 400),
    existing_source: probe(1280, 720, 'h264', 400),
    comparison: null,
    thresholds,
    matched_segments: []
  }
];

const toSummary = (x: Schemas['DuplicateDetail']): Schemas['DuplicateSummary'] => ({
  id: x.id,
  status: x.status,
  match_type: x.match_type,
  query_match_pct: x.query_match_pct,
  target_match_pct: x.target_match_pct,
  new_is_better: x.new_is_better,
  new_video: x.new_video,
  existing_video: x.existing_video,
  detected_at: x.detected_at,
  resolved_by: x.resolved_by,
  resolved_at: x.resolved_at
});
const probeInfo = (over: Schemas['ProbeInfo'] = {}): Schemas['ProbeInfo'] => ({
  container: 'matroska',
  video_codec: 'h264',
  audio_codecs: ['aac'],
  size_bytes: 1_200_000_000,
  bitrate: 8_000_000,
  width: 1920,
  height: 1080,
  fps: 25,
  bit_depth: 8,
  hdr: null,
  duration_s: 215,
  ...over
});

/** 26 chars: 20 fixed + 4-digit video id + 2-digit event number. */
const eventId = (video: number, n: number) =>
  `01JD7X3K9V5T2M8Q4R6W${String(video).padStart(4, '0')}${String(n).padStart(2, '0')}`;

export const videoDetail = (id: number): Schemas['VideoDetail'] | undefined => {
  const v = videos.find((x) => x.id === id);
  if (!v) return undefined;
  const done = v.status === 'STORED' && v.encode_status === 'DONE';
  return {
    id: v.id,
    correlation_id: v.correlation_id,
    original_name: v.original_name,
    origin: 'manual',
    status: v.status,
    encode_status: v.encode_status,
    ...(v.encode_detail ? { encode_detail: v.encode_detail } : {}),
    ...(v.stalled ? { stalled: true } : {}),
    status_since: '2026-11-23T17:30:00Z',
    stored_path: v.stored_path ?? null,
    replaces: id === 4716 ? 4715 : null,
    replaced_by: id === 4715 ? 4716 : null,
    sha256_original: 'a'.repeat(64),
    sha256_stored: done ? 'b'.repeat(64) : null,
    source: probeInfo(),
    result: done ? probeInfo({ video_codec: 'av1', size_bytes: 310_000_000 }) : null,
    encode: done
      ? { profile: 'av1-svt-essential', encoded_on: 'encoder@macmini', encode_seconds: 1840 }
      : null,
    warnings: id === 4713 ? [{ code: 'NO_AUDIO', message: 'Keine Tonspur gefunden' }] : [],
    created_at: v.created_at,
    updated_at: v.updated_at
  };
};

/**
 * Event chain with a branch:
 * discovered → probed → hashed → match.completed → (unique → encode.requested | duplicate.found)
 */
export const videoEvents = (id: number): Schemas['EventEnvelope'][] => {
  const v = videos.find((x) => x.id === id);
  if (!v) return [];
  const ev = (
    n: number,
    type: string,
    source: string,
    minute: number,
    cause: number | null,
    data: Record<string, unknown> = {}
  ): Schemas['EventEnvelope'] => ({
    id: eventId(id, n),
    type,
    version: 1,
    source,
    time: `2026-11-23T17:${String(minute).padStart(2, '0')}:00Z`,
    subject: `video/${id}`,
    correlation_id: v.correlation_id,
    causation_id: cause === null ? null : eventId(id, cause),
    data: { video_id: id, ...data } as never // generated type is Record<string, never>
  });
  return [
    ev(1, 'video.discovered', 'analyzer@nas-01', 0, null),
    ev(2, 'video.probed', 'analyzer@nas-01', 1, 1, { container: 'matroska' }),
    ev(3, 'video.hashed', 'hash-worker@nas-01', 5, 2),
    ev(4, 'match.completed', 'hash-worker@nas-01', 6, 3, { matches: 0 }),
    ev(5, 'video.unique', 'analyzer@nas-01', 7, 4),
    ev(6, 'encode.requested', 'analyzer@nas-01', 8, 5, { profile: 'av1-svt-essential' }),
    ev(7, 'video.note', 'catalog@nas-01', 9, 4, { reason: 'Nebenzweig' })
  ];
};

export const duplicatePage: Schemas['DuplicatePage'] = {
  ...page,
  total: duplicateDetails.length,
  items: duplicateDetails.map(toSummary)
};

export { toSummary as duplicateSummary };

export const rejectPage: Schemas['RejectPage'] = {
  ...page,
  total: 3,
  items: [
    {
      id: 1,
      video_id: 4801,
      original_name: 'kaputt.mkv',
      file_path: 'rejected/1/kaputt.mkv',
      reason_code: 'PROBE_FAILED',
      reason_detail: 'ffprobe: Invalid data found when processing input',
      service: 'analyzer',
      event_id: ulid(801),
      created_at: now,
      resolved: null
    },
    {
      id: 2,
      video_id: 4802,
      original_name: 'Schnipsel.mp4',
      file_path: 'rejected/2/Schnipsel.mp4',
      reason_code: 'TOO_SHORT',
      reason_detail: 'Dauer 0,8 s < Mindestdauer 3 s',
      service: 'analyzer',
      event_id: null,
      created_at: now,
      resolved: null
    },
    {
      id: 3,
      video_id: null,
      original_name: 'notizen.txt',
      file_path: 'rejected/3/notizen.txt',
      reason_code: 'UNSUPPORTED_EXTENSION',
      reason_detail: null,
      service: 'analyzer',
      event_id: null,
      created_at: now,
      resolved: 'RETRIED'
    }
  ]
};

export const unsortedPage: Schemas['UnsortedPage'] = {
  ...page,
  total: 1,
  items: [{ video: videos[2]!, inbox_relpath: null, title: 'Clip' }]
};

export const artistPage: Schemas['ArtistPage'] = {
  ...page,
  total: 2,
  items: [
    {
      id: 1,
      name: 'Lena Muster',
      match_key: 'lena muster',
      group: 'jkl',
      aliases: [],
      source: 'manual',
      video_count: 12,
      created_at: now
    },
    {
      id: 2,
      name: 'Max Beispiel',
      match_key: 'max beispiel',
      group: 'mno',
      aliases: [],
      source: 'import',
      video_count: 3,
      created_at: now
    }
  ]
};

export const trashEntries: Schemas['TrashEntry'][] = [
  {
    id: 1,
    video_id: 4700,
    original_name: 'alt.mkv',
    path: 'trash/1/alt.mkv',
    kind: 'replaced',
    size_bytes: 1_500_000_000,
    added_at: now
  },
  {
    id: 2,
    video_id: 4701,
    original_name: 'Original Sommerlied.mkv',
    path: 'trash/2/Original Sommerlied.mkv',
    kind: 'original',
    size_bytes: 8_400_000_000,
    added_at: '2026-11-22T10:00:00Z'
  },
  {
    id: 3,
    video_id: 4702,
    original_name: 'Doppelt.mp4',
    path: 'trash/3/Doppelt.mp4',
    kind: 'discarded_duplicate',
    size_bytes: 320_000_000,
    added_at: '2026-11-21T08:30:00Z'
  }
];

export const trashPage: Schemas['TrashPage'] = {
  ...page,
  total: trashEntries.length,
  total_size_bytes: trashEntries.reduce((n, e) => n + e.size_bytes, 0),
  items: trashEntries
};

/** Seed revisions (oldest first); keys without an entry have no stored value (→ 404). */
export interface MockConfigRevision {
  revision: number;
  value: Record<string, unknown>;
  updated_at: string;
  updated_by: string | null;
  comment: string | null;
  operation: 'put' | 'restore';
  restored_from: number | null;
}

export const settingsRevisions: Record<string, MockConfigRevision[]> = {
  sorter: [
    {
      revision: 1,
      value: { ignore_leading_articles: true },
      updated_at: '2026-11-20T09:00:00Z',
      updated_by: 'admin',
      comment: 'Initial',
      operation: 'put',
      restored_from: null
    },
    {
      revision: 2,
      value: { ignore_leading_articles: true, separators: [' - ', ' – '] },
      updated_at: '2026-11-21T10:30:00Z',
      updated_by: 'admin',
      comment: 'Nur Bindestriche',
      operation: 'put',
      restored_from: null
    },
    {
      revision: 3,
      value: { ignore_leading_articles: true, trash: { auto_purge_after_days: 30 } },
      updated_at: now,
      updated_by: 'admin',
      comment: null,
      operation: 'put',
      restored_from: null
    }
  ],
  'hash-service': [
    {
      revision: 1,
      value: { matching: { distance_tolerance: 31 } },
      updated_at: '2026-11-19T08:00:00Z',
      updated_by: 'admin',
      comment: null,
      operation: 'put',
      restored_from: null
    },
    {
      revision: 2,
      value: { matching: { distance_tolerance: 24 }, hashing: { sample_interval_s: 2 } },
      updated_at: '2026-11-22T12:00:00Z',
      updated_by: 'admin',
      comment: 'Strenger',
      operation: 'put',
      restored_from: null
    }
  ]
};

/** All mock events of all videos, newest first (ties by id). Gives the event log ~30 rows. */
export const allEvents: Schemas['EventEnvelope'][] = videos
  .flatMap((v) => videoEvents(v.id))
  .sort((a, b) => Date.parse(b.time) - Date.parse(a.time) || (a.id < b.id ? 1 : -1));

export const eventPage: Schemas['EventPage'] = {
  ...page,
  total: allEvents.length,
  items: allEvents
};

export const commandAccepted = (subject = 'vp.job.retry'): Schemas['CommandAccepted'] => ({
  command_id: ulid(900),
  subject,
  accepted_at: new Date().toISOString()
});

const logCid = (videoId: number) => videos.find((v) => v.id === videoId)!.correlation_id;

const log = (
  id: number,
  ts: string,
  instance: string,
  level: Schemas['LogLevel'],
  target: string,
  message: string,
  extra: Partial<Schemas['LogEntry']> = {}
): Schemas['LogEntry'] => ({
  id,
  ts,
  service: instance.split('@')[0]!,
  instance,
  level,
  target,
  message,
  fields: {},
  correlation_id: null,
  video_id: null,
  ...extra
});

/** Application logs of all services, newest first (descending `id`). */
export const logs: Schemas['LogEntry'][] = [
  log(
    12,
    '2026-11-23T19:44:10.250Z',
    'catalog@nas-01',
    'INFO',
    'vp_catalog::api',
    'config revision applied',
    { fields: { key: 'encoder', revision: 7 } }
  ),
  log(
    11,
    '2026-11-23T19:43:58.904Z',
    'encoder@macmini',
    'ERROR',
    'vp_encoder::job',
    'encode failed: SvtAv1EncApp exited with status 1',
    {
      fields: { exit_code: 1, attempt: 2, retryable: true },
      correlation_id: logCid(4711),
      video_id: 4711
    }
  ),
  log(
    10,
    '2026-11-23T19:43:40.100Z',
    'hash-worker@macmini',
    'DEBUG',
    'vp_hash::vpdq',
    'frame hashes computed',
    {
      fields: { frames: 5400, duration_ms: 812 },
      correlation_id: logCid(4712),
      video_id: 4712
    }
  ),
  log(
    9,
    '2026-11-23T19:43:12.007Z',
    'sorter@nas-01',
    'WARN',
    'vp_sorter::library',
    'artist not in list, using Unbekannt',
    {
      fields: { name: 'Unbekannt' },
      correlation_id: logCid(4713),
      video_id: 4713
    }
  ),
  log(
    8,
    '2026-11-23T19:42:31.480Z',
    'analyzer@nas-01',
    'INFO',
    'vp_analyzer::ingest',
    'file stable, ingesting',
    {
      fields: { path: 'inbox/Lena Muster - Sommerlied.mkv', size_bytes: 1200000000 },
      correlation_id: logCid(4711),
      video_id: 4711
    }
  ),
  log(
    7,
    '2026-11-23T19:42:30.001Z',
    'analyzer@nas-01',
    'TRACE',
    'vp_analyzer::inbox',
    'scan tick',
    {
      fields: { files: 3 }
    }
  ),
  log(
    6,
    '2026-11-23T19:41:05.333Z',
    'catalog@nas-01',
    'WARN',
    'vp_catalog::ws',
    'slow WebSocket consumer',
    {
      fields: { session: 's1', lagged: 12 }
    }
  ),
  log(
    5,
    '2026-11-23T19:40:00.000Z',
    'encoder@macmini',
    'INFO',
    'vp_encoder::main',
    'encoder started',
    {
      fields: { version: '0.1.0', parallel_jobs: 1 }
    }
  ),
  log(
    4,
    '2026-11-23T19:39:12.500Z',
    'hash-worker@macmini',
    'INFO',
    'hash_service.main',
    'hash worker started'
  ),
  log(
    3,
    '2026-11-23T19:38:50.120Z',
    'analyzer@nas-01',
    'ERROR',
    'vp_analyzer::probe',
    'ffprobe failed',
    {
      fields: { reason: 'invalid data found when processing input' }
    }
  ),
  log(2, '2026-11-23T19:38:20.000Z', 'sorter@nas-01', 'INFO', 'vp_sorter::main', 'sorter started'),
  log(
    1,
    '2026-11-23T19:38:00.000Z',
    'catalog@nas-01',
    'INFO',
    'vp_catalog::main',
    'catalog started'
  )
];
