# When something is wrong

Look at what the server says first:

```bash
docker logs -f emuserver
```

## The page does not open

- It is `https://`, and port 8443. Plain `http://` gets no answer there.
- The browser warns about the certificate, as nobody vouches for it. Accept it, or use
  [one of your own](install.md#a-certificate-of-your-own).

## There are no games

- The folder needs a name that says which console it is for ([the list](games.md#folders)).
- The user with `PUID` and `PGID` has to be able to read them. This has to list them:
  `docker exec -u abc emuserver ls /roms`.
- Games that came later need **Settings → Library → Rescan All Folders**.

## A game is there, but does not start

- **"the server has no ... for browsers yet":** it could not get the emulator. `docker logs` says why. **Settings → Cores →
  Check Now** tries again, and **Refresh** reconciles cores added or removed in `/config/own-cores`.
- **Xbox, PlayStation 2, GameCube, and Switch 2** games run on the server for a browser: choose **Stream**
  ([streaming](streaming.md)). **N64 and Dreamcast** play locally in browsers with a hardware GPU and also use
  **Stream** on phones or browsers in CPU-drawing mode. The [app](app.md) plays all 26 systems locally.
- **An arcade game** needs its whole set, with the files of its parent. A game that also needs a hard disk or CD
  (`.chd` in a folder of its own) does not play from a server yet.

[Each emulator's page](https://emuforge.org/#emulators) says how far which game runs.

## It stutters

- **Sound that crackles, or a slow picture:** the device is too slow for this emulator, or the browser does not use its
  GPU (`chrome://gpu` says so in Chromium). The [app](app.md) needs less.
- **A disc game that stops for a moment, again and again:** the network is slow. Use `.chd`, which is smaller, or download
  the game into the app's library.
- **Sound with a long delay:** the page was opened over plain HTTP. Use HTTPS.

## WebTransport does not appear in Streaming settings

The **Transport** (`WebSockets` / `WebTransport`) option only appears when the server has WebTransport enabled and your
device passes the automatic UDP smoke test:

- Check `docker logs emuserver` for `webtransport: udp://...` on startup.
- Verify the container publishes the UDP port (`-p 8443:8443/udp`, or the port set in `EMUSERVER_WEBTRANSPORT_PORT`) and
  that your firewall / router forwards UDP for remote connections.
- If you are behind a reverse proxy (Caddy, nginx, SWAG, Traefik, Nginx Proxy Manager), set
  `EMUSERVER_WEBTRANSPORT_PORT=8443` and publish `8443:8443/udp` directly on `emuserver`
  ([how](reverse-proxy.md#optional-webtransport-udp-behind-a-reverse-proxy)).
- Safari and iOS browsers do not support browser `WebTransport` yet, and Cloudflare Tunnel / Tailscale Serve only carry
  TCP; those clients stay on WebSockets automatically.

## The gamepad does nothing

Press a button on it while the page is open: the browser tells the page only then. It needs HTTPS too. The system may give
a gamepad to another program, such as Steam.

## A save is not the one that you expected

**Settings → Saves** has all of them with their dates and devices. Take the right one into use. Nothing was overwritten by
another device.

## Say what you found

[Open an issue](https://github.com/emuforge/emuserver/issues), with what you did, what you saw, and what
`docker logs` said. Leave out your keys. Or let your agent do it: the
[harness](https://github.com/emuforge/harness) has the way for that.
