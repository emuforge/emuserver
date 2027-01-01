# How discs are streamed

A PlayStation disc is up to 700 MB, and an Xbox game is several GB. A game reads only a little of that at a time. So emuserver
sends what the game asks for, when it asks, and the game starts at once, in a browser and in the app.

## Where it works

| | Browser | App |
|---|---|---|
| PlayStation | `.chd`, `.cue` with its files, `.m3u` | the same |
| Mega CD | the same | the same |
| PC Engine CD | the same | the same |
| Neo Geo CD | `.chd`, `.cue` with its files | the same |
| Dreamcast | `.chd`, `.gdi` with its tracks, `.cdi`, `.cue` with its files, `.iso`, `.m3u` (or **Stream** from server) | the same |
| PlayStation 2 | runs on server via **Stream** | `.chd`, `.iso`, `.cue` with its files |
| GameCube | runs on server via **Stream** | `.rvz`, `.wia`, `.iso`, `.gcm`, `.ciso`, `.gcz` |
| Xbox | runs on server via **Stream** | `.iso`, `.xiso`, `.cci` |

It is one mechanism for all of them. No console has a way of its own, and a new emulator with discs has streaming from its first
build.

Two things come whole first: a disc in a `.zip`, which can only be unpacked from its start, and arcade games, whose files are small.
Use `.chd`: it is as small, and made to be read in parts.

## Why an emulator can do this

An emulator usually is given the name of a file, opens it, and reads it when it likes. In a browser there is no such file, so all of the
disc would have to be in memory before the game starts.

Our emulators never open a disc themselves. There are three layers between a game and its bytes, and all three are ours:

```text
  the game          "read sector 24,310"
     │
  the drive         the emulator's own: seek times, speed, interrupts, sound tracks
     │              asks for a sector
  forge-disc        finds it: which track, which piece of a CHD, which file of a cue sheet
     │              asks for bytes: "65,536 of them, from 41,200,000 on"
  a source          gives them: a file on this computer, or a server
     │
  emuserver         an HTTP request for that part of the file
```

The drive does not know what a file is, and the source does not know what a disc is. Only the last step is different for a server, so
everything above it is the same code that plays from a hard disk: no console had to learn about networks.

## forge-disc

[forge-disc](https://github.com/emuforge/forge/tree/main/crates/forge-disc) is the disc reader that our emulators share. It turns any
kind of image into one thing: a disc with tracks, of which any sector can be read.

| It reads | What it does |
|---|---|
| `.cue` with its files | Reads the sheet, and then each track in its own file or at its place in a large one. |
| `.gdi` with its tracks, `.cdi` | Reads Dreamcast GD-ROM / CDI track layouts and streams companion track files on demand. |
| `.chd`, CDs and DVDs | Reads the map once, and unpacks only the piece that a sector is in. |
| `.chd`, hard disks | The same, for arcade machines. |
| `.iso` | Reads sectors as they are. |
| `.zip` with one of them | Without unpacking it to the disk. |
| `.m3u` | The discs of one game. |

It also does what a real disc has and an image may leave out:

- **Sectors are whole.** An image with only the data of each sector gets its headers again. Pauses that were left out are silence.
- **Sound tracks** come as a CD player gives them, whatever order an image has their bytes in.
- **The subchannel,** which says where the drive is, is made or read from the image, with the changes of a `.sbi` file beside it. Some
  games look there.

It knows no console. The speed of the drive, its errors and its timing belong to each emulator.

Xbox `.cci` images (`xbemu`) and GameCube compressed/raw containers (`.rvz`, `.wia`, `.gcm`, `.ciso`, `.gcz` in `gcemu`)
are read by their own cores through the same `ReadAt` streaming sources.

## Why CHD fits so well

A CHD is cut into small pieces, usually of eight sectors, and each is packed on its own. A map says where each one is. To read a sector in
the middle of the disc, the map says which piece, that piece is fetched, about 20 KB or less, and unpacked where you play. The network
carries the packed bytes, so a disc that is half the size also needs half the network.

A `.zip` packs a file as one long stream. To know what is in the middle, everything before it has to be unpacked. That is why it comes
whole.

## The way of a sector, step by step

**Before the game starts,** what every disc needs is fetched: its start, the list of tracks, and a CHD's map, which can be at the end of
the file. Those are a few requests.

**Then the game reads.** The source looks in which block the bytes are. Blocks have 256 KiB, as a request for a few bytes takes as long as
one for many.

1. **The block is there:** it was read before, or fetched ahead. Nothing goes over the network. This is most reads.
2. **The block is on its way:** the read waits for it.
3. **The block is missing:** it is asked for before everything else that is waiting.

**Reading ahead** is what makes it smooth. Games read long runs of sectors: a level, a film, music. So after each block, the next ones are
asked for, before the game does. When the game jumps to another place, only a little after that is fetched, as it may jump again.

| | App | Browser |
|---|---|---|
| Ahead, where a game reads on | 8 MB | 2 MB |
| Ahead, after a jump | 1 MB | 512 KB |
| In one request, at most | 2 MB | 1 MB |
| Kept | up to 64 GB on the disk, for all games | 192 MB in memory, and the browser's own cache |

## Waiting without breaking

If a block is late, the emulator waits, and the console with it. For the game, no time passes: its clock, its drive and its music stand still
together, and go on where they were. So a slow network makes a game pause, and never makes it do something else. A game behaves as with a
local file, to the cycle.

**In the app,** a few threads fetch, and the emulator's own thread waits only for what it needs. A server that does not answer is asked again for
a minute before the drive reports an error.

**In a browser** this is the hard part. WebAssembly cannot wait for something that comes later: a page that waits stands still, and its requests
with it. So each core runs in a worker, away from the page. There, a read that has nothing yet makes an ordinary synchronous request, which a
worker may do, and the page stays alive. What is fetched ahead goes beside it in the usual way. It needs no special headers from your server and
no build of the core for it.

The core imports nothing from the browser for that either. When it opens a game, the page gives it a function to read with, which it puts in
the module's own table, as C code is given a callback.

## The interface

The same idea has one form for each way that our cores are used:

| Core as | It is given | In |
|---|---|---|
| a Rust library | `ReadAt`: its size, and "read these bytes from here" | `forge_disc::opened` |
| a native library | `emuforge_files`: open, read, close | `emuforge.h` |
| WebAssembly | `openFiles(files, name)` | `emuforge-wasm.mjs` |

Any front end can use them, not only ours. Whoever has the bytes of a game somewhere, in an archive, in a cloud or behind another server,
answers "read these bytes from here", and all emulators play from there.

## What it asks of your network

A PlayStation's drive reads 350 KB each second at most, which is 3 Mbit/s, and less with a CHD. The other CD consoles read no more than that. Any home
network does that many times over, so after the start you do not see a difference to a local file. An Xbox game reads more, several MB each
second, and wants a good wireless network or a cable.

What was read stays. A game that you play for the second time asks for little, and in the app one that was read through is all there.

## What the server does

Little, on purpose. `GET /api/games/{id}/files` lists the files that a game is in: a cue sheet's tracks, or a playlist's discs. `GET
/api/games/{id}/files/{name}` with a `Range` sends a part of one, as it is on the disk. It unpacks nothing and keeps nothing in memory, so a small
computer can serve many players, and the games are never written to.

## Not yet

- Changing discs while a game runs works for the PlayStation.
- Arcade games with a hard disk or CD of their own do not come from a server.
