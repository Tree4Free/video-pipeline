import type { Schemas } from '#lib/api';

export interface MergeTarget {
  name: string;
  group: string;
}

export interface FolderMove {
  videoId: number;
  from: string;
  to: string;
}

export interface MergePreview {
  moves: FolderMove[];
  /** Videos without a `stored_path` (not in the library yet); they are not moved. */
  skipped: number;
}

/**
 * Client-side preview of the folder moves a merge causes: group and artist folder of every
 * stored video are replaced by those of the target (`library/<group>/<name>/<file>`).
 * Mirrors the sorter's path logic only roughly; name collisions are resolved by the sorter.
 */
export function previewMerge(
  videos: Pick<Schemas['VideoSummary'], 'id' | 'stored_path'>[],
  target: MergeTarget
): MergePreview {
  const moves: FolderMove[] = [];
  let skipped = 0;
  for (const v of videos) {
    const from = v.stored_path;
    if (!from) {
      skipped += 1;
      continue;
    }
    const file = from.slice(from.lastIndexOf('/') + 1);
    const to = `library/${target.group}/${target.name}/${file}`;
    if (to !== from) moves.push({ videoId: v.id, from, to });
  }
  return { moves, skipped };
}
