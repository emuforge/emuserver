# Playing

Choose a game and press **Play**. The emulator comes once, is kept by the browser, and runs there. The server only
sends files. 22 of emuforge's 26 emulators play locally in browsers as WebAssembly, including GPU-accelerated Nintendo 64
and Dreamcast on browsers with a hardware GPU.

**Stream** runs the game on the server instead, and sends its picture and sound: used by default for the 4 native-only
consoles (Xbox, PlayStation 2, GameCube, and Switch 2), and available for heavier 3D cores (such as N64 and Dreamcast)
or any console on a phone or a browser without a hardware GPU. A console that only streams shows **Stream** where
**Play** would be. [How games stream from the server](streaming.md) says how it works and what it needs. A streamed
game has the same menu, with its **Streaming** settings first.

**Co-op** streams a game that others can join, with a link, or from the red **LIVE** light on their home screen. Four can
play, more can watch, and the room has webcams, voices and a chat ([Playing together](coop.md)).

![A game in the page](pictures/playing-dark.webp)

## Gamepads, keys and touch

- **Gamepads** work in the library and in games, several at a time, one for each player. A browser tells a page about a
  gamepad only after its first button press.
- **A keyboard** has keys for every console. Arcade games have MAME's: coins on `5` to `8`, starts on `1` to `4`.
- **A mouse** aims light guns.
- **Touch** works across the library, menus, and games on phones and tablets: drag-to-scroll with momentum, horizontal tab and carousel swiping, direct slider dragging, per-console multi-touch controller overlays (Overlay and Bezel layouts, editable from Settings or the in-game Pause Menu), plus aiming and a DS's lower screen. Connecting and pressing a physical gamepad hides the on-screen buttons automatically; tapping the screen brings them back.

**Settings → Controllers** changes them for each console, and the menu over a game for that game only. Choose a button
of the picture, and press what it should be.

![Controls](pictures/controls-dark.webp)

## The menu over a game

`F1`, `Escape`, the gamepad's guide button, or both sticks pressed at once. The browser's Back button opens it and goes
back too. The game stops meanwhile.

![The menu over a game](pictures/menu-dark.webp)

What you change there is for this game only, and starts a profile for it:

- **Volume,** in steps of five, or finer with the mouse.
- **Save States** (with a cancelable progress dialog while uploading or downloading) and **Game Saves**
  ([more about them](saves.md)).
- **Controls.**
- **Video:** fullscreen (synced with the browser's fullscreen state), scaling in whole steps, the shape of the picture,
  filters such as those of an old television, and what the emulator itself offers.
- **Audio,** where the emulator has more than a volume.
- **Change Disc** for multi-disc games where the emulator supports disc swapping (such as PlayStation).

![A console's settings](pictures/console-dark.webp)

**Settings → Core Settings** has the same for a whole console, with named profiles that games can share. Your profiles are
kept on the server and go with you.

## Shortcuts

| | Gamepad | Keyboard |
|---|---|---|
| The menu | Guide, or L3 and R3 | `F1` |
| Save a state | Select and R1 | `F2` |
| Load it | Select and L1 | `F4` |
| Another slot | Select and Left or Right | `F6`, `F7` |
| Fast forward | Select and L2 | `Tab` |
| End the game | Select and Start | |

**Settings → Controllers → Hotkeys & Combos** changes them.

## What plays where

| | Browser | App |
|---|---|---|
| 2D consoles, PlayStation, DS, Vectrex, and Arcade (20 cores) | yes (GPU or CPU) | yes |
| Nintendo 64, Dreamcast (2 GPU-accelerated WebAssembly cores) | yes with hardware GPU, or **Stream** from server | yes |
| Xbox, PlayStation 2, GameCube, Switch 2 (4 native-only cores) | **Stream** from server | yes |
| Buttons on a touch screen | yes | yes |
| Changing discs | PlayStation | PlayStation |

## Themes and languages

The interface has the app's themes, in dark and light: **Settings → Appearance**. It also supports 16 languages
(`en`, `es`, `pt`, `fr`, `de`, `it`, `nl`, `pl`, `ru`, `tr`, `vi`, `da`, `ja`, `zh-CN`, `zh-TW`, `ko`), detected
automatically from your browser's language preferences and overridable per profile in **Settings → Appearance**. Each
person chooses their own.

![Another theme](pictures/themes-dark.webp)
