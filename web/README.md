# Web UI

SPA in TypeScript (design doc 9). Built and served as static files by the catalog (axum) from `web/dist`; `index.html` serves as the SPA fallback.

## Framework decision

**SvelteKit 2 + Svelte 5** with `@sveltejs/adapter-static` in pure SPA mode (`ssr = false`, `fallback: 'index.html'`), TypeScript `strict`.

- small bundle and little boilerplate (runes instead of store scaffolding),
- file-based routing fits the ten areas (`src/routes/<area>`),
- static export without a Node server at runtime – fits "catalog serves static files".

## Commands

```bash
cd web
npm ci
npm run dev          # Vite dev server, /api (incl. WebSocket) is forwarded to VP_API_TARGET
npm run dev:mock     # without catalog: MSW mock backend in the browser, log in with any user and password "mock"
npm run gen:event-types # regenerate src/lib/events/types.gen.ts from ../schemas/catalog.json (check it in)
npm run gen:api      # regenerate src/lib/api/schema.d.ts from ../docs/api/openapi.yaml (check it in)
npm run lint && npm run check && npm test && npm run build
```

- `VP_API_TARGET` (default `http://localhost:8080`): target of the dev proxy.
- `npm run check` fails if `types.gen.ts` does not match `schemas/catalog.json` ("npm run gen:event-types") or `schema.d.ts` does not match `openapi.yaml` ("npm run gen:api").
- `npm run build` checks afterwards (`postbuild`) that no MSW code is in the bundle. `static/mockServiceWorker.js` is removed from `dist/` again so that it is not served.

## Structure

| Path                        | Contents                                                                                                                       |
| --------------------------- | ------------------------------------------------------------------------------------------------------------------------------ |
| `src/lib/api/`              | `openapi-fetch` client (`api`), `ApiError`, `unwrap`, `idempotencyHeaders`, type aliases (`types.ts`), generated `schema.d.ts` |
| `src/lib/session.svelte.ts` | Session (`session`, `loadSession`, `login`, `logout`)                                                                          |
| `src/lib/live/`             | `LiveSocket` (reconnect with backoff, resubscribe, `since`, duplicate filter), app instance `live`                             |
| `src/lib/nav.ts`            | Areas/navigation (`apiArea` = `x-ui-area`)                                                                                     |
| `src/mocks/`                | MSW handlers (`handlers.ts`), typed sample data (`data.ts`), `browser.ts`/`node.ts`                                            |
| `src/routes/`               | Pages, one directory per area                                                                                                  |

## Convention for area issues (#42–#47)

- Page under `src/routes/<area>/`; navigation is already in `src/lib/nav.ts`.
- Add types via aliases in `src/lib/api/types.ts`, never hand-written API types.
- Extend mock data and handlers in `src/mocks/` (typed with `Schemas[...]`) so the page runs with `npm run dev:mock` without the catalog.
- Live data via `live.subscribe(...)`; for subscriptions per area see `docs/api/websocket.md`.
