# Install it and sign in

## What you need

- A computer that runs Docker or another container engine, x86-64 or arm64. The server itself has little to do: it
  lists games and sends files, and the emulators run where you play, unless you [stream](streaming.md) a game from it.
- For streaming, a GPU with a video encoder is best: Intel or AMD (VA-API) or NVIDIA (NVENC). Without one, the CPU
  encodes.
- Your own games in folders ([which names](games.md)).
- A folder for what it keeps: a few hundred megabytes for emulators and pictures, and your saves.

## Compose

```yaml
services:
  emuserver:
    image: ghcr.io/emuforge/emuserver:latest
    container_name: emuserver
    environment:
      - PUID=1000
      - PGID=1000
      - TZ=Etc/UTC
    volumes:
      - /path/to/emuserver/config:/config
      - /path/to/roms:/roms:ro
    ports:
      - 8443:8443
    restart: unless-stopped
```

## Docker run

```bash
docker run -d \
  --name=emuserver \
  -e PUID=1000 \
  -e PGID=1000 \
  -e TZ=Etc/UTC \
  -p 8443:8443 \
  -v /path/to/emuserver/config:/config \
  -v /path/to/roms:/roms:ro \
  --restart unless-stopped \
  ghcr.io/emuforge/emuserver:latest
```

`PUID` and `PGID` are the numbers of a user who can read your games: `id` says yours. `:ro` makes sure that nothing
in the container can write to them.

## The first sign-in

1. Open `https://yourhost:8443`. The server made its certificate itself, so the browser asks if you trust it.
2. Get the root key, which is the admin's:

   ```bash
   docker exec emuserver cat /config/root_key
   ```

3. Paste it into the page. Your games are listed at once, and get their names and emulators while you look.

Keep the root key for yourself. Other people and devices get [keys of their own](people.md). A browser stays signed
in for 30 days.

## What happens at the first start

- **Every game file is read once,** to find out what it is. A large library takes some minutes, and you can play
  meanwhile. The next start only reads what is new or changed.
- **The emulators come** for the consoles that you have games of, from emuforge's releases.
- **Pictures and texts do not come by themselves.** An admin asks for them in
  [Settings → Metadata](games.md#names-texts-and-pictures).

## A certificate of your own

Put it in place of the one in `/config/ssl`, as `cert.pem` (with its chain) and `cert.key`. It is used within a
minute, and after it is renewed too, without a restart.

HTTPS matters here. Browsers give a page gamepads, the clipboard and sound with little delay only over HTTPS. The
server's own certificate is enough for that once you accepted it.

With a certificate that the browser trusts, the page can also be installed as an app: **Install** in the address bar,
or **Add to Home Screen** on a phone.

## Behind a reverse proxy

A proxy that does not check the certificate can be given `https://emuserver:8443`. For another one, there is plain
HTTP on port 8000 inside of the container: put the proxy in the same Docker network, give it `http://emuserver:8000`,
and do not publish that port.

The proxy has to send:

- `X-Forwarded-Proto`, and `Host` or `X-Forwarded-Host`: new keys are made for that address. Or set
  `EMUSERVER_PUBLIC_URL`.
- `Range` as it came, and no limit on the time or size of answers: discs are read in parts.

It must not hold back what comes slowly: `/api/events` is a stream that stays open. emuserver can also be in a folder
of a site, such as `https://example.com/games/`.

For Caddy, nginx, SWAG, Traefik, Nginx Proxy Manager, OpenID Connect, and forward-auth proxies, see
[Behind a reverse proxy](reverse-proxy.md).

## Updates

```bash
docker compose pull emuserver && docker compose up -d emuserver
```

Everything that is yours is in `/config` and stays. The emulators are newer by themselves
([the emulators](cores.md)), so an update of the container is for the server and its page.

## A GPU for streaming

A [streamed](streaming.md) game runs and is encoded on the server. Give the container the GPU:

- **Intel and AMD:** add the render node, and a group that may open it (`getent group render` says its number).

  ```yaml
      devices:
        - /dev/dri:/dev/dri
      group_add:
        - "993"
  ```

- **NVIDIA:** the [NVIDIA Container Toolkit](https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/), and

  ```yaml
      runtime: nvidia
      environment:
        - NVIDIA_VISIBLE_DEVICES=all
        - NVIDIA_DRIVER_CAPABILITIES=all
  ```

With `docker run`, that is `--device /dev/dri:/dev/dri --group-add 993`, or `--runtime nvidia` with the same two
variables. A server with no GPU streams too, encoded on its CPU; a cheap VPS handles a 2D console at a modest size.

## What to back up

`/config`. It has the saves of everybody, the profiles and keys, your own names and pictures, and the settings. What
can be had again is in `web-cores`, `cores` and `pictures`. Stop the container first, or use a snapshot, as its
databases are written to while it runs.

## What can be set

| Variable | What it does |
|---|---|
| `PUID`, `PGID` | The user that emuserver runs as. |
| `TZ` | The time zone. |
| `EMUSERVER_PUBLIC_URL` | The address that keys and QR codes are for. Without it, it is the one that you opened. |
| `EMUSERVER_TRUSTED_PROXIES` | Comma-separated proxy addresses or CIDRs whose forwarded and sign-in headers are believed. |
| `EMUSERVER_ROOT_SIGN_IN` | `false`: refuse the root key (set in the environment only). |
| `EMUSERVER_OIDC_ISSUER`, `EMUSERVER_OIDC_CLIENT_ID`, `EMUSERVER_OIDC_CLIENT_SECRET`, `EMUSERVER_OIDC_SCOPES`, `EMUSERVER_OIDC_LABEL` | OpenID Connect provider settings (also editable via **Settings, Server, Sign-in**). |
| `EMUSERVER_USERNAME_CLAIM`, `EMUSERVER_GROUPS_CLAIM`, `EMUSERVER_ADMIN_GROUP` | Claims for login name, groups, and admin group (default `preferred_username`, `groups`, none). |
| `EMUSERVER_CREATE_USERS`, `EMUSERVER_HOLD_NEW_USERS`, `EMUSERVER_SIGN_IN_HOURS`, `EMUSERVER_AUTO_SIGN_IN` | Login provisioning, hold queue, max session hours (`12`), and `oidc` auto-redirect. |
| `EMUSERVER_PROXY_AUTH_USER_HEADER`, `EMUSERVER_PROXY_AUTH_GROUPS_HEADER`, `EMUSERVER_PROXY_AUTH_LOGOUT_URL`, `EMUSERVER_PROXY_AUTH_UNCHECKED` | Forward-auth proxy headers, logout URL, and env-only self-check override. See [reverse-proxy.md](reverse-proxy.md). |
| `EMUSERVER_CORE_DOWNLOADS` | `off`: no emulators are downloaded, and those in `/config/own-cores` are used. |
| `EMUSERVER_STREAM_CPU` | `true`: streams are encoded on the CPU even where there is a GPU. |

Each can be read from a file too: `FILE__EMUSERVER_PUBLIC_URL=/run/secrets/address`.
