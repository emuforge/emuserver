# Behind a reverse proxy, and signing in from elsewhere

A reverse proxy in front of emuserver can hold the certificate, share port 443 with other services,
and sign people in with the account they already have for those services. This page is what the
proxy has to do, what emuserver has to be told, and the three ways in:

| Way in | Who asks for the password | emuserver learns who it is from |
|---|---|---|
| **The root key** | Nobody: the key is the password | The key ([people](people.md)) |
| **OpenID Connect** (Authelia, Authentik, Keycloak, Pocket ID, and others) | The provider, on its own page | The provider's signed answer |
| **A proxy that signs people in** (forward-auth) | The proxy, before a request reaches emuserver | A header that the proxy adds |

OpenID Connect is the one to prefer. A person who is signed in at the provider goes straight
through, nothing rests on how the proxy is set up, and invite links, the app and its keys keep
working. A proxy that signs people in suits a site where every service behind it is already guarded
that way.

> The configurations below follow each product's own documentation. emuserver's side of them (the
> check of a proxy, the OpenID Connect flow, logins) is tested against made-up proxies and providers
> in `server/tests/signin.rs`. They have not been run here against each real product.

## What the proxy has to do

- **Reach emuserver.** Either over HTTPS, `https://emuserver:8443`, where the proxy does not check the
  certificate (it is the server's own one unless you placed yours), or over plain HTTP,
  `http://emuserver:8000`, on a network that only the proxy shares. Do not publish port 8000.
- **Pass the request as the browser sent it**: `Host`, `Range`, cookies, and WebSockets. No limit on
  the time or size of answers, since discs are read in parts and streams stay open, and no buffering
  of what comes slowly: `/api/events` is a stream that stays open.
- **Say where the request came from**: `X-Forwarded-For`, `X-Forwarded-Proto`, and `X-Forwarded-Host`
  (or `Host`). Each proxy here sends them unasked.

## What emuserver has to be told

```yaml
    environment:
      - EMUSERVER_TRUSTED_PROXIES=172.20.0.0/16
      - EMUSERVER_PUBLIC_URL=https://games.example.com
```

- **`EMUSERVER_TRUSTED_PROXIES`**: the addresses or networks of the proxy, separated by commas.
  `X-Forwarded-For`, `X-Forwarded-Proto`, `X-Forwarded-Host` and `X-Forwarded-Prefix` are believed
  only from them, and so are the sign-in headers of a proxy that signs people in. Anybody else can
  write those headers too: from another address they count for nothing. The list of addresses that
  failed to sign in too often goes by the browser's own address, which only a trusted proxy can say.
- **`EMUSERVER_PUBLIC_URL`**: the address that browsers open, with a folder where emuserver is in one
  (`https://example.com/games`). OpenID Connect needs it (or a trusted proxy's `X-Forwarded-Host`) for
  the address that the provider sends the browser back to, and the check of a proxy that signs people
  in asks it.

`GET /api/server/signin` (an admin's) says under `arrival` how a request reached the server: the
address it came from, whether that is a trusted proxy, whether the browser came over HTTPS, and the
public address as the server sees it.

## Proxies

### Caddy

```caddyfile
games.example.com {
	reverse_proxy emuserver:8000
}
```

`reverse_proxy` passes `Host` and WebSockets and sets the forwarded headers. For the HTTPS port
instead, `reverse_proxy https://emuserver:8443 { transport http { tls_insecure_skip_verify } }`.

### nginx and SWAG

```nginx
server {
    listen 443 ssl;
    server_name games.example.com;
    # SWAG: include /config/nginx/ssl.conf;
    client_max_body_size 0;

    location / {
        proxy_pass http://emuserver:8000;
        proxy_http_version 1.1;
        proxy_set_header Host $http_host;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header X-Forwarded-Host $http_host;
        proxy_buffering off;
        proxy_read_timeout 1d;
    }
}
```

SWAG's `proxy.conf` sets the same headers: `include /config/nginx/proxy.conf;` with
`proxy_pass http://emuserver:8000;` is enough there. `$connection_upgrade` is the usual `map` of
`$http_upgrade` to `upgrade` or `close`, which SWAG has already.

### Traefik

```yaml
    labels:
      - traefik.enable=true
      - traefik.http.routers.emuserver.rule=Host(`games.example.com`)
      - traefik.http.routers.emuserver.entrypoints=websecure
      - traefik.http.routers.emuserver.tls.certresolver=letsencrypt
      - traefik.http.services.emuserver.loadbalancer.server.port=8000
```

Traefik passes WebSockets and the forwarded headers unasked.

### Nginx Proxy Manager

A proxy host for `games.example.com` to `http` `emuserver` `8000`, with **Websockets Support** on and
the certificate under **SSL**.

## OpenID Connect

Register emuserver with the provider as a client of the authorization code flow:

- **Redirect URI**: `https://games.example.com/api/auth/oidc/callback`, the public address with
  `/api/auth/oidc/callback`.
- **Client type**: confidential, with a secret (a public client works with no secret). emuserver uses
  PKCE (S256) either way, and sends the secret with HTTP Basic (`client_secret_basic`).
- **Scopes**: `openid profile email`, and the provider's scope for groups where it has one.
- **Signing**: RS256 (or PS256, ES256, ES384, EdDSA). HS256, signed with the client's secret, is not
  taken.

Then tell emuserver, in the environment or in **Settings, Server, Sign-in**:

```yaml
      - EMUSERVER_OIDC_ISSUER=https://auth.example.com
      - EMUSERVER_OIDC_CLIENT_ID=emuserver
      - EMUSERVER_OIDC_CLIENT_SECRET=a-long-random-secret
      - EMUSERVER_OIDC_LABEL=Authelia
      - EMUSERVER_ADMIN_GROUP=admins
```

The sign-in page then offers **Sign in with Authelia**. With `EMUSERVER_AUTO_SIGN_IN=oidc`, a browser
that is not signed in goes to the provider at once; `#root` at the end of the address shows the
page with the root key anyway (`https://games.example.com/#root`). The client secret is better kept
in the environment: what an admin writes on the page is kept in the server's database.

`POST /api/server/signin/test` with `{"mode":"oidc"}` reads what the provider publishes and says
what came back, the redirect URI to register, and which asked-for scopes the provider does not offer.

### Authelia

```yaml
identity_providers:
  oidc:
    clients:
      - client_id: emuserver
        client_name: emuserver
        client_secret: '$pbkdf2-sha512$310000$...'  # the digest; emuserver gets the secret itself
        public: false
        authorization_policy: two_factor
        require_pkce: true
        pkce_challenge_method: S256
        redirect_uris:
          - https://games.example.com/api/auth/oidc/callback
        scopes: [openid, profile, email, groups]
        response_types: [code]
        grant_types: [authorization_code]
        token_endpoint_auth_method: client_secret_basic
```

`EMUSERVER_OIDC_ISSUER=https://auth.example.com` and `EMUSERVER_OIDC_SCOPES=openid profile email groups`.
Where Authelia leaves the name and groups out of the ID token, emuserver reads them from UserInfo.

### Authentik

An **OAuth2/OpenID Provider** with an application: client type **Confidential**, the redirect URI
above as **Strict**, a signing key (RS256), and the scopes `openid`, `email` and `profile` (Authentik's
`profile` carries the groups). The issuer is the application's,
`EMUSERVER_OIDC_ISSUER=https://authentik.example.com/application/o/emuserver/`.

### Keycloak

A client in the realm with **Client authentication** on and **Standard flow**, the redirect URI as
**Valid redirect URIs**, and under its dedicated scope a **Group Membership** mapper with the token
claim name `groups` and **Full group path** off.
`EMUSERVER_OIDC_ISSUER=https://keycloak.example.com/realms/home`.

### Pocket ID

An OIDC client with the callback URL above. `EMUSERVER_OIDC_ISSUER=https://id.example.com` and
`EMUSERVER_OIDC_SCOPES=openid profile email groups`.

## A proxy that signs people in

Authelia, Authentik, Tinyauth, oauth2-proxy and others guard a site through the proxy (forward-auth):
the proxy asks them about each request, sends a visitor who is not signed in to their page, and adds
headers that name the person. emuserver takes the person from those headers:

```yaml
      - EMUSERVER_TRUSTED_PROXIES=172.20.0.2
      - EMUSERVER_PUBLIC_URL=https://games.example.com
      - EMUSERVER_PROXY_AUTH_USER_HEADER=Remote-User
      - EMUSERVER_PROXY_AUTH_GROUPS_HEADER=Remote-Groups
      - EMUSERVER_ADMIN_GROUP=admins
```

| Provider | User header | Groups header |
|---|---|---|
| Authelia | `Remote-User` | `Remote-Groups` (commas between them) |
| Authentik | `X-authentik-username` | `X-authentik-groups` (bars between them) |
| Tinyauth | `Remote-User` | `Remote-Groups` |
| oauth2-proxy | `X-Auth-Request-Preferred-Username` | `X-Auth-Request-Groups` |

Name only headers that the proxy sets for this site. The groups header has no default: a header the
proxy does not set is one that a signed-in visitor can write, and with it their own groups.

The page opens signed in. The root key still signs in once the browser is past the proxy: it wins over
the proxy's person, and signing out of it goes back to the proxy's.

### The headers are believed only from a proxy that sets them

A header is something any visitor can send. Two mistakes at a proxy let a visitor's own header
through: the forward-auth is left out of this site, or the proxy sets the user header and not the
groups header that emuserver was told to read. So emuserver does not take the proxy on trust. The
headers count only when:

- the connection comes from an address in `EMUSERVER_TRUSTED_PROXIES`;
- the request was not made by a page of another site (`Origin`, `Sec-Fetch-Site`), which the browser's
  cookie of the proxy would go with;
- **the check passes.** The server asks its own public address for `/api/auth/proxy` with the sign-in
  headers set to a made-up value, once with no sign-in and once with the cookies of the request that it
  is about to believe, which are the proxy's own sign-in. The page sends the same from the browser of
  everybody the proxy signs in.

| The check finds | What it means | Header sign-ins |
|---|---|---|
| `guarded` | The proxy answered with its sign-in page or a refusal, or passed the request on with its own values in place of the made-up ones. | Taken |
| `open` | A made-up value arrived: the proxy does not set that header for this site. | Refused |
| `unreachable` | The server could not reach its public address. | Refused |

A `guarded` result is kept for a minute and checked again in the background while it is used; any
other is tried again after 15 seconds. A made-up value that arrives from a browser holds the headers
off for five minutes, or until `POST /api/server/signin/test` with `{"mode":"proxy"}` finds it gone.
The server's log says each change.

A server that cannot reach its own public address (a router that does not turn its own address
around) gives it a name of its own, the proxy's address on the network:

```yaml
    extra_hosts:
      - games.example.com:192.168.1.10
```

Where that cannot be done, `EMUSERVER_PROXY_AUTH_UNCHECKED=true` believes the headers without the
check. Set it only after checking by hand that a made-up header does not get in, with no sign-in and
with the proxy's cookie of a signed-in browser:

```bash
curl -i -H 'Remote-User: admin' -H 'Remote-Groups: admins' https://games.example.com/api/auth/proxy
curl -i -H 'Remote-User: admin' -H 'Remote-Groups: admins' -b 'authelia_session=...' https://games.example.com/api/auth/proxy
```

A proxy that sets the headers answers the first with its sign-in page or a 401, and the second with
`"forged":[]`. Any header named under `"forged"` is one that the proxy leaves to the visitor.

### Caddy with Authelia

```caddyfile
games.example.com {
	forward_auth authelia:9091 {
		uri /api/authz/forward-auth
		copy_headers Remote-User Remote-Groups
	}
	reverse_proxy emuserver:8000
}
```

### SWAG with Authelia or Authentik

In the server block, `include /config/nginx/authelia-server.conf;` (or `authentik-server.conf`), and in
`location /`, `include /config/nginx/authelia-location.conf;` (or `authentik-location.conf`) before
`proxy_pass`. These set `Remote-User` and `Remote-Groups` (for Authentik, its `X-authentik-*`
headers) from the provider's answer.

### Traefik with Authelia

```yaml
      - traefik.http.middlewares.authelia.forwardauth.address=http://authelia:9091/api/authz/forward-auth
      - traefik.http.middlewares.authelia.forwardauth.trustForwardHeader=true
      - traefik.http.middlewares.authelia.forwardauth.authResponseHeaders=Remote-User,Remote-Groups
      - traefik.http.routers.emuserver.middlewares=authelia@docker
```

### What a guarded site turns away

- **Invite links.** A guest of a room has no account at the provider, and a proxy that guards the whole
  site turns them away at its sign-in page. Where guests are invited, use OpenID Connect.
- **The app.** It signs in with a key and has no cookie of the proxy. Use OpenID Connect, or a VPN.

A path that is let past the forward-auth reaches emuserver with whatever headers the visitor wrote,
unless the proxy takes them away there. The check asks `/api/auth/proxy` alone, so it cannot see that.
Let nothing past the forward-auth unless the proxy removes the sign-in headers on that path.

### Signing out

The sign-in is the proxy's, and emuserver cannot end it. Set `EMUSERVER_PROXY_AUTH_LOGOUT_URL` to the
page that does, and signing out goes there:

| Provider | Logout URL |
|---|---|
| Authelia | `https://auth.example.com/logout` |
| Authentik | `https://games.example.com/outpost.goauthentik.io/sign_out` |
| Tinyauth | `https://tinyauth.example.com/logout` |
| oauth2-proxy | `https://games.example.com/oauth2/sign_out` |

## Who a sign-in is

The provider's name for the person (`preferred_username`, or `EMUSERVER_USERNAME_CLAIM`), or the
proxy's header, is a **login**, and a login is a profile here, with its own saves and settings
([people](people.md#logins)). What becomes of a name that signs in:

- **A name with no login gets one**, with a new profile of that name, unless
  `EMUSERVER_CREATE_USERS=false`, which refuses it. An admin can also give an existing profile a
  login name first, so that the person who signs in with it gets that profile and its saves.
- **A new login is held** until an admin lets it in: it is signed in, and told to wait, and can do
  nothing else. `EMUSERVER_HOLD_NEW_USERS=false` lets new logins in at once.
- **The first OpenID Connect sign-in binds the login** to the provider's account (`sub`), and another
  account with the same name is refused from then on.
- **Members of `EMUSERVER_ADMIN_GROUP` are admins** (the groups come from `EMUSERVER_GROUPS_CLAIM`,
  `groups`, or the proxy's groups header), and are never held. They are read again at each sign-in.
- **A sign-in lasts** `EMUSERVER_SIGN_IN_HOURS` (12) at most, and a proxy's as long while it is used.
  A login's keys sleep while it has no sign-in, and wake when the person signs in on the web again.

Who may sign in at all is the provider's rule, not emuserver's: an access policy at Authelia or
Authentik, the users assigned to the application at Keycloak or Pocket ID. Where the provider admits
everybody with an account there, holding new logins, or `EMUSERVER_CREATE_USERS=false`, keeps
strangers out.

## The root key, once there is a provider

The root key is the first way in, and the way in when the provider is away. Once admins sign in through
the provider (`EMUSERVER_ADMIN_GROUP`, or a profile made an admin), `EMUSERVER_ROOT_SIGN_IN=false`
switches it off: the sign-in page no longer offers it, and the server refuses it, in a browser and as
a key of a program. It is set in the environment alone, so that a provider that is gone is put right
by starting the container again without it.

## What can be set

Each is read from the environment at the start. Those marked **page** can also be written by an admin
in **Settings, Server, Sign-in** (`PUT /api/server/signin`), and then take the place of the
environment's; one written empty goes back to it.

| Variable | Default | What it does | Page |
|---|---|---|---|
| `EMUSERVER_TRUSTED_PROXIES` | none | The proxies' addresses or networks, separated by commas. | |
| `EMUSERVER_PUBLIC_URL` | the request's | The address that browsers open. | |
| `EMUSERVER_ROOT_SIGN_IN` | `true` | `false`: the root key does not sign in. | |
| `EMUSERVER_OIDC_ISSUER` | none | The provider's issuer. | page |
| `EMUSERVER_OIDC_CLIENT_ID` | none | emuserver's client at the provider. | page |
| `EMUSERVER_OIDC_CLIENT_SECRET` | none | Its secret; none for a public client. Never shown back. | page |
| `EMUSERVER_OIDC_SCOPES` | `openid profile email` | The scopes asked for. | page |
| `EMUSERVER_OIDC_LABEL` | `your account` | What the button says after "Sign in with". | page |
| `EMUSERVER_USERNAME_CLAIM` | `preferred_username` | The claim that names the login. | page |
| `EMUSERVER_GROUPS_CLAIM` | `groups` | The claim that lists the groups. | page |
| `EMUSERVER_ADMIN_GROUP` | none | The provider's group whose members are admins. | page |
| `EMUSERVER_CREATE_USERS` | `true` | A name with no login gets one. | page |
| `EMUSERVER_HOLD_NEW_USERS` | `true` | A new login waits for an admin. | page |
| `EMUSERVER_SIGN_IN_HOURS` | `12` | The longest a sign-in from elsewhere lasts. | page |
| `EMUSERVER_AUTO_SIGN_IN` | none | `oidc`: go to the provider at once. | page |
| `EMUSERVER_PROXY_AUTH_USER_HEADER` | none | The proxy's header that names the person. | page |
| `EMUSERVER_PROXY_AUTH_GROUPS_HEADER` | none | The proxy's header that lists the groups. | page |
| `EMUSERVER_PROXY_AUTH_LOGOUT_URL` | none | Where signing out of a proxy's sign-in goes. | page |
| `EMUSERVER_PROXY_AUTH_UNCHECKED` | `false` | Believe the proxy's headers without the check. | |

## When it does not work

| What you see | Why |
|---|---|
| The check says `unreachable` | The server cannot reach `EMUSERVER_PUBLIC_URL`: a router without hairpin NAT (`extra_hosts`, above), or a certificate that the server does not trust. |
| The check says `open` | The proxy does not set the header it names for this site: the forward-auth is missing, or it sets the user header and not the groups header. |
| The provider says the redirect URI is wrong | The public address that emuserver sees is not the one you registered: set `EMUSERVER_PUBLIC_URL`, or `EMUSERVER_TRUSTED_PROXIES` so that `X-Forwarded-Host` counts. |
| `#signin-error=token` and "is this server's clock right?" | The server's or the provider's clock is more than two minutes off. |
| "The provider says its issuer is ..." | `EMUSERVER_OIDC_ISSUER` has to be exactly the provider's issuer, as its `/.well-known/openid-configuration` says it. |
| `#signin-error=bound` | Another account of the provider already has that login. An admin can forget the account it is bound to (`PATCH /api/server/profiles/{id}` with `{"unbind":true}`). |
| `#signin-error=claim` | The provider gave no `preferred_username` (or the claim set): add the `profile` scope, or set `EMUSERVER_USERNAME_CLAIM` to `email`. |

emuserver's way of doing this follows [SealSkin](https://github.com/selkies-project/sealskin) (MPL-2.0),
by the Selkies project ([credits](../ATTRIBUTION.md)).
