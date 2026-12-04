import { http, HttpResponse, ws, type RequestHandler, type WebSocketHandler } from 'msw';
import * as d from './data';
import { artistHandlers, bindMockSession } from './artists';
import type { Schemas } from '../lib/api/types';
import { validateConfig } from '../lib/settings/validate';
import { CONFIG_KEYS } from '../lib/settings/schemas';
import { checkFileStem, nfc, splitFileName } from '../lib/naming';

const BASE = '/api/v1';
export const MOCK_PASSWORD = 'mock';

let loggedIn = false;
bindMockSession(() => loggedIn);

/** Mutable copy of the seed videos (encode selection changes `encode_status`). */
let videoStore = structuredClone(d.videos);

export function resetMockSession(value = false): void {
  loggedIn = value;
  videoStore = structuredClone(d.videos);
}

const unauthorized = () =>
  HttpResponse.json(
    { title: 'Unauthorized', status: 401, detail: 'Anmeldung erforderlich' },
    { status: 401, headers: { 'Content-Type': 'application/problem+json' } }
  );

/** Liest sind nur mit Sitzung erlaubt. */
const authed = (body: unknown) => () =>
  loggedIn ? HttpResponse.json(body as never) : unauthorized();

const lists: Record<string, unknown> = {
  '/dashboard': d.dashboard,
  '/services': { items: d.services },
  '/unsorted': d.unsortedPage,
  '/artists': d.artistPage
};

export const authHandlers: RequestHandler[] = [
  http.post(`${BASE}/auth/login`, async ({ request }) => {
    const body = (await request.json()) as { username?: string; password?: string };
    if (body.password === MOCK_PASSWORD && body.username) {
      loggedIn = true;
      return HttpResponse.json({ ...d.session, username: body.username });
    }
    return HttpResponse.json(
      { title: 'Unauthorized', status: 401, detail: 'Benutzername oder Passwort falsch' },
      { status: 401, headers: { 'Content-Type': 'application/problem+json' } }
    );
  }),
  http.post(`${BASE}/auth/logout`, () => {
    loggedIn = false;
    return new HttpResponse(null, { status: 204 });
  }),
  http.get(`${BASE}/auth/session`, () => (loggedIn ? HttpResponse.json(d.session) : unauthorized()))
];

export const readHandlers: RequestHandler[] = [
  ...Object.entries(lists).map(([path, body]) => http.get(`${BASE}${path}`, authed(body))),
  http.get(`${BASE}/health`, () =>
    HttpResponse.json({ status: 'ok', version: '0.1.0', commit: d.BACKEND_COMMIT })
  )
];

const notFound = (detail = 'Video nicht gefunden') =>
  HttpResponse.json(
    { title: 'Not Found', status: 404, detail },
    { status: 404, headers: { 'Content-Type': 'application/problem+json' } }
  );

/** `POST /videos/encode` for explicit IDs; skip reasons as in openapi.yaml. */
function selectVideos(req: Schemas['EncodeSelectionRequest'], ids: number[]) {
  const items: Schemas['CommandAccepted'][] = [];
  const skipped: Schemas['EncodeSelectionResult']['skipped'] = [];
  for (const id of ids) {
    const v = videoStore.find((x) => x.id === id);
    const skip = (reason: Schemas['EncodeSelectionResult']['skipped'][number]['reason']) =>
      skipped.push({ video_id: id, reason });
    if (!v) skip('not_found');
    else if (v.status !== 'STORED' && v.status !== 'UNORGANIZED') skip('not_in_library');
    else if (req.action === 'queue') {
      if (v.encode_status === 'QUEUED' || v.encode_status === 'ENCODING') skip('already_active');
      else if (v.encode_status === 'DONE' && !req.confirm_reencode) skip('reencode_not_confirmed');
      else items.push(d.commandAccepted('vp.encode.select'));
    } else if (req.action === 'exclude') {
      if (v.encode_status === 'EXCLUDED') skip('already_excluded');
      else {
        v.encode_status = 'EXCLUDED';
        items.push(d.commandAccepted('vp.encode.select'));
      }
    } else if (v.encode_status !== 'EXCLUDED') skip('not_excluded');
    else {
      v.encode_status = 'NONE';
      items.push(d.commandAccepted('vp.encode.select'));
    }
  }
  return { items, skipped };
}

/** Videos: minimal filtering so that mock mode is usable. */
function filterToQuery(f: Record<string, unknown>): [string, string][] {
  return Object.entries(f).flatMap(([k, v]) =>
    Array.isArray(v) ? v.map((x): [string, string] => [k, String(x)]) : [[k, String(v)]]
  );
}

