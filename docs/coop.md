# Playing together

Up to four people play one game, each on their own screen: in a browser, in the app, or by a link with neither an
account nor the app. The game runs on the server, which [streams](streaming.md) it to everyone in the room, so all of
them see the same picture, and a phone plays an N64 game as well as a computer does. More can come to watch.

![Four people in a room, with their webcams](pictures/coop-dark.webp)

## Start a room

Choose a game, and press **Co-op** beside **Play** and **Stream**. The game starts in a room, with the room's bar under it.

**A friend outside your home** gets a link:

1. In the bar, press the invite card, which turns over to two links.
2. Copy the **Player Invite Link**, or the **Viewer Invite Link** for someone who only watches, and send it.
3. The link opens the room in their browser. They choose a name, and play with their own gamepad, keyboard or phone.

For that, forward your server's port in the router, and open the server by its address on the internet
([how](internet.md#invite-a-friend)). A link says what one is in the room, even for the host's own profile. It lets its guest into that room and
nothing else on the server: not the library, the saves or another room. When the room ends, or the guest leaves it or
the link no longer works, their page says **This session has ended**.

**Someone with a profile on your server** needs no link. They see the room by themselves:

## Live rooms

While somebody plays in co-op, a red light blinks on everyone else's home screen: **LIVE**, with the number of rooms,
in the browser and in the app. It opens the live rooms: each with its game, its host, who plays and who watches, the
free seats, and how long it runs.

![The live rooms](pictures/coop-rooms-dark.webp)

**Ask to play** or **Ask to watch** asks the host, who gets a card over the game with **Play**, **Watch** and **Deny**,
and a chime that comes again until they answer. The game does not stop for it, and its controls stay the game's: click
the card, or press **F8**, or **Select and Up** on a controller, and the card is chosen. While the host has the game's
menu open, the menu says who asks. The host has two minutes to answer. After a no, the same person can ask again in a
minute, or come in at once by a link that the host gives them. Someone whom the host removed stays out for ten minutes.

**Join by link**, on the same screen, takes the link of an invite card, also in an app that is not paired with that
server: it comes in as a guest, and asks about a certificate that nobody vouches for. In the app, copy the link first
(on Android, its screen for a server's code takes a room's link too). The start menu and **Settings → Server** open the
screen as well, when nobody plays.

## The bar

The bar is laid out as SealSkin's collaboration room, in the theme you chose, the same in the browser and in the app.
The game is fitted above it, and the handle under it hides it. **F8**, or **Select and Up** on a controller, gives the
controller the bar, and the game back. From the left:

- **Games**, for the host: the game that plays, and under it the server's library in the theme's own style. A game
  chosen there starts in place of the one that plays. Everyone stays in the room and keeps their controllers.
- **People**: who is in the room, who runs it, who plays and who watches, and the controllers each holds. Under it,
  **Menu** opens the game's own menu, for someone with a mouse.
- The stream's **volume**, its sound off, the stream opened again, and the whole screen for the game with its bar.
- The **controllers** no one holds, for the host, who drags one onto someone's tile to give it to them, or back into the
  box to free it. Someone who comes to play is given the next free one. Your controllers drive the ones you hold, in
  order, so two pads on one device can hold two.
- **Everyone's tile**, with the controllers they hold. Point at your own tile, or tap it, for your **microphone**, your
  **webcam** and the **settings** that choose the devices. The host's **star** marks one tile as the speaker's, for
  everyone.
- The **invite card**, for the host.
- The **chat**, docked at the right, which grows when you write in it; a line can answer another. What is said while it
  is closed peeks over the game a moment, and who came, left or was given a controller is said in it.

![The host changes the game while everyone stays](pictures/coop-games-dark.webp)

The host's saves are the game's, as when they play alone, and the menu's other pages are the host's: a guest's menu has
their controls, how their own device shows the game (full screen, aspect, integer scaling, anti-aliasing, the stats
overlay and the volume), a screenshot and **Leave Room**. The server takes nothing else about the game or its stream from a guest. The host's menu holds the game only while nobody else is in the room.

Someone whose browser or app cannot decode the stream is tagged on their tile, and in the People list for a viewer, who
has none: `Can't decode H.265`, or `H.265 full color` where it is the full color (4:4:4). They read the same over the
game, and have no picture until the host chooses another encoder, or turns full color off, in the
[Streaming settings](streaming.md#settings-that-set-themselves). The app and the usual browsers decode H.264, the one it starts with.

When the server has [WebTransport](streaming.md#transports-websockets-webtransport-webrtc) enabled
(`EMUSERVER_WEBTRANSPORT=true` or `EMUSERVER_WEBTRANSPORT_PORT`), participants who support UDP and participants who
fall back to WebSockets still share the same single encoded stream seamlessly. Anyone running on WebSockets is tagged
`WebSockets` (or `WS`) on their tile and in the People list so the host can tell at a glance who is on TCP fallback
(for example on a browser without WebTransport or a network blocking UDP).

## Webcams and voices

Everyone in a room can turn on their camera and their microphone, on their own tile. The others see the camera in their
tile and hear the voice beside the game's sound, whose volume does not change it. Whoever speaks is lit on everyone's
bar, the speaker's own too, and the handle under the bar is green, also while the bar is hidden.

On another's tile you turn their voice or their camera off, for yourself only: nothing of it is decoded then, and the
others do not notice.

The settings offer the microphones and cameras of your device. The choice is kept, and works at once, also while one is
on. When the browser does not let the page use one, or there is none, the bar says so and the button stays off. The
camera's light goes off with the button, as the device is let go of.

A browser gives a page the devices only over HTTPS, or on the server's own computer. What each does:

| Browser | Sends a camera and a microphone | Sees and hears the others |
|---|---|---|
| Chrome, Edge and others on Chromium | yes | yes |
| Firefox (computers) | yes | yes |
| Safari 26, iOS 26 | written for it, not tried | written for it, not tried |
| Safari 16.4 to 18 | not tried; a camera at most, as it has no sound codec for pages | not tried; cameras at most |

The app sends and shows them on every system that it has
([which cameras and microphones](https://emuforge.org/frontend/docs/using/#camera-and-microphone-in-a-co-op-room)).

A webcam is 240 by 180 in H.264, at 30 frames a second from a browser and 15 from the app: about 0.5 Mbps from a browser.
A voice is Opus at 64 kbps. Both are for each person who sends to each who receives. Of a microphone nothing is sent
while its person is silent. They pass through the server, which only hands them on.

## On a phone

A room in the app has the same bar and the same people. A phone sends its own camera and microphone, and lets go of both
while another app is in front.

![The same room in the app](pictures/coop-phone-dark.webp)

## When it ends

Only the host ends a room: with **End Room**, or by leaving it or closing the app. Rooms and their games end with the
server too.

- **The host was alone and their connection is lost** (a phone call, a page that was closed): the game is paused and
  waits five minutes for them. The app comes back by itself, and **Return** in the live rooms goes back from any device
  of theirs. Nobody else sees the room meanwhile.
- **Others are in the room:** the game goes on, and the room ends when the host is not back in a minute.
- **A guest's connection is lost:** the app comes back by itself. Someone who was let in before may also press
  **Return**, and the host is not asked again.

## What it takes

Your server sends the stream to each person: about 10 Mbps for each at 1080 rows, and the webcams besides. Someone
outside your home takes that from your upload. The game itself runs once, however many are in the room.

## In the code

- `server/src/rooms.rs`: rooms, their links and seats, and each person's sockets to the game; what each may drive is
  decided there. `GET` and `PUT /api/rooms/{id}/state` give the host the game's state and load one, for the app's own
  Save States. [HTTP API](api.md#rooms) has all of them.
- The frontend's `room_ui` is the room's bar, for the page and the app, and `room_menu` the room as a front end has it.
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
- `tools/room-check.py`, `tools/coop-check.py`, `tools/app-coop-check.py` and `tools/rooms-check.py` play a room, a room
  in two browsers, a room hosted by the app, and how people find a room and are let in, on a server of their own.
  `room-check.py` takes `--url` and `--key` for a server that runs, such as an image's. `tools/media-check.py` uses a
  room's webcams and voices in three browsers, and `tools/app-media-check.py` sends made pictures and tones between the
  app and a browser in one room, and looks for each on the other's screen.
- `tools/app-codec-check.py` changes a room's encoder and its full color, with the app and a browser in it: who shows
  the picture, and who is tagged.
- `tools/capture-coop.py` takes this page's pictures: four players, three webcams that are drawn (`tools/faces.py`), and
  a homebrew game.
