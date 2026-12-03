// Resolves the commit the UI is built from (issue #365). Runs in Node (vite.config.ts).
import { execFileSync } from 'node:child_process';

export interface CommitInfo {
  commit: string;
  dirty: boolean;
}

/** Runs a command and returns trimmed stdout; throws on failure. */
export type Run = (cmd: string, args: string[]) => string;

export const runGit: Run = (cmd, args) =>
  execFileSync(cmd, args, { stdio: 'pipe', encoding: 'utf8' }).trim();

const SHA = /^[0-9a-f]{7,40}$/;
const SHORT = 12;

/**
 * Order: `VP_GIT_COMMIT` (Docker build arg; optional `-dirty` suffix), then `git`, then `unknown`.
 * Only hex SHAs are accepted so arbitrary strings never end up in the bundle.
 */
export function resolveCommit(
  env: Record<string, string | undefined>,
  run: Run = runGit
): CommitInfo {
  const fromEnv = env.VP_GIT_COMMIT?.trim().toLowerCase();
  if (fromEnv) {
    const dirty = fromEnv.endsWith('-dirty');
    const sha = dirty ? fromEnv.slice(0, -'-dirty'.length) : fromEnv;
    if (SHA.test(sha)) return { commit: sha.slice(0, SHORT), dirty };
  }
  try {
    const sha = run('git', ['rev-parse', `--short=${SHORT}`, 'HEAD']);
    if (!SHA.test(sha)) return { commit: 'unknown', dirty: false };
    let dirty = false;
    try {
      dirty = run('git', ['status', '--porcelain', '--untracked-files=no']) !== '';
    } catch {
      dirty = false;
    }
    return { commit: sha, dirty };
  } catch {
    return { commit: 'unknown', dirty: false };
  }
}
