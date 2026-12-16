// Mutable mock store for artists, unsorted videos and sort suggestions (#46).
import { http, HttpResponse, type RequestHandler } from 'msw';
import type { Schemas } from '../lib/api/types';
import * as d from './data';
import { checkFileStem, splitFileName } from '../lib/naming';

const BASE = '/api/v1';
const NOW = '2026-11-23T19:44:12Z';

type Artist = Schemas['Artist'];
type Video = Schemas['VideoSummary'];

export const matchKey = (s: string): string =>
  s
    .normalize('NFD')
    .replace(/\p{Diacritic}/gu, '')
    .trim()
    .toLowerCase();

const GROUPS: [string, string][] = [
  ['abc', 'abc'],
  ['def', 'def'],
  ['ghi', 'ghi'],
  ['jkl', 'jkl'],
  ['mno', 'mno'],
  ['pqrs', 'pqrs'],
  ['tuv', 'tuv'],
  ['wxyz', 'wxyz']
];
export function groupOf(name: string): string {
  const c = matchKey(name)[0] ?? '';
  return GROUPS.find(([, letters]) => letters.includes(c))?.[0] ?? '0-9';
}

const artist = (
  id: number,
  name: string,
  aliases: string[],
  video_count: number,
  source: Artist['source'] = 'manual'
): Artist => ({
  id,
  name,
  match_key: matchKey(name),
  group: groupOf(name),
  aliases: aliases.map((alias) => ({ alias, alias_key: matchKey(alias) })),
  source,
  video_count,
  created_at: NOW
});

const stored = (id: number, artistName: string, a: number, file: string): Video => ({
  ...d.videos[3]!,
  id,
  original_name: file,
  artist: { id: a, name: artistName },
  title: file.replace(/\.[^.]+$/, ''),
  stored_path: `library/${groupOf(artistName)}/${artistName}/${file}`
});

const seedArtists = (): Artist[] => [
  artist(1, 'Lena Muster', ['L. Muster', 'Lena M.'], 2),
  artist(2, 'Max Beispiel', ['Max B.'], 3, 'import'),
  artist(3, 'Ärzte Cover', [], 1, 'separator'),
  artist(4, 'Zoë Leer', [], 0),
  artist(5, '3 Doors Up', ['Three Doors Up'], 1, 'import')
];

const seedStored = (): Video[] => [
  stored(5001, 'Lena Muster', 1, 'Winterlied.mkv'),
  stored(5002, 'Lena Muster', 1, 'Herbstlied.mkv'),
  stored(5003, 'Max Beispiel', 2, 'Regen.mp4'),
  stored(5004, 'Max Beispiel', 2, 'Nachtfahrt.mp4'),
  stored(5005, 'Max Beispiel', 2, 'Größe & Weite (live).mp4'),
  stored(5006, 'Ärzte Cover', 3, 'Schrei.mkv'),
  stored(5007, '3 Doors Up', 5, 'Kryptonit.mkv')
];

type Unsorted = Schemas['UnsortedItem'];
const unsortedItem = (
  id: number,
  name: string,
  title: string,
  suggestion?: { id: number; name: string; title: string }
): Unsorted => ({
  video: {
    ...d.videos[2]!,
    id,
    original_name: name,
    stored_path: `library/_Unsortiert/${name}`
  },
  inbox_relpath: `inbox/${name}`,
  title,
  ...(suggestion
    ? {
        suggestion: {
          artist: { id: suggestion.id, name: suggestion.name },
          title: suggestion.title
        }
      }
    : {})
});

const seedUnsorted = (): Unsorted[] => [
  unsortedItem(4801, 'Lena Muster - Frühlingslied.mkv', 'Lena Muster - Frühlingslied', {
    id: 1,
    name: 'Lena Muster',
    title: 'Frühlingslied'
  }),
  unsortedItem(4802, 'Lena Muster - Sommerregen.mkv', 'Lena Muster - Sommerregen', {
    id: 1,
    name: 'Lena Muster',
    title: 'Sommerregen'
  }),
  unsortedItem(4803, 'Lena Muster - Herbstwind.mp4', 'Lena Muster - Herbstwind', {
    id: 1,
    name: 'Lena Muster',
    title: 'Herbstwind'
  }),
  unsortedItem(4804, 'Max B. - Gewitter.mkv', 'Max B. - Gewitter', {
    id: 2,
    name: 'Max Beispiel',
    title: 'Gewitter'
  }),
  unsortedItem(4805, 'Mitschnitt 2026-11-20.ts', 'Mitschnitt 2026-11-20'),
  unsortedItem(4806, 'clip_final_v2.avi', 'clip_final_v2')
];

