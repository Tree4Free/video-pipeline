// Beispieldaten, typisiert gegen den OpenAPI-Vertrag. Die Bereichs-Issues (#42–#47) erweitern sie.
import type { Schemas } from '../lib/api/types';

const now = '2026-11-23T19:44:12Z';
const ulid = (n: number) => `01JD7X3K9V5T2M8Q4R6W0YB${String(n).padStart(3, '0')}`.slice(0, 26);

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
    { status: 'ENCODE_QUEUED', count: 12, oldest_since: '2026-11-23T18:10:00Z' }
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

export const services: Schemas['ServiceInstance'][] = [
  {
    instance: 'encoder@macmini',
    service: 'encoder',
    host: 'macmini',
    version: '0.1.0',
    status: 'online',
    status_detail: null,
    paused: false,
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
    status: 'degraded',
    status_detail: 'SMB-Freigabe nicht erreichbar',
    paused: false,
    last_heartbeat_at: now
  },
  {
    instance: 'hash-worker@nas-01',
    service: 'hash-worker',
    host: 'nas-01',
    version: '0.1.0',
    status: 'offline',
    status_detail: 'Heartbeat ausgeblieben',
    paused: false,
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
    last_heartbeat_at: now,
    started_at: '2026-11-22T08:00:00Z',
    load: { active_jobs: 0, max_jobs: 1 }
  }
];

const video = (
  id: number,
  name: string,
  status: Schemas['VideoStatus']
): Schemas['VideoSummary'] => ({
  id,
  correlation_id: ulid(id),
  original_name: name,
  status,
  created_at: '2026-11-23T18:00:00Z',
  updated_at: now
});

export const videos: Schemas['VideoSummary'][] = [
  video(4711, 'Lena Muster - Sommerlied.mkv', 'ENCODING'),
  video(4712, 'Max Beispiel - Nachtfahrt.mp4', 'HASHED'),
  video(4713, 'Unbekannt - Clip.avi', 'UNORGANIZED')
];

const page = { next_cursor: null };

export const videoPage: Schemas['VideoPage'] = { ...page, total: videos.length, items: videos };

export const duplicatePage: Schemas['DuplicatePage'] = {
  ...page,
  total: 1,
  items: [
    {
      id: 1,
      status: 'OPEN',
      match_type: 'perceptual',
      query_match_pct: 97.5,
      target_match_pct: 96.1,
      new_is_better: true,
      new_video: videos[1]!,
      existing_video: videos[0]!,
      detected_at: now
    }
  ]
};

export const rejectPage: Schemas['RejectPage'] = {
  ...page,
  total: 1,
  items: [
    {
      id: 1,
      video_id: null,
      original_name: 'kaputt.mkv',
      file_path: 'rejects/kaputt.mkv',
      reason_code: 'PROBE_FAILED',
      reason_detail: 'ffprobe: Invalid data found',
      service: 'analyzer',
      created_at: now,
      resolved: null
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

export const trashPage: Schemas['TrashPage'] = {
  ...page,
  total: 1,
  total_size_bytes: 1_500_000_000,
  items: [
    {
      id: 1,
      video_id: 4700,
      original_name: 'alt.mkv',
      path: 'trash/alt.mkv',
      kind: 'replaced',
      size_bytes: 1_500_000_000,
      added_at: now
    }
  ]
};

export const settings: Schemas['ConfigEntry'][] = [
  {
    key: 'encoder',
    revision: 3,
    value: {}, // Schema generiert `Record<string, never>`; Bereichs-Issue #47 ergänzt Inhalte
    updated_at: now,
    updated_by: 'admin',
    comment: null
  }
];

export const eventPage: Schemas['EventPage'] = {
  ...page,
  total: 2,
  items: [
    {
      id: ulid(1),
      type: 'video.hashed',
      version: 1,
      source: 'hash-worker@nas-01',
      time: now,
      subject: 'video/4712',
      correlation_id: ulid(4712),
      causation_id: null,
      data: {}
    },
    {
      id: ulid(2),
      type: 'video.probed',
      version: 1,
      source: 'analyzer@nas-01',
      time: now,
      subject: 'video/4712',
      correlation_id: ulid(4712),
      causation_id: null,
      data: {}
    }
  ]
};

export const commandAccepted = (subject = 'vp.job.retry'): Schemas['CommandAccepted'] => ({
  command_id: ulid(900),
  subject,
  accepted_at: new Date().toISOString()
});
