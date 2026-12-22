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

People can also sign in with an account that they have at Authelia, Authentik, Keycloak or another provider
([how](signin.md)). Such an account is a **login**, which is a profile here as any other. A new one waits until an admin
lets it in: **Settings → Server → Sign-in** lists them, with a button for each thing you can do:

- **Approve** lets somebody in who waits.
- **Admin** makes them an admin, or takes it away again.
- **Disable** ends everything of theirs at once: browsers, keys, and games that run. **Enable** undoes it.
- **Unbind** lets another account of the provider with the same name have the profile.

To give somebody who has a profile already an account as well, tie the name to it before they first sign in. This is
done with the root key, and `ID` is the profile's in `GET /api/server/profiles`:

```bash
curl -X PATCH https://games.example.com/api/server/profiles/ID \
  -H "Authorization: Bearer $(docker compose exec -T emuserver cat /config/root_key)" \
  -H 'Content-Type: application/json' -d '{"login":"alice"}'
```

## Who may do what

| | Admin | An admin's device (with a key) | Others | A guest with a link |
|---|---|---|---|---|
| Play and save, their own settings | yes | yes | yes | no |
| Open a room, and stream | yes | yes | yes | no |
| Be in a room | yes | yes | yes | the link's room alone |
| See the other profiles, folders and keys | yes | yes | no | no |
| Change names and pictures of games | yes | yes | no | no |
| Folders, emulators, making and deleting profiles | yes | yes | no | no |
| Keys, logins, sign-in settings | yes | no | no | no |

A phone that is lost can so make no new keys for whoever finds it: revoke its key, and it is out.

## When somebody goes

- **Revoke a key:** that device is out at once, also in the middle of a game.
- **Delete a profile:** all its keys and sign-ins end, its games and rooms are ended. Its settings
  are gone. Its save files stay in the folder `saves` of `/config`, where you can delete them.
- **An admin who is one no more:** look through the keys for others that they made.

## The root key

It signs in as the admin from anywhere, and is in `/config/root_key`, which only the server's user can read. To change it,
delete that file and start the container again: it makes a new one, and whoever signed in with the old one is out. Keys of
devices stay.

Whoever sends five wrong root keys within a minute has to wait for a minute. Others are not held up by that.

## Letting people in from outside

- **To play together now and then:** send a link to your room. [What your friend sees](reverse-proxy.md#invite-a-friend).
- **To play your games when they like:** make them a profile and a key, or let them sign in with an
  [account](signin.md). They see your whole library then.

Give each person a key or login of their own, so that you can end one without the others.
