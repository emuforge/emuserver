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
   browser's WebCodecs, configured from each key frame as Selkies' own page does; the picture is drawn by the same WebGL picture as a game that runs in the page, and the sound
   by its player. The app does the same with its own decoders. The page asks the browser's decoder which codecs it
   takes, and the Streaming settings offer only those: the app decodes H.264. Your buttons, the stick and the menu go back over a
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
- **Encoder**, **rate control**, **full color** and **CPU encoding** start the stream again with the new setting, for
  everyone who watches it.

The line under **Stream scaling** says what the stream runs at, for example `256x224 to 1440x1080 for this screen, 9.5 Mbps`,
and the server's log says the same each time it changes.

**Stats overlay** (`F3`, or Select and Down on a gamepad) shows over the game what the server says of the stream (frames
encoded, its processors, GPU and memory) and what your device measured (frames shown, bitrate, round trip, decode time):
compact, detailed, or off, in the browser and in the app.

## Playing together

Every streamed game is in a **room**. **Stream** starts one that only you see; **Co-op** starts one that every
profile of the server sees among its live rooms.

**Getting in.** While somebody plays in co-op, a red light blinks on everyone else's home screen: **LIVE**, with the
number of rooms, in the browser and in the app. It opens the live rooms: each with its game, its host, who plays and
who watches, the free seats, and how long it runs. **Ask to play** or **Ask to watch** asks the host, who gets a card over
the game with **Play**, **Watch** and **Deny**, and a chime that comes again until they answer. The game does not
stop for it, and its controls stay the game's: click the card, or press **F8**, or **Select and Up** on a controller,
and the card is chosen. While the host has the game's menu open, the menu says who asks. The host
has two minutes to answer. After a no, the same person can ask again in a minute, or come in at once by a link that the
host gives them; someone whom the host removed stays out for ten minutes.

The app comes back by itself when its connection was lost. Someone who was let in before may also press
**Return**, and the host is not asked again.

**Join by link**, on the same screen, takes the link of an invite card, also in an app that is not paired with that
server: it comes in as a guest, and asks about a certificate that nobody vouches for. In the app, copy the link first
(on Android, its screen for a server's code takes a room's link too). The start menu and **Settings → Server** open the
screen as well, when nobody plays.

**When it ends.** Only the host ends a room: with **End Room**, or by leaving it or closing the app. When the host was
alone and their connection is lost (a phone call, a page that was closed), the game is paused and waits five minutes for them. The app
comes back by itself, and **Return** in the live rooms goes back from any device of theirs; nobody else sees the room
meanwhile. With others in the room the game goes on, and the room ends when the host is not back in a minute.
Its rooms and games end with the server.

A co-op room has its **bar** under the game, laid out as SealSkin's
collaboration room, in the theme you chose, the same in the browser and in the app. The game is fitted above it. From
the left:

- **Games**, for the host: the game that plays in a header as the pause menu shows it, and under it the front end's
  own landing, in its style, with the library's games that the server has. A game chosen there starts in place of
  the one that plays, which is closed; everyone stays in the room and keeps their controllers.
- **People**: who is in the room, who runs it, who plays and who watches, and the controllers each holds. Under it,
  **Menu** opens the game's own menu, for someone with a mouse.
- The stream's **volume**, its sound off, the stream opened again, and the whole screen for the game with its bar.
- The **controllers** no one holds, for the host, who drags one onto someone's tile to give it to them, or back into the
  box to free it. Someone who comes to play is given the next free one. Your controllers drive the ones you hold, in
  order, so two pads on one device can hold two.
- Your own tile and each other player's, with the controllers they hold. Point at your own tile, or tap it, for your
  **microphone**, your **webcam** and the **settings** that choose the devices. On another's tile you turn their voice
  or their webcam off, for yourself only. Who speaks has a green tile, and the handle under the bar is green too, also
  while the bar is hidden. The host's **star** marks one tile as the speaker's, for everyone. Someone whose browser or
  app cannot decode the stream's encoder is tagged on their tile, and in the People list for a viewer, who has none:
  they have no picture until the host chooses another encoder in the Streaming settings.
- The **invite card**, for the host: it turns over to the **Player Invite Link** and the **Viewer Invite Link**, which
  it copies. Hand each to whom it is for. Anyone with a link comes in from a browser, without a profile on the server,
  and chooses a name; someone signed in goes by their profile's name. The link says what one is in the room, even
  for the host's own profile. A link lets its guest into that room and nothing else on the server. When the room
  ends, or the guest leaves it or the link no longer works, their page says **This session has ended**, with
  **Sign in** for someone who has a profile here and **Close**: it never shows the server's library.

**Webcams and voices.** Everyone in a room can turn on their camera and their microphone, on their own tile. The others
see the camera in their tile and hear the voice beside the game's sound, whose volume does not change it. Whoever speaks
is lit on everyone's bar, the speaker's own too. You can turn someone's voice or camera off for yourself: nothing of it
is decoded then, and the others do not notice. The bar offers the microphones and cameras of your device; the choice
is kept in the browser and works at once, also while one is on. When the browser does not let the page use one, or there is
none, the bar says so and the button stays off. The camera's light goes off with the button, as the device is let go of.

