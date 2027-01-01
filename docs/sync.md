# How things stay in sync

The server has what is shared, and each device has what it needs to play. This page says what goes where, and what happens when two devices
disagree.

## What is kept where

| | Server | Browser | App |
|---|---|---|---|
| Games | your folders, only read | those that were fetched whole | a cache, and your own library |
| Parts of discs | | in memory, and the browser's cache | a cache on the disk |
| Saves, savestates | all of them | while a game runs | the last ones of each game |
| Settings, controls, profiles of cores | for each person | while the page is open | its own |
| Names, texts, pictures | for everybody | cached | cached |
| Emulators | for browsers | cached | native ones of its own |

## Saves

A save has a kind (a battery, a PlayStation / PlayStation 2 / Dreamcast / GameCube / N64 memory card, Xbox HDD title
folders, a Switch 2 save archive, or a savestate), the game it belongs to, its date, the device, and the core and build
that wrote it. The game is known by its content, so a save finds it under any file name.

**One save of each kind is in use.** Before a game starts, the app compares three things by their SHA-256: the save that is here, the one in use on
the server, and the one that both had the last time.

| Here | On the server | What happens |
|---|---|---|
| nothing | a save | It comes here. |
| a save | nothing | It goes there. |
| the same as there | | Nothing. |
| as it was the last time | another one | The server's comes: somebody played on elsewhere. |
| another one | as it was the last time | This one goes there: you played on here. |
| another one | another one too | The newer one is in use, and the older one is kept. |

The last line is the case that loses saves in other ways of syncing, such as a shared folder. Here **nothing is overwritten that the server has not
seen**: this device's save goes there first, and only then does another one take its place.

After the game, what it kept goes to the server, if it changed. If the server cannot be reached, the game still starts with the save that is here, and
the comparison does the right thing the next time.

**In a browser,** the page fetches the save in use, gives it to the core, and sends what the game writes: at most every
five seconds, and at the end. When an admin disables **Save Sync** (`allow_save_sync: false`) for a profile or App Key,
the browser keeps saves and savestates locally in IndexedDB (`emuserver-local-saves-v1`) instead of reading or writing
on the server.

**One time of play is one save.** A game that saves twenty times in an evening writes over the same one. The next evening is another.

## Savestates

The ten slots are the same everywhere. They come and go while the game runs, so it does not wait for them. Each state has its picture.

When a slot was written here and elsewhere, the newer state is in it. The other one stays on the server, beside the slots. A state that was deleted on a
device is deleted on the server too. One that was deleted elsewhere stays where it still is.

A state is the core's own format, the same in a browser and in the app. A state says which version wrote it, and a core that cannot read it says so and
changes nothing.

## The library, live

The page and the app hold one connection open to the server (`/api/events`). When a game is found, a name comes in or a picture is ready, everybody who is
connected is told, and their screens change. Nobody has to reload.

If the connection breaks, it is made again, and what is on the screen is asked about anew.

## Names and pictures

There is one program for looking things up, in the frontend's `meta`. In the app with its own library it is a thread. With a server, the app and the page send
the same questions there, and the server's copy of that program answers. So one look-up is enough for a household, and a limit of a service is shared.

## Games that come to the app

There are two ways, and they do not mix:

- **The cache** is for playing from the server. It holds parts of discs, and whole cartridges. It makes room by itself, at 64 GB. The app notes which blocks of a
  disc are there, so it goes on after a restart. Blocks that are missing are holes in the file, which take no space.
- **Your library** is yours. [Download to Local Library](app.md#taking-games-with-you) puts whole games there, and the app never removes them. They come in parts of
  4 MB, each is asked for again when the network fails, and the files get their real names together at the end.

A file that changed on the server has another address, so an old part is never mixed with a new one.

The app keeps an emulator's saves in one place, for both ways. So a game that you downloaded goes on with the save that it had from the server. The next time that you
start it from the server's library, the comparison above brings back what you did meanwhile.