function filterVideos(p: URLSearchParams) {
  const q = p.get('q')?.toLowerCase();
  const status = p.getAll('status');
  const encode = p.getAll('encode_status');
  const codec = p.getAll('codec').map((c) => c.toLowerCase());
  const exclude = p.getAll('exclude_codec').map((c) => c.toLowerCase());
  const bound = (k: string) => (p.get(k) === null ? null : Number(p.get(k)));
  const [minSize, maxSize] = [bound('min_size_bytes'), bound('max_size_bytes')];
  const [minBpp, maxBpp] = [bound('min_bits_per_pixel'), bound('max_bits_per_pixel')];
  return videoStore.filter((v) => {
    const size = v.size_bytes ?? v.src_size_bytes ?? null;
    const vc = v.video_codec?.toLowerCase() ?? '';
    return (
      (!q || v.original_name.toLowerCase().includes(q)) &&
      (status.length === 0 || status.includes(v.status)) &&
      (status.length > 0 ||
        p.get('include_hidden') === 'true' ||
        !['REJECTED', 'DISCARDED', 'REPLACED'].includes(v.status)) &&
      (encode.length === 0 || encode.includes(v.encode_status)) &&
      (minSize === null || (size !== null && size >= minSize)) &&
      (maxSize === null || (size !== null && size <= maxSize)) &&
      (codec.length === 0 || codec.includes(vc)) &&
      !exclude.includes(vc) &&
      (minBpp === null || (v.bits_per_pixel != null && v.bits_per_pixel >= minBpp)) &&
      (maxBpp === null || (v.bits_per_pixel != null && v.bits_per_pixel <= maxBpp)) &&
      (p.get('stalled') !== 'true' || v.stalled)
    );
  });
}

/** `GET /encode/preview`: query overrides the defaults of `analyzer.encode_policy`. */
function encodePreview(p: URLSearchParams): Schemas['EncodePreview'] {
  const draft = ['mode', 'min_size_mb', 'min_bits_per_pixel', 'skip_codecs'].some((k) => p.has(k));
  const mode: 'off' | 'rules' = p.get('mode') === 'off' ? 'off' : 'rules';
  const minSizeMb = Number(p.get('min_size_mb') ?? 1024);
  const minBpp = Number(p.get('min_bits_per_pixel') ?? 0.05);
  const skip = p.has('skip_codecs') ? p.getAll('skip_codecs').filter((c) => c !== '') : ['av1'];
  const policy = { mode, min_size_mb: minSizeMb, min_bits_per_pixel: minBpp, skip_codecs: skip };
  const source = draft ? ('draft' as const) : ('stored' as const);
  if (mode === 'off') return { source, policy, count: 0, total_size_bytes: 0, filter: null };
  const filter: Schemas['EncodeSelectionFilter'] = {
    status: ['STORED', 'UNORGANIZED'],
    encode_status: ['NONE'],
    ...(minSizeMb > 0 ? { min_size_bytes: minSizeMb * 1_048_576 } : {}),
    ...(skip.length > 0 ? { exclude_codec: skip } : {}),
    ...(minBpp > 0 ? { min_bits_per_pixel: minBpp } : {})
  };
  const hits = filterVideos(new URLSearchParams(filterToQuery(filter)));
  const total = hits.reduce((n, v) => n + (v.size_bytes ?? v.src_size_bytes ?? 0), 0);
  return { source, policy, count: hits.length, total_size_bytes: total, filter };
}

