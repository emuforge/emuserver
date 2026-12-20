# Why it can do this

A server for games usually connects things that others made: emulators from many projects, built for a browser by somebody
else, behind a page that knows little of them. What such an emulator cannot do, the page cannot add.

emuforge makes every layer itself:

```text
  the server        your folders, people, saves, emulators          emuserver
  the interface     library, menus, settings, sync                  frontend
  the shared parts  pictures, sound, input, discs, savestates       forge
  the emulators     22 consoles and the arcade, in Rust             nesemu, ps1emu, xbemu, ...
```

So what one layer needs of another is put where it belongs, once, and all of them have it. These are some examples.

## Discs that start at once

An emulator normally opens a file. Ours ask for bytes, and whoever runs them decides where those come from. That is one
small interface in forge, and since then a server can stream a disc to any of our emulators on any platform. Nobody could
add that from outside. [How discs are streamed](discs.md) follows a sector all the way.

## One program for the desktop and the browser

The page's screens are the app's, from the same source. A theme, a menu or a fix is made once. The
[page is the app](page.md), and JavaScript is only the thin layer between it and the browser.

## Browsers are not an afterthought

An emuforge emulator is one core in Rust, and that core is built for Linux, Windows, macOS, Android, iOS and WebAssembly. A
browser is one of the places that a release is built for, on the same day as the others. There is no port that is months
behind. N64 and Xbox are not there yet, and play in the app.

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

- **Games that run on the server,** with their picture streamed, for what a device cannot play itself.
- **Playing together on one couch,** with several people and several screens.
- **Signing in with other services.**
