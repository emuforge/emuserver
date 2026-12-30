# Behind a reverse proxy

This page adds emuserver to a reverse proxy that runs already. [Sign in with an account](signin.md) then connects it to
the auth provider behind that proxy. For a new proxy with a domain, a certificate and user accounts, see [A stack with user
names and passwords](stack.md).

## What to add

1. Put emuserver in the proxy's Docker network. It needs no `ports` then.
2. Tell it its address, and the proxy's name:

   ```yaml
       environment:
         - EMUSERVER_PUBLIC_URL=https://games.example.com
         - EMUSERVER_TRUSTED_PROXIES=caddy
   ```

3. Send the site to `http://emuserver:8000`, as below for [Caddy](#caddy), [nginx](#nginx), [SWAG](#swag),
   [Traefik](#traefik), [Nginx Proxy Manager](#nginx-proxy-manager) or [any other](#any-other).

| Setting | What to write | What goes wrong without it |
|---|---|---|
| `EMUSERVER_PUBLIC_URL` | The address that people open, with `https://` | Keys and QR codes may name another address, and [a proxy that signs people in](signin.md#a-proxy-that-signs-people-in) is not believed. |
| `EMUSERVER_TRUSTED_PROXIES` | The proxy: its container's name, or its address | Everybody seems to come from the proxy, so that nobody who guesses keys is [banned](internet.md#bans), and the server does not know that you came over HTTPS. |

Name the proxy alone and not your whole network: what a trusted proxy says about a visitor is believed. From everybody
else it is not, whatever they send. Several are separated by commas. When a proxy passes requests on that is not in the
list, the server's log says its address.

**Do not publish port 8000.** It has no HTTPS, and is for the proxy in the same Docker network. You can publish 8443
beside the proxy for your own network (`ports: ["8443:8443"]`).

**Signing in** is emuserver's part: with the accounts of an [auth provider](signin.md), or with [keys](people.md). An
invite link is also in the proxy's access log, if you keep one.

**Bans need nothing in the proxy.** emuserver bans [who guesses keys](internet.md#bans) by the address that the proxy says,
which is why it has to know the proxy.

## Optional: WebTransport (UDP) behind a reverse proxy

Reverse proxies only forward TCP/HTTP and WebSockets. If you also want low-latency
[WebTransport](streaming.md#transports-websockets-webtransport-webrtc) (QUIC/HTTP/3 over UDP) while keeping your proxy
in front of HTTPS:

1. Add `EMUSERVER_WEBTRANSPORT_PORT=8443` (or another free UDP port) and publish `8443:8443/udp` directly on the
   `emuserver` service:

   ```yaml
       environment:
         - EMUSERVER_WEBTRANSPORT_PORT=8443
       ports:
         - 8443:8443/udp
   ```

2. Forward that UDP port (`8443/udp`) in your router to the Docker host.

Browsers and the native app still load the site, sign in, and fall back to WebSockets through your reverse proxy on TCP
443, while clients that pass the UDP smoke test open the QUIC media stream directly to `games.example.com:8443/udp`.
Clients on networks that block UDP stay on WebSockets through your proxy automatically.

## Your proxy

### Caddy

```caddyfile
# Caddyfile
games.example.com {
	reverse_proxy emuserver:8000
}
```

### nginx

`cert.pem`, with its chain, and `cert.key` are your certificate.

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

Save this as `nginx/proxy-confs/emuserver.subdomain.conf` in SWAG's `/config`. It answers at `emuserver.` and `games.` of
your domain.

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

Labels for emuserver. `websecure` and `letsencrypt` are the names of your entry point and your certificate resolver:

```yaml
# compose.yaml, at emuserver
    labels:
      - traefik.enable=true
      - traefik.http.routers.emuserver.rule=Host(`games.example.com`)
      - traefik.http.routers.emuserver.entrypoints=websecure
      - traefik.http.routers.emuserver.tls.certresolver=letsencrypt
      - traefik.http.services.emuserver.loadbalancer.server.port=8000
```

### Nginx Proxy Manager

Add a **Proxy Host**:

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

## Complete compose files

The proxy takes ports 80 and 443, which the router sends to it, and `games.example.com` leads to your home. Caddy gets
the certificate and renews it. Its `Caddyfile` is [above](#caddy).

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

With **nginx** in place of Caddy, set `EMUSERVER_TRUSTED_PROXIES=nginx`, and put the certificate in the folder `ssl`:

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

With **Traefik**, set `EMUSERVER_TRUSTED_PROXIES=traefik`:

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
| `too many wrong keys came from this address` | It is [banned](internet.md#bans) for an hour. |

How the server sees you is in **Settings → Server → Sign-in**, for an admin: the address you came from, whether the
proxy is trusted, and whether you came over HTTPS.
