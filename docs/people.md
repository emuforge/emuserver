# People and devices

![Settings, Server](pictures/server-dark.webp)

## Profiles (virtual users)

A profile is a virtual user with its own saves, savestates, settings, controls, shortcuts, theme, and baseline access
policy (`role`, `can_issue_keys`, capabilities, `allowed_systems`, and optional `kiosk` or `kids` settings). Only
admins can create, edit, or delete profiles.

Narrowing a profile's policy immediately applies to every child key under that profile (effective permissions are always
the intersection of the profile policy and the key's permissions), and deleting a profile or calling
`DELETE /api/server/profiles/{id}/keys` revokes all child keys in that chain and cuts live sessions.

If an admin enables **Can create own keys** (`can_issue_keys: true`) on a profile, that profile can list, create,
update, and revoke child keys for its own profile (even when signed in via an `efk_` web or app key). Child keys are
strictly capped by the profile's policy and the issuing key's permissions so privilege escalation is impossible.

Make or edit profiles in **Settings -> Server -> Profiles**. Each profile row shows its role, key count, and direct
**+ Key** and **Edit** actions. The admin can also switch to another profile to see what that person sees.

## Keys and permissions

An access key (`efk_...`) signs in one device or browser for one profile, with configurable role and permissions. Choose
the person with **Switch** first, or pass `profile_id` via the API or CLI. Then **Create Key** asks for the label,
role, client target, permissions, allowed systems, and optional expiry, and shows the key once as a QR code and as text:

![A key for a phone](pictures/pairing-dark.webp)

- **A browser** opens the link in the QR code (when `allow_web` is enabled), and is signed in.
- **The app on Android** scans the code, with the camera or from a picture. The code can be saved as a picture to send it
  to somebody.
- **The app on a computer** takes the text ([how](app.md#pairing)), or manual key entry.

Each key carries a `role` and `permissions` object:

- **Roles:**
  - `admin`: full admin permissions (only available on admin profiles; device keys still cannot mint/revoke other keys).
  - `user`: standard player profile, subject to any capability or system restrictions on the key.
  - `kids`: sees and launches only games in the Kids catalog, intersected with `allowed_systems` if set, with configurable capabilities (`allow_multiplayer` for co-op sessions, `allow_stream`, `allow_download`, `allow_save_states`, `allow_save_delete`, `allow_settings`, `allow_favorites_edit`).
  - `kiosk`: locked-down arcade/living-room mode with configurable launch tier (`single_game`, `curated`, `systems`, `full`), optional `allowed_games`, disabled settings writes (unless `allow_settings`), disabled save deletion, and optional savestates (`allow_save_states`).
- **Capabilities:** `allow_web`, `allow_app` (or `client: "web"` / `"app"` presets), `allow_stream`, `allow_download`, and `allow_multiplayer`.
- **Per-system access:** `allowed_systems` (list of canonical system folder IDs such as `["nes", "snes", "gba"]`, or `null` for all systems). Restricted keys only see permitted systems across `/api/games`, `/api/cores`, `/api/streams/capabilities`, downloads, streams, and rooms.

Keys can also be created, listed, and revoked from the server CLI:

```bash
emuserver key create --name "Kids Tablet" --role kids --client app --systems nes,snes --download false --stream true
emuserver key list
emuserver key revoke <key-id>
```

The list says when each key was last used. **Revoke** ends one at once, also for a browser that is signed in with it.
`PATCH /api/server/keys/{id}` updates permissions in place and immediately cuts active connections whose scope changed.
The server keeps only a fingerprint of a key, so one that is lost is made again and not looked up.

## Kids mode and passkey

Admins curate the Kids catalog from the library (**Add to kids**) or via `POST/DELETE/PUT /api/kids/games`, and can set
a server-side passkey via `PUT /api/kids/passkey`. Front ends verify the passkey with `POST /api/kids/passkey/verify`
before leaving Kids Mode, while devices signed in with a `role: "kids"` key remain server-enforced in Kids Mode.

## Logins

People can also sign in with an account that they have at Authelia, Authentik, Keycloak or another provider
([how](signin.md)). Such an account is a **login**, which is a profile here as any other. A new one waits until an admin
lets it in: **Settings → Server → Sign-in** lists them, with a button for each thing you can do:

- **Approve** lets somebody in who waits.
- **Admin** makes them an admin, or takes it away again.
- **Disable** ends everything of theirs at once: browsers, keys, and games that run. **Enable** undoes it.
- **Unbind** lets another account of the provider with the same name have the profile.

To give somebody who has a profile already an account as well, tie the name to it before they first sign in. This is
done with the server key, and `ID` is the profile's in `GET /api/server/profiles`:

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

## The server key

The server key (`efr_...`) signs in as the admin from anywhere, and is stored in `/config/root_key`, which only the
server's user can read. To rotate it, delete that file and start the container again: it generates a new one, and
whoever signed in with the old one is out. Scoped access keys (`efk_...`) stay.

Whoever sends five wrong server keys within a minute has to wait for a minute. Others are not held up by that.

## Letting people in from outside

- **To play together now and then:** send a link to your room. [What your friend sees](internet.md#invite-a-friend).
- **To play your games when they like:** make them a profile and a key, or an account at your
  [auth provider](signin.md). They see your whole library then.

Give each person a key or login of their own, so that you can end one without the others.
