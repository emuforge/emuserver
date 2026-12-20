# How discs are streamed

A PlayStation game is up to 700 MB for each disc, and an Xbox game is several GB. A game reads only a little of
that at a time. So emuserver sends what the game asks for, when it asks, and the game starts at once.

## Where it works

| | Browser | App |
|---|---|---|
| PlayStation, Mega CD, PC Engine CD, Neo Geo CD | `.chd`, and `.cue` with its files | the same |
| Xbox | not in browsers | `.iso`, `.cci` and `.xiso` |

A disc in a `.zip` is unpacked from its start, so it comes whole first. `.chd` is small and read in parts, and the
best choice.

## The way of a sector

1. The game reads a sector. The emulator's drive asks its disc for it.
2. The disc is not a file. It is something that gives bytes: a file on a computer, and here the server.
3. If the block that has those bytes is not there yet, it is fetched: 256 KiB, with an ordinary HTTP request for a
   part of the file (`Range`). Some blocks after it are fetched ahead, as a game mostly reads on.
4. A compressed disc is unpacked where it is played. The network carries the small file.

The emulator waits for a block that is late, and the game with it, as a real drive would take its time. Nothing is
skipped or guessed, so a game does the same as from a local file.

## What is kept

- **The app** keeps the blocks on the disk, up to 64 GB, and the games that were not played for longest make room. A
  game that was played through is nearly all there.
- **The browser** keeps up to 192 MB in memory, and its own cache has the rest for the next time.

## Why it works everywhere

Every part has to play along. Our cores ask for their files through one interface (`emuforge_files`), in each
emulator and on each platform, and not for a whole file. In a browser each core runs in a worker of its own, which
may wait for the network while the page goes on. And the server gives any part of a file.

[Architecture](architecture.md#discs) has the details.
