// Stellt sicher, dass kein MSW-Code im Produktions-Build landet (außer der statischen mockServiceWorker.js).
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';

const root = new URL('../dist', import.meta.url).pathname;
const hits = [];
(function walk(dir) {
    for (const name of readdirSync(dir)) {
        const p = join(dir, name);
        if (statSync(p).isDirectory()) walk(p);
        else if (/\.(js|mjs|html)$/.test(name) && name !== 'mockServiceWorker.js') {
            if (/setupWorker|msw\/browser|mockServiceWorker/.test(readFileSync(p, 'utf8')))
                hits.push(p);
        }
    }
})(root);
if (hits.length) {
    console.error('MSW-Code im Produktions-Build gefunden:\n' + hits.join('\n'));
    process.exit(1);
}
console.log('Kein MSW-Code im Build.');
