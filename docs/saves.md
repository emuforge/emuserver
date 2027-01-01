# Saves and savestates

Both are kept on the server, for each person. [How things stay in sync](sync.md) says how that works.

## What a game saves by itself

A cartridge's battery, a console memory card (PlayStation, PlayStation 2 8 MB, Dreamcast VMU, GameCube, or N64
Controller Pak), an Xbox game's HDD title folders (`UDATA`/`TDATA`), or a Switch 2 save archive (`saves/`). You save in
the game as you always did, and:

- **One save of each game is in use:** the one that was written last. Every device plays on with it.
- **The others are kept,** each with its date and the device that wrote it.
- What is written in one time of play is one save, so the list stays short.

![The saves of a game](pictures/saves-dark.webp)

**Settings → Saves** has all of your saves, by game. There you take an older one into use, or delete one. **Game Saves** in
the menu over a game has that game's, and can export and import them as files.

In a browser, a save goes to the server a few seconds after the game wrote it, and again when the game ends. The app
brings it when the game ends. Streamed sessions stage your saves before launch, save periodically in the background, and
flush changes on exit.

PlayStation, PlayStation 2, Dreamcast, and GameCube memory cards are shared across each console's games per port
(`port1` and `port2`), as on the real hardware.

## Local-only save mode

When an admin disables **Save Sync** (`allow_save_sync: false`) on a profile or App Key, client saves never touch the
server:

- **In a browser,** saves and savestates are kept locally in IndexedDB (`emuserver-local-saves-v1`), separate from the
  ROM cache so clearing the cache does not delete your saves.
- **In the app,** saves and savestates stay on local disk only.
- **In streamed sessions,** the emulator runs with ephemeral storage and neither stages nor persists saves in the server
  database.

## Savestates

There are ten slots for each game, with a picture and a date. They are the same ten on every device.

![Savestates](pictures/states-dark.webp)

When two devices saved in the same slot, the newer state is in it, and the other one is kept beside the slots, in
**Settings → Saves**.

A savestate belongs to its emulator. Save in the game too before you leave something for long: that save is for good.

Savestates that require large external files (such as Xbox) stay on the device that made them. Their saved games do go
to the server.
