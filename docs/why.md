# Why it can do this

emuforge makes all of it: the emulators, the app, the server and the page. So what one part needs of another can
be put where it belongs, and is there for all of them.

## Made for browsers from the start

An emuforge emulator is one core in Rust, and the same core is built for Linux, Windows, macOS, Android, iOS and
WebAssembly. A browser is one of the places that a release is built for, on the same day as the others. The N64
and the Xbox are not there yet, and play in the app.

Performance is a top priority, as many people play on small computers. A core that is made faster is faster in the
browser too.

## The same program, not a copy of it

The page's interface is the app: the same code, as WebAssembly. A theme, a menu or a setting is written once, and is
in both. JavaScript only brings it what a browser hears, and carries what it asks for.

It is drawn on the GPU, with the app's own shaders. Where there is no GPU, the same interface is drawn on the
processor, and a game's picture too, so it also works on a machine without one.

## Discs as they are needed

To read a disc over a network, the emulator, the disc's reader, the page and the server have to agree on how. Here
they are all ours: [how discs are streamed](discs.md).

## Made by people and their agents

That is a lot of software for a few people. It exists because people steer AI agents that write it, test it and
repair it, in the open. Every part says how it was made, and tests that anybody can repeat say if it works.

You can help in the same way: [start here](https://github.com/emuforge/harness), with the agent that you have, and
ask it what needs doing.

emuforge is free, open source and driven by its community, and stays so.

## What comes next

- Games that run on the server, with their picture streamed, for what a device cannot play itself.
- Playing together on one couch, with several people and several screens.
- Signing in with other services.
