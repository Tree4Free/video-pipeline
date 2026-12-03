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

export const buildInfo: BuildInfo = makeBuildInfo(__VP_COMMIT__, __VP_COMMIT_DIRTY__);
