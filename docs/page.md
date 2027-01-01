# The page is the app

What a browser shows is the emuforge app, compiled to WebAssembly. It is not a web app with the same look: the same Rust code
draws the library, handles the gamepad, opens the menu over a game and knows what a setting means. HTML has the sign-in, two
canvases and a few messages.

```text
 browser tab
 ├─ web/app.js             what a browser hears goes in, what the app asks for goes out
 │   ├─ emuserver_web.wasm     the app: every screen, every menu, every setting
 │   │    └─ a list of shapes ──► interface-picture.js ──► WebGL 2, the app's shader
 │   └─ game-picture.js    ──► WebGL 2, the app's shader for a game's picture
 └─ core-worker.js         a worker, so that a game and the interface do not wait for each other
     └─ <emulator>.wasm        the same core that the app runs natively
          └─ FileReader ──► the server, a part of a file at a time
```

## How the app runs in a page

`web-ui/` is a small Rust crate around the `frontend` library. It exports over a hundred C-ABI functions with names such
as `ef_point`, `ef_pads`, `ef_set_games`, and `ef_set_locale`, and imports nothing: no bindings, no framework, and
nothing of a browser. All it has is its memory and those functions.

That makes the way of talking simple. The page **tells** it what happened: the pointer moved, these buttons are held, this
answer came from the server. Then it **asks** what is wanted: `ef_take_launch` says which game to start,
`ef_take_wanted_images` which pictures to fetch, `ef_take_settings` what to keep. And `ef_frame` gives the picture.

So there are no two versions of anything. A theme that is added to the app is in the page with the next build, and a test of
a screen is a test of both.

## What is different in a page

The app on a desktop opens files, threads and connections itself. In a page, these parts are exchanged, under the same
screens:

| | On a desktop | In a page |
|---|---|---|
| The library | a thread with a database | the list that the server sends |
| Looking up names and pictures | a thread of the app | the same code on the server, asked over HTTP |
| Settings, profiles of controls | files | the same files, kept by the server |
| The emulator | a library in the process | WebAssembly in a worker |
| The menu over a game | talks to the emulator | talks to a stand-in, which the page carries to the worker |
| Gamepads, sound, window | the system's | the browser's |

The menu over a game is a good example. It only knows "a session": its settings, its slots, what can be done to it. On a desktop
that is the running emulator. In a page it is `forge_app::mirror`, which says the same of a game in a worker, and notes what the
menu did. `app.js` then tells the worker. The menu cannot tell the difference.

## How it is drawn

**With a GPU,** the app paints nothing. It records what is to be drawn as a list of shapes, text and pictures, as it does on a
desktop, and the page draws the list with WebGL 2 and the app's own shader. While nothing changes, nothing is drawn, so an open
page costs next to nothing.

**Without a GPU,** the app paints the pixels itself on the processor. Some browsers offer a WebGL that the processor runs, which
costs more than that. The page knows them by name, and does not use them.

**A game's picture** is drawn with the app's shader too, in the place and shape that the settings say. The canvas has one dot for
each of the screen's, so the browser scales nothing and the picture stays sharp.

`?draw=cpu` or `?draw=gpu` at the end of the address chooses by hand.

## How a game runs

The core runs in a worker of its own, at the console's own speed. For each frame, the worker is given what the players
hold, steps the core (using `MessageChannel` for zero-delay catch-up ticks), and hands over the picture and the sound.
GPU-accelerated WebAssembly cores (`n64emu`, `dcemu`) pair with a sidecar `<id>-gpu.mjs` renderer and synchronize GPU
packet presentation to `requestAnimationFrame`. A page that is busy misses a picture, and the game does not fall behind.
Sound goes to an audio worklet, which plays it with little delay.

A quick press is held for three frames at least, as a busy page can tell of a press and its end at once, and some games look at
the buttons only every second frame.

`web/i18n.js` resolves the browser's `navigator.languages` across all 16 supported locales, forwards the hint to WASM
via `ef_set_locale`, and honors any explicit `language = <code>` override stored in `settings.txt`. When **Save Sync**
is disabled for a profile or App Key, browser saves and savestates are persisted locally in IndexedDB
(`emuserver-local-saves-v1`) instead of being uploaded to the server.

## What the browser keeps

The address of an emulator, a picture or a disc has its version in it, so a browser keeps it and asks again only when there is a
newer one. The second visit starts from what is there.