A browser gives a page the devices only over HTTPS, or on the server's own computer. What each does:

| Browser | Sends a camera and a microphone | Sees and hears the others |
|---|---|---|
| Chrome, Edge and others on Chromium | yes | yes |
| Firefox (computers) | yes | yes |
| Safari 26, iOS 26 | written for it, not tried | written for it, not tried |
| Safari 16.4 to 18 | not tried; a camera at most, as it has no sound codec for pages | not tried; cameras at most |

A webcam is 240 by 180 at 30 frames a second in H.264, about 0.5 Mbps, and a voice Opus at 64 kbps, for each person who
sends to each who receives. Of a microphone nothing is sent while its person is silent. They pass through the server, which only hands them on.

The **chat** is docked at the bar's right and grows when you write in it; a line can answer another. What is said
while it is closed peeks over the game a moment, and who came, left or was given a controller is said in it. The handle
under it hides the bar. **F8**, or **Select and Up** on a controller, gives the controller the bar, and the game
back. The host's saves are the game's, as when they play alone, and the
menu's other pages are the host's: a guest's menu has their controls, the volume and **Leave Room**. The host's menu
holds the game only while nobody else is in the room.

## What it needs

- **A GPU for the best of it.** Give the container `/dev/dri` (Intel and AMD) or the NVIDIA runtime ([Install](install.md#a-gpu-for-streaming)).
  Without one, streams are encoded on the CPU.
- **The emulator's library for the server.** emuserver downloads it from the hub with the browser's emulators, for each
  console of your library.
- **A connection.** A stream at 1080 rows takes about 10 Mbps.

**Powered by Selkies**, at the bottom of the Streaming settings, opens [selkies.io](https://selkies.io/).

## In the code

- `session/`: `emuserver-session`, one emulator and one Selkies stream. `runner.rs` runs the emulator, sizes each frame
  (`forge_app::stream`, the one rule for sizes and bitrates), and says how much of it changed. `capture.rs` stands for
  Selkies' capture, and keeps the encoder settings the game's menu chose when Selkies starts it again. Selkies comes
  from its own repository at the commit `session/Cargo.toml` pins.
- `server/src/streams.rs`: starts and ends sessions.
- `server/src/rooms.rs`: rooms, their links and seats, and each person's sockets to the game; what each may drive is
  decided there. `GET` and `PUT /api/rooms/{id}/state` give the host the game's state and load one, for the app's own
  Save States.
- `web/stream-worker.js` and `web/stream-client.js`: the page's worker, with the sockets and WebCodecs, and the game as
  the page sees it.
- `web/room-media-worker.js` has the room's socket and everything that a room's webcams and voices cost: encoding,
  decoding, and the levels that say who speaks. The page's thread sees only the room's texts. `web/room-media.js` is the
  page's side of it: the devices, a `<video>` for each camera, which lies under the bar's canvas where the bar leaves a
  tile open (`RoomUi::set_live`), and a sound player with a jitter buffer for each voice (`web/audio-worklet.js`), in the
  AudioContext of the game's sound, as each context that runs costs as much as a voice. The
  frames reach the worker without passing the page where the browser can do so (Chromium, Safari); Firefox's page hands
  each over. No picture is read back from the GPU, and none draws the bar again.
- A microphone's packets are of 20 ms. One is sent when it is clearly louder than the room is by itself, by the rule that
  the app has too (`Gate` in the front end's `room_capture`), with the packet before it, so that a word has its
  beginning, and those of 400 ms after it. The light is lit by a voice's first loud packet.
- A webcam has a key frame every 2 seconds, and one as soon as someone comes in. Someone whose connection is behind
  misses frames of it, never of a voice first; the server then leaves the camera's later frames out up to its next key
  frame, as they need the lost one, so the picture stands still for a moment and is never garbage.
- forge's `forge-stream`: the game's and the room's messages, the stream's receiving side (`selkies`), what a
  player decodes (`caps`), and the codec string a decoder is configured with (`codecs`), for the page and the app. The frontend's `room_ui` is the room's bar, `room_menu` the room as a
  front end has it, and `stream_play` the game in the app.
- `tools/stream-check.py`, `tools/room-check.py`, `tools/coop-check.py`, `tools/app-coop-check.py` and
  `tools/rooms-check.py` play a stream, a room, a room in two browsers, a room hosted by the app, and how people find
  a room and are let in, on a server of their own. `tools/media-check.py` uses a room's webcams and voices in three
  browsers, and `tools/app-media-check.py` sends made pictures and tones between the app and a browser in one room, and
  looks for each on the other's screen. `tools/codec-check.py` plays
  every encoder the page offers. `room-check.py` and `codec-check.py` take `--url` and `--key` for a server that runs,
  such as an image's.
- Selkies' side is `ws::app` in the `selkies` crate, and `AppPipeline` in pixelflux ([its documentation](https://github.com/selkies-project/selkies/blob/main/docs/embedding.md)).
