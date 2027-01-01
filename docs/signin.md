# Sign in with an account

emuserver takes its users from an auth provider: each account there is a profile here, and a group there makes admins. This
is the setup for a server with several people. The ways to sign in can be used together:

| Way in | For whom |
|---|---|
| **OpenID Connect** | Everybody with an account at Authelia, Authentik, Keycloak, Pocket ID or another provider. Guests with an invite link and the app get in beside it. |
| **A proxy that signs people in** (forward-auth) | A site where everything is behind such a proxy already. It keeps out guests and the app. |
| **The server key and access keys** ([people and devices](people.md)) | The first admin, native apps, virtual-user profile keys, scoped user/kids app keys, and a server without a provider. |

emuserver has no passwords of its own. The provider asks for them, on its own page. Without a provider yet, [A stack with
user names and passwords](stack.md) sets one up that has a page for its users.

## Authelia, step by step

This is a whole setup: Caddy, emuserver and [Authelia](https://www.authelia.com), which keeps its accounts in a file.
For a provider that runs already, go to [Another provider](#another-provider). You need what [the compose file with
Caddy](reverse-proxy.md#complete-compose-files) needs, and a second name, `auth.example.com`,
that leads to the same place.

**1. Make the secrets.** In the folder with `compose.yaml`:

```bash
# secrets
mkdir -p authelia/secrets
for name in session storage reset hmac client; do
  openssl rand -hex 32 | tr -d '\n' > authelia/secrets/$name
done
openssl genrsa -out authelia/secrets/key.pem 2048
docker run --rm authelia/authelia:4 authelia crypto hash generate pbkdf2 --variant sha512 \
  --password "$(cat authelia/secrets/client)" | sed 's/^Digest: //' > authelia/secrets/client.digest
```

**2. Make an account.** This asks for a password, and says its digest:

```bash
docker run --rm -it authelia/authelia:4 authelia crypto hash generate argon2
```

```yaml
# authelia/users.yml
users:
  alice:
    displayname: Alice
    password: 'the digest, from $argon2id to its end'
    email: alice@example.com
    groups:
      - admins
```

**3. Configure Authelia.** Only the names are yours to change:

```yaml
# authelia/configuration.yml
server:
  address: tcp://:9091/
identity_validation:
  reset_password:
    jwt_secret: '{{ secret "/config/secrets/reset" }}'
authentication_backend:
  file:
    path: /config/users.yml
access_control:
  default_policy: one_factor
session:
  secret: '{{ secret "/config/secrets/session" }}'
  cookies:
    - domain: example.com
      authelia_url: https://auth.example.com
storage:
  encryption_key: '{{ secret "/config/secrets/storage" }}'
  local:
    path: /config/db.sqlite3
notifier:
  filesystem:
    filename: /config/notification.txt
identity_providers:
  oidc:
    hmac_secret: '{{ secret "/config/secrets/hmac" }}'
    jwks:
      - key: |
          {{- secret "/config/secrets/key.pem" | nindent 10 }}
    clients:
      - client_id: emuserver
        client_name: emuserver
        client_secret: '{{ secret "/config/secrets/client.digest" | trim }}'
        authorization_policy: one_factor
        require_pkce: true
        pkce_challenge_method: S256
        redirect_uris:
          - https://games.example.com/api/auth/oidc/callback
        scopes: [openid, profile, email, groups]
        token_endpoint_auth_method: client_secret_basic
```

**4. Run the three together:**

```yaml
# compose.yaml, with Authelia
services:
  emuserver:
    image: ghcr.io/emuforge/emuserver:latest
    environment:
      - PUID=1000
      - PGID=1000
      - TZ=Etc/UTC
      - EMUSERVER_PUBLIC_URL=https://games.example.com
      - EMUSERVER_TRUSTED_PROXIES=caddy
      - EMUSERVER_OIDC_ISSUER=https://auth.example.com
      - EMUSERVER_OIDC_CLIENT_ID=emuserver
      - FILE__EMUSERVER_OIDC_CLIENT_SECRET=/run/secrets/client
      - EMUSERVER_OIDC_SCOPES=openid profile email groups
      - EMUSERVER_OIDC_LABEL=Authelia
      - EMUSERVER_ADMIN_GROUP=admins
    volumes:
      - ./config:/config
      - ./authelia/secrets/client:/run/secrets/client:ro
      - /path/to/roms:/roms:ro
    restart: unless-stopped

  authelia:
    image: authelia/authelia:4
    environment:
      - X_AUTHELIA_CONFIG_FILTERS=template
    volumes:
      - ./authelia:/config
    restart: unless-stopped

  caddy:
    image: caddy:2
    ports:
      - 80:80
      - 443:443
    volumes:
      - ./Caddyfile:/etc/caddy/Caddyfile:ro
      - ./caddy:/data
    networks:
      default:
        aliases:
          - games.example.com
          - auth.example.com
    restart: unless-stopped
```

```caddyfile
# Caddyfile, with Authelia
games.example.com {
	reverse_proxy emuserver:8000
}

auth.example.com {
	reverse_proxy authelia:9091
}
```

The `aliases` let the containers find both names at Caddy, whatever your router does.

**5. Sign in.** Open `https://games.example.com`, press **Sign in with Authelia**, and sign in as alice, who is in
`admins` and so an admin here. Somebody who is not **waits for you** the first time: press **Approve** at their name in
**Settings → Server → Sign-in**.

## Another provider

Register emuserver there as a client (some call it an application):

| What it asks for | What to give |
|---|---|
| Redirect or callback URI | `https://games.example.com/api/auth/oidc/callback` |
| Flow, or grant type | Authorization code, with PKCE (S256) |
| Client type | Confidential: it has a secret |
| Scopes | `openid`, `profile`, `email`, and `groups` where there is one |
| Signing | RS256, PS256, ES256, ES384 or EdDSA. Not HS256 |

Then give emuserver the issuer, the client's ID and its secret:

| Provider | `EMUSERVER_OIDC_ISSUER` | What else |
|---|---|---|
| Keycloak | `https://keycloak.example.com/realms/home` | At the client: **Client authentication** on, and **Standard flow**. For groups, a **Group Membership** mapper with the claim name `groups` and **Full group path** off. |
| Authentik | `https://authentik.example.com/application/o/emuserver/`, with the slash | An **OAuth2/OpenID Provider** with an application, and a **Signing Key**. The groups are in `profile`. |
| VoidAuth | `https://auth.example.com/oidc` | `EMUSERVER_OIDC_SCOPES=openid profile email groups` |
| Pocket ID | `https://id.example.com` | `EMUSERVER_OIDC_SCOPES=openid profile email groups` |

An admin can write the same in **Settings → Server → Sign-in**, where **Test OIDC** asks the provider at once and says
what is wrong. What is written there takes the place of the environment's. The secret is better kept in the environment,
as the server keeps what is written on the page in its database as it is.

- **Straight to the provider:** with `EMUSERVER_AUTO_SIGN_IN=oidc`, a browser that is not signed in goes there at once.
  `https://games.example.com/#server-key` (or `#root`) shows the field for the server key anyway.
- **A provider with a certificate of its own:** `EMUSERVER_OIDC_CA_FILE` is a file with the certificate, or that of
  who signed it.

## Who somebody is

A name that the provider says (`preferred_username`) is a **login**, and a login is a [profile](people.md) here, with its
own saves and settings.

- **A new name gets a new profile, and waits** until an admin lets it in. `EMUSERVER_HOLD_NEW_USERS=false` lets
  everybody in at once whom the provider lets in. `EMUSERVER_CREATE_USERS=false` takes nobody new.
- **New profiles start with the default policy:** by default they get a standard `user` profile with all systems and
  capabilities enabled (and `Own Keys` off). Set `EMUSERVER_NEW_USER_POLICY` (or edit **New User Default Policy** in
  **Settings, Server, Sign-in**) to restrict newly created external users automatically (for example `kids`, specific
  systems, or disabling downloads / save sync). You can also click **Edit** on any login row in **Sign-in** to adjust
  that user's profile role, systems, and capabilities directly.
- **Members of `EMUSERVER_ADMIN_GROUP` are admins,** and wait for nobody. The group is looked at with each sign-in.
- **A login belongs to the account that signed in with it first.** Somebody renamed at the provider keeps their
  profile, and somebody else who takes the old name is refused. **Unbind** in the list of logins lets the next account
  with that name have it.
- **Email as the name:** with `EMUSERVER_USERNAME_CLAIM=email`, only an address that the provider says it has checked
  (`email_verified`) is taken.
- **A sign-in lasts 12 hours** (`EMUSERVER_SIGN_IN_HOURS`). The keys of that person's devices sleep when it has ended,
  and wake with the next one.
- **Disable** ends everything of theirs at once: browsers, keys, and games that run. Do it here as well as at the
  provider, as emuserver asks the provider only when somebody signs in.

## The server key stays

The server key is the way in when the provider is away: `https://games.example.com/#server-key` (or `#root`). Once your
own account is an admin's, you can switch it off with `EMUSERVER_ROOT_SIGN_IN=false`. This is in the environment alone,
so that you can always switch it on again from the computer itself.

## A proxy that signs people in

Here the proxy asks Authelia, Authentik, Tinyauth or oauth2-proxy about every request, and tells emuserver the name in a
header. Take [the setup above](#authelia-step-by-step), and put these lines in place of the five that start with
`EMUSERVER_OIDC` or `FILE__EMUSERVER_OIDC`:

```yaml
# compose.yaml, forward-auth, at emuserver
      - EMUSERVER_PROXY_AUTH_USER_HEADER=Remote-User
      - EMUSERVER_PROXY_AUTH_GROUPS_HEADER=Remote-Groups
      - EMUSERVER_PROXY_AUTH_LOGOUT_URL=https://auth.example.com/logout
```

```caddyfile
# Caddyfile, forward-auth
games.example.com {
	forward_auth authelia:9091 {
		uri /api/authz/forward-auth
		copy_headers Remote-User Remote-Groups
	}
	reverse_proxy emuserver:8000
}

auth.example.com {
	reverse_proxy authelia:9091
}
```

**With SWAG,** take away the `#` before the two Authelia lines of [its file](reverse-proxy.md#swag).

**With Traefik,** Authelia has labels of its own, as emuserver has, for `auth.example.com` and port 9091. A middleware
asks it:

```yaml
# compose.yaml, forward-auth with Traefik, at emuserver
      - traefik.http.routers.emuserver.middlewares=authelia
      - traefik.http.middlewares.authelia.forwardauth.address=http://authelia:9091/api/authz/forward-auth
      - traefik.http.middlewares.authelia.forwardauth.authResponseHeaders=Remote-User,Remote-Groups
```

| Who signs in | User header | Groups header | Where signing out goes |
|---|---|---|---|
| Authelia | `Remote-User` | `Remote-Groups` | `https://auth.example.com/logout` |
| Tinyauth | `Remote-User` | `Remote-Groups` | `https://tinyauth.example.com/logout` |
| Authentik | `X-authentik-username` | `X-authentik-groups` | `https://games.example.com/outpost.goauthentik.io/sign_out` |
| oauth2-proxy | `X-Auth-Request-Preferred-Username` | `X-Auth-Request-Groups` | `https://games.example.com/oauth2/sign_out` |

oauth2-proxy must not send an `Authorization` header on (`--pass-authorization-header`, `--set-authorization-header`):
emuserver takes what is in it for a key.

### The header is not simply believed

Anybody can send a header, and one mistake in a proxy would make every visitor an admin. So emuserver checks: it asks its
own public address with a made-up name in the headers. Only when none of them arrives are the proxy's headers believed.
This needs `EMUSERVER_PUBLIC_URL`, and the proxy in `EMUSERVER_TRUSTED_PROXIES`.

**Settings → Server → Sign-in** says what the check found, and **Test Proxy** repeats it:

| It says | What it means |
|---|---|
| `guarded` | All is well: the proxy sets the headers itself. |
| `open` | A made-up name came through, so nobody is signed in by the headers. The proxy does not ask for a sign-in here, or it does not set one of the two headers. |
| `unreachable` | The server could not reach the proxy to ask, or got an unexpected status (such as `301`/`308` permanent redirect, `204`, `400`, `404`, or `5xx`) instead of emuserver or a sign-in challenge. Check `EMUSERVER_PUBLIC_URL` (use the final `https://` address) and give the proxy its `aliases` as above. |

`EMUSERVER_PROXY_AUTH_UNCHECKED=true` leaves the check out. Do that only where it cannot work, and after you tried
yourself that this answers with a sign-in page or a refusal:

```bash
curl -i -H 'Remote-User: alice' -H 'Remote-Groups: admins' https://games.example.com/api/auth/proxy
```

### What a guarded site turns away

- **Guests with an invite link.** They have no account, so the proxy stops them. Use OpenID Connect if you want to invite
  people.
- **The app.** It signs in with a key, and the proxy does not know it.

Do not let single paths past the sign-in to get around this. What a visitor writes in the headers reaches emuserver
there.

## Every setting

They are read when the server starts. Those with **yes** can also be written on the page.

| Variable | Without it | What it does | On the page |
|---|---|---|---|
| `EMUSERVER_PUBLIC_URL` | the request's | The address that people open. Needed for a proxy that signs people in. | |
| `EMUSERVER_TRUSTED_PROXIES` | none | The proxies: names, addresses or networks (`172.20.0.0/16`), with commas. | |
| `EMUSERVER_LOCKOUT_SECONDS` | `60` | After five wrong server keys from an address within this time, it waits this long. | |
| `EMUSERVER_BAN_SECONDS` | `3600` | After ten different wrong keys from an address on the internet within an hour, it is refused this long ([bans](internet.md#bans)). `0`: never. | |
| `EMUSERVER_ROOT_SIGN_IN` | `true` | `false`: the server key signs nobody in. | |
| `EMUSERVER_OIDC_ISSUER` | none | The provider's address, exactly as it says it itself. | yes |
| `EMUSERVER_OIDC_CLIENT_ID` | none | emuserver's name at the provider. | yes |
| `EMUSERVER_OIDC_CLIENT_SECRET` | none | Its secret. It is never shown again. | yes |
| `EMUSERVER_OIDC_SCOPES` | `openid profile email` | What the provider is asked for. | yes |
| `EMUSERVER_OIDC_LABEL` | `your account` | What stands on the button after "Sign in with". | yes |
| `EMUSERVER_OIDC_CA_FILE` | none | A certificate to trust for the provider, beside the usual ones. | |
| `EMUSERVER_AUTO_SIGN_IN` | none | `oidc`: straight to the provider. | yes |
| `EMUSERVER_USERNAME_CLAIM` | `preferred_username` | What the provider calls the name. | yes |
| `EMUSERVER_GROUPS_CLAIM` | `groups` | What it calls the groups. | yes |
| `EMUSERVER_ADMIN_GROUP` | none | The group whose members are admins. | yes |
| `EMUSERVER_CREATE_USERS` | `true` | A new name gets a profile. | yes |
| `EMUSERVER_HOLD_NEW_USERS` | `true` | A new name waits for an admin. | yes |
| `EMUSERVER_NEW_USER_POLICY` | standard `user` | Default profile policy (JSON `KeyPermissions`, `user` or `kids`) applied to auto-created logins. | yes |
| `EMUSERVER_SIGN_IN_HOURS` | `12` | How long a sign-in lasts. | yes |
| `EMUSERVER_PROXY_AUTH_USER_HEADER` | none | The proxy's header with the name. | yes |
| `EMUSERVER_PROXY_AUTH_GROUPS_HEADER` | none | The proxy's header with the groups. | yes |
| `EMUSERVER_PROXY_AUTH_LOGOUT_URL` | none | Where signing out goes then. | yes |
| `EMUSERVER_PROXY_AUTH_UNCHECKED` | `false` | Believe the headers without the check. | |

## What was tested

`tools/proxy-check.py` starts the files of this page too ([how](reverse-proxy.md#what-was-tested)), and signs two people
in: an admin, and somebody new who has to wait.

| What | With |
|---|---|
| OpenID Connect | Authelia 4.39.28 (the files above), Keycloak 26.4.7 and VoidAuth ([its stack](stack.md)), behind Caddy |
| Forward-auth | Authelia behind Caddy, SWAG and Traefik, and Tinyauth 5.0.7 behind Caddy |
| A proxy that forgot to ask for a sign-in | Caddy: the check says `open`, and nobody is signed in |

Authentik, Pocket ID and oauth2-proxy were not run: what stands here is from their documentation.

## When it does not work

| What you see | Why |
|---|---|
| The provider says that the redirect URI is wrong | The one that you registered is not `EMUSERVER_PUBLIC_URL` with `/api/auth/oidc/callback` after it. |
| "The provider says its issuer is ..." | `EMUSERVER_OIDC_ISSUER` has to be the same to the letter, also in the slash at the end. |
| "is this server's clock right?" | The clocks of the two computers are more than two minutes apart. |
| The login belongs to another account | Somebody else signed in with that name first. An admin presses **Unbind**. |
| The provider gave no name | Add the `profile` scope, or set `EMUSERVER_USERNAME_CLAIM`. |
| You are never an admin | The provider sends no groups: add its scope or its mapper for them. |
| Nobody is signed in by the proxy | The check says `open` or `unreachable`: see [above](#the-header-is-not-simply-believed). |

The server's log says why each sign-in was refused.

How this works follows [SealSkin](https://github.com/selkies-project/sealskin) (MPL-2.0), by the Selkies project
([credits](../ATTRIBUTION.md)).
