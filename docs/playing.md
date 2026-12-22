# Playing

Choose a game and press **Play**. The emulator comes once, is kept by the browser, and runs there. The server only
sends files.

**Stream** runs the game on the server instead, and sends its picture and sound: for a console no browser can run
(Xbox, N64), or a device too small for one. A console that only streams shows **Stream** where **Play** would be.
[How games stream from the server](streaming.md) says how it works and what it needs. A streamed game has the same menu,
with its **Streaming** settings first.

**Co-op** streams a game that others can join. When somebody plays in co-op, a red **LIVE** light blinks on the home
screen: press it, choose the room, and ask to play or to watch ([Playing together](streaming.md#playing-together)).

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
- **Save States** and **Game Saves** ([more about them](saves.md)).
- **Controls.**
- **Video:** scaling in whole steps, the shape of the picture, filters such as those of an old television, and what the
  emulator itself offers.
- **Audio,** where the emulator has more than a volume.
- **Change Disc** for a PlayStation game with several.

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
| N64, Xbox | no | yes |
| All other consoles and the arcade | yes | yes |
| Buttons on a touch screen | yes | yes |
| Changing discs | PlayStation | PlayStation |

## Themes

The interface has the app's themes, in dark and light: **Settings → Appearance**. Each person chooses their own.

![Another theme](pictures/themes-dark.webp)
