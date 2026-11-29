import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import { EVENT_TYPES } from './types.gen';

describe('event type list', () => {
  it('matches_schemas_catalog_json', () => {
    const catalog = JSON.parse(
      readFileSync(resolve(process.cwd(), '../schemas/catalog.json'), 'utf8')
    ) as { entries: { kind: string; type: string }[] };
    const types = catalog.entries.filter((e) => e.kind === 'event').map((e) => e.type);
    expect([...EVENT_TYPES]).toEqual(types);
  });
});
