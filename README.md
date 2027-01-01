<p align="center">
  <img src="assets/logo/emuserver-text.svg" alt="emuserver" width="420">
</p>

[![GitHub Release](https://img.shields.io/github/release/emuforge/emuserver.svg?color=94398d&labelColor=555555&logoColor=ffffff&style=for-the-badge&logo=github)](https://github.com/emuforge/emuserver/releases)
[![GitHub Package Repository](https://img.shields.io/static/v1.svg?color=94398d&labelColor=555555&logoColor=ffffff&style=for-the-badge&label=emuforge&message=GitHub%20Package&logo=github)](https://github.com/emuforge/emuserver/pkgs/container/emuserver)

emuserver is a home for your own game library. It shows your games with their pictures and facts in
any browser, plays them there, and keeps your saves and savestates for every device. The
[emuforge](https://github.com/emuforge/frontend) app pairs with it, and plays the same library with
its native cores. Discs are read as they are needed, and not downloaded first.

It comes with no games, and its emulators need no BIOS. Its interface is available in 16 languages
and includes an in-app documentation viewer (**Settings -> Docs**).

## Supported Architectures

Pulling `ghcr.io/emuforge/emuserver:latest` gets the right image for your machine. These are the tags:

| Architecture | Available | Tag |
| :----: | :----: | ---- |
| x86-64 | ✅ | amd64-\<version tag\> |
| arm64 | ✅ | arm64v8-\<version tag\> |

## Version Tags

| Tag | Available | Description |
| :----: | :----: | ---- |
| latest | ✅ | The last stable release |
| \<0.0.0\> | ✅ | That release |
| dev | ✅ | The last commit of `main` |
| \<commit\> | ✅ | That commit of `main`, by the first seven characters of its name |

## Application Setup

The application can be accessed at:

* https://yourhost:8443/

It makes its own certificate when it first starts, so your browser asks if you trust it.

**The first sign-in** takes the server key, which is in `/config/root_key`. The log never has it:

```bash
docker exec emuserver cat /config/root_key
```

**Other people and devices** get their own: create a profile for each person in **Settings -> Server ->
Profiles** to mint their primary **Profile Key** (QR code, browser link, and pairing text), and issue
scoped **App Keys** (roles `admin`, `user`, or `kids`, per-system limits, and optional local-only saves)
for individual devices ([how](docs/people.md)). In the app, scan the QR code or copy the pairing text
and choose **Settings -> Server -> Pair Server**. The app shows the server's certificate and asks if
you accept it.

### Games

`/roms` has a folder for each of the 26 supported systems, with the names that other front ends use too:
`nes`, `snes`, `genesis` or `megadrive`, `segacd`, `psx`, `ps2`, `dc`, `gc`, `xbox`, `nx2`, `n64`,
`gba`, `neogeo`, `arcade` and
[many more](https://github.com/emuforge/frontend/blob/main/docs/library.md). A disc can have a folder
of its own in there. The games are only read, and `:ro` makes sure of it.

### Streaming games from the server

22 of emuforge's 26 emulators run locally in the browser as WebAssembly (including GPU-accelerated N64
and Dreamcast on browsers with a hardware GPU). **Stream** runs any game on the server and sends its
picture and sound: used by default for the 4 native-only 3D consoles (Xbox, PlayStation 2, GameCube,
and Switch 2), and available for heavier 3D cores (such as N64 and Dreamcast) on phones or devices
without a hardware GPU. It is [Selkies](https://selkies.io/), built in: the server's GPU draws and
encodes each frame without a copy, and every stream setting follows your screen by itself
([how](docs/streaming.md)).

#### GPU acceleration

A GPU is optional; without one, streams are encoded on the CPU. When a GPU is mounted into the container, it is
detected and configured automatically for zero-copy rendering and hardware encoding (set `-e EMUSERVER_STREAM_CPU=true`
to force CPU encoding).

**Intel / AMD (open-source drivers), one flag is all it takes:**

```bash
docker run -d \
  --name=emuserver \
  -e PUID=1000 \
  -e PGID=1000 \
  -e TZ=Etc/UTC \
  -p 8443:8443 \
  -v /path/to/emuserver/config:/config \
  -v /path/to/roms:/roms:ro \
  --device /dev/dri \
  --restart unless-stopped \
  ghcr.io/emuforge/emuserver:latest
```

**NVIDIA (proprietary drivers):**

Requires host driver **580 or newer** installed from the `.run` file downloaded directly from NVIDIA (distribution-packaged
drivers frequently cause issues). On **595.80 and newer**, no kernel parameters or dummy plug are needed; ensure
`/dev/nvidia-modeset` exists on the host (`sudo nvidia-modprobe --modeset` if needed) and bind-mount it alongside the
GPU. On **580 to 594**, you may also need kernel parameters (`nvidia-drm.modeset=1 nvidia_drm.fbdev=1`) and a dummy plug
on headless hosts. `--device /dev/nvidia-modeset` is required for proper Vulkan support:

```bash
docker run -d \
  --name=emuserver \
  -e PUID=1000 \
  -e PGID=1000 \
  -e TZ=Etc/UTC \
  -p 8443:8443 \
  -v /path/to/emuserver/config:/config \
  -v /path/to/roms:/roms:ro \
  --runtime nvidia \
  --gpus all \
  --device /dev/nvidia-modeset \
  --restart unless-stopped \
  ghcr.io/emuforge/emuserver:latest
```

Compose examples, multi-GPU selection (`DRI_NODE`), and driver version notes are in
[A GPU for streaming](docs/install.md#a-gpu-for-streaming) (and in the upstream
[Selkies GPU Acceleration](https://docs.linuxserver.io/selkies/user-guide/gpu/) guide).

#### Optional: WebTransport (low-latency UDP streaming)

By default, streaming and Co-op run over **WebSockets** (TCP port `8443`), which works everywhere including behind HTTP
reverse proxies and CGNAT tunnels.

If your network allows UDP, you can opt in to **WebTransport** (QUIC / HTTP/3 over UDP with Reed-Solomon FEC video
datagrams and unreliable Opus audio datagrams) for lower latency and smoother play over Wi-Fi or the internet:

* **Direct connection:** set `-e EMUSERVER_WEBTRANSPORT=true` and publish `-p 8443:8443/udp` alongside `8443:8443` (and
  forward `8443/udp` in your router for remote play).
* **Behind a reverse proxy:** set `-e EMUSERVER_WEBTRANSPORT_PORT=8443` (or another UDP port), publish that UDP port
  directly on the `emuserver` container (`8443:8443/udp`), and forward it in your router. Browsers and the app continue
  to load HTTPS through your proxy while media streams directly over UDP.

Both browsers and the native app run an automatic UDP smoke test before showing **Transport** (`WebSockets` /
`WebTransport`) in **Menu -> Streaming**, switch live without restarting the game, and mix WebTransport and WebSocket
players off the same single encode in Co-op rooms (with a `WebSockets` / `WS` badge on anyone using TCP fallback).
Clients without WebTransport support (such as Safari/iOS) or behind UDP-blocking firewalls stay on WebSockets
automatically ([details](docs/streaming.md#transports-websockets-webtransport-webrtc)).

### Playing together

**Co-op** starts a streamed game in a room for up to four players, and more who watch: in browsers, in the app, or by
an invite link that needs neither an account nor the app. The room has webcams, voices and a chat, and the host hands
out the controllers and changes the game while everybody stays ([how](docs/coop.md)). For friends outside your home,
forward port 8443 ([how](docs/internet.md)).

### Users

| Setup | Users sign in with |
|---|---|
| emuserver alone | A key for each device, made by the admin ([how](docs/people.md)) |
| Behind your reverse proxy, with your auth provider | Their accounts there, over OpenID Connect or forward-auth ([proxy](docs/reverse-proxy.md), [provider](docs/signin.md)) |
| A new stack with Caddy, VoidAuth and a free DuckDNS domain | A user name and a password ([how](docs/stack.md)) |

### On the internet

Forward port 8443, or your reverse proxy's port. An address that guesses keys is banned for an hour ([how](docs/internet.md)).

### Your own certificate

Put it in place of the one in `/config/ssl`, as `cert.pem` (with its chain) and `cert.key`. It is used
within a minute, and after it is renewed too.

### Install it as an app

The page can be installed from the browser's menu (**Install**, or **Add to Home Screen**), and then
has its own window and icon. Chrome and Edge offer that only where they trust the certificate, so it
takes one of your own or a reverse proxy with one.

### Reverse proxies

A proxy that does not check the certificate can be given `https://emuserver:8443`.

For one that does, or that does the sign-in, there is plain HTTP on port 8000 inside of the container:
put the proxy in the same Docker network, give it `http://emuserver:8000`, and do not publish that
port. It has to send `X-Forwarded-Proto` and `Host` (or `X-Forwarded-Host`), as that is the address
that new keys are for. `EMUSERVER_PUBLIC_URL` sets it by hand.

## Usage

To help you get started creating a container from this image you can either use docker-compose or the
docker cli.

> [!NOTE]
> Unless a parameter is flagged as 'optional', it is *mandatory* and a value must be provided.

### docker-compose (recommended, [click here for more info](https://docs.linuxserver.io/general/docker-compose))

```yaml
---
services:
  emuserver:
    image: ghcr.io/emuforge/emuserver:latest
    container_name: emuserver
    environment:
      - PUID=1000
      - PGID=1000
      - TZ=Etc/UTC
      # - EMUSERVER_WEBTRANSPORT=true # optional: enable QUIC/HTTP/3 UDP streaming
    volumes:
      - /path/to/emuserver/config:/config
      - /path/to/roms:/roms:ro
    ports:
      - 8443:8443
      # - 8443:8443/udp # optional: publish UDP port when EMUSERVER_WEBTRANSPORT=true
    restart: unless-stopped
```

### docker cli ([click here for more info](https://docs.docker.com/engine/reference/commandline/cli/))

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

To enable opt-in **WebTransport (UDP)** with `docker run`, add `-e EMUSERVER_WEBTRANSPORT=true` and
`-p 8443:8443/udp`:

```bash
docker run -d \
  --name=emuserver \
  -e PUID=1000 \
  -e PGID=1000 \
  -e TZ=Etc/UTC \
  -e EMUSERVER_WEBTRANSPORT=true \
  -p 8443:8443/tcp \
  -p 8443:8443/udp \
  -v /path/to/emuserver/config:/config \
  -v /path/to/roms:/roms:ro \
  --restart unless-stopped \
  ghcr.io/emuforge/emuserver:latest
```

If you run emuserver behind a reverse proxy on TCP port 443 and also want WebTransport, set
`-e EMUSERVER_WEBTRANSPORT_PORT=8443` and publish `-p 8443:8443/udp` directly on the `emuserver` container
([install guide](docs/install.md#webtransport-optional-low-latency-udp-streaming),
[reverse proxies](docs/reverse-proxy.md#optional-webtransport-udp-behind-a-reverse-proxy)).

## Parameters

Containers are configured using parameters passed at runtime (such as those above). These parameters
are separated by a colon and indicate `<external>:<internal>` respectively. For example, `-p 8080:80`
would expose port `80` from inside the container to be accessible from the host's IP on port `8080`
outside the container.

| Parameter | Function |
| :----: | --- |
| `-p 8443:8443` | The web interface and the app's connection, over HTTPS (TCP). |
| `-p 8443:8443/udp` | Optional: QUIC/HTTP/3 UDP port for WebTransport streaming when `EMUSERVER_WEBTRANSPORT=true` (or match `EMUSERVER_WEBTRANSPORT_PORT`). |
| `-e PUID=1000` | for UserID - see below for explanation |
| `-e PGID=1000` | for GroupID - see below for explanation |
| `-e TZ=Etc/UTC` | specify a timezone to use, see this [list](https://en.wikipedia.org/wiki/List_of_tz_database_time_zones#List). |
| `-e EMUSERVER_PUBLIC_URL=` | Optional: the address that keys and QR codes are for, such as `https://games.example.com`. Without it, it is the one that you opened. |
| `-e EMUSERVER_CORE_DOWNLOADS=` | Optional: `off`, and the emulators are not downloaded from emuforge. Browser and native cores in `/config/own-cores` are used then. |
| `-e EMUSERVER_STREAM_CPU=` | Optional: `true` forces CPU video encoding for streams even when a GPU is mounted. |
| `-e EMUSERVER_WEBTRANSPORT=` | Optional: `true` enables opt-in QUIC/HTTP/3 WebTransport UDP streaming on the HTTPS port (`8443/udp` by default). |
| `-e EMUSERVER_WEBTRANSPORT_PORT=` | Optional: enables WebTransport on a dedicated UDP port (for example `8443`) and advertises that port to clients, allowing WebTransport behind a TCP reverse proxy. |
| `-v /config` | Everything that emuserver keeps: settings, people, saves, pictures, its certificate and the emulators that it downloaded. |
| `-v /roms:ro` | Your games, a folder for each system. They are only read. |

Additional options for multi-GPU selection (`DRI_NODE`), CGNAT breakout (`CLOUDFLARED_*`,
`TAILSCALE_*`), reverse proxies (`EMUSERVER_TRUSTED_PROXIES`), and external sign-in (`EMUSERVER_OIDC_*`,
`EMUSERVER_PROXY_AUTH_*`) are listed in [the install guide](docs/install.md#what-can-be-set).

## Environment variables from files (Docker secrets)

You can set any environment variable from a file by using a special prepend `FILE__`.

As an example:

```bash
-e FILE__MYVAR=/run/secrets/mysecretvariable
```

Will set the environment variable `MYVAR` based on the contents of the `/run/secrets/mysecretvariable`
file.

## User / Group Identifiers

When using volumes (`-v` flags), permissions issues can arise between the host OS and the container, we
avoid this issue by allowing you to specify the user `PUID` and group `PGID`.

Ensure any volume directories on the host are owned by the same user you specify and any permissions
issues will vanish like magic. That user has to be able to read your games.

To find yours use `id your_user`:

```text
uid=1000(your_user) gid=1000(your_user) groups=1000(your_user)
```

## Support Info

* Shell access whilst the container is running:

    ```bash
    docker exec -it emuserver /bin/bash
    ```

* To monitor the logs of the container in realtime:

    ```bash
    docker logs -f emuserver
    ```

* Container version number:

    ```bash
    docker inspect -f '{{ index .Config.Labels "build_version" }}' emuserver
    ```

## Updating Info

Your saves and settings are in `/config`, and stay there when the container is replaced.

### Via Docker Compose

```bash
docker-compose pull emuserver
docker-compose up -d emuserver
docker image prune
```

### Via Docker Run

```bash
docker pull ghcr.io/emuforge/emuserver:latest
docker stop emuserver
docker rm emuserver
```

Recreate it with the same docker run parameters as above, and remove the old image with
`docker image prune`.

## Building locally

[docs/development.md](docs/development.md) says how to build the program, the page and the image, and
how to test them. [docs/architecture.md](docs/architecture.md) says how it works, and
[docs/releases.md](docs/releases.md) what is new.

emuserver is under the [MPL-2.0](COPYING). Its container is based on an image of
[LinuxServer.io](https://linuxserver.io), and its streaming is [Selkies](https://selkies.io/).
[ATTRIBUTION.md](ATTRIBUTION.md) names what it is built from.
