import { http, HttpResponse, ws, type RequestHandler, type WebSocketHandler } from 'msw';
import * as d from './data';
import { artistHandlers, bindMockSession } from './artists';
import type { Schemas } from '../lib/api/types';

const BASE = '/api/v1';
export const MOCK_PASSWORD = 'mock';

let loggedIn = false;
bindMockSession(() => loggedIn);

export function resetMockSession(value = false): void {
  loggedIn = value;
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
  '/artists': d.artistPage,
  '/settings': { items: d.settings }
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

export const readHandlers: RequestHandler[] = Object.entries(lists).map(([path, body]) =>
  http.get(`${BASE}${path}`, authed(body))
);

const notFound = (detail = 'Video nicht gefunden') =>
  HttpResponse.json(
    { title: 'Not Found', status: 404, detail },
    { status: 404, headers: { 'Content-Type': 'application/problem+json' } }
  );

/** Videos: minimal filtering (`q`, `status`, `stalled`) so that mock mode is usable. */
export const videoHandlers: RequestHandler[] = [
  http.get(`${BASE}/videos`, ({ request }) => {
    if (!loggedIn) return unauthorized();
    const p = new URL(request.url).searchParams;
    const q = p.get('q')?.toLowerCase();
    const status = p.getAll('status');
    let items = d.videos.filter(
      (v) =>
        (!q || v.original_name.toLowerCase().includes(q)) &&
        (status.length === 0 || status.includes(v.status)) &&
        (p.get('stalled') !== 'true' || v.stalled)
    );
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
    return v ? HttpResponse.json(v) : notFound();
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

const problem = (status: number, title: string, detail: string) =>
  HttpResponse.json(
    { title, status, detail },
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
    client.addEventListener('close', () => clearInterval(timer));
  })
];

/** Reihenfolge: spezifische Handler vor dem generischen Command-Catch-all. */
export const handlers: (RequestHandler | WebSocketHandler)[] = [
  ...authHandlers,
  ...duplicateHandlers,
  ...artistHandlers,
  ...rejectTrashHandlers,
  ...readHandlers,
  ...videoHandlers,
  ...eventHandlers,
  ...commandHandlers,
  ...liveHandlers
];
