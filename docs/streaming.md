# How games stream from the server

A game can run in your browser, or on the server with its picture and sound streamed to you. **Play** runs it in the
browser. **Stream** runs it on the server: the browser only shows a video and sends your buttons. That is how a phone,
an old laptop or a TV plays an Xbox, PlayStation 2, GameCube or Switch 2 game (which no browser can run itself), or
offloads heavier 3D cores like Dreamcast and N64 when a browser has no hardware GPU or the user prefers server streaming.

The streaming itself is [Selkies](https://selkies.io/), open-source low-latency streaming, built into the server as a
library. emuserver hands it each frame and each run of sound from the emulator, and Selkies encodes and sends them.
The page plays them with the app's own code, the same that the native app plays them with.

![A streamed game with the stats overlay](pictures/streaming-dark.webp)

## What a frame goes through

1. **The emulator.** Each stream runs in a process of its own, `emuserver-session`, with the same emulator the app
   uses (its `forge-c` library, downloaded from the hub like the browser's). The server starts it, and talks to it
   over a private socket.
2. **The GPU, without a copy.** A 3D emulator (Xbox, PlayStation 2, Dreamcast, GameCube, Switch 2, N64, PlayStation, DS) draws on the GPU, and hands
   the frame to Selkies where it lies, as a pipelined Linux dmabuf ring on a dedicated encode thread. A 2D emulator
   draws its frame in memory; it is uploaded to the GPU once, at the emulator's own size, and the GPU draws it at the
   stream's size, as a desktop draws a window. Either way the picture is scaled on the GPU and never read back.
3. **The encoder.** The GPU's own video encoder (VA-API on Intel and AMD, NVENC on NVIDIA) encodes the frame in
   place: H.264 by default, H.265, VP9 or AV1 if you choose. A server with no GPU encodes on its CPU with the same
   settings, which costs a lot more of it.
4. **The player.** Selkies sends the frames and the Opus sound over a WebSocket of their own (with page-level `_ping,1`
   RTT probes so reverse proxies terminating WebSockets do not skew congestion control). In the browser a worker of
   the page reads it with forge-stream (the app's own code for a streamed game, as WebAssembly) and decodes with the
   browser's WebCodecs, configured from each key frame as Selkies' own page does; the picture is drawn by the same WebGL picture as a game that runs in the page, and the sound
   by its player. The app does the same with the decoders of its system. The page and the app ask their decoder which
   codecs it takes, and the Streaming settings offer only those
   ([what the app decodes](https://github.com/emuforge/frontend/blob/main/docs/using.md)). Your buttons, the stick and the menu go back over a
   second socket to the emulator.

## Transports (WebSockets, WebTransport, WebRTC)

By default, `emuserver-session` and its clients stream over **WebSockets** (`/api/websockets`, proxied over each
session's private Unix domain socket by `emuserver`), which works over standard port `8443` and behind HTTP reverse
proxies or CGNAT tunnels without extra UDP ports.

- **WebTransport (opt-in, UDP):** Enable with `EMUSERVER_WEBTRANSPORT=true` and publish `8443:8443/udp` (for direct
  access), or set `EMUSERVER_WEBTRANSPORT_PORT=<port>` and publish `<port>:<port>/udp` (for setups behind an HTTP
  reverse proxy, so QUIC/UDP reaches `emuserver` directly while HTTPS stays on the proxy). `emuserver` opens a single
  shared `quinn` QUIC/HTTP/3 UDP listener with an auto-rotating 13-day ECDSA certificate pinned by SHA-256 hash
  (`serverCertificateHashes`, so WebTransport works even with a self-signed HTTPS certificate) and bridges Selkies'
  `WsService` data plane over unreliable QUIC datagrams with Reed-Solomon FEC parity (`selkies-wt`) for video,
  unreliable Opus audio datagrams, and a reliable control stream.
  - **Smoke-tested per client:** Both the browser (`POST /api/webtransport/probe`) and the native app (automatically on
    server sync) run a real QUIC + UDP datagram echo test before showing the **Transport** (`WebSockets` /
    `WebTransport`) option in **Streaming** settings. If UDP is blocked, behind an HTTP-only tunnel, or unsupported by
    the browser (such as Safari/iOS), the option stays hidden and the client stays on WebSockets automatically.
  - **Client support:** Supported in Chromium-based browsers (Chrome, Edge, Brave, Opera on desktop and Android),
    Firefox, and the native `emuforge` app. Safari / iOS does not expose browser `WebTransport` yet and stays on
    WebSockets seamlessly.
  - **Live switching, persistence, and single-encode mixing:** Switching **Transport** swaps only the media connection
    in place without restarting the game, and your choice persists across cold launches and co-op joins. In a co-op
    room, WebTransport and WebSocket participants share the exact same single encode simultaneously; anyone running on
    WebSockets shows a `WebSockets` (`WS`) badge on their tile and in the People list.
- **WebRTC (planned Phase 2):** adds ICE/STUN/TURN NAT traversal and broad browser fallback for UDP over restrictive
  NATs. Requires an `AppDisplayPlane` / `AppMediaPipeline` adapter in `selkies::ws::app` for `WebRtcService`, signaling
  routes and TURN config in `emuserver`, and `RTCPeerConnection` / `selkies-rtc` client paths.

A frame that is the same as the one before is not sent again. A paused game or a still screen is sharpened for a moment
and then costs nothing.

## Settings that set themselves

Every setting is in the menu over a streamed game, under **Streaming**, and each starts on **Auto**:

- **Transport** (shown only when `EMUSERVER_WEBTRANSPORT=true` or `EMUSERVER_WEBTRANSPORT_PORT` is set and the client
  passes the UDP smoke test) switches this device between **WebSockets** (TCP) and **WebTransport** (low-latency
  QUIC/UDP with FEC) without restarting the game.
- **Stream scaling** draws the game at the size it takes on your screen, the way the app draws it in a window. The page
  tells the server the game's size on your screen in real pixels, after the **Video** settings (the shape of the
  picture, whole steps), and the server draws exactly that, with sharp pixels: whole steps stay hard-edged, and only
  what is left over is smoothed. Resize the window and the stream follows. A screen finer than twice its CSS size counts
  as twice, and the stream is at most 1440 rows, so a phone or a 4K screen gets what it can show. A 3D game whose
  render scale already reaches that size is sent as it is drawn. A console's own overscan crop is included. Off and 2x
  to 4x are there too.
- **Video bitrate** follows the stream's size, frame rate and codec: about a tenth of a bit for each pixel of each frame
  in H.264, less in the newer codecs, from 6 to 40 Mbps. 1440 by 1080 at 60 frames is about 9.5 Mbps.
- **Encoder**, **rate control**, **full color** and **CPU encoding** start the stream again with the new setting, for
  everyone who watches it.

The line under **Stream scaling** says what the stream runs at, for example `256x224 to 1440x1080 for this screen, 9.5 Mbps`,
and the server's log says the same each time it changes.

**Stats overlay** (`F3`, or Select and Down on a gamepad) shows over the game what the server says of the stream (frames
encoded, its processors, GPU and memory) and what your device measured (active transport `WebTransport` or `WebSockets`,
frames shown, bitrate, round trip, decode time): compact, detailed, or off, in the browser and in the app.

## Playing together

A streamed game can be a room that others play in, watch and talk in: [Playing together](coop.md).

## What it needs

- **A GPU for the best of it.** Pass `--device /dev/dri` for Intel and AMD, or
  `--runtime nvidia --gpus all --device /dev/nvidia-modeset` for NVIDIA (host driver **580+**, with **595.80+**
  needing no kernel parameters or dummy plug; [Install](install.md#a-gpu-for-streaming)). Without one, streams are
  encoded on the CPU.
- **The emulator's library for the server.** emuserver downloads it from the hub with the browser's emulators, for each
  console of your library.
- **A connection.** A stream at 1080 rows takes about 10 Mbps.

**Powered by Selkies**, at the bottom of the Streaming settings, opens [selkies.io](https://selkies.io/).

## In the code

- `session/`: `emuserver-session`, one emulator and one Selkies stream. `main.rs` wires Selkies' `WsService`,
  `AppEncoderKnobs`, and app-managed primary congestion control over a private Unix domain socket; `runner.rs` runs the
  emulator, sizes each frame (`forge_app::stream`, the one rule for sizes and bitrates), tracks live FPS, dispatches
  DMA-BUF or CPU frames onto the dedicated encode thread, and broadcasts resize events only when encoded output
  dimensions change; `audio.rs` paces `Pace::Own` cores at their native sound rate and resamples audio to 48 kHz for
  `pcmflux`; `game_ws.rs` handles buttons, pause menu control, and live encoder knobs. Selkies comes from its own
  repository at the commit `session/Cargo.toml` pins.
- `server/src/streams.rs`: starts and ends sessions. `server/src/wt.rs`: shared `quinn` QUIC/HTTP/3 WebTransport
  listener, ephemeral 13-day ECDSA certificate rotation, UDP smoke-test probe, and `selkies-wt` FEC bridge to each
  session's private Unix socket.
- `web/stream-worker.js`, `web/stream-client.js`, `web/wt-repair.js`, and `web/wt-socket.js`: the page's worker, with
  the WebSocket and WebTransport (FEC) carriers, WebCodecs, and the game as the page sees it.
- forge's `forge-stream`: the game's and the room's messages, the stream's receiving side (`selkies`), what a
  player decodes (`caps`), and the codec string a decoder is configured with (`codecs`), for the page and the app. The frontend's `stream_play` is
  the game in the app.
- `tools/stream-check.py` plays a stream on a server of its own, and `tools/codec-check.py` every encoder that the page
  offers, there or on a server that runs, such as an image's (`--url`, `--key`). [Playing together](coop.md#in-the-code)
  has the checks of rooms.
- Selkies' side is `ws::app` in the `selkies` crate, and `AppPipeline` in pixelflux ([its documentation](https://github.com/selkies-project/selkies/blob/main/docs/embedding.md)).
