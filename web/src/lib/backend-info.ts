import { api } from '#lib/api/client';
import { parseCommit, type BuildInfo } from '#lib/build-info';

let cached: Promise<BuildInfo | null> | null = null;

async function fetchBackendInfo(): Promise<BuildInfo | null> {
  try {
    const { data } = await api.GET('/health');
    return data ? parseCommit(data.commit) : null;
  } catch {
    return null;
  }
}

/**
 * Build commit of the catalog (`GET /health`), fetched once and shared by the sidebar and the
 * services page. A failed fetch is not cached, so the next caller retries.
 */
export function loadBackendInfo(): Promise<BuildInfo | null> {
  if (!cached) {
    const p = fetchBackendInfo().then((info) => {
      if (!info && cached === p) cached = null;
      return info;
    });
    cached = p;
  }
  return cached;
}

/** For tests. */
export function resetBackendInfo(): void {
  cached = null;
}
