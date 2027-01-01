# Your games

emuserver shows the games in `/roms` and only reads them. It does not rename, move, change or upload them.

## Folders

`/roms` has a folder for each console. The folder says which emulator a game is for, so a `.bin` is never guessed at.
These are some of the names that are known, and spaces, dashes and capitals do not matter:

| Console | Folder | Files |
|---|---|---|
| NES, Famicom, Disk System | `nes`, `famicom`, `fds` | `.nes` `.fds` `.qd` |
| Super Nintendo | `snes`, `sfc` | `.sfc` `.smc` |
| Nintendo 64 | `n64` | `.z64` `.n64` `.v64` |
| Game Boy, Game Boy Color | `gb`, `gbc` | `.gb` `.gbc` `.sgb` |
| Game Boy Advance | `gba` | `.gba` |
| Nintendo DS | `nds`, `ds` | `.nds` |
| Mega Drive, Mega CD, 32X | `megadrive`, `genesis`, `segacd`, `sega32x` | `.md` `.gen` `.smd` `.bin` `.32x`, discs |
| Master System, Game Gear | `mastersystem`, `sms`, `gamegear` | `.sms` `.gg` |
| SG-1000, SC-3000 | `sg1000` | `.sg` `.sc` |
| PlayStation | `psx`, `ps1` | discs, `.exe` |
| PlayStation 2 | `ps2` | `.iso`, `.cue`, `.chd`, `.elf` |
| Dreamcast | `dc`, `dreamcast` | `.gdi`, `.cdi`, `.chd`, `.cue`, `.iso`, `.elf`, `.bin` |
| GameCube | `gc`, `gamecube` | `.rvz`, `.wia`, `.iso`, `.gcm`, `.ciso`, `.gcz`, `.dol`, `.elf` |
| Xbox | `xbox` | `.iso` `.cci` `.xiso` `.xbe` |
| Switch 2 | `nx2`, `switch2` | `.nx` `.nup` |
| PC Engine, with CDs | `pcengine`, `tg16`, `pcenginecd` | `.pce` `.sgx`, discs |
| Neo Geo, with CDs | `neogeo`, `neogeocd` | `.neo`, MAME's ZIPs, discs |
| Neo Geo Pocket | `ngp`, `ngpc` | `.ngp` `.ngc` |
| WonderSwan | `wonderswan`, `wonderswancolor` | `.ws` `.wsc` |
| Atari 2600, 5200, 7800 | `atari2600`, `atari5200`, `atari7800` | `.a26` `.a52` `.a78` `.bin` |
| Atari Lynx | `lynx` | `.lnx` `.lyx` |
| ColecoVision | `colecovision` | `.col` `.rom` |
| Intellivision | `intellivision` | `.int` `.bin` |
| Odyssey 2, Videopac | `odyssey2`, `videopac` | `.bin` |
| Vectrex | `vectrex` | `.vec` `.bin` |
| Arcade | `arcade`, `mame`, `fbneo` | MAME's ZIPs |

A cartridge can be in a `.zip`. Discs are `.chd`, `.cue` with its files, Dreamcast `.gdi`/`.cdi`, GameCube
`.rvz`/`.wia`/`.gcm`/`.ciso`/`.gcz`, PlayStation 2 `.iso`, Xbox `.iso`/`.xiso`/`.cci`, or `.chd`/`.cue` in a `.zip`.

Folders in a console's folder are fine, up to three deep: one for each disc, for a region or for a series. A folder
with a file `noload.txt` in it is left out.

## Discs

**`.chd` is the best choice for CD/DVD consoles** (and `.rvz` for GameCube, `.cci` for Xbox): it is one file, about
half as large, and it is [read in parts](discs.md), so the game starts at once. `.cue` and `.gdi` sets with their
track files are read in parts too. A disc in a `.zip` is fetched whole before it starts.

The discs of one game belong together when their names differ only by `(Disc 1)`, `(Disc 2)`. An `.m3u` with their
names works too.

## New games

Choose **Settings → Library → Rescan All Folders**, or start the container again. A live rescan banner reports progress
and added/removed counts, and everybody who has the page or the app open sees the new games at once.

More folders are added in **Settings → Server**. They have to be in the container, so give it another volume first.

## How a game is known

A new file with a known title's name is listed as that title at once. Then each file is read once, and what is in it says which game it is, as emuforge's test results and other catalogs list
them. So:

- The name of a file does not matter for pictures, texts or saves.
- Regions and revisions of a game are one entry. **Versions** chooses between them.
- A file that is moved or renamed keeps its saves, pictures and play count.

## Names, texts and pictures

**Settings → Metadata** looks up what games are called, their texts and their pictures, when an admin asks for it. The
server asks, once for everybody, and keeps what it found.

| From | What | Needs |
|---|---|---|
| [emuforge's test results](https://emuforge.org) | how far a game runs, and pictures from it | nothing |
| [REG-Vault](https://regvault.org) | titles, texts, covers, banners, logos | nothing |
| [IGDB](https://www.igdb.com) | texts, dates and covers | a free key of your own |
| [SteamGridDB](https://www.steamgriddb.com) | banners, logos and covers | a free key of your own |
| [Arcade Italia](https://adb.arcadeitalia.net) | arcade and Neo Geo games | nothing |

Only a game's checksum or title is sent. **Actions → Edit Metadata** changes one game by hand, also its pictures, and
your own text is never overwritten by a later scan.
