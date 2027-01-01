# A stack with user names and passwords

This sets up emuserver on a domain of its own with a trusted certificate, where everybody signs in with a user name and a
password. An admin invites people on a web page. Four containers run together:

| Container | What it does |
|---|---|
| emuserver | The games |
| [VoidAuth](https://voidauth.app) | Users, passwords and invitations |
| [Caddy](https://caddyserver.com) | HTTPS, with a wildcard certificate from Let's Encrypt |
| [duckdns](https://docs.linuxserver.io/images/docker-duckdns/) | Keeps the domain on your home's address |

With a proxy or an auth provider of your own, see [Behind a reverse proxy](reverse-proxy.md) and [Sign in with an
account](signin.md).

## 1. The domain

Sign in at [duckdns.org](https://www.duckdns.org) and add a domain. It is free. This page needs its name (`NAME` in
`NAME.duckdns.org`) and the token at the top of the page. All names below it lead to the same address, and the stack uses two:

- `games.NAME.duckdns.org` is emuserver.
- `auth.NAME.duckdns.org` is VoidAuth.

Forward TCP port 443 of your router to the computer that runs the stack. No other port is needed.

## 2. The files

Put these three files in an empty folder. Only `.env` has something to change.

```bash
# .env
NAME=your-duckdns-name
DUCKDNS_TOKEN=your-duckdns-token
ROMS=/path/to/roms
```

Add two secrets to it:

```bash
# more of .env
echo "STORAGE_KEY=$(openssl rand -hex 32)" >> .env
echo "CLIENT_SECRET=$(openssl rand -hex 32)" >> .env
```

```yaml
# compose.yaml, with VoidAuth
services:
  emuserver:
    image: ghcr.io/emuforge/emuserver:latest
    environment:
      - PUID=1000
      - PGID=1000
      - TZ=Etc/UTC
      - EMUSERVER_PUBLIC_URL=https://games.${NAME}.duckdns.org
      - EMUSERVER_TRUSTED_PROXIES=caddy
      - EMUSERVER_OIDC_ISSUER=https://auth.${NAME}.duckdns.org/oidc
      - EMUSERVER_OIDC_CLIENT_ID=emuserver
      - EMUSERVER_OIDC_CLIENT_SECRET=${CLIENT_SECRET}
      - EMUSERVER_OIDC_SCOPES=openid profile email groups
      - EMUSERVER_ADMIN_GROUP=auth_admins
      - EMUSERVER_HOLD_NEW_USERS=false
      - EMUSERVER_SIGN_IN_HOURS=720
    volumes:
      - ./config:/config
      - ${ROMS}:/roms:ro
    restart: unless-stopped

  voidauth:
    image: voidauth/voidauth:1
    environment:
      - APP_URL=https://auth.${NAME}.duckdns.org
      - DEFAULT_REDIRECT=https://games.${NAME}.duckdns.org
      - STORAGE_KEY=${STORAGE_KEY}
      - DB_ADAPTER=sqlite
      - OIDC_emuserver_CLIENT_DISPLAY_NAME=emuserver
      - OIDC_emuserver_CLIENT_SECRET=${CLIENT_SECRET}
      - OIDC_emuserver_CLIENT_REDIRECT_URLS=https://games.${NAME}.duckdns.org/api/auth/oidc/callback
      - OIDC_emuserver_CLIENT_SKIP_CONSENT=true
    volumes:
      - ./voidauth/config:/app/config
      - ./voidauth/db:/app/db
    restart: unless-stopped

  caddy:
    build:
      dockerfile_inline: |
        FROM caddy:2-builder AS builder
        RUN xcaddy build --with github.com/caddy-dns/duckdns
        FROM caddy:2
        COPY --from=builder /usr/bin/caddy /usr/bin/caddy
    environment:
      - NAME=${NAME}
      - DUCKDNS_TOKEN=${DUCKDNS_TOKEN}
    ports:
      - 443:443
    volumes:
      - ./Caddyfile:/etc/caddy/Caddyfile:ro
      - ./caddy:/data
    networks:
      default:
        aliases:
          - games.${NAME}.duckdns.org
          - auth.${NAME}.duckdns.org
    restart: unless-stopped

  duckdns:
    image: lscr.io/linuxserver/duckdns:latest
    environment:
      - TZ=Etc/UTC
      - SUBDOMAINS=${NAME}
      - TOKEN=${DUCKDNS_TOKEN}
      - UPDATE_IP=ipv4
    restart: unless-stopped
```

```caddyfile
# Caddyfile, with VoidAuth
{
	acme_dns duckdns {env.DUCKDNS_TOKEN}
}

*.{$NAME}.duckdns.org {
	@games host games.{$NAME}.duckdns.org
	handle @games {
		reverse_proxy emuserver:8000
	}

	@auth host auth.{$NAME}.duckdns.org
	handle @auth {
		reverse_proxy voidauth:3000
	}

	handle {
		abort
	}
}
```

`PUID` and `PGID` are the user who can read the games (`id` says yours).

## 3. The first start

```bash
docker compose up -d
docker compose logs voidauth
```

The first start builds Caddy with its DuckDNS module, which takes a few minutes. VoidAuth's log has a link to set the password
of its first admin, `auth_admin`. The certificate is there within a minute or two of the start; `docker compose logs caddy` says
how far it is.

1. Open the link, and set the password.
2. Open `https://games.NAME.duckdns.org`, press **Sign in with your account**, and sign in as `auth_admin`. VoidAuth
   offers a passkey after a password; **Skip** goes on without one. Members of the group `auth_admins` are admins in
   emuserver too.

## Users

All of this is at `https://auth.NAME.duckdns.org`, signed in as an admin:

- **Add somebody:** **Invitations**, a new one with their user name. Send them the link that it shows. They choose
  their own password, and their profile in emuserver is made when they first sign in there.
- **A forgotten password:** **Password Resets** makes a link for a user.
- **Make somebody an admin:** add them to the group `auth_admins` under **Users**.
- **Remove somebody:** delete them under **Users**, and press **Disable** at their name in emuserver, in **Settings → Server
  → Sign-in**, which also ends their devices.

VoidAuth sends no email unless a mail server is [set up](https://voidauth.app/#/Configuration) for it. The links are copied
by hand without one.

The [app](app.md) signs in with an App Key, which an admin (or a user with **Can create own app keys**) creates for the
device ([App Keys](people.md#app-keys-and-permissions)). A sign-in
lasts 720 hours in this stack, and the person's device keys sleep when it has ended, until they sign in again in a browser.
Guests with an [invite
link](coop.md#start-a-room) need no account.

## Add another service

The certificate is for every name below the domain. Another container in the same `compose.yaml` takes a name and a block in
the `Caddyfile`:

```caddyfile
	@photos host photos.{$NAME}.duckdns.org
	handle @photos {
		reverse_proxy photos:8080
	}
```

## When it does not work

| What you see | Why |
|---|---|
| Nothing opens from outside | Port 443 is not forwarded, or the provider gives no public address (CGNAT). |
| It opens from outside and not at home | The router does not lead back in. Let your router's or a local DNS server answer both names with the computer's own address. |
| Caddy's log says `NXDOMAIN` or `KO` | The name or the token in `.env` is wrong. |
| `required variable` or an empty name at the start | `.env` is not in the folder of `compose.yaml`. |
| The sign-in says that the provider did not answer | VoidAuth is still starting, or Caddy has no certificate yet. |

What to back up: `config`, `voidauth` and `.env`.

## What was tested

`tools/proxy-check.py` starts these files with a made-up domain and certificate: the first admin sets a password by the link,
somebody invited chooses theirs and signs in, and a guest joins a room by an invite link. Caddy is built with the DuckDNS
module, and takes this `Caddyfile`.

With a real DuckDNS name, Caddy got the wildcard certificate from Let's Encrypt with no port forwarded, and the first
admin signed in over it. The duckdns container was left out of both.
