import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { parse } from 'yaml';
import { describe, expect, it } from 'vitest';
import { areas } from './nav';

const routes = Object.keys(import.meta.glob('/src/routes/**/+page.svelte'));
const spec = parse(readFileSync(resolve(process.cwd(), '../docs/api/openapi.yaml'), 'utf8'));

describe('areas', () => {
  it('has_ten_areas', () => {
    expect(areas).toHaveLength(10);
  });

  it('has_a_route_for_every_area', () => {
    for (const a of areas) {
      const file =
        a.path === '/' ? '/src/routes/+page.svelte' : `/src/routes${a.path}/+page.svelte`;
      expect(routes, a.path).toContain(file);
    }
  });

  it('api_areas_match_openapi_x_ui_area', () => {
    const used = new Set<string>();
    for (const item of Object.values<Record<string, { 'x-ui-area'?: string | string[] }>>(
      spec.paths
    )) {
      for (const op of Object.values(item)) {
        const area = op['x-ui-area'];
        for (const a of Array.isArray(area) ? area : area ? [area] : []) used.add(a);
      }
    }
    for (const a of areas) expect(used, a.apiArea).toContain(a.apiArea);
    // Alle Bereiche außer Anmeldung/System sind in der Navigation.
    // `Logs`: API seit #370 vorhanden, die Seite und der Navigationseintrag kommen mit #371
    // (dort diese Ausnahme entfernen).
    const nav = new Set(areas.map((a) => a.apiArea));
    for (const a of used) {
      if (!['Anmeldung', 'System', 'Logs'].includes(a)) expect(nav, a).toContain(a);
    }
  });
});
