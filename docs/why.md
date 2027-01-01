# Why it can do this

Between your game folder and a game in a browser there are many layers: a server, a page, menus, pictures, sound, discs, and
the emulator. emuforge makes every one of them itself:

```text
  the server        your folders, people, saves, emulators          emuserver
  the interface     library, menus, settings, sync                  frontend
  the shared parts  pictures, sound, input, discs, savestates       forge
  the emulators     25 consoles and the arcade, in Rust             nesemu, ps1emu, ps2emu, dcemu, gcemu, xbemu, nx2emu, ...
```

So what one layer needs of another is put where it belongs, once, and all of them have it. These are some examples.

## Discs that start at once

An emulator normally opens a file. Ours ask for bytes, and whoever runs them decides where those come from. That is one
small interface in forge, and with it a server can stream a disc to any of our emulators, on any platform. [How discs are streamed](discs.md) follows a sector all the way.

## One program for the desktop and the browser

The page's screens are the app's, from the same source. A theme, a menu or a fix is made once. The
[page is the app](page.md), and JavaScript is only the thin layer between it and the browser.

## Browsers are not an afterthought

An emuforge emulator is one core in Rust, and that core is built for Linux, Windows, macOS, Android, iOS and WebAssembly. A
browser is one of the places that a release is built for, on the same day as the others. There is no port that is months
behind. 22 of the 26 emulators run locally in browsers as WebAssembly (including GPU-accelerated N64 and Dreamcast on
browsers with a hardware GPU), and the 4 native-only 3D consoles (Xbox, PlayStation 2, GameCube, and Switch 2) stream
from the server to browsers while all 26 run natively in the app.

Performance is a top priority, as many people play on small computers. What makes a core faster makes it faster in a
browser too.

Everything has a fast way on a GPU and a way without one. The interface, the pictures and the filters are drawn with the
app's shaders, and on a machine without a GPU the processor draws all of it.

## Saves that go anywhere

A savestate from the browser loads in the app, as it is the same core that wrote it, in one format that all of our
emulators share. Nothing is converted.

## No BIOS files

Our emulators have their own replacement for what a console had built in. So a server needs only your games, and there is
no list of files to look for.

## Made by people and their agents

That is a lot of software for a few people. It exists because people steer AI agents that write it, test it and repair it,
in the open. Every part says how it was made, and tests that anybody can repeat say if it works.

You can help in the same way. Clone the [harness](https://github.com/emuforge/harness), start the agent that you have in it,
and ask what needs doing. Testing your own games, finding what is wrong, writing and drawing all help too.

emuforge is free, open source and driven by its community, and stays so.

## What comes next

- **Rooms on every browser and phone:** what [nobody has tried yet](coop.md#webcams-and-voices), tried and made to work.
