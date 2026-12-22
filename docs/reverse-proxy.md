# Behind a reverse proxy

A reverse proxy takes `https://games.example.com` from the internet, holds the certificate that browsers trust, and
passes everything on to emuserver. With one, a friend opens a link and plays, with no warning and no VPN.

You need:

- **A name that leads to your home,** `games.example.com` here: a domain of yours, or a free one from a dynamic DNS
  service.
- **Ports 80 and 443** of your router sent on to the computer with the proxy. 80 is for getting the certificate, and
  443 is for everything else. The page, the game's picture and sound, the controllers and the webcams all go
  over 443, so nothing else is opened.

## The shortest way: Caddy

Put two files in an empty folder. Change the name in both, and the folder of your games.

```yaml
# compose.yaml
services:
  emuserver:
    image: ghcr.io/emuforge/emuserver:latest
    environment:
      - PUID=1000
      - PGID=1000
      - TZ=Etc/UTC
      - EMUSERVER_PUBLIC_URL=https://games.example.com
      - EMUSERVER_TRUSTED_PROXIES=caddy
    volumes:
      - ./config:/config
      - /path/to/roms:/roms:ro
    restart: unless-stopped

  caddy:
    image: caddy:2
    ports:
      - 80:80
      - 443:443
    volumes:
      - ./Caddyfile:/etc/caddy/Caddyfile:ro
      - ./caddy:/data
    restart: unless-stopped
```

```caddyfile
# Caddyfile
games.example.com {
	reverse_proxy emuserver:8000
}
```

Start it, and read the root key:

```bash
docker compose up -d
docker compose exec emuserver cat /config/root_key
```

Open `https://games.example.com`, paste the key, and you are in. Caddy gets the certificate by itself and renews it.

**Caddy signs nobody in here.** It brings HTTPS and passes everything on, and emuserver asks who somebody is. The root key
is yours, the admin's. For everybody else, choose one:

- **Keys:** make a profile for each person in the settings, and a key for each of their devices ([People and
  devices](people.md)). Nothing more to set up.
