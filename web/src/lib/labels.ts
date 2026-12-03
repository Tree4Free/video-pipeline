import type { Schemas } from '#lib/api';

/** German labels for reject reason codes (design doc 5.2). */
export const rejectReasonLabel = {
  UNSUPPORTED_EXTENSION: 'Dateityp nicht unterstützt',
  PROBE_FAILED: 'Analyse fehlgeschlagen',
  NO_VIDEO_STREAM: 'kein Videostream',
  TOO_SHORT: 'zu kurz',
  HASH_FAILED: 'Hashing fehlgeschlagen',
  ENCODE_FAILED: 'Encoding fehlgeschlagen',
  VERIFY_FAILED: 'Prüfung fehlgeschlagen',
  SORT_NO_RULE: 'keine Sortierregel',
  MANUAL: 'manuell abgewiesen'
} as const satisfies Record<Schemas['RejectReason'], string>;

/** German labels for trash entry kinds (design doc 7.4). */
export const trashKindLabel = {
  original: 'Original',
  replaced: 'Ersetzt',
  discarded_duplicate: 'Verworfenes Duplikat',
  reject: 'Reject'
} as const satisfies Record<Schemas['TrashKind'], string>;

/** German labels for sort rules (design doc 7.2). */
export const sortRuleLabel = {
  separator: 'Trennzeichen',
  artist_list: 'Künstlerliste',
  parent_folder: 'Elternordner',
  manual: 'manuell',
  unorganized: 'unsortiert'
} as const satisfies Record<Schemas['SortRule'], string>;

/** German labels for `/duplicates/recheck` changes (design doc 5.5). */
export const recheckChangeLabel = {
  unchanged: 'unverändert',
  changed: 'geändert',
  dropped: 'entfällt',
  added: 'neu'
} as const;

/** German labels for the optional encoding state of library videos (design doc 6.8). */
export const encodeStatusLabel = {
  NONE: 'nicht kodiert',
  QUEUED: 'wartet',
  ENCODING: 'kodiert gerade',
  DONE: 'kodiert',
  SKIPPED: 'übersprungen',
  FAILED: 'fehlgeschlagen',
  EXCLUDED: 'ausgeschlossen'
} as const satisfies Record<Schemas['EncodeStatus'], string>;

/** German labels for `POST /videos/encode` skip reasons. */
export const encodeSkipReasonLabel = {
  not_found: 'nicht gefunden',
  not_in_library: 'nicht in der Bibliothek',
  already_active: 'wartet bereits oder läuft',
  reencode_not_confirmed: 'bereits kodiert',
  already_excluded: 'bereits ausgeschlossen',
  not_excluded: 'nicht ausgeschlossen'
} as const satisfies Record<Schemas['EncodeSelectionResult']['skipped'][number]['reason'], string>;
