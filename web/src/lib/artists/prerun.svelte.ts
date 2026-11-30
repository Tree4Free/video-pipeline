import { ApiError } from '#lib/api';
import {
  getPrerun,
  importArtists,
  startPrerun,
  type ArtistImportRequest,
  type PrerunResult
} from './api';

type Candidate = PrerunResult['candidates'][number];
export type ArtistRef = { id: number; name: string };
export type RowAction = 'import' | 'alias' | 'skip';

export interface CandidateRow {
  /** Original candidate name from the scan (stable key). */
  name: string;
  /** Edited name that is sent on import. */
  edited: string;
  action: RowAction;
  aliasOf: ArtistRef | null;
  /** `aliasOf` was pre-filled from `similar_to` and not yet confirmed by the user. */
  suggested: boolean;
  file_count: number;
  examples: string[];
  known: boolean;
  similar_to: ArtistRef[];
}

export const POLL_MS = 2000;

const keyOf = (s: string): string => s.trim().toLowerCase();

/** Pre-fills the action: known → skip, similar → alias (suggestion), else import. */
export function toRow(c: Candidate): CandidateRow {
  const similar = c.similar_to ?? [];
  const base = {
    name: c.name,
    edited: c.name,
    file_count: c.file_count,
    examples: c.examples ?? [],
    known: c.known,
    similar_to: similar
  };
  if (c.known) return { ...base, action: 'skip', aliasOf: null, suggested: false };
  if (similar.length > 0) {
    return { ...base, action: 'alias', aliasOf: similar[0]!, suggested: true };
  }
  return { ...base, action: 'import', aliasOf: null, suggested: false };
}

export interface ImportPlan {
  request: ArtistImportRequest;
  /** Names that were merged because they are equal after trim/case folding. */
  merged: string[];
  /** Original names of rows that would be sent with an empty name or an alias without target. */
  invalid: string[];
}

/** Builds the import payload from the edited rows: skipped rows are left out. */
export function toImportRequest(rows: CandidateRow[]): ImportPlan {
  const out: { key: string; name: string; alias_of?: number }[] = [];
  const merged: string[] = [];
  const invalid: string[] = [];
  for (const r of rows) {
    if (r.action === 'skip') continue;
    const name = r.edited.trim();
    if (name === '' || (r.action === 'alias' && !r.aliasOf)) {
      invalid.push(r.name);
      continue;
    }
    const alias_of = r.action === 'alias' ? r.aliasOf!.id : undefined;
    const prev = out.find((o) => o.key === keyOf(name));
    if (prev) {
      merged.push(name);
      if (prev.alias_of === undefined && alias_of !== undefined) prev.alias_of = alias_of;
      continue;
    }
    out.push(
      alias_of === undefined ? { key: keyOf(name), name } : { key: keyOf(name), name, alias_of }
    );
  }
  return {
    request: {
      artists: out.map(({ name, alias_of }) =>
        alias_of === undefined ? { name } : { name, alias_of }
      )
    },
    merged,
    invalid
  };
}

export interface Forecast {
  importFiles: number;
  skipFiles: number;
  /** Server forecast plus files of discarded, not yet known candidates. */
  unorganized: number;
}

/**
 * The server forecast assumes that all candidates are imported. Discarding a candidate that is
 * not already in the list leaves its files unorganized; known candidates are still matched.
 */
export function forecast(rows: CandidateRow[], serverForecast: number): Forecast {
  let importFiles = 0;
  let skipFiles = 0;
  let extra = 0;
  for (const r of rows) {
    if (r.action === 'skip') {
      skipFiles += r.file_count;
      if (!r.known) extra += r.file_count;
    } else importFiles += r.file_count;
  }
  return { importFiles, skipFiles, unorganized: serverForecast + extra };
}

const storageKey = (commandId: string) => `prerun-edit:${commandId}`;

type Saved = Record<string, Pick<CandidateRow, 'edited' | 'action' | 'aliasOf' | 'suggested'>>;

const msg = (e: unknown): string => (e instanceof Error ? e.message : String(e));

export class PrerunState {
  result: PrerunResult | null = $state(null);
  rows: CandidateRow[] = $state([]);
  loaded = $state(false);
  starting = $state(false);
  importing = $state(false);
  error: string | null = $state(null);
  notice: string | null = $state(null);
  importAccepted = $state(false);
  importError: string | null = $state(null);

  #timer: ReturnType<typeof setInterval> | undefined;

  get running(): boolean {
    return this.result?.status === 'running';
  }

  /** Loads the last run; adopts rows (restoring saved edits) when it changed. */
  async refresh(): Promise<void> {
    try {
      const res = await getPrerun();
      this.#adopt(res);
      this.error = null;
    } catch (e) {
      this.error = msg(e);
    } finally {
      this.loaded = true;
    }
    this.#syncPolling();
  }

  #adopt(res: PrerunResult | null): void {
    const prev = this.result;
    this.result = res;
    if (res?.status !== 'completed') {
      if (!prev || prev.command_id !== res?.command_id) this.rows = [];
      return;
    }
    if (prev?.command_id === res.command_id && prev?.status === 'completed') return;
    const rows = res.candidates.map(toRow);
    const saved = this.#load(res.command_id);
    for (const r of rows) {
      const s = saved?.[r.name];
      if (s) Object.assign(r, s);
    }
    this.rows = rows;
  }

  async start(): Promise<void> {
    this.starting = true;
    this.error = null;
    this.notice = null;
    this.importAccepted = false;
    try {
      await startPrerun();
      this.result = { status: 'running', candidates: [] };
      this.rows = [];
      this.notice = 'Vorlauf gestartet.';
    } catch (e) {
      if (e instanceof ApiError && e.status === 409) {
        this.notice = 'Vorlauf läuft bereits.';
        await this.refresh();
      } else {
        this.error = msg(e);
      }
    } finally {
      this.starting = false;
    }
    this.#syncPolling();
  }

  async doImport(): Promise<boolean> {
    const plan = toImportRequest(this.rows);
    if (plan.invalid.length > 0) {
      this.importError = `Ungültige Zeilen: ${plan.invalid.join(', ')}`;
      return false;
    }
    this.importing = true;
    this.importError = null;
    try {
      await importArtists(plan.request.artists);
      this.importAccepted = true;
      return true;
    } catch (e) {
      this.importError =
        e instanceof ApiError && e.status === 400 ? `Import abgelehnt: ${e.message}` : msg(e);
      return false;
    } finally {
      this.importing = false;
    }
  }

  /** Call after every edit: keeps the edit state per run across reloads. */
  persist(): void {
    const id = this.result?.command_id;
    if (!id) return;
    const saved: Saved = {};
    for (const r of this.rows) {
      saved[r.name] = {
        edited: r.edited,
        action: r.action,
        aliasOf: r.aliasOf,
        suggested: r.suggested
      };
    }
    try {
      sessionStorage.setItem(storageKey(id), JSON.stringify(saved));
    } catch {
      /* storage unavailable: edits just do not survive a reload */
    }
  }

  #load(id: string | undefined): Saved | null {
    if (!id) return null;
    try {
      const raw = sessionStorage.getItem(storageKey(id));
      return raw ? (JSON.parse(raw) as Saved) : null;
    } catch {
      return null;
    }
  }

  #syncPolling(): void {
    if (this.running && !this.#timer) {
      this.#timer = setInterval(() => void this.refresh(), POLL_MS);
    } else if (!this.running && this.#timer) {
      clearInterval(this.#timer);
      this.#timer = undefined;
    }
  }

  destroy(): void {
    clearInterval(this.#timer);
    this.#timer = undefined;
  }
}
