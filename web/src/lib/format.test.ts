import { describe, expect, it } from 'vitest';
import {
  formatBytes,
  formatDuration,
  formatNumber,
  formatPercent01,
  formatPercent100,
  formatRelative
} from './format';

describe('formatBytes', () => {
  it('handles_zero_and_small', () => {
    expect(formatBytes(0)).toBe('0 B');
    expect(formatBytes(1023)).toBe('1.023 B');
  });
  it('uses_binary_units', () => {
    expect(formatBytes(1024)).toBe('1,0 KiB');
    expect(formatBytes(1.5 * 1024 ** 3)).toBe('1,5 GiB');
  });
  it('keeps_sign_and_handles_null', () => {
    expect(formatBytes(-1024)).toBe('-1,0 KiB');
    expect(formatBytes(null)).toBe('–');
  });
  it('caps_at_largest_unit', () => {
    expect(formatBytes(2 * 1024 ** 6)).toMatch(/PiB$/);
  });
});

describe('formatDuration', () => {
  it('formats_seconds_minutes_hours', () => {
    expect(formatDuration(0)).toBe('0 s');
    expect(formatDuration(42)).toBe('42 s');
    expect(formatDuration(59)).toBe('59 s');
    expect(formatDuration(60)).toBe('1 min 00 s');
    expect(formatDuration(3900)).toBe('1 h 05 min');
  });
  it('null_and_negative_are_dash', () => {
    expect(formatDuration(null)).toBe('–');
    expect(formatDuration(-1)).toBe('–');
  });
});

describe('formatPercent', () => {
  it('distinguishes_scales', () => {
    expect(formatPercent01(0.03)).toBe('3,0 %');
    expect(formatPercent100(42.5)).toBe('42,5 %');
    expect(formatPercent01(undefined)).toBe('–');
  });
});

describe('formatRelative', () => {
  const now = Date.parse('2026-11-23T12:00:00Z');
  it('picks_unit', () => {
    expect(formatRelative('2026-11-23T11:59:48Z', now)).toBe('vor 12 s');
    expect(formatRelative('2026-11-23T11:55:00Z', now)).toBe('vor 5 min');
    expect(formatRelative('2026-11-23T10:00:00Z', now)).toBe('vor 2 h');
    expect(formatRelative('2026-11-20T12:00:00Z', now)).toBe('vor 3 d');
  });
  it('future_clamps_to_zero_and_invalid_is_dash', () => {
    expect(formatRelative('2026-11-23T12:00:05Z', now)).toBe('vor 0 s');
    expect(formatRelative(null, now)).toBe('–');
    expect(formatRelative('nope', now)).toBe('–');
  });
});

describe('formatNumber', () => {
  it('uses_german_decimal_comma', () => {
    expect(formatNumber(1.1, 1)).toBe('1,1');
  });
});
