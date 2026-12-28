# emuserver

emuserver is your own games, on your own server, in any browser. It is one container: give it your game folders,
open its address, and play. The emuforge app on your computers and your phone pairs with it, and plays the same
library with the same saves.

![The library in a browser's window](pictures/library-dark.webp)

[Try it in your browser](https://emuforge.org/server/demo/): the real interface with free homebrew games, and no
server behind it. Then [install it](install.md).

**It is in alpha:** it works, and it is new. [The release notes](releases.md#what-alpha-means) say what to expect.

## What it does

**Your library**

- One library from the folders that you have, with the folder names that other front ends use.
- Games are known by what is in them, so a wrong file name does not matter, and versions of a game are one entry.
- Covers, banners, logos and texts, looked up when you ask for it, and changed by hand where you like.

**Playing**

- 20 of emuforge's emulators in the browser, with nothing to install, and 6 3D consoles (N64, Xbox, PlayStation 2,
  Dreamcast, GameCube, and Switch 2) streamed from the server. All 26 run natively in the app.
- **Stream** a game from the server, for what a device cannot run: Xbox, PlayStation 2, Dreamcast, GameCube, Switch 2,
  and N64 on a phone or browser. The server's GPU draws
  and encodes it without a copy, and every setting sets itself to your screen ([how](streaming.md)). Streaming is
  [Selkies](https://selkies.io/).
- **Play together:** up to four in one game, in browsers and in the app, with webcams, voices and a chat. A friend needs
  only a link ([how](coop.md)).
- Discs are read as they are needed, and start at once ([how](discs.md)).
- The same menu as in the app: volume, picture, controls, save slots and the emulator's own settings, for each game
  or for a console.
- Gamepads for several players, keyboards, mice, and a finger on a DS's lower screen.

**On every device**

- Saves and savestates are on the server. Start in the browser, go on in the app, and come back
  ([how](sync.md)).
- The app downloads games from the server into its own library, to play without it ([the app](app.md)).
- A profile for each person, and a key for each device, as a QR code or as text. Or everybody
  [signs in with an account](signin.md) that they have, through OpenID Connect or your proxy.

**Running it**

- One container for x86-64 and arm64. It makes its own certificate, and gets new emulators by itself.
- Your games are only read. Nothing about you is sent anywhere.
- No games and no BIOS files come with it, and its emulators need no BIOS.

## How it is made

The page is not a web app that looks like emuforge. It [is the emuforge app](page.md), built for browsers, over an
interface of our own to the server and to the emulators. [Why it can do this](why.md) says what that makes possible,
and [Architecture](architecture.md) has the parts and folders.

It is free and open source, under the MPL-2.0, and made by people and their AI agents. It stays that way.