- **Accounts with passwords:** an account provider beside Caddy, such as Authelia
  ([the whole setup](signin.md#authelia-step-by-step)).
- **Only an invite link,** for a friend who joins one game ([below](#invite-a-friend)).

## The two settings

| Setting | What to write | What goes wrong without it |
|---|---|---|
| `EMUSERVER_PUBLIC_URL` | The address that people open, with `https://` | Keys and QR codes may name another address, and [a proxy that signs people in](signin.md#a-proxy-that-signs-people-in) is not believed. |
| `EMUSERVER_TRUSTED_PROXIES` | The proxy: its container's name, or its address | Everybody seems to come from the proxy, so that one stranger's wrong keys count for all, and the server does not know that you came over HTTPS. |

Name the proxy alone and not your whole network: what a trusted proxy says about a visitor is believed. From everybody
else it is not, whatever they send. Several are separated by commas. When a proxy passes requests on that is not in the
list, the server's log says its address.

**Do not publish port 8000.** It has no HTTPS, and is for the proxy in the same Docker network. You can publish 8443
beside the proxy for your own network (`ports: ["8443:8443"]`).

## Another proxy

Each of these takes the place of Caddy: use the compose file above, with the part here in place of `caddy`, and the
proxy's name in `EMUSERVER_TRUSTED_PROXIES`.

### nginx

Set `EMUSERVER_TRUSTED_PROXIES=nginx`, and put your certificate (`cert.pem` with its chain, and `cert.key`) in the
folder `ssl`.

```yaml
# compose.yaml, in place of caddy
  nginx:
    image: nginx:1.29-alpine
    ports:
      - 80:80
      - 443:443
    volumes:
      - ./games.conf:/etc/nginx/conf.d/default.conf:ro
      - ./ssl:/etc/nginx/ssl:ro
    restart: unless-stopped
```

```nginx
# games.conf
map $http_upgrade $connection_upgrade {
    default upgrade;
    ''      close;
}

server {
    listen 80;
    server_name games.example.com;
    return 301 https://$host$request_uri;
}

server {
    listen 443 ssl;
    server_name games.example.com;

    ssl_certificate     /etc/nginx/ssl/cert.pem;
    ssl_certificate_key /etc/nginx/ssl/cert.key;

    client_max_body_size 0;

    location / {
        resolver 127.0.0.11 valid=30s;
        set $emuserver http://emuserver:8000;
        proxy_pass $emuserver;
        proxy_http_version 1.1;
        proxy_set_header Host $http_host;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto $scheme;
        proxy_set_header X-Forwarded-Host $http_host;
        proxy_buffering off;
        proxy_request_buffering off;
    }
}
```

`127.0.0.11` is Docker's own name server: with it, nginx finds emuserver again after an update. Outside of Docker, leave
out the `resolver` and `set` lines, and write the address after `proxy_pass`.

### SWAG

Set `EMUSERVER_TRUSTED_PROXIES=swag`, and save this as `nginx/proxy-confs/emuserver.subdomain.conf` in SWAG's
`/config`. emuserver's container has to be in SWAG's network. It answers at `emuserver.` and `games.` of your domain.

```nginx
# emuserver.subdomain.conf
server {
    listen 443 ssl;
    listen [::]:443 ssl;

    server_name emuserver.* games.*;

    include /config/nginx/ssl.conf;

    client_max_body_size 0;

    #include /config/nginx/authelia-server.conf;

    location / {
        #include /config/nginx/authelia-location.conf;

        include /config/nginx/proxy.conf;
        include /config/nginx/resolver.conf;
        set $upstream_app emuserver;
        set $upstream_port 8000;
        set $upstream_proto http;
        proxy_pass $upstream_proto://$upstream_app:$upstream_port;

        proxy_buffering off;
        proxy_request_buffering off;
    }
}
```

### Traefik

Set `EMUSERVER_TRUSTED_PROXIES=traefik`, and give emuserver these labels:

```yaml
# compose.yaml, at emuserver
    labels:
      - traefik.enable=true
      - traefik.http.routers.emuserver.rule=Host(`games.example.com`)
      - traefik.http.routers.emuserver.entrypoints=websecure
      - traefik.http.routers.emuserver.tls.certresolver=letsencrypt
      - traefik.http.services.emuserver.loadbalancer.server.port=8000
```

```yaml
# compose.yaml, in place of caddy
  traefik:
    image: traefik:v3
    command:
      - --providers.docker=true
      - --providers.docker.exposedbydefault=false
      - --entrypoints.web.address=:80
      - --entrypoints.web.http.redirections.entrypoint.to=websecure
      - --entrypoints.websecure.address=:443
      - --certificatesresolvers.letsencrypt.acme.email=you@example.com
      - --certificatesresolvers.letsencrypt.acme.storage=/letsencrypt/acme.json
      - --certificatesresolvers.letsencrypt.acme.tlschallenge=true
    ports:
      - 80:80
      - 443:443
    volumes:
      - /var/run/docker.sock:/var/run/docker.sock:ro
      - ./letsencrypt:/letsencrypt
    restart: unless-stopped
```

### Nginx Proxy Manager

Set `EMUSERVER_TRUSTED_PROXIES` to the name of its container, and add a **Proxy Host**:

| Field | Value |
|---|---|
| Domain Names | `games.example.com` |
| Scheme | `http` |
| Forward Hostname / IP | `emuserver` |
| Forward Port | `8000` |
| Websockets Support | on |
| Block Common Exploits | off |
| SSL Certificate | your certificate, or **Request a new SSL Certificate** |
| Force SSL | on |

### Any other

The proxy has to:

- pass WebSockets on, and `Host`, `Range` and cookies as they came;
- set `X-Forwarded-For` and `X-Forwarded-Proto`, and `X-Forwarded-Host` where it changes `Host`;
- not hold back answers (no buffering), and have no limit on their size or on how long they take. A quiet connection
  is kept open by emuserver, which says something at least every 25 seconds;
- not ask for a password of its own in front of emuserver, which would keep out [the app and your
  guests](signin.md#what-a-guarded-site-turns-away).

A proxy that can only speak HTTPS to what is behind it takes `https://emuserver:8443`, with its check of the
certificate switched off.

## Invite a friend

A friend needs no account, no app and no VPN to play with you: the server streams the game to their browser.

1. **Check that your server is reached from outside.** Open `https://games.example.com` on a phone with its Wi-Fi
   off.
2. Pick a game, and press **Co-op**.
3. In the room's bar, turn the invite card over, and copy the **Player Invite Link**, or the **Viewer Invite Link** for
   somebody who only watches. Send it.
4. **What your friend sees:** the link opens the room in their browser. They choose a name, and are in the game, with
   their own gamepad or keyboard. You give them a controller from the bar.
5. The link opens that one room and nothing else: not your library, your saves or another room. It ends with the room.

[Playing together](coop.md) has the rest: the bar, webcams and voices, and who may do what.

What it takes on your side is upload: about the stream's bitrate for each guest ([streaming](streaming.md)).

**Whoever has a link can use it** while the room is open, so send it as you would a key. It is also in the proxy's access
log, if you keep one.

A friend who comes often can have [a profile and a key](people.md) of their own, or [an account](signin.md). They
then have their own saves, and see the rooms that are open.

**When it does not open from outside:** some internet providers give no address of your own (CGNAT), and forwarded ports
do nothing then. Ask the provider for a public address, or put emuserver on a rented server.

## What was tested

`tools/proxy-check.py` takes the files out of this page and [the next](signin.md), and starts them in Docker with a
made-up certificate. Then it does what people do: it signs in, starts a co-op room, lets a guest in by the link in a
second browser, and looks that both still have the picture after a quiet minute. It reads a part of a file and sends a
large save, and it tries made-up headers and a request from another site, which have to be refused.

| Proxy | Version |
|---|---|
| Caddy | 2.11.9 |
| nginx | 1.29.8 |
| SWAG | 5.12.1, with its own nginx files. Getting its certificate was left out. |
| Traefik | 3.8.3. Getting its certificate was left out. |
| Nginx Proxy Manager | 2.17.1, with a certificate of one's own |

## When it does not work

| What you see | Why |
|---|---|
| `502 Bad Gateway` | The proxy does not reach emuserver: they are not in the same Docker network, or it is not `http` and port 8000. |
| The page loads, and a game does not start or ends at once | WebSockets are not passed on. |
| `a page of another site asked for this` | The proxy changes `Host`, and says no `X-Forwarded-Host`. Set `EMUSERVER_PUBLIC_URL` to the address in the browser. |
| QR codes and links say `http://` | `EMUSERVER_PUBLIC_URL` is not set, and the proxy is not in `EMUSERVER_TRUSTED_PROXIES` or sends no `X-Forwarded-Proto`. The log names a proxy that is not in the list. |
| `Too many wrong keys. Wait a minute.` | Five wrong root keys came from your address within a minute. |

How the server sees you is in **Settings → Server → Sign-in**, for an admin: the address you came from, whether the
proxy is trusted, and whether you came over HTTPS.
