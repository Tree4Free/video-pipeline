// Prüft, dass src/lib/api/schema.d.ts zu docs/api/openapi.yaml passt (Drift-Check).
import { readFileSync } from 'node:fs';
import { fileURLToPath, pathToFileURL } from 'node:url';
import openapiTS, { astToString } from 'openapi-typescript';

const spec = fileURLToPath(new URL('../../docs/api/openapi.yaml', import.meta.url));
const target = fileURLToPath(new URL('../src/lib/api/schema.d.ts', import.meta.url));

const ast = await openapiTS(pathToFileURL(spec));
const fresh = astToString(ast);
const current = readFileSync(target, 'utf8');

// Die CLI hängt dieselbe Ausgabe an; Zeilenenden normalisieren.
const norm = (s) => s.replace(/\r\n/g, '\n').trim();
if (!norm(current).endsWith(norm(fresh)) && norm(current) !== norm(fresh)) {
    console.error(
        'src/lib/api/schema.d.ts passt nicht zu docs/api/openapi.yaml – bitte "npm run gen:api" ausführen und das Ergebnis einchecken.'
    );
    process.exit(1);
}
console.log('API-Typen aktuell.');
