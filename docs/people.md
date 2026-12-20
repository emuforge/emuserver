# People and devices

![Settings, Server](pictures/server-dark.webp)

## Profiles

A profile is a person. Each has their own saves, savestates, settings, controls, shortcuts and theme. What is on the
server is the same for all: the games, their pictures and texts, and the emulators.

Make one in **Settings → Server → New Profile**. The admin can switch to another profile there, to see what that person
sees.

## Keys

A key signs in one device of one profile. Choose the person with **Switch** first. Then **Create Key** asks for the
device's name and for how many days it is good, and shows the key once, as a QR code and as text:

![A key for a phone](pictures/pairing-dark.webp)

- **A browser** opens the link in the QR code, and is signed in.
- **The app on Android** scans the code, with the camera or from a picture. The code can be saved as a picture to send it
  to somebody.
- **The app on a computer** takes the text ([how](app.md#pairing)).

The list says when each key was last used. **Revoke** ends one at once, also for a browser that is signed in with it. The
server keeps only a fingerprint of a key, so one that is lost is made again and not looked up.

## Who may do what

| | Admin | Others |
|---|---|---|
| Play, save, change their own settings | yes | yes |
| See what is known of a game | yes | yes |
| Look up or change names and pictures | yes | no |
| Folders, profiles, keys, emulators | yes | no |

The root key is the admin's, and signs in as the admin from anywhere. It is in `/config/root_key`. To change it, delete
that file and start the container again: it makes a new one.

## Letting people in from outside

Anybody with a key can reach your library from wherever your server can be reached. Use a certificate that browsers
trust, behind a [reverse proxy](install.md#behind-a-reverse-proxy) or with a VPN, and give each person a key of their own,
so that you can end one without the others.