export const videoHandlers: RequestHandler[] = [
  http.get(`${BASE}/encode/preview`, ({ request }) =>
    loggedIn ? HttpResponse.json(encodePreview(new URL(request.url).searchParams)) : unauthorized()
  ),
  http.get(`${BASE}/videos`, ({ request }) => {
    if (!loggedIn) return unauthorized();
    const p = new URL(request.url).searchParams;
    let items = filterVideos(p);
    const total = items.length;
    const limit = Number(p.get('limit') ?? 50);
    const start = Number(p.get('cursor') ?? 0);
    items = items.slice(start, start + limit);
    const next = start + limit < total ? String(start + limit) : null;
    return HttpResponse.json({ items, total, next_cursor: next });
  }),
  http.get(`${BASE}/videos/:id`, ({ params }) => {
    if (!loggedIn) return unauthorized();
    const v = d.videoDetail(Number(params.id));
    const live = videoStore.find((x) => x.id === Number(params.id));
    return v && live ? HttpResponse.json({ ...v, encode_status: live.encode_status }) : notFound();
  }),
  http.post(`${BASE}/videos/encode`, async ({ request }) => {
    if (!loggedIn) return unauthorized();
    const req = (await request.json()) as Schemas['EncodeSelectionRequest'];
    const ids =
      req.video_ids ??
      filterVideos(new URLSearchParams(filterToQuery(req.filter ?? {}))).map((v) => v.id);
    return HttpResponse.json(selectVideos(req, ids), { status: 202 });
  }),
  http.post(`${BASE}/videos/:id/rename`, async ({ request, params }) => {
    if (!loggedIn) return unauthorized();
    const v = videoStore.find((x) => x.id === Number(params.id));
    if (!v) return notFound();
    const parts = v.status === 'STORED' && v.stored_path ? splitFileName(v.stored_path) : null;
    if (!parts) return problem(409, 'Conflict', 'Not in library', 'not_in_library');
    const body = (await request.json()) as { title?: string };
    const stem = nfc(body.title ?? '');
    if (checkFileStem(stem, parts.ext) !== null) {
      return problem(400, 'Bad Request', 'Invalid file name', 'invalid_name');
    }
    if (stem === parts.stem) return problem(409, 'Conflict', 'Unchanged', 'unchanged');
    const path = `${parts.dir}/${stem}.${parts.ext}`;
    const clash = videoStore.some(
      (x) => x.id !== v.id && x.stored_path?.toLowerCase() === path.toLowerCase()
    );
    if (clash) return problem(409, 'Conflict', 'Target exists', 'target_exists');
    const from = v.stored_path!;
    v.stored_path = path;
    v.title = stem;
    const accepted = d.commandAccepted('vp.library.rename');
    // Dev mock: report the result like the sorter would.
    setTimeout(() => {
      for (const [client, subs] of liveClients) {
        for (const [id, channels] of subs) {
          if (!channels.includes('events')) continue;
          client.send(
            JSON.stringify({
              type: 'event',
              subscription: id,
              event: {
                id: `01JD7X3K9V5T2M8Q4R6WRN${String(v.id).padStart(4, '0')}`,
                type: 'library.moved',
                version: 1,
                source: 'sorter@mock',
                time: new Date().toISOString(),
                subject: `video/${v.id}`,
                correlation_id: v.correlation_id,
                causation_id: accepted.command_id,
                data: { video_id: v.correlation_id, from, to: path, reason: 'rename', title: stem }
              },
              video: { id: v.id, status: 'STORED' }
            })
          );
        }
      }
    }, 300);
    return HttpResponse.json(accepted, { status: 202 });
  }),
  http.post(`${BASE}/videos/:id/jobs/retry`, ({ params }) => {
    if (!loggedIn) return unauthorized();
    const v = videoStore.find((x) => x.id === Number(params.id));
    if (!v) return notFound();
    return HttpResponse.json(d.commandAccepted(), { status: 202 });
  }),
  http.get(`${BASE}/videos/:id/events`, ({ params }) => {
    if (!loggedIn) return unauthorized();
    const id = Number(params.id);
    if (!d.videoDetail(id)) return notFound();
    return HttpResponse.json({ items: d.videoEvents(id), next_cursor: null });
  }),
  http.get(`${BASE}/videos/:id/thumbnail`, ({ params }) => {
    if (!loggedIn) return unauthorized();
    if (!d.videoDetail(Number(params.id))) return notFound();
    const svg =
      '<svg xmlns="http://www.w3.org/2000/svg" width="320" height="180"><rect width="320" height="180" fill="#888"/></svg>';
    return new HttpResponse(svg, { headers: { 'Content-Type': 'image/svg+xml' } });
  })
];

const badRequest = (detail: string) =>
  HttpResponse.json(
    { title: 'Bad Request', status: 400, detail },
    { status: 400, headers: { 'Content-Type': 'application/problem+json' } }
  );

const typeMatches = (pattern: string, type: string) =>
  pattern.endsWith('*') ? type.startsWith(pattern.slice(0, -1)) : type === pattern;

