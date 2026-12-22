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
| `GET` | `/api/me` | public | Returns active session authentication, profile ID/name, and `is_admin`. |
| `POST` | `/api/auth/login` | public | Accepts `efr_...`, `efk_...`, or `efk_...@host`; sets `HttpOnly; SameSite=Strict` cookie. |
| `POST` | `/api/auth/logout` | any | Clears active session. |
| `GET` | `/api/cores` | auth | The cores that play in a browser: sizes, release (`tag`, `channel`), the releases that there are (`stable`, `nightly`), the channel that is `wanted`, and what each says of itself (`hello`). |
| `PUT` | `/api/cores/{id}/channel` | admin | Takes a core from another channel: `{"channel": "stable"}`, `"nightly"`, or `"own"` for the one in the folder of own cores. |
| `POST` | `/api/cores/check` | admin | Looks for newer cores now. |
| `GET` | `/api/cores/coming` | auth | The emulators whose first core the server is still getting: a game of theirs that is started waits for it. |
| `GET` | `/api/cores/{id}` | auth | The core, packed; `?v=` is its version, and that address never changes what it has. |
| `GET` | `/api/games` | auth | Each game's file (`frontend::remote::RemoteGame`): its system, name, size, what it is, and how often this person played it. |
| `GET` | `/api/events` | auth | Server-sent events ([below](#events)). |
| `POST` | `/api/meta/ask?client=N` | auth | Asks the metadata worker, as that number. Only an admin may change or look up anything; the others see what is known. |
| `GET` | `/api/games/{id}/rom` | auth | Read-only ROM bytes with `Range` (`206`), `ETag`, `304`, COOP/COEP headers. |
| `POST` | `/api/plays/{id}` | auth | Increments per-profile play count and timestamp. |
| `GET/POST` | `/api/games/{id}/saves` | auth | A person's saves of a game, each with its device, its date and whether it is in use; or brings one (`kind`, `slot`, `device`, `session`, `core`, `build`, `at`, `use_it`). |
| `GET` | `/api/games/{id}/saves/latest` | auth | The save in use of a `kind` (and of a memory card's `slot`), and what is known of it in the header `x-save`. `204`: there is none. |
| `GET` | `/api/games/{id}/files` | auth | The files that a game is in, its own first: a disc's tracks, a playlist's discs. |
| `GET` | `/api/games/{id}/files/{name}` | auth | A file beside the game, or its own, whole or in parts (`Range`): what a disc's core reads. |
| `GET` | `/api/saves` | auth | All of a person's saves, by game. |
| `GET/DELETE` | `/api/saves/{id}` | auth | A save's bytes; or deletes it. |
| `POST` | `/api/saves/{id}/use` | auth | Every device plays on with this save. |
| `POST` | `/api/library/rescan` | admin | Re-scans read-only folders and computes `frontend::identify` hashes. |
| `GET` | `/api/server/info` | auth | Live server overview, public URL, active profile, folders, profiles, keys, scraper status. |
| `GET/POST` | `/api/server/profiles` | auth/admin | Lists or makes profiles. |
| `POST` | `/api/server/profiles/switch` | admin | Switches active browser session profile. |
| `DELETE` | `/api/server/profiles/{id}` | admin | Deletes a non-admin profile and revokes its keys (`admin` is protected). |
| `POST/DELETE` | `/api/server/folders` | admin | Adds/removes read-only ROM folders and rescans. |
| `POST` | `/api/server/keys` | admin | Mints scoped/expiring `efk_...` key and returns `pairing_string` + `browser_url`. |
| `DELETE` | `/api/server/keys/{id}` | admin | Revokes an application key. |
| `GET/PUT` | `/api/settings` | auth | Per-profile persisted `settings.txt`. |
| `GET/PUT` | `/api/files` | auth | A person's small files that the app keeps on a disk and a page keeps here: profiles of the cores, controls and layouts, by their names. `PUT` takes those that changed, with `null` for one that is gone. |
| `GET/PUT` | `/api/hotkeys` | auth | Per-profile persisted `hotkeys.txt` (shared with `Settings -> Controllers -> Hotkeys & Combos` and live in-game tracker). |
| `GET` | `/api/art/{*key}` | auth | Serves cached artwork with `ETag`, `304`, and `Cache-Control`. |

"Auth" says who may ask: everybody (`public`), who is signed in (`auth`), or only the admin (`admin`).

## Streams

A [streamed game](streaming.md) has these, each behind the same sign-in. `{id}` is the stream's.

| Method | Path | Auth | Notes |
|---|---|---|---|
| `GET` | `/api/streams/capabilities` | auth | Whether this server streams, and which consoles. |
| `GET` | `/api/streams` | auth | The streams that this person may see. |
| `POST` | `/api/streams` | auth | Starts one: the game, and the Streaming settings it starts with. |
| `PATCH` | `/api/streams/{id}` | auth | Changes whether others see it. |
| `DELETE` | `/api/streams/{id}` | auth | Ends it; its save goes back to the server first. |
| `POST` | `/api/streams/{id}/invite` | auth | A link for someone else to join. |
| `POST` | `/api/streams/{id}/save` | auth | Keeps the game's save now. |
| `POST` | `/api/streams/{id}/state/save`, `/state/load` | auth | A savestate in a slot, the same slots as in a browser or the app. |
| `GET` | `/api/streams/{id}/ws` | auth or `?invite=` | Selkies' WebSocket: the video, the sound and its settings. A listed stream is open to every profile of the server; someone who is not signed in comes only with its invite. |
| `GET` | `/api/streams/{id}/game` | auth or `?invite=` | The game's WebSocket: buttons, the menu, the size on the screen (`view`), stream scaling and bitrate, and what the stream runs at (`shape`). Let in as the one above. |
| `GET` | `/api/streams/{id}/view/` | auth | Selkies' player, in the page's frame. |

## Rooms

A streamed game that is played is in a room ([Playing together](streaming.md#playing-together)). `{id}` is the room's.

| Method | Path | Auth | Notes |
|---|---|---|---|
| `GET` | `/api/rooms` | auth | The rooms that this person may come into: those that are `listed`, and those that they are in (`yours`: `host`, `player` or `viewer`). Each with its game (`game_id`, `title`, `system`), its `host`, its `seats` and the `players` who hold one, `people`, `viewers`, whether it is `full` or `open` to come in without asking, and `running_for` in seconds. |
| `POST` | `/api/rooms` | auth | Starts a game in a room (`game_id`, `stream_settings`, `listed`): `{room, stream}`. |
| `GET` | `/api/rooms/{id}` | host | The room, its stream and its two links' tokens. |
| `DELETE` | `/api/rooms/{id}` | host | Ends it. |
| `GET` | `/api/rooms/{id}/ws` | auth or `?invite=` | The room's WebSocket, whose messages are forge-stream's `room`. Someone with no invite asks with `?wants=player` or `viewer`: they hear `waiting`, and then `welcome`, with the ticket for the next two, or `ended`, with the reason. A room that is not there, or that this person does not see, is a 404. |
| `GET` | `/api/rooms/{id}/media`, `/game` | `?ticket=` | The stream and the game, as `/api/streams/{id}/ws` and `/game` have them. A viewer's buttons and settings are refused. |
| `GET/PUT` | `/api/rooms/{id}/state` | host | The game's state. |

## Events

`GET /api/events` stays open and sends server-sent events:

| Event | What it says |
|---|---|
| `hello` | This connection's number, to ask the metadata worker with. |
| `library` | There is a new list of games: get `/api/games`. |
| `rooms` | This person's list of live rooms, as `/api/rooms` gives it: when the connection starts, and each time that it is another one. |
| `meta` | Something came in about a game: its texts, a picture, or how far a scan is. |

The answers' forms are the frontend's own types: `frontend::remote` for games and saves, and `frontend::meta::link` for metadata.
