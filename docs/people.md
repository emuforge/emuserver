# People and devices

![Settings, Server](pictures/server-dark.webp)

**A profile** is a person: each has their own saves, savestates, settings and controls. Make one in
**Settings → Server → New Profile**.

**A key** signs in one device of a profile. **Create Key** shows it once, as a QR code and as text:

- **A browser** opens the link in the QR code, and is signed in.
- **The emuforge app on Android** scans the code, with the camera or from a picture.
- **The app on a computer** takes the text: copy it, and choose **Settings → Server → Pair Server**.

A key can end by itself after some days, and **Revoke** ends it at once. The server keeps only a fingerprint of
it, so a key that is lost is made again and not looked up.

Only the admin changes the server: its folders, people, keys, emulators and what is known of games.

## The app

The [emuforge app](https://emuforge.org/frontend/) shows the server's library in place of its own, and plays
with its native emulators, so the N64 and the Xbox are there too. It asks about the server's certificate once, as
a browser does, and asks again if the server has another one.

**Download to Local Library** in a game's actions copies a game into the app's own folder, to play without the
server.