let artists = seedArtists();
let storedVideos = seedStored();
let unsorted = seedUnsorted();
let nextId = 100;

export function resetMockArtists(): void {
  artists = seedArtists();
  storedVideos = seedStored();
  unsorted = seedUnsorted();
  nextId = 100;
  prerun = null;
}

// ── Prerun (#185): 404 → POST → running for two polls → completed ──
type Prerun = Schemas['PrerunResult'];
type PrerunCandidate = Prerun['candidates'][number];
let prerun: { polls: number } | null = null;
const PRERUN_POLLS = 2;

const cand = (
  name: string,
  file_count: number,
  extra: Partial<PrerunCandidate> = {}
): PrerunCandidate => ({
  name,
  file_count,
  examples: [`${name} - Beispiel.mkv`, `${name} - Live.mp4`].slice(0, Math.min(file_count, 2)),
  known: false,
  ...extra
});

export const prerunCandidates = (): PrerunCandidate[] => [
  cand('Sonnenfeld', 412),
  cand('Lena Muster', 25, { known: true }),
  cand('Max Beispiel', 18, { known: true }),
  cand('Lena Mustr', 4, { similar_to: [{ id: 1, name: 'Lena Muster' }] }),
  cand('Max Beispeil', 3, { similar_to: [{ id: 2, name: 'Max Beispiel' }] }),
  cand('Three Doors Up', 9, { known: true }),
  cand('Nachtschicht', 31),
  cand('Die Wellen', 22),
  cand('Rotes Haus', 17),
  cand('Zoe Leer', 6, { similar_to: [{ id: 4, name: 'Zoë Leer' }] }),
  cand('Kaffeesatz', 12),
  cand('DJ Nebel', 8),
  cand('Waldlicht', 5),
  cand('Eisvogel', 2),
  cand('Mitschnitt', 1)
];

const prerunResult = (): Prerun => {
  const candidates = prerunCandidates();
  const running = (prerun?.polls ?? 0) < PRERUN_POLLS;
  const base = { command_id: d.ulid(901), started_at: NOW, candidates: [] };
  if (running) return { ...base, status: 'running' };
  return {
    ...base,
    status: 'completed',
    completed_at: NOW,
    files_scanned: 1450,
    unorganized_forecast: 37,
    unorganized_examples: ['clip_final_v2.avi', 'Mitschnitt 2026-11-20.ts', 'IMG_0042.mov'],
    candidates
  };
};

const problem = (status: number, title: string, detail: string, code?: string) =>
  HttpResponse.json(
    { title, status, detail, ...(code ? { code } : {}) },
    { status, headers: { 'Content-Type': 'application/problem+json' } }
  );
const unauthorized = () => problem(401, 'Unauthorized', 'Anmeldung erforderlich');
const notFound = () => problem(404, 'Not Found', 'Künstler nicht gefunden');

const find = (id: unknown) => artists.find((a) => a.id === Number(id));
const conflictingKey = (key: string, exceptId?: number) =>
  artists.find(
    (a) => a.id !== exceptId && (a.match_key === key || a.aliases.some((x) => x.alias_key === key))
  );

function page<T>(all: T[], url: URL) {
  const limit = Number(url.searchParams.get('limit') ?? 50);
  const start = Number(url.searchParams.get('cursor') ?? 0);
  const next = start + limit < all.length ? String(start + limit) : null;
  return { items: all.slice(start, start + limit), total: all.length, next_cursor: next };
}

const sorters: Record<string, (a: Artist, b: Artist) => number> = {
  name: (a, b) => a.match_key.localeCompare(b.match_key),
  video_count: (a, b) => a.video_count - b.video_count,
  created_at: (a, b) => a.id - b.id
};

/** Session check, injected by handlers.ts (avoids an import cycle). */
let isLoggedIn: () => boolean = () => false;
export function bindMockSession(fn: () => boolean): void {
  isLoggedIn = fn;
}

