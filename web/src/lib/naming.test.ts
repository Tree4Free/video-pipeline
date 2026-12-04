import { describe, expect, it } from 'vitest';
import { checkFileStem, MAX_COMPONENT_BYTES, nfc, splitFileName } from './naming';

describe('checkFileStem', () => {
  it('accepts_normal_names', () => {
    expect(checkFileStem('Müller - Live (2019)', 'mp4')).toBeNull();
    expect(checkFileStem('Ölfrisch v1.2-final', 'mkv')).toBeNull();
    expect(checkFileStem('Console', 'mkv')).toBeNull();
  });

  it('rejects_empty_and_dots_only', () => {
    for (const s of ['', '   ', '...', ' . ']) {
      expect(checkFileStem(s, 'mkv')).toBe('Bitte einen Dateinamen eingeben.');
    }
  });

  it('names_the_forbidden_character', () => {
    for (const c of ['/', '\\', ':', '*', '?', '"', '<', '>', '|']) {
      expect(checkFileStem(`a${c}b`, 'mkv')).toContain(`„${c}“`);
    }
  });

  it('rejects_control_characters', () => {
    expect(checkFileStem('a\u0007b', 'mkv')).toBe('Der Name enthält ein Steuerzeichen.');
  });

  it('rejects_edge_dots_and_spaces_without_trimming', () => {
    for (const s of [' x', 'x.', 'x ', '.x']) {
      expect(checkFileStem(s, 'mkv')).toMatch(/nicht mit einem Punkt oder Leerzeichen/);
    }
  });

  it('rejects_reserved_device_names', () => {
    expect(checkFileStem('CON', 'mkv')).toBe('„CON“ ist ein reservierter Gerätename.');
    expect(checkFileStem('con.live', 'mkv')).toContain('„con“');
    expect(checkFileStem('LPT9', 'mkv')).toContain('reservierter');
  });

  it('counts_utf8_bytes_including_extension', () => {
    const ok = 'ä'.repeat((MAX_COMPONENT_BYTES - 4) / 2);
    expect(checkFileStem(ok, 'mkv')).toBeNull();
    expect(checkFileStem(`${ok}a`, 'mkv')).toBe(
      `Der Name ist zu lang: ${MAX_COMPONENT_BYTES + 1} Bytes mit Endung, höchstens 200.`
    );
  });

  it('normalizes_to_nfc_before_checking', () => {
    expect(nfc('Café')).toBe('Café');
    expect(checkFileStem('Café', 'mkv')).toBeNull();
    expect(checkFileStem('Café', 'mkv', 'Café')).toBe('Der Name ist unverändert.');
  });

  it('reports_unchanged_only_for_exact_match', () => {
    expect(checkFileStem('Winterlied', 'mkv', 'Winterlied')).toBe('Der Name ist unverändert.');
    expect(checkFileStem('winterlied', 'mkv', 'Winterlied')).toBeNull();
  });
});

describe('splitFileName', () => {
  it('splits_dir_stem_and_extension', () => {
    expect(splitFileName('library/jkl/Lena Muster/a.b.mkv')).toEqual({
      dir: 'library/jkl/Lena Muster',
      stem: 'a.b',
      ext: 'mkv'
    });
    expect(splitFileName('x.mp4')).toEqual({ dir: '', stem: 'x', ext: 'mp4' });
  });

  it('returns_null_without_extension', () => {
    expect(splitFileName('library/a/b/noext')).toBeNull();
    expect(splitFileName('library/a/b.d/noext')).toBeNull();
  });
});
