# Web-UI

SPA in TypeScript (Design-Doc 9). Wird gebaut und als statische Dateien vom Catalog (axum) aus `web/dist` ausgeliefert, `index.html` dient als SPA-Fallback.

## Framework-Entscheidung

**SvelteKit 2 + Svelte 5** mit `@sveltejs/adapter-static` im reinen SPA-Modus (`ssr = false`, `fallback: 'index.html'`), TypeScript `strict`.

- kleines Bundle und wenig Boilerplate (Runes statt Store-Gerüst),
- Dateirouting passt zu den zehn Bereichen (`src/routes/<bereich>`),
- statischer Export ohne Node-Server zur Laufzeit – passt zu „Catalog liefert statische Dateien aus“.

## Befehle

```bash
cd web
npm ci
npm run dev          # Vite-Dev-Server, /api (inkl. WebSocket) wird an VP_API_TARGET weitergeleitet
npm run dev:mock     # ohne Catalog: MSW-Mock-Backend im Browser, Login mit beliebigem Benutzer und Passwort „mock“
npm run gen:event-types # src/lib/events/types.gen.ts aus ../schemas/catalog.json neu erzeugen (mit einchecken)
npm run gen:api      # src/lib/api/schema.d.ts aus ../docs/api/openapi.yaml neu erzeugen (mit einchecken)
npm run lint && npm run check && npm test && npm run build
```

- `VP_API_TARGET` (Standard `http://localhost:8080`): Ziel des Dev-Proxys.
- `npm run check` schlägt fehl, wenn `types.gen.ts` nicht zu `schemas/catalog.json` passt („npm run gen:event-types“) oder `schema.d.ts` nicht zu `openapi.yaml` passt („npm run gen:api“).
- `npm run build` prüft nachgelagert (`postbuild`), dass kein MSW-Code im Bundle liegt. `static/mockServiceWorker.js` wird dabei wieder aus `dist/` entfernt, damit es nicht ausgeliefert wird.

## Aufbau

| Pfad                        | Inhalt                                                                                                                         |
| --------------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| `src/lib/api/`              | `openapi-fetch`-Client (`api`), `ApiError`, `unwrap`, `idempotencyHeaders`, Typ-Aliase (`types.ts`), generiertes `schema.d.ts` |
| `src/lib/session.svelte.ts` | Sitzung (`session`, `loadSession`, `login`, `logout`)                                                                          |
| `src/lib/live/`             | `LiveSocket` (Reconnect mit Backoff, Neu-Abo, `since`, Duplikat-Filter), App-Instanz `live`                                    |
| `src/lib/nav.ts`            | Bereiche/Navigation (`apiArea` = `x-ui-area`)                                                                                  |
| `src/mocks/`                | MSW-Handler (`handlers.ts`), typisierte Beispieldaten (`data.ts`), `browser.ts`/`node.ts`                                      |
| `src/routes/`               | Seiten, ein Verzeichnis je Bereich                                                                                             |

## Konvention für Bereichs-Issues (#42–#47)

- Seite unter `src/routes/<bereich>/`, Navigation steht bereits in `src/lib/nav.ts`.
- Typen über Aliase in `src/lib/api/types.ts` ergänzen, nie handgeschriebene API-Typen.
- Mockdaten und -Handler in `src/mocks/` erweitern (typisiert mit `Schemas[...]`), damit die Seite mit `npm run dev:mock` ohne Catalog läuft.
- Live-Daten über `live.subscribe(...)`, Abos je Bereich siehe `docs/api/websocket.md`.
