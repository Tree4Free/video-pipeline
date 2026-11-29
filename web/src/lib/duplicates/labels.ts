import type { Schemas } from '$lib/api';

export const matchTypeLabel = {
  exact: 'exakt',
  perceptual: 'perceptual',
  partial: 'Ausschnitt'
} as const satisfies Record<Schemas['MatchType'], string>;

export const statusLabel = {
  OPEN: 'offen',
  REPLACED: 'ersetzt',
  DISCARDED: 'verworfen',
  NOT_DUPLICATE: 'kein Duplikat'
} as const satisfies Record<Schemas['DuplicateStatus'], string>;

type CriterionName = Schemas['QualityComparison']['criteria'][number]['name'];

export const criterionLabel = {
  resolution: 'Auflösung',
  duration: 'Dauer',
  bit_depth_hdr: 'Bittiefe/HDR',
  effective_quality: 'Effektive Qualität',
  audio: 'Audio'
} as const satisfies Record<CriterionName, string>;

/** Known threshold keys (design doc 5.5); unknown keys are shown as-is. */
const THRESHOLDS: Record<string, string> = {
  distance_tolerance: 'Distanz-Toleranz',
  quality_tolerance: 'Qualitäts-Toleranz',
  match_percent_duplicate: 'Übereinstimmung für Duplikat (%)',
  match_percent_partial: 'Übereinstimmung für Ausschnitt (%)',
  candidate_min_hits: 'Mindest-Treffer für Kandidaten'
};
export const thresholdLabel = (key: string): string => THRESHOLDS[key] ?? key;

/** Formats a comparison value: resolutions as `1920×1080`, durations via `formatDuration`. */
export function formatCriterionValue(
  name: CriterionName,
  v: unknown,
  formatDuration: (s: number) => string
): string {
  if (v == null) return '–';
  if (name === 'duration' && typeof v === 'number') return formatDuration(v);
  if (
    name === 'resolution' &&
    typeof v === 'object' &&
    'width' in v &&
    'height' in v &&
    typeof v.width === 'number' &&
    typeof v.height === 'number'
  ) {
    return `${v.width}×${v.height}`;
  }
  return typeof v === 'object' ? JSON.stringify(v) : String(v);
}
