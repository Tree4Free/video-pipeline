import { describe, expect, it } from 'vitest';
import { CONFIG_DEFS, type ConfigKey } from './schemas';
import { validateConfig } from './validate';

describe('validateConfig', () => {
  it.each(CONFIG_DEFS)('accepts_schema_example_and_empty_override_for_$key', (def) => {
    expect(validateConfig(def.key, def.defaults)).toEqual([]);
    expect(validateConfig(def.key, {})).toEqual([]);
  });

  // One targeted violation per key: [key, override, pointer, message fragment]
  const violations: [ConfigKey, unknown, string, string][] = [
    ['analyzer', { probe: { min_duration_s: -1 } }, '/probe/min_duration_s', 'mindestens'],
    [
      'analyzer',
      { duplicate_decision: { match_percent_duplicate: 101 } },
      '/duplicate_decision/match_percent_duplicate',
      'höchstens'
    ],
    ['analyzer', { bogus: 1 }, '/bogus', 'Unbekanntes Feld'],
    ['analyzer', { profile_rules: [{ when: {} }] }, '/profile_rules/0/profile', 'Pflichtfeld'],
    ['hash-service', { hashing: { hwaccel: 'warp-drive' } }, '/hashing/hwaccel', 'Muss einer von'],
    [
      'hash-service',
      { matching: { distance_tolerance: 300 } },
      '/matching/distance_tolerance',
      'höchstens'
    ],
    ['encoder', { container: 'avi' }, '/container', 'Muss einer von'],
    ['encoder', { parallel_jobs: 0 }, '/parallel_jobs', 'mindestens 1'],
    ['encoder', { parallel_jobs: 'many' }, '/parallel_jobs', 'Falscher Typ'],
    ['sorter', { letter_groups: [] }, '/letter_groups', 'Mindestens 1'],
    ['sorter', { collision: 'overwrite' }, '/collision', 'Muss einer von'],
    [
      'sorter',
      { trash: { auto_purge_after_days: 0 } },
      '/trash/auto_purge_after_days',
      'mindestens'
    ],
    [
      'catalog',
      { stuck_jobs: { default_timeout_s: 'x' } },
      '/stuck_jobs/default_timeout_s',
      'Falscher Typ'
    ],
    [
      'catalog',
      { stuck_jobs: { state_timeouts_s: { ENCODING: 5 } } },
      '/stuck_jobs/state_timeouts_s/ENCODING',
      'mindestens 60'
    ],
    [
      'catalog',
      { stuck_jobs: { watchdog: { encoding_liveness_s: 5 } } },
      '/stuck_jobs/watchdog/encoding_liveness_s',
      'mindestens 300'
    ]
  ];

  it.each(violations)('rejects_%s_%j_at_%s', (key, value, pointer, fragment) => {
    const issues = validateConfig(key, value);
    const hit = issues.find((i) => i.pointer === pointer);
    expect(hit, JSON.stringify(issues)).toBeDefined();
    expect(hit?.message).toContain(fragment);
  });

  it('every_key_has_a_rejected_violation', () => {
    for (const def of CONFIG_DEFS) {
      expect(violations.some(([k]) => k === def.key)).toBe(true);
    }
  });

  it('validates_the_merged_value_so_partial_overrides_are_fine', () => {
    expect(validateConfig('sorter', { collision: 'suffix' })).toEqual([]);
  });

  it('rejects_non_objects', () => {
    expect(validateConfig('sorter', [])[0]?.pointer).toBe('');
    expect(validateConfig('sorter', null)[0]?.message).toContain('JSON-Objekt');
  });
});