const guard =
  (
    fn: (ctx: { request: Request; params: Record<string, unknown> }) => Response | Promise<Response>
  ) =>
  (ctx: { request: Request; params: Record<string, unknown> }) =>
    isLoggedIn() ? fn(ctx) : unauthorized();

export const artistHandlers: RequestHandler[] = [
  // Registered first: `/artists/:id` would otherwise swallow `/artists/prerun`.
  http.get(
    `${BASE}/artists/prerun`,
    guard(() => {
      if (!prerun) return problem(404, 'Not Found', 'Noch kein Vorlauf');
      const res = prerunResult();
      if (res.status === 'running') prerun.polls++;
      return HttpResponse.json(res);
    })
  ),
  http.post(
    `${BASE}/artists/prerun`,
    guard(() => {
      if (prerun && prerun.polls < PRERUN_POLLS) {
        return problem(409, 'Conflict', 'Vorlauf läuft bereits');
      }
      prerun = { polls: 0 };
      return HttpResponse.json(d.commandAccepted('vp.artist.prerun'), { status: 202 });
    })
  ),
  http.post(
    `${BASE}/artists/import`,
    guard(async ({ request }) => {
      const body = (await request.json()) as {
        artists?: { name: string; alias_of?: number }[];
      };
      const list = body.artists ?? [];
      if (list.some((x) => !x.name?.trim())) return problem(400, 'Bad Request', 'Name fehlt');
      for (const x of list) {
        const name = x.name.trim();
        if (x.alias_of !== undefined) {
          const target = find(x.alias_of);
          if (!target) return problem(400, 'Bad Request', `Künstler ${x.alias_of} unbekannt`);
          if (!conflictingKey(matchKey(name))) {
            target.aliases.push({ alias: name, alias_key: matchKey(name) });
          }
        } else if (!conflictingKey(matchKey(name))) {
          artists.push(artist(nextId++, name, [], 0, 'import'));
        }
      }
      return HttpResponse.json(d.commandAccepted('vp.artist.import'), { status: 202 });
    })
  ),
  http.get(
    `${BASE}/artists`,
    guard(({ request }) => {
      const url = new URL(request.url);
      const q = matchKey(url.searchParams.get('q') ?? '');
      const group = url.searchParams.get('group');
      const sort = url.searchParams.get('sort') ?? 'name';
      const key = sort.replace(/^-/, '');
      const cmp = sorters[key];
      if (!cmp) return problem(400, 'Bad Request', `Ungültige Sortierung: ${sort}`);
      let items = artists.filter(
        (a) =>
          (!q || a.match_key.includes(q) || a.aliases.some((x) => x.alias_key.includes(q))) &&
          (!group || a.group === group)
      );
      items = [...items].sort(cmp);
      if (sort.startsWith('-')) items.reverse();
      return HttpResponse.json(page(items, url));
    })
  ),
  http.post(
    `${BASE}/artists`,
    guard(async ({ request }) => {
      const body = (await request.json()) as { name: string; aliases?: string[] };
      const name = body.name.trim();
      if (!name) return problem(400, 'Bad Request', 'Name fehlt');
      const keys = [name, ...(body.aliases ?? [])].map(matchKey);
      const hit = keys.map((k) => conflictingKey(k)).find(Boolean);
      if (hit) return problem(409, 'Conflict', `Name oder Alias kollidiert mit „${hit.name}“`);
      const a = artist(nextId++, name, body.aliases ?? [], 0);
      artists.push(a);
      return HttpResponse.json(a, { status: 201 });
    })
  ),
  http.get(
    `${BASE}/artists/:id`,
    guard(({ params }) => {
      const a = find(params.id);
      return a ? HttpResponse.json(a) : notFound();
    })
  ),
  http.patch(
    `${BASE}/artists/:id`,
    guard(async ({ request, params }) => {
      const a = find(params.id);
      if (!a) return notFound();
      const body = (await request.json()) as { name: string; keep_old_name_as_alias?: boolean };
      const name = body.name.trim();
      const hit = conflictingKey(matchKey(name), a.id);
      if (hit) return problem(409, 'Conflict', `Name kollidiert mit „${hit.name}“`);
      if (body.keep_old_name_as_alias !== false && matchKey(a.name) !== matchKey(name)) {
        a.aliases.push({ alias: a.name, alias_key: matchKey(a.name) });
      }
      a.name = name;
      a.match_key = matchKey(name);
      a.group = groupOf(name);
      a.aliases = a.aliases.filter((x) => x.alias_key !== a.match_key);
      return HttpResponse.json(a);
    })
  ),
  http.delete(
    `${BASE}/artists/:id/aliases/:alias`,
    guard(({ params }) => {
      const a = find(params.id);
      if (!a) return notFound();
      const alias = decodeURIComponent(String(params.alias));
      const before = a.aliases.length;
      a.aliases = a.aliases.filter((x) => x.alias !== alias && x.alias_key !== alias);
      if (a.aliases.length === before) return problem(404, 'Not Found', 'Alias nicht gefunden');
      return HttpResponse.json(a);
    })
  ),
  http.post(
    `${BASE}/artists/:id/aliases`,
    guard(async ({ request, params }) => {
      const a = find(params.id);
      if (!a) return notFound();
      const { alias } = (await request.json()) as { alias: string };
      const hit = conflictingKey(matchKey(alias));
      if (hit) return problem(409, 'Conflict', `Alias kollidiert mit „${hit.name}“`);
      a.aliases.push({ alias: alias.trim(), alias_key: matchKey(alias) });
      return HttpResponse.json(a, { status: 201 });
    })
  ),
  http.delete(
    `${BASE}/artists/:id`,
    guard(({ params }) => {
      const a = find(params.id);
      if (!a) return notFound();
      if (a.video_count > 0) {
        return problem(409, 'Conflict', 'Künstler hat noch Videos – erst zusammenführen');
      }
      artists = artists.filter((x) => x !== a);
      return new HttpResponse(null, { status: 204 });
    })
  ),
  http.post(
    `${BASE}/artists/:id/merge`,
    guard(async ({ request, params }) => {
      const src = find(params.id);
      if (!src) return notFound();
      const { into_artist_id } = (await request.json()) as { into_artist_id: number };
      const dst = find(into_artist_id);
      if (!dst) return notFound();
      if (dst.id === src.id) return problem(409, 'Conflict', 'Quelle und Ziel sind identisch');
      for (const v of storedVideos.filter((x) => x.artist?.id === src.id)) {
        v.artist = { id: dst.id, name: dst.name };
        v.stored_path = `library/${dst.group}/${dst.name}/${v.stored_path!.split('/').pop()}`;
      }
      dst.video_count += src.video_count;
      for (const al of [{ alias: src.name, alias_key: src.match_key }, ...src.aliases]) {
        if (!dst.aliases.some((x) => x.alias_key === al.alias_key)) dst.aliases.push(al);
      }
      artists = artists.filter((x) => x !== src);
      return HttpResponse.json(dst);
    })
  ),
  // Only artist-filtered video lists are served here; everything else falls through.
  http.get(`${BASE}/videos`, ({ request }) => {
    const url = new URL(request.url);
    const id = url.searchParams.get('artist_id');
    if (id === null) return undefined;
    if (!isLoggedIn()) return unauthorized();
    return HttpResponse.json(
      page(
        storedVideos.filter((v) => v.artist?.id === Number(id)),
        url
      )
    );
  }),
  http.get(`${BASE}/unsorted/suggestions`, () => {
    if (!isLoggedIn()) return unauthorized();
    const byArtist = new Map<number, Schemas['SuggestionGroup']>();
    for (const u of unsorted) {
      if (!u.suggestion) continue;
      const g = byArtist.get(u.suggestion.artist.id) ?? {
        artist: u.suggestion.artist,
        video_ids: []
      };
      g.video_ids.push(u.video.id);
      byArtist.set(u.suggestion.artist.id, g);
    }
    return HttpResponse.json({ items: [...byArtist.values()] });
  }),
  http.post(`${BASE}/unsorted/suggestions/confirm`, async ({ request }) => {
    if (!isLoggedIn()) return unauthorized();
    const body = (await request.json()) as { video_ids?: number[]; artist_id?: number };
    const hit = unsorted.filter(
      (u) =>
        u.suggestion &&
        (body.video_ids
          ? body.video_ids.includes(u.video.id)
          : u.suggestion.artist.id === body.artist_id)
    );
    if (hit.length === 0) return problem(400, 'Bad Request', 'Keine passenden Vorschläge');
    unsorted = unsorted.filter((u) => !hit.includes(u));
    return HttpResponse.json(
      { items: hit.map(() => d.commandAccepted('vp.sort.confirm')) },
      { status: 202 }
    );
  }),
  http.get(`${BASE}/unsorted`, ({ request }) => {
    if (!isLoggedIn()) return unauthorized();
    const url = new URL(request.url);
    const q = url.searchParams.get('q')?.toLowerCase();
    const has = url.searchParams.get('has_suggestion');
    const items = unsorted.filter(
      (u) =>
        (!q || u.video.original_name.toLowerCase().includes(q)) &&
        (has === null || Boolean(u.suggestion) === (has === 'true'))
    );
    return HttpResponse.json(page(items, url));
  }),
  http.post(`${BASE}/unsorted/:id/assign`, async ({ request, params }) => {
    if (!isLoggedIn()) return unauthorized();
    const item = unsorted.find((u) => u.video.id === Number(params.id));
    if (!item) return problem(404, 'Not Found', 'Video nicht gefunden');
    const body = (await request.json()) as {
      artist_id?: number;
      artist_name?: string;
      no_artist?: boolean;
      title: string;
      strict_name?: boolean;
    };
    if (body.strict_name) {
      const ext = splitFileName(item.video.stored_path ?? '')?.ext ?? '';
      if (checkFileStem(body.title, ext) !== null) {
        return problem(400, 'Bad Request', 'Invalid file name', 'invalid_name');
      }
    }
    if (body.no_artist) {
      // Filed without an artist: nothing to look up or create.
    } else if (body.artist_id !== undefined) {
      if (!find(body.artist_id)) return problem(404, 'Not Found', 'Künstler nicht gefunden');
    } else {
      const key = matchKey(body.artist_name ?? '');
      if (conflictingKey(key)) {
        return problem(409, 'Conflict', `Künstler „${body.artist_name}“ existiert bereits`);
      }
      artists.push(artist(nextId++, body.artist_name!.trim(), [], 0));
    }
    unsorted = unsorted.filter((u) => u !== item);
    return HttpResponse.json(d.commandAccepted('vp.sort.assign'), { status: 202 });
  }),
  http.post(
    `${BASE}/settings/sorter/test`,
    guard(async ({ request }) => {
      const body = (await request.json().catch(() => null)) as {
        names?: unknown;
        config?: unknown;
      } | null;
      if (!body || !Array.isArray(body.names) || body.names.length === 0) {
        return problem(400, 'Bad Request', 'names darf nicht leer sein');
      }
      if (
        body.config !== undefined &&
        (typeof body.config !== 'object' || body.config === null || Array.isArray(body.config))
      ) {
        return problem(422, 'Validation failed', 'config muss ein Objekt sein');
      }
      const cfg = (body.config ?? {}) as { unorganized_dir?: string; separators?: string[] };
      const unorganized = cfg.unorganized_dir ?? '_Unsortiert';
      const separators = cfg.separators ?? [' - ', ' – ', ' — '];
      const results = (body.names as string[]).map((name) => {
        const sep = separators.find((s) => name.includes(s));
        const stem = name.replace(/\.[^.]+$/, '');
        if (!sep) {
          return {
            name,
            rule: 'unorganized' as const,
            title: stem,
            target_path: `${unorganized}/${name}`
          };
        }
        const [artistRaw = '', ...rest] = stem.split(sep);
        const known = artists.find(
          (a) =>
            a.match_key === matchKey(artistRaw) ||
            a.aliases.some((x) => x.alias_key === matchKey(artistRaw))
        );
        const artistName = known?.name ?? artistRaw.trim();
        const group = groupOf(artistName);
        const ext = name.slice(stem.length);
        const title = rest.join(sep).trim();
        return {
          name,
          rule: known ? ('artist_list' as const) : ('separator' as const),
          artist: artistName,
          artist_is_new: !known,
          matched_alias: known && known.name !== artistRaw.trim() ? artistRaw.trim() : null,
          title,
          group,
          target_path: `library/${group}/${artistName}/${title}${ext}`
        };
      });
      return HttpResponse.json({ results });
    })
  )
];