/** Event log: filters by type (prefix `*`), service, source, video, correlation, range, `q`, `order`. */
export const eventHandlers: RequestHandler[] = [
  http.get(`${BASE}/events`, ({ request }) => {
    if (!loggedIn) return unauthorized();
    const p = new URL(request.url).searchParams;
    const types = p.getAll('type');
    const bad = types.find((t) => t.slice(0, -1).includes('*') || t === '');
    if (bad !== undefined) return badRequest(`Ungültiges Typ-Muster: ${bad}`);
    const from = p.get('from') ? Date.parse(p.get('from')!) : null;
    const to = p.get('to') ? Date.parse(p.get('to')!) : null;
    const q = p.get('q')?.toLowerCase();
    let items = d.allEvents.filter((e) => {
      const t = Date.parse(e.time);
      return (
        (types.length === 0 || types.some((x) => typeMatches(x, e.type))) &&
        (!p.get('service') || e.source.split('@')[0] === p.get('service')) &&
        (!p.get('source') || e.source === p.get('source')) &&
        (!p.get('video_id') || e.subject === `video/${p.get('video_id')}`) &&
        (!p.get('correlation_id') || e.correlation_id === p.get('correlation_id')) &&
        (from === null || t >= from) &&
        (to === null || t <= to) &&
        (!q || JSON.stringify(e.data).toLowerCase().includes(q))
      );
    });
    if (p.get('order') === 'asc') items = [...items].reverse();
    const total = items.length;
    const limit = Number(p.get('limit') ?? 50);
    const start = Number(p.get('cursor') ?? 0);
    const next = start + limit < total ? String(start + limit) : null;
    return HttpResponse.json({
      items: items.slice(start, start + limit),
      total,
      next_cursor: next
    });
  }),
  http.get(`${BASE}/events/:id`, ({ params }) => {
    if (!loggedIn) return unauthorized();
    const e = d.allEvents.find((x) => x.id === params.id);
    return e ? HttpResponse.json(e) : notFound('Event nicht gefunden');
  })
];

/** Mutable config store with revision history; `resetMockSettings` restores the seed. */
let settingsStore = structuredClone(d.settingsRevisions);
export function resetMockSettings(): void {
  settingsStore = structuredClone(d.settingsRevisions);
}

const configEntry = (key: string, r: d.MockConfigRevision): Schemas['ConfigEntry'] => ({
  key: key as Schemas['ConfigKey'],
  revision: r.revision,
  value: r.value as never,
  schema_ref: `schemas/config/${key}.schema.json`,
  updated_at: r.updated_at,
  updated_by: r.updated_by,
  comment: r.comment
});

const etagged = (key: string, r: d.MockConfigRevision) =>
  HttpResponse.json(configEntry(key, r), { headers: { ETag: `"${r.revision}"` } });

const validationFailed = (errors: { pointer: string; message: string }[]) =>
  HttpResponse.json(
    { title: 'Unprocessable Entity', status: 422, detail: 'Ungültige Konfiguration', errors },
    { status: 422, headers: { 'Content-Type': 'application/problem+json' } }
  );

