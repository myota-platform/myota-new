# web/participant

The participants' interface, served at `myota-test.ea7klk.es`.

| | |
| --- | --- |
| Chunk | **P2** |
| Framework | Svelte 5 (runes) + Vite |
| Output | static tree, no server runtime |
| Design system | `04-organic`, from `docs/ui/styles/04-organic/` |

## What it is

A single-page application with a hand-written router, because every path is static and a
routing dependency would do pattern matching for six strings. The route table is
`src/router.js`; it is also the list of every URL the app answers, including the four that
arrive from an email.

| Screen | Route | State |
| --- | --- | --- |
| Discover | `/` | front door when signed out; the catalogue with debounced search when signed in |
| Map | `/map` | viewport of pins, keyboard pannable, with a detail sheet |
| Place | `/place/{id}` | one place: geometry summary, categories, publication |
| Activate | `/activate` | routed, session required, arrives with P5 |
| Awards | `/awards` | routed, arrives with P6 |
| Account | `/account` | complete: profile, sessions, address change, sign-out |
| Sign in | `/login` | complete |
| Register | `/register` | complete |
| Check your email | `/check-email` | complete (mockup `participant-05`) |
| Recover | `/recover` | complete |
| Set a new password | `/reset` | complete (mockup `participant-06`) |
| Confirm an address | `/verify` | complete |
| Address change | `/email/confirm`, `/email/revert` | complete |

The two "arrives with" screens (Activate, Awards) use one component
(`src/lib/ComingUp.svelte`) that names the chunk and the issue. When the chunk lands, that
component and its callers are deleted in the same change.

The map (P7) is Leaflet over raster tiles, with the tile URL, attribution and zoom ceiling in
`libs/ui-map/tiles.json` — one file, read by the app and by `tools/check_csp.py`, so the
policy and the map cannot drift apart. The library is code-split: `/` and the auth screens
never download it. `GET /v1/entities?bbox=…` is the data, asked for
`map.getBounds().toBBoxString()`, which is already in the contract's `minLon,minLat,maxLon,maxLat`
order. Each marker is a real `<button>`, because Leaflet's own marker is not focusable and Tab
must reach the pins. A place whose record is under review is drawn in ochre and never hidden.

## The three rules the client follows

1. **No token in storage.** The refresh credential is an HttpOnly cookie; the access token is
   a module binding in `src/api.js` and dies with the tab. `src/api.test.js` asserts that
   nothing is written to `localStorage` or `sessionStorage` after signing in.
2. **One refresh attempt, then give up.** A 401 triggers a single refresh and a single retry.
3. **Relative paths only.** `/v1/...` on this origin; the bundle contains no other host.

The guard (`src/guard.js`) decides what to *show*. It is not an authorisation mechanism: the
gateway refuses a participant session on `/v1/admin/**`, and every endpoint authorises its
own caller.

Email links do not act on page load. A mail scanner that prefetches `/verify` or
`/email/confirm` must not spend the token or move an account, so those screens act only on a
button press.

## Design system

`04-organic`, imported from `docs/ui/styles/04-organic/style.css`, which imports
`libs/ui-tokens/tokens.css`. The palette has exactly one definition in the repository;
`tools/check_design_system.py` fails a build that copies it or overrides a token locally. The
app adds only what a static mockup does not need: a skip link, focus visibility, and the
states a screen has while a request is in flight.

## Tasks

```sh
make -C web/participant build   # npm ci && vite build → dist/
make -C web/participant test    # vitest
make -C web/participant dev     # vite dev server
```
