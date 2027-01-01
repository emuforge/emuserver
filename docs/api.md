# HTTP API

The page and the app use the same API, and so can a program of yours. It answers with JSON, or with a file.

**Signing in.** A program sends a key with each request: `Authorization: Bearer efk_...`. A browser signs in once and has a cookie from then on. Make a key for
your program in **Settings → Server**, as for a device, and end it there.

```bash
curl -k -H "Authorization: Bearer $KEY" https://yourhost:8443/api/games
```

`-k` is for the server's own certificate.

**A part of a file** is asked for with `Range`, and answered with `206`. Files have an `ETag`.

## Addresses

| Method | Path | Auth | Notes |
|---|---|---|---|
| `GET` | `/api/me` | public | Returns active session authentication, profile ID/name, `is_admin`, `role`, `capabilities`, and `permissions`. |
| `POST` | `/api/auth/login` | public | Accepts server key (`efr_...`) or access key (`efk_...`, `efk_...@host`); sets `HttpOnly; SameSite=Strict` cookie and returns `role` + `permissions`. Refuses `allow_web: false` keys with `403`. |
| `POST` | `/api/auth/logout` | public | Ends the browser's session. `logout_url` is where a sign-in from elsewhere ends. |
| `GET` | `/api/auth/config` | public | The ways in that the server offers. |
| `GET` | `/api/auth/oidc/login`, `/api/auth/oidc/callback` | public | The way to an OpenID Connect provider, and back ([signing in](signin.md)). |
| `GET` | `/api/auth/proxy`, `/api/rooms/proxy-check` | public | Which made-up sign-in headers arrived: the check of a proxy that signs people in. Configured header names (`headers`) are included only for signed-in callers, and `forged` is populated only from trusted proxies. |
| `GET` | `/api/cores` | auth | The cores that play in a browser: sizes, release (`tag`, `channel`), the releases that there are (`stable`, `nightly`), the channel that is `wanted`, whether an `own` build exists, `requires_gpu` / `gpu_script`, and what each says of itself (`hello`). |
| `PUT` | `/api/cores/{id}/channel` | admin | Switches an emulator's browser `.wasm` and/or native streaming `.so` core to another channel: `{"channel": "stable"}`, `"nightly"`, or `"own"` for the build in `/config/own-cores`. |
| `POST` | `/api/cores/refresh` | admin | Reconciles browser (`own-cores/`, `web-cores/`) and native (`cores/`, `own-cores/`) cores against disk without contacting the release hub, returning `{ ok, browser_cores, native_cores, own_cores, total_cores, added, updated, removed, changed }`. |
| `POST` | `/api/cores/check` | admin | Reconciles disk and queries the release hub for newer browser and native cores now, returning `{ ok, online, browser_cores, native_cores, total_cores, updated, error }`. |
| `GET` | `/api/cores/coming` | auth | The emulators whose first core the server is still getting: a game of theirs that is started waits for it. |
| `GET` | `/api/cores/{id}/gpu.mjs` | auth | Optional packed sidecar GPU renderer script for GPU-accelerated WebAssembly cores (`n64emu`, `dcemu`); `?v=` is its content hash. |
| `GET` | `/api/cores/{id}` | auth | The core, packed; `?v=` is its version, and that address never changes what it has. |
| `GET` | `/api/games` | auth | Each permitted game's file (`frontend::remote::RemoteGame`), filtered by role, `allowed_systems`, Kids catalog, and (for strictly web-only non-streaming accounts) installed `.wasm` cores. |
| `GET` | `/api/events` | auth | Server-sent events ([below](#events)). |
| `POST` | `/api/meta/ask?client=N` | auth | Asks the metadata worker, as that number. Only an admin may change or look up anything; the others see what is known. |
| `GET` | `/api/games/{id}/rom` | auth | Read-only ROM bytes with `Range` (`206`), `ETag`, `304`, COOP/COEP headers. Permitted for all visible games even when `allow_download` is `false` so live browser/native play works. |
| `POST` | `/api/plays/{id}` | auth | Increments per-profile play count and timestamp. |
| `GET/POST` | `/api/games/{id}/saves` | auth | A person's saves of a game, or uploads one. When `allow_save_sync` is `false`, `GET` returns `[]` and `POST` returns `403`. |
| `GET` | `/api/games/{id}/saves/latest` | auth | The save in use of a `kind` (and of a memory card's `slot`), and what is known of it in the header `x-save`. `204`: there is none; `404` when `allow_save_sync` is `false`. |
| `GET` | `/api/games/{id}/files` | auth | The files that a game is in, its own first: a disc's tracks, a playlist's discs. |
| `GET` | `/api/games/{id}/files/{name}` | auth | A file beside the game, or its own, whole or in parts (`Range`): what a disc's core reads. |
| `GET` | `/api/saves` | auth | All of a person's saves, by game (`[]` when `allow_save_sync` is `false`). |
| `GET/DELETE` | `/api/saves/{id}` | auth | A save's bytes (`404` when `allow_save_sync` is `false`); or deletes it (`403` when `allow_save_sync` is `false`). |
| `POST` | `/api/saves/{id}/use` | auth | Every device plays on with this save (`403` when `allow_save_sync` is `false`). |
| `GET/PUT` | `/api/saves/{id}/picture` | auth | Serves or uploads the savestate thumbnail PNG for save `{id}` (`404`/`403` when `allow_save_sync` is `false`). |
| `POST` | `/api/library/rescan`, `/api/server/rescan` | admin | Re-scans read-only folders, broadcasts SSE `rescan` status (`scanning` / `complete` / `error`), and returns `{ ok, games, total, added, removed, message }`. |
| `GET` | `/api/server/info` | auth | Live server overview, public URL, active profile, `role`, `can_issue_keys`, `permissions`, and `kids_games`. Admins see all folders/profiles/keys; profiles with `can_issue_keys` see their own Level-2 App Keys. |
| `GET/POST` | `/api/server/profiles` | auth/admin | Lists virtual-user profiles (`role`, `can_issue_keys`, `permissions`, `key_count`; non-admins see only their own), or (admin) creates one with baseline access policy and immediately mints its primary Profile Key (`{ profile, key, pairing_string, browser_url, key_info }`). |
| `POST` | `/api/server/profiles/{id}/regenerate-key` | root | Revokes profile `{id}`'s existing primary Profile Key, cuts its live sessions, and mints a fresh primary Profile Key (`{ profile, key, pairing_string, browser_url, key_info }`). Child App Keys stay active; `admin` returns `400`. |
| `DELETE` | `/api/server/profiles/{id}` | admin | Deletes a profile, revokes its primary Profile Key and all child App Keys, and ends its games. `admin` and one's own stay. |
| `DELETE` | `/api/server/profiles/{id}/keys` | root or key-issuer | Revokes all active access keys under profile `{id}` (admins revoke both Profile Key and App Keys; non-admin key-issuers revoke only their own child App Keys) and cuts live connections. |
| `PATCH` | `/api/server/profiles/{id}` | root | Updates a profile's name, virtual-user access policy (`role`, `can_issue_keys`, `allow_web`, `allow_app`, `allow_stream`, `allow_download`, `allow_multiplayer`, `allow_save_sync`, `allowed_systems`, `kids`), admin flag, or login (`login`, `approve`, `disabled`, `unbind`), cutting stale child sessions immediately. |
| `GET/PUT` | `/api/server/signin` | root | The [sign-in settings](signin.md#every-setting) and logins, and how this request arrived; or changes those that an admin may write. |
| `POST` | `/api/server/signin/test` | root | `{"mode":"oidc"}` asks the provider what it publishes, `{"mode":"proxy"}` checks the proxy anew. |
| `POST/DELETE` | `/api/server/folders` | admin | Adds/removes read-only ROM folders and rescans. |
| `GET` | `/api/server/keys` | admin or key-issuer | Lists active access keys with effective intersected `role`, `can_issue_keys`, `is_profile_key`, and `permissions` (non-admin key-issuers see only their own Level-2 child App Keys). |
| `POST` | `/api/server/keys` | root or key-issuer | Mints a Level-2 scoped/expiring `efk_...` App Key (`is_profile_key: false`) strictly capped by its profile policy and issuer permissions; returns `pairing_string` + `browser_url`. |
| `PATCH` | `/api/server/keys/{id}` | root or key-issuer | Updates an active key's label, role, permissions, allowed systems, kids policy, or expiry in place (capped by profile/issuer; non-admins may only update their own Level-2 App Keys) and cuts stale connections. |
| `DELETE` | `/api/server/keys/{id}` | root or key-issuer | Revokes an access key (non-admin key-issuers may only revoke their own Level-2 App Keys, never their primary Profile Key). |
| `GET` | `/api/kids/config` | auth | Returns `kids_mode_enforced`, `can_manage`, and the `games` key list. |
| `GET/POST/PUT/DELETE` | `/api/kids/games` | auth/admin | Lists the kids catalog (`games` and `keys`), or (admin) adds, bulk-replaces, or removes a title from the kids list. |
| `GET/PUT` | `/api/settings` | auth | Per-profile persisted `settings.txt`. |
| `GET/PUT` | `/api/files` | auth | A person's small files that the app keeps on a disk and a page keeps here: profiles of the cores, controls and layouts, by their names. `PUT` takes those that changed, with `null` for one that is gone. |
| `GET/PUT` | `/api/hotkeys` | auth | Per-profile persisted `hotkeys.txt` (shared with `Settings -> Controllers -> Hotkeys & Combos` and live in-game tracker). |
| `GET` | `/api/art/{*key}` | auth | Serves cached artwork with `ETag`, `304`, and `Cache-Control`. |
| `GET` | `/api/docs/{repo}/{*path}` | auth | Server-side proxy and 24-hour disk cache (`<data_dir>/docs_cache/`) for official emuforge markdown docs (`emuserver`, `frontend`, and official emulator repos). Pass `?refresh=1` to bypass cache freshness; returns `text/markdown; charset=utf-8` with `X-Docs-Cache: hit\|miss\|stale` and falls back to stale cache when upstream is unreachable. |

"Auth" says who may ask: everybody (`public`), who is signed in (`auth`), an admin (`admin`), or an admin who came in
with the server key or an account, and not with a device's key (`root`). `401` is for somebody whom the server does not
know, and `403` for one who may not. `server/tests/people.rs` asks every route as each of them, and
`server/tests/access.rs` tests every role, channel, system, and kids boundary.

What changes something, and every WebSocket, is refused with `403` when a page of another site asks for it with the
browser's cookie. After five wrong server keys in a minute, an address gets `429` with `Retry-After`.

A socket that is open ends when the way in that opened it does: a key that is revoked, a browser that signs out, a login
that is switched off.

## Streams

A [streamed game](streaming.md) has these, each behind the same sign-in. `{id}` is the stream's.

| Method | Path | Auth | Notes |
|---|---|---|---|
| `GET` | `/api/streams/capabilities` | auth | Whether this server streams, whether `webtransport` is enabled, and which consoles it supports. |
| `POST` | `/api/webtransport/probe` | auth, `?invite=`, or `?room=&ticket=` | Issues a short-lived WebTransport offer (`{ port, hashes, ticket }`) for the client UDP datagram smoke test (`0x0B` echo). Requires an active (non-held, non-disabled) account, a valid room invite, or a valid room ticket. Returns `204` when WebTransport is disabled. |
| `GET` | `/api/streams` | auth | The streams that this person may see. |
| `POST` | `/api/streams` | auth | Starts one: the game, and the Streaming settings it starts with. |
| `PATCH` | `/api/streams/{id}` | auth | Changes whether others see it. |
| `DELETE` | `/api/streams/{id}` | auth | Ends it; its save goes back to the server first. |
| `POST` | `/api/streams/{id}/save` | auth | Keeps the game's save now. |
| `POST` | `/api/streams/{id}/state/save`, `/state/load` | auth | A savestate in a slot, the same slots as in a browser or the app. |
| `GET` | `/api/streams/{id}/ws` | its host, or an admin | Selkies' WebSocket: the video, the sound and its settings. Everybody else comes through a room. |
| `POST` | `/api/streams/{id}/webtransport` | its host, or an admin | Issues a one-time WebTransport offer (`{ port, hashes, ticket }`) bridged to this stream's media session. Returns `204` when WebTransport is disabled. |
| `GET` | `/api/streams/{id}/webtransport/line` | its host, or an admin (`?wt=`) | Companion liveness WebSocket that ends the QUIC WebTransport session immediately when the client disconnects. Returns `404` before upgrade when `{id}` is not accessible or `?wt=` does not match a live session ticket. |
| `GET` | `/api/streams/{id}/game` | its host, or an admin | The game's WebSocket: buttons, the menu, the size on the screen (`view`), stream scaling and bitrate, and what the stream runs at (`shape`). |

## Rooms

A room is around a streamed game, and has [a bar](coop.md#the-bar). `{id}` is the room's.

| Method | Path | Auth | Notes |
|---|---|---|---|
| `GET` | `/api/rooms` | auth | The rooms that this person may come into: those that are `listed`, and those that they are in (`yours`: `host`, `player` or `viewer`). Each with its game (`game_id`, `title`, `system`), its `host`, its `seats` and the `players` who hold one, `people`, `viewers`, whether it is `full` or `open` to come in without asking, `running_for` in seconds, and whether it is `paused`: its host was alone in it and lost their connection. Only they see it then. |
| `POST` | `/api/rooms` | auth | Starts a game in a room (`game_id`, `stream_settings`, `listed`): the room, its stream and the tokens of its links. |
| `GET/DELETE` | `/api/rooms/{id}` | its host | The same again; or ends the room. |
| `GET/PUT` | `/api/rooms/{id}/state` | its host | The game's state, or loads one. |
| `GET` | `/api/rooms/{id}/ws` | auth or `?invite=` | The room's WebSocket, whose messages are forge-stream's `room`: who is there, the chat, the controllers. Someone with no invite asks with `?wants=player` or `viewer`: they hear `waiting`, and then `welcome`, or `ended` with the reason. The `ticket` in `welcome` is for the two below, and good as long as this socket is open. A room that is not there, or that this person does not see, is a `404`. A host who closes it with no code, or 1000, leaves, and the room ends; one whose connection ends in another way may open it again: within five minutes when they were alone, as their game is paused, and within one when others are in the room. |
| `GET` | `/api/rooms/{id}/media` | `?ticket=` | The video and the sound over WebSockets. |
| `POST` | `/api/rooms/{id}/webtransport` | `?ticket=` | Issues a one-time WebTransport offer (`{ port, hashes, ticket }`) for this room member's media stream (shares the single room encode with WebSocket members). Returns `204` when WebTransport is disabled. |
| `GET` | `/api/rooms/{id}/webtransport/line` | `?wt=` | Companion liveness WebSocket that ends the room member's QUIC WebTransport session immediately on disconnect. Returns `404` before upgrade when `?wt=` does not match a live ticket. |
| `GET` | `/api/rooms/{id}/game` | `?ticket=` | The game's WebSocket, held to what this member may do: a viewer's buttons and settings are refused. |

## Events

`GET /api/events` stays open and sends server-sent events:

| Event | What it says |
|---|---|
| `hello` | This connection's number, to ask the metadata worker with. |
| `library` | There is a new list of games: get `/api/games`. |
| `rescan` | Live server folder rescan status (`scanning`, `complete` with `total`/`added`/`removed`, or `error`). |
| `kids` | The kids catalog changed: refresh `/api/kids/config` and `/api/games`. |
| `rooms` | This person's list of live rooms, as `/api/rooms` gives it: when the connection starts, and each time that it is another one. |
| `meta` | Something came in about a game: its texts, a picture, or how far a scan is. |

The answers' forms are the frontend's own types: `frontend::remote` for games and saves, and `frontend::meta::link` for metadata.
