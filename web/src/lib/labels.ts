import type { Schemas } from '$lib/api';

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
