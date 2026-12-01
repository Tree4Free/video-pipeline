import { afterEach, describe, expect, it, vi } from 'vitest';
import { uuidV4 } from './uuid';

const V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;
const realGetRandomValues = globalThis.crypto.getRandomValues.bind(globalThis.crypto);

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('uuidV4', () => {
  it('delegates_to_random_uuid_when_available', () => {
    const spy = vi.fn(() => '11111111-1111-4111-8111-111111111111');
    vi.stubGlobal('crypto', { randomUUID: spy, getRandomValues: realGetRandomValues });
    expect(uuidV4()).toBe('11111111-1111-4111-8111-111111111111');
    expect(spy).toHaveBeenCalledOnce();
  });

  it('falls_back_to_get_random_values_without_random_uuid', () => {
    const grv = vi.fn(realGetRandomValues);
    vi.stubGlobal('crypto', { getRandomValues: grv });
    expect(uuidV4()).toMatch(V4);
    expect(grv).toHaveBeenCalledOnce();
  });

  it('fallback_sets_version_and_variant_bits', () => {
    const fill = (v: number) => (a: Uint8Array) => {
      a.fill(v);
      return a;
    };
    vi.stubGlobal('crypto', { getRandomValues: fill(0xff) });
    expect(uuidV4()).toBe('ffffffff-ffff-4fff-bfff-ffffffffffff');
    vi.stubGlobal('crypto', { getRandomValues: fill(0x00) });
    expect(uuidV4()).toBe('00000000-0000-4000-8000-000000000000');
  });

  it('fallback_values_are_unique', () => {
    vi.stubGlobal('crypto', { getRandomValues: realGetRandomValues });
    const set = new Set(Array.from({ length: 1000 }, () => uuidV4()));
    expect(set.size).toBe(1000);
  });
});