/** Same semantics as the catalog: first write needs no `If-Match`, later ones the current revision. */
function writeConfig(
  key: string,
  value: unknown,
  ifMatch: string | null,
  extra: { comment: string | null; operation: 'put' | 'restore'; restored_from: number | null }
): Response {
  const issues = validateConfig(key as Schemas['ConfigKey'], value);
  if (issues.length > 0) return validationFailed(issues);
  const list = (settingsStore[key] ??= []);
  const current = list[list.length - 1];
  const expected = ifMatch === null ? null : Number(ifMatch.replace(/^W\//, '').replace(/"/g, ''));
  if ((current?.revision ?? null) !== expected) {
    return problem(412, 'Precondition Failed', 'Die Einstellungen wurden inzwischen geändert');
  }
  const next: d.MockConfigRevision = {
    revision: (current?.revision ?? 0) + 1,
    value: structuredClone(value) as Record<string, unknown>,
    updated_at: new Date().toISOString(),
    updated_by: 'admin',
    ...extra
  };
  list.push(next);
  return etagged(key, next);
}

const LEVEL_RANK: Record<string, number | undefined> = {
  ERROR: 0,
  WARN: 1,
  INFO: 2,
  DEBUG: 3,
  TRACE: 4
};

/** Logs: filters service (repeatable), instance, level (minimum severity), q, video, correlation, range. */
export const logHandlers: RequestHandler[] = [
  http.get(`${BASE}/logs`, ({ request }) => {
    if (!loggedIn) return unauthorized();
    const p = new URL(request.url).searchParams;
    const services = p.getAll('service');
    const maxRank = p.get('level') ? LEVEL_RANK[p.get('level')!.toUpperCase()] : null;
    if (p.get('level') && maxRank === undefined)
      return badRequest(`Ungültiges Level: ${p.get('level')}`);
    const from = p.get('from') ? Date.parse(p.get('from')!) : null;
    const to = p.get('to') ? Date.parse(p.get('to')!) : null;
    const q = p.get('q')?.toLowerCase();
    const items = d.logs.filter((e) => {
      const t = Date.parse(e.ts);
      return (
        (services.length === 0 || services.includes(e.service)) &&
        (!p.get('instance') || e.instance === p.get('instance')) &&
        (maxRank == null || LEVEL_RANK[e.level]! <= maxRank) &&
        (!p.get('video_id') || e.video_id === Number(p.get('video_id'))) &&
        (!p.get('correlation_id') || e.correlation_id === p.get('correlation_id')) &&
        (from === null || t >= from) &&
        (to === null || t < to) &&
        (!q ||
          e.message.toLowerCase().includes(q) ||
          Object.values(e.fields).some((v) => String(v).toLowerCase().includes(q)))
      );
    });
    const limit = Number(p.get('limit') ?? 50);
    const start = Number(p.get('cursor') ?? 0);
    return HttpResponse.json({
      items: items.slice(start, start + limit),
      next_cursor: start + limit < items.length ? String(start + limit) : null
    });
  })
];

export const settingsHandlers: RequestHandler[] = [
  http.get(`${BASE}/settings`, () => {
    if (!loggedIn) return unauthorized();
    const items = CONFIG_KEYS.flatMap((k) => {
      const cur = settingsStore[k]?.at(-1);
      return cur ? [configEntry(k, cur)] : [];
    });
    return HttpResponse.json({ items });
  }),
  http.get(`${BASE}/settings/:key`, ({ params }) => {
    if (!loggedIn) return unauthorized();
    const key = String(params.key);
    const cur = settingsStore[key]?.at(-1);
    if (!CONFIG_KEYS.includes(key as never) || !cur) {
      return problem(404, 'Not Found', 'Noch keine Konfiguration gespeichert');
    }
    return etagged(key, cur);
  }),
  http.put(`${BASE}/settings/:key`, async ({ params, request }) => {
    if (!loggedIn) return unauthorized();
    const key = String(params.key);
    if (!CONFIG_KEYS.includes(key as never))
      return problem(404, 'Not Found', 'Unbekannter Schlüssel');
    const body = (await request.json()) as { value?: unknown; comment?: string };
    return writeConfig(key, body.value, request.headers.get('If-Match'), {
      comment: body.comment ?? null,
      operation: 'put',
      restored_from: null
    });
  }),
  http.get(`${BASE}/settings/:key/history`, ({ params }) => {
    if (!loggedIn) return unauthorized();
    const list = settingsStore[String(params.key)] ?? [];
    const items = [...list].reverse().map((r) => ({
      revision: r.revision,
      updated_at: r.updated_at,
      updated_by: r.updated_by,
      comment: r.comment,
      operation: r.operation,
      restored_from: r.restored_from
    }));
    return HttpResponse.json({ items, total: items.length, next_cursor: null });
  }),
  http.get(`${BASE}/settings/:key/history/:revision`, ({ params }) => {
    if (!loggedIn) return unauthorized();
    const key = String(params.key);
    const r = settingsStore[key]?.find((x) => x.revision === Number(params.revision));
    return r
      ? HttpResponse.json(configEntry(key, r))
      : problem(404, 'Not Found', 'Revision nicht gefunden');
  }),
  http.post(`${BASE}/settings/:key/history/:revision/restore`, ({ params, request }) => {
    if (!loggedIn) return unauthorized();
    const key = String(params.key);
    const rev = Number(params.revision);
    const r = settingsStore[key]?.find((x) => x.revision === rev);
    if (!r) return problem(404, 'Not Found', 'Revision nicht gefunden');
    return writeConfig(key, r.value, request.headers.get('If-Match'), {
      comment: `Restored revision ${rev}`,
      operation: 'restore',
      restored_from: rev
    });
  })
];

/** Alle Command-Endpunkte (POST/PUT/PATCH/DELETE außer Auth) → 202 CommandAccepted. */
export const commandHandlers: RequestHandler[] = (['post', 'put', 'patch', 'delete'] as const).map(
  (method) =>
    http[method](`${BASE}/*`, ({ request }) => {
      if (new URL(request.url).pathname.startsWith(`${BASE}/auth/`)) return undefined;
      return loggedIn ? HttpResponse.json(d.commandAccepted(), { status: 202 }) : unauthorized();
    })
);

/** Mutable duplicate store; `resetMockDuplicates` restores the seed data. */
let duplicates = structuredClone(d.duplicateDetails);
export function resetMockDuplicates(): void {
  duplicates = structuredClone(d.duplicateDetails);
}

const RESOLVED = {
  replace: 'REPLACED',
  discard: 'DISCARDED',
  not_duplicate: 'NOT_DUPLICATE'
} as const;

const problem = (status: number, title: string, detail: string, code?: string) =>
  HttpResponse.json(
    { title, status, detail, ...(code ? { code } : {}) },
    { status, headers: { 'Content-Type': 'application/problem+json' } }
  );

const SVG = (label: string) =>
  `<svg xmlns="http://www.w3.org/2000/svg" width="320" height="180"><rect width="320" height="180" fill="#667"/><text x="160" y="95" fill="#fff" font-size="20" text-anchor="middle">${label}</text></svg>`;

export const duplicateHandlers: RequestHandler[] = [
  http.get(`${BASE}/duplicates`, ({ request }) => {
    if (!loggedIn) return unauthorized();
    const url = new URL(request.url);
    const statuses = url.searchParams.getAll('status');
    const matchType = url.searchParams.get('match_type');
    const items = duplicates
      .filter((x) => statuses.length === 0 || statuses.includes(x.status))
      .filter((x) => !matchType || x.match_type === matchType)
      .map(d.duplicateSummary);
    return HttpResponse.json({ items, total: items.length, next_cursor: null });
  }),
  http.post(`${BASE}/duplicates/recheck`, async ({ request }) => {
    if (!loggedIn) return unauthorized();
    const body = (await request.json().catch(() => null)) as {
      thresholds?: { distance_tolerance?: number };
      duplicate_ids?: number[];
    } | null;
    if (!body) return problem(400, 'Bad Request', 'Ungültiger Body');
    const ids = body.duplicate_ids;
    if (ids?.includes(999)) return problem(504, 'Gateway Timeout', 'Matcher antwortet nicht');
    if (ids?.includes(998)) return problem(503, 'Service Unavailable', 'Matcher im Aufbau');
    if (ids?.some((i) => !duplicates.some((x) => x.id === i))) {
      return problem(404, 'Not Found', 'Duplikat-Fall nicht gefunden');
    }
    const dist = body.thresholds?.distance_tolerance ?? 31;
    const mockUlid = (n: number) => `01JD7X3K9V5T2M8Q4R6W0Y${String(n).padStart(4, '0')}`;
    const open = duplicates.filter((x) => x.status === 'OPEN' && (!ids || ids.includes(x.id)));
    const pairs = open.map((x, i) => {
      const before = {
        match_type: x.match_type,
        query_match_pct: x.query_match_pct,
        target_match_pct: x.target_match_pct
      };
      const kind = dist < 20 ? 'dropped' : (['unchanged', 'changed'] as const)[i % 2]!;
      return {
        duplicate_id: x.id,
        video_id: mockUlid(x.new_video.id),
        other_video_id: mockUlid(x.existing_video.id),
        change: kind,
        before,
        ...(kind === 'dropped'
          ? {}
          : {
              after:
                kind === 'changed'
                  ? {
                      ...before,
                      query_match_pct: Math.max(0, (before.query_match_pct ?? 0) - 12.5)
                    }
                  : before
            })
      };
    });
    if (dist > 40) {
      pairs.push({
        video_id: mockUlid(9001),
        other_video_id: mockUlid(9002),
        change: 'added',
        after: { match_type: 'partial', query_match_pct: 55, target_match_pct: 91.2 }
      } as never);
    }
    return HttpResponse.json({
      thresholds: {
        distance_tolerance: dist,
        quality_tolerance: 50,
        match_percent_duplicate: 80,
        match_percent_partial: 80,
        candidate_min_hits: 8
      },
      pairs,
      truncated: false
    });
  }),
  http.get(`${BASE}/duplicates/:id`, ({ params }) => {
    if (!loggedIn) return unauthorized();
    const found = duplicates.find((x) => x.id === Number(params.id));
    return found ? HttpResponse.json(found) : problem(404, 'Not Found', 'Fall nicht gefunden');
  }),
  http.post(`${BASE}/duplicates/:id/resolve`, async ({ params, request }) => {
    if (!loggedIn) return unauthorized();
    const found = duplicates.find((x) => x.id === Number(params.id));
    if (!found) return problem(404, 'Not Found', 'Fall nicht gefunden');
    if (found.status !== 'OPEN') return problem(409, 'Conflict', 'Fall bereits entschieden');
    const body = (await request.json()) as { action: keyof typeof RESOLVED | 'defer' };
    if (body.action !== 'defer') {
      found.status = RESOLVED[body.action];
      found.resolved_by = 'admin';
      found.resolved_at = new Date().toISOString();
    }
    return HttpResponse.json(d.commandAccepted(), { status: 202 });
  }),
  http.get(`${BASE}/videos/:id/thumbnail`, ({ params, request }) => {
    const t = new URL(request.url).searchParams.get('t') ?? '';
    return new HttpResponse(SVG(`Video ${String(params.id)} @ ${t} s`), {
      headers: { 'Content-Type': 'image/svg+xml' }
    });
  })
];

/** Mutable reject/trash stores; `resetMockRejectsTrash` restores the seed data. */
let rejects = structuredClone(d.rejectPage.items ?? []);
let trash = structuredClone(d.trashEntries);
let nextTrashId = 100;
export function resetMockRejectsTrash(): void {
  rejects = structuredClone(d.rejectPage.items ?? []);
  trash = structuredClone(d.trashEntries);
  nextTrashId = 100;
}

const trashTotal = () => trash.reduce((n, e) => n + e.size_bytes, 0);

export const rejectTrashHandlers: RequestHandler[] = [
  http.get(`${BASE}/rejects`, ({ request }) => {
    if (!loggedIn) return unauthorized();
    const p = new URL(request.url).searchParams;
    const resolved = p.get('resolved') ?? 'open';
    const codes = p.getAll('reason_code');
    const items = rejects
      .filter((r) =>
        resolved === 'any'
          ? true
          : resolved === 'open'
            ? r.resolved === null
            : r.resolved === resolved
      )
      .filter((r) => codes.length === 0 || codes.includes(r.reason_code));
    return HttpResponse.json({ items, total: items.length, next_cursor: null });
  }),
  http.post(`${BASE}/rejects/:id/retry`, ({ params }) => {
    if (!loggedIn) return unauthorized();
    const r = rejects.find((x) => x.id === Number(params.id));
    if (!r) return problem(404, 'Not Found', 'Reject nicht gefunden');
    if (r.resolved) return problem(409, 'Conflict', 'Reject bereits bearbeitet');
    r.resolved = 'RETRIED';
    return HttpResponse.json(d.commandAccepted('vp.job.retry'), { status: 202 });
  }),
  http.post(`${BASE}/rejects/:id/trash`, ({ params }) => {
    if (!loggedIn) return unauthorized();
    const r = rejects.find((x) => x.id === Number(params.id));
    if (!r) return problem(404, 'Not Found', 'Reject nicht gefunden');
    if (r.resolved || r.video_id == null) {
      return problem(409, 'Conflict', 'Reject bereits bearbeitet oder ohne Video');
    }
    r.resolved = 'DELETED';
    nextTrashId += 1;
    trash.unshift({
      id: nextTrashId,
      video_id: r.video_id,
      original_name: r.original_name ?? null,
      path: `trash/${nextTrashId}/${r.original_name ?? 'unbekannt'}`,
      kind: 'reject',
      size_bytes: 52_000_000,
      added_at: new Date().toISOString()
    });
    return HttpResponse.json(d.commandAccepted('vp.reject.trash'), { status: 202 });
  }),
  http.get(`${BASE}/trash/summary`, () => {
    if (!loggedIn) return unauthorized();
    const by = new Map<string, { kind: string; count: number; size_bytes: number }>();
    for (const e of trash) {
      const k = by.get(e.kind) ?? { kind: e.kind, count: 0, size_bytes: 0 };
      k.count += 1;
      k.size_bytes += e.size_bytes;
      by.set(e.kind, k);
    }
    const oldest = trash.map((e) => e.added_at).sort()[0] ?? null;
    return HttpResponse.json({
      count: trash.length,
      total_size_bytes: trashTotal(),
      oldest_added_at: oldest,
      by_kind: [...by.values()]
    } as Schemas['TrashSummary']);
  }),
  http.get(`${BASE}/trash`, ({ request }) => {
    if (!loggedIn) return unauthorized();
    const kinds = new URL(request.url).searchParams.getAll('kind');
    const items = trash.filter((e) => kinds.length === 0 || kinds.includes(e.kind));
    return HttpResponse.json({
      items,
      total: items.length,
      total_size_bytes: trashTotal(),
      next_cursor: null
    });
  }),
  http.post(`${BASE}/trash/purge`, async ({ request }) => {
    if (!loggedIn) return unauthorized();
    const body = (await request.json()) as { confirm?: boolean; expected_count?: number };
    if (body.confirm !== true || typeof body.expected_count !== 'number') {
      return problem(400, 'Bad Request', 'confirm und expected_count erforderlich');
    }
    if (body.expected_count !== trash.length) {
      return problem(409, 'Conflict', 'Papierkorb hat sich geändert');
    }
    trash = [];
    return HttpResponse.json(d.commandAccepted('vp.trash.purge'), { status: 202 });
  }),
  http.post(`${BASE}/trash/:id/purge`, async ({ params, request }) => {
    if (!loggedIn) return unauthorized();
    const body = (await request.json()) as { confirm?: boolean };
    if (body.confirm !== true) return problem(400, 'Bad Request', 'confirm erforderlich');
    if (!trash.some((e) => e.id === Number(params.id))) {
      return problem(404, 'Not Found', 'Eintrag nicht gefunden');
    }
    trash = trash.filter((e) => e.id !== Number(params.id));
    return HttpResponse.json(d.commandAccepted('vp.trash.purge'), { status: 202 });
  }),
  http.post(`${BASE}/trash/:id/restore`, ({ params }) => {
    if (!loggedIn) return unauthorized();
    if (!trash.some((e) => e.id === Number(params.id))) {
      return problem(404, 'Not Found', 'Eintrag nicht gefunden');
    }
    trash = trash.filter((e) => e.id !== Number(params.id));
    return HttpResponse.json(d.commandAccepted('vp.trash.restore'), { status: 202 });
  })
];

export const liveLink = ws.link('*/api/v1/ws');
/** Connected mock clients with their subscriptions (dev mock pushes rename results to them). */
const liveClients = new Map<{ send: (data: string) => void }, Map<string, string[]>>();

export const liveHandlers: WebSocketHandler[] = [
  liveLink.addEventListener('connection', ({ client }) => {
    client.send(
      JSON.stringify({
        type: 'hello',
        server_time: new Date().toISOString(),
        api_version: '0.1.0',
        last_event_id: null
      })
    );
    const subs = new Map<string, string[]>();
    liveClients.set(client, subs);
    let n = 0;
    const timer = setInterval(() => {
      n += 1;
      for (const [id, channels] of subs) {
        if (channels.includes('heartbeats')) {
          client.send(
            JSON.stringify({
              type: 'heartbeat',
              subscription: id,
              instance: { ...d.services[0], last_heartbeat_at: new Date().toISOString() }
            })
          );
        }
        if (channels.includes('events') && n % 5 === 0) {
          client.send(
            JSON.stringify({
              type: 'event',
              subscription: id,
              event: {
                id: `01JD7X3K9V5T2M8Q4R6W0Y${String(n).padStart(4, '0')}`,
                type: n % 10 === 0 ? 'encode.completed' : 'video.hashed',
                version: 1,
                source: 'mock@localhost',
                time: new Date().toISOString(),
                subject: `video/${d.progress.video_id}`,
                correlation_id: '01JD7X3K9V5T2M8Q4R6W0YB711',
                causation_id: null,
                data: { video_id: d.progress.video_id }
              }
            })
          );
        }
        if (channels.includes('progress')) {
          client.send(
            JSON.stringify({
              type: 'progress',
              subscription: id,
              event_type: 'encode.progress',
              progress: { ...d.progress, percent: Math.min(100, d.progress.percent + n) }
            })
          );
        }
      }
    }, 2000);
    client.addEventListener('message', (ev) => {
      const msg = JSON.parse(String(ev.data)) as {
        type: string;
        id?: string;
        channels?: string[];
        nonce?: string;
      };
      if (msg.type === 'subscribe' && msg.id) {
        subs.set(msg.id, msg.channels ?? []);
        client.send(
          JSON.stringify({ type: 'subscribed', id: msg.id, channels: msg.channels ?? [] })
        );
      } else if (msg.type === 'unsubscribe' && msg.id) subs.delete(msg.id);
      else if (msg.type === 'ping') client.send(JSON.stringify({ type: 'pong', nonce: msg.nonce }));
    });
    client.addEventListener('close', () => {
      clearInterval(timer);
      liveClients.delete(client);
    });
  })
];

/** Reihenfolge: spezifische Handler vor dem generischen Command-Catch-all. */
export const handlers: (RequestHandler | WebSocketHandler)[] = [
  ...authHandlers,
  ...duplicateHandlers,
  ...artistHandlers,
  ...rejectTrashHandlers,
  ...settingsHandlers,
  ...readHandlers,
  ...videoHandlers,
  ...eventHandlers,
  ...logHandlers,
  ...commandHandlers,
  ...liveHandlers
];
