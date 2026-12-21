# How games stream from the server

A game can run in your browser, or on the server with its picture and sound streamed to you. **Play** runs it in the
browser. **Stream** runs it on the server: the browser only shows a video and sends your buttons. That is how a phone,
an old laptop or a TV plays an Xbox or an N64 game, which no browser can run itself.

The streaming itself is [Selkies](https://selkies.io/), open-source low-latency streaming, built into the server as a
library. emuserver hands it each frame and each run of sound from the emulator, and Selkies encodes and sends them.
The page plays them with the app's own code, the same that the native app plays them with.

![A streamed game with the stats overlay](pictures/streaming-dark.webp)

## What a frame goes through

1. **The emulator.** Each stream runs in a process of its own, `emuserver-session`, with the same emulator the app
   uses (its `forge-c` library, downloaded from the hub like the browser's). The server starts it, and talks to it
   over a private socket.
2. **The GPU, without a copy.** A 3D emulator (Xbox, N64, PlayStation, DS) draws on the GPU, and hands the frame to
   Selkies where it lies, as a Linux dmabuf. A 2D emulator draws its frame in memory; it is uploaded to the GPU once, at
   the emulator's own size, and the GPU draws it at the stream's size, as a desktop draws a window. Either way the
   picture is scaled on the GPU and never read back.
3. **The encoder.** The GPU's own video encoder (VA-API on Intel and AMD, NVENC on NVIDIA) encodes the frame in
   place: H.264 by default, H.265, VP9 or AV1 if you choose. A server with no GPU encodes on its CPU with the same
   settings, which costs a lot more of it.
4. **The player.** Selkies sends the frames and the Opus sound over a socket of their own. In the browser a worker of
   the page reads it with forge-stream (the app's own code for a streamed game, as WebAssembly) and decodes with the
   browser's WebCodecs; the picture is drawn by the same WebGL picture as a game that runs in the page, and the sound
   by its player. The app does the same with its own decoders. Your buttons, the stick and the menu go back over a
   second socket to the emulator.

A frame that is the same as the one before is not sent again. A paused game or a still screen is sharpened for a moment
and then costs nothing.

## Settings that set themselves

Every setting is in the menu over a streamed game, under **Streaming**, and each starts on **Auto**:

- **Stream scaling** draws the game at the size it takes on your screen, the way the app draws it in a window. The page
  tells the server the game's size on your screen in real pixels, after the **Video** settings (the shape of the
  picture, whole steps), and the server draws exactly that, with sharp pixels: whole steps stay hard-edged, and only
  what is left over is smoothed. Resize the window and the stream follows. A screen finer than twice its CSS size counts
  as twice, and the stream is at most 1440 rows, so a phone or a 4K screen gets what it can show. A 3D game whose
  render scale already reaches that size is sent as it is drawn. A console's own overscan crop is included. Off and 2x
  to 4x are there too.
- **Video bitrate** follows the stream's size, frame rate and codec: about a tenth of a bit for each pixel of each frame
  in H.264, less in the newer codecs, from 6 to 40 Mbps. 1440 by 1080 at 60 frames is about 9.5 Mbps.
- **Encoder**, **rate control**, **full color** and **CPU encoding** are Selkies' own.

The line under **Stream scaling** says what the stream runs at, for example `256x224 to 1440x1080 for this screen, 9.5 Mbps`,
and the server's log says the same each time it changes.

**Stats overlay** (`F3`, or Select and Down on a gamepad) shows the stream's frame rate, latency, bitrate and frame times
over the game: compact, detailed, or off.

## Playing together

Every streamed game is in a **room**. **Stream** starts one that only you are in; **Co-op** starts one that every
profile of the server sees in its list of live rooms. The menu over the game has a **Room** page, in the theme you
chose, in the browser and in the app alike:

- **Seats**, one for each controller port, each with a colour of your theme. The host is in the first. Someone who
  comes to play takes the next free seat; the host puts people in seats and takes them out, and a player can move to
  a free seat. Your controllers drive the seats you hold, in order, so two pads on one device can hold two seats.
- **Two links.** **Invite Players** gives a link that lets someone in to play, and **Invite Viewers** one that lets
  someone in to watch and chat. Hand each to whom it is for. Anyone with a link comes in from a browser, without a
  profile on the server.
- **Chat**, with phrases that a controller can say.
- **Change Game**, for the host: the next game starts in the same room, and everyone stays in it and in their seats.

The host's saves are the game's, as when they play alone, and the menu's other pages are the host's: a guest's menu
has their controls, the volume and **Leave Room**. The host's menu holds the game only while nobody else is in the
room; once others are there, the game goes on while any menu is open. **End Room** ends it for everyone.

## What it needs

- **A GPU for the best of it.** Give the container `/dev/dri` (Intel and AMD) or the NVIDIA runtime ([Install](install.md#a-gpu-for-streaming)).
  Without one, streams are encoded on the CPU.
- **The emulator's library for the server.** emuserver downloads it from the hub with the browser's emulators, for each
  console of your library.
- **A connection.** A stream at 1080 rows takes about 10 Mbps.

**Powered by Selkies**, at the bottom of the Streaming settings, opens [selkies.io](https://selkies.io/).

## In the code

- `session/`: `emuserver-session`, one emulator and one Selkies stream. `runner.rs` runs the emulator, sizes each frame
  (`forge_app::stream`, the one rule for sizes and bitrates), and says how much of it changed.
- `server/src/streams.rs`: starts and ends sessions.
- `server/src/rooms.rs`: rooms, their links and seats, and each person's sockets to the game; what each may drive is
  decided there.
- `web/stream-worker.js` and `web/stream-client.js`: the page's worker, with the sockets and WebCodecs, and the game as
  the page sees it.
- forge's `forge-stream`: the game's and the room's messages, and the stream's receiving side (Selkies'
  `selkies-client`), for the page and the app. The frontend's `room_menu` is the Room page, and `stream_play` the game
  in the app.
- `tools/stream-check.py`, `tools/room-check.py`, `tools/coop-check.py` and `tools/app-coop-check.py` play a stream, a
  room, a room in two browsers, and a room hosted by the app, on a server of their own.
- Selkies' side is `ws::app` in the `selkies` crate, and `AppPipeline` in pixelflux ([its documentation](https://github.com/selkies-project/selkies/blob/main/docs/embedding.md)).
