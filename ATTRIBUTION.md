# Credits

emuserver is under the [MPL-2.0](COPYING). It is built from:

- **[Selkies](https://selkies.io/)** ([selkies-project/selkies](https://github.com/selkies-project/selkies),
  MPL-2.0), by the **Selkies project** and its contributors: every streamed game goes through it. Its `selkies`,
  `selkies-wt`, `pixelflux` and `pcmflux` crates encode and send the picture and the sound (over WebSockets and
  QUIC/HTTP/3 WebTransport with Reed-Solomon FEC), and its web player (`selkies-web-core`, including the WebTransport
  carrier and FEC repair in `web/wt-socket.js` and `web/wt-repair.js`) shows them in the page. The Selkies logo is the
  project's own.
- **[SealSkin](https://github.com/selkies-project/sealskin)** (MPL-2.0), by the **Selkies project** and its
  contributors: emuserver's OpenID Connect sign-in, reverse-proxy header check, lockout after wrong keys, root-key controls,
  reverse-proxy guides, and a room's webcams and voices in the browser (`web/room-media.js` and its worker, after
  `client/src/ui/room/room.ts`) follow SealSkin's design and documentation.
- **x264** (GPL-2.0-or-later), by **VideoLAN** and the x264 developers, and **x265** (GPL-2.0-or-later), by
  **MulticoreWare**, are linked into `emuserver-session` for software H.264 and H.265, as Selkies' default build has
  them. That program, as built and shipped in the container, is therefore under the GPL-2.0-or-later as a whole; the
  rest of emuserver is not linked with them. Selkies' own [licensing page](https://github.com/selkies-project/selkies/blob/main/docs/licensing.md)
  lists every library of that build with its licence.
- **[forge](https://github.com/emuforge/forge)** and the
  **[emuforge front end](https://github.com/emuforge/frontend)** (each with its own credits), and emuforge's
  emulators, each with its own `ATTRIBUTION.md`.
- **[LinuxServer.io](https://linuxserver.io)**: the container's base image.
- The Rust crates it is built with are listed, with their licences, by `cargo tree` and `Cargo.lock`.
