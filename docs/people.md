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

## Logins

With an [OpenID Connect provider or a reverse proxy that signs people in](reverse-proxy.md), a login ties a name from
that provider (`preferred_username`, `Remote-User`) to a profile here, with its own saves and settings:

- A name with no login gets a new profile on its first sign-in (unless `EMUSERVER_CREATE_USERS=false`), held until an
  admin lets it in (`PATCH /api/server/profiles/{id}` with `{"approve":true}`), unless `EMUSERVER_HOLD_NEW_USERS=false`
  or the provider puts it in `EMUSERVER_ADMIN_GROUP`.
- An admin can give an existing profile a login name first so that person keeps their saves.
- The first OpenID Connect sign-in binds the login to the provider's account (`sub`); another account with the same name
  is refused until an admin clears the binding (`"unbind":true`).
- A login's device keys sleep while it has no active sign-in (or while held or disabled), and wake when the person signs
  in on the web again.

## Who may do what

| | Admin | Others |
|---|---|---|
| Play, save, change their own settings | yes | yes |
| See what is known of a game | yes | yes |
| Look up or change names and pictures | yes | no |
| Folders, profiles, keys, emulators | yes | no |
| Sign-in settings and logins | yes (not with a device key) | no |

The root key is the admin's, and signs in as the admin from anywhere (unless `EMUSERVER_ROOT_SIGN_IN=false`, which turns
it off in the environment once provider admins are set up). It is in `/config/root_key`. To change it, delete that file
and start the container again: it makes a new one.

## Letting people in from outside

Anybody with a key can reach your library from wherever your server can be reached. Use a certificate that browsers
trust, behind a [reverse proxy](reverse-proxy.md) or with a VPN, and give each person a key or login of their own, so
that you can end one without the others.
