// Client-side mirror of `vp_common::naming::check_file_stem`
// (crates/common/src/naming/sanitize.rs, design doc 7.2 step 5). The server stays authoritative
// (`400 invalid_name`, `sort.failed`); this only gives early, German feedback. Edge cases where
// JS `\s` and Rust `char::is_whitespace` differ are caught by the server check.

export const FORBIDDEN_CHARS = ['/', '\\', ':', '*', '?', '"', '<', '>', '|'] as const;
export const MAX_COMPONENT_BYTES = 200;
const RESERVED_NAMES = new Set([
  'CON',
  'PRN',
  'AUX',
  'NUL',
  ...Array.from({ length: 9 }, (_, i) => `COM${i + 1}`),
  ...Array.from({ length: 9 }, (_, i) => `LPT${i + 1}`)
]);

const encoder = new TextEncoder();
const utf8Bytes = (s: string): number => encoder.encode(s).length;

/** Unicode NFC, as the catalog normalizes before checking. */
export const nfc = (s: string): string => s.normalize('NFC');

export interface FileNameParts {
  dir: string;
  stem: string;
  ext: string;
}

/** Splits a logical path into directory, stem and extension (without dot); `null` without extension. */
export function splitFileName(path: string): FileNameParts | null {
  const slash = path.lastIndexOf('/');
  const dir = slash < 0 ? '' : path.slice(0, slash);
  const file = path.slice(slash + 1);
  const dot = file.lastIndexOf('.');
  if (dot <= 0 || dot === file.length - 1) return null;
  return { dir, stem: file.slice(0, dot), ext: file.slice(dot + 1) };
}

/**
 * Returns `null` if the name is valid, otherwise a German message.
 * `current` is the present stem; an exactly equal name is reported as unchanged.
 */
export function checkFileStem(raw: string, ext: string, current?: string): string | null {
  const stem = nfc(raw);
  const trimmed = stem.replace(/^[\s.]+|[\s.]+$/gu, '');
  if (stem === '' || trimmed === '') return 'Bitte einen Dateinamen eingeben.';
  for (const c of stem) {
    if ((FORBIDDEN_CHARS as readonly string[]).includes(c)) {
      return `Unzulässiges Zeichen „${c}“ – nicht erlaubt sind / \\ : * ? " < > |`;
    }
    if (/\p{Cc}/u.test(c)) return 'Der Name enthält ein Steuerzeichen.';
  }
  if (trimmed !== stem) {
    return 'Der Name darf nicht mit einem Punkt oder Leerzeichen beginnen oder enden.';
  }
  const first = stem.split('.')[0] ?? '';
  if (RESERVED_NAMES.has(first.toUpperCase())) return `„${first}“ ist ein reservierter Gerätename.`;
  const bytes = utf8Bytes(stem) + 1 + utf8Bytes(ext);
  if (bytes > MAX_COMPONENT_BYTES) {
    return `Der Name ist zu lang: ${bytes} Bytes mit Endung, höchstens ${MAX_COMPONENT_BYTES}.`;
  }
  if (current !== undefined && stem === current) return 'Der Name ist unverändert.';
  return null;
}
