export const COMMIT_URL_BASE = 'https://github.com/Tree4Free/video-pipeline/commit/';

export interface BuildInfo {
  commit: string;
  dirty: boolean;
  url: string | null;
}

export function makeBuildInfo(commit: string, dirty = false): BuildInfo {
  const known = commit !== 'unknown';
  return { commit, dirty, url: known ? `${COMMIT_URL_BASE}${commit}` : null };
}

/** `abc123def456`, `abc123def456-dirty` or `unknown`. */
export function formatCommit(i: { commit: string; dirty?: boolean }): string {
  return i.dirty && i.commit !== 'unknown' ? `${i.commit}-dirty` : i.commit;
}

/** Splits `abc123def456-dirty` (as in `GET /health` and the heartbeat) into a [`BuildInfo`]. */
export function parseCommit(value: string): BuildInfo {
  const c = value.replace(/-dirty$/, '');
  return makeBuildInfo(c.slice(0, 12), value.endsWith('-dirty'));
}

export type CommitStatus = 'same' | 'different' | 'unknown';

/**
 * Compares the build of an instance with a reference build (the catalog). `-dirty` is ignored,
 * short hashes compare by prefix; a missing or `unknown` side yields `'unknown'`.
 */
export function commitStatus(
  instance: string | null | undefined,
  reference: string | null | undefined
): CommitStatus {
  const norm = (c: string | null | undefined) => (c ?? '').replace(/-dirty$/, '').toLowerCase();
  const a = norm(instance);
  const b = norm(reference);
  if (!a || !b || a === 'unknown' || b === 'unknown') return 'unknown';
  return a.startsWith(b) || b.startsWith(a) ? 'same' : 'different';
}

export const buildInfo: BuildInfo = makeBuildInfo(__VP_COMMIT__, __VP_COMMIT_DIRTY__);
