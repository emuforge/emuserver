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
2. Get the server key (stored in `/config/root_key`), which is the admin's:

   ```bash
   docker exec emuserver cat /config/root_key
   ```

3. Paste it into the page. Your games are listed at once, and get their names and emulators while you look.

Keep the server key for yourself. Other people and devices get [profiles and keys of their own](people.md). A browser
stays signed in for 30 days.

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

## Users and access from outside

The root key is enough to try the server and to change its settings. What comes next depends on who uses it:

| Setup | Users sign in with | Guide |
|---|---|---|
| emuserver alone | A key for each device, made by the admin | [People and devices](people.md) |
| Behind CGNAT (no port forwarding) | Built-in Cloudflare Tunnel or Tailscale with keys or accounts | [Behind CGNAT](tunnels.md) |
| Behind your reverse proxy, with your auth provider | Their accounts there | [Behind a reverse proxy](reverse-proxy.md), then [Sign in with an account](signin.md) |
| A new stack with Caddy, VoidAuth and a free DuckDNS domain | A user name and a password | [A stack with user names and passwords](stack.md) |

Port 8443 can be forwarded to the internet in the first setup ([On the internet](internet.md)). In the others, it is the
proxy's port.

## Updates

```bash
docker compose pull emuserver && docker compose up -d emuserver
```

Everything that is yours is in `/config` and stays. The emulators are newer by themselves
([the emulators](cores.md)), so an update of the container is for the server and its page.

## A GPU for streaming

A [streamed](streaming.md) game runs and is encoded on the server. A GPU is optional: a server with no GPU encodes on
its CPU (a cheap VPS handles a 2D console at a modest size). When a GPU is mounted into the container, it is detected
automatically for zero-copy rendering and hardware encoding, and `init-video` configures device permissions for `abc`
at startup. Set `EMUSERVER_STREAM_CPU=true` to force CPU encoding even when a GPU is mounted.

### Intel and AMD (open-source drivers)

One flag is all it takes; you do not need `--group-add` or `group_add`:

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

Compose:

```yaml
services:
  emuserver:
    image: ghcr.io/emuforge/emuserver:latest
    container_name: emuserver
    environment:
      - PUID=1000
      - PGID=1000
      - TZ=Etc/UTC
    devices:
      - /dev/dri:/dev/dri
    volumes:
      - /path/to/emuserver/config:/config
      - /path/to/roms:/roms:ro
    ports:
      - 8443:8443
    restart: unless-stopped
```

On multi-GPU hosts, list `/dev/dri` on the host and set `DRI_NODE=/dev/dri/renderD129` (for example) to select the
encoding render node. On older Intel GPUs (10th gen and lower), `init-video` detects and sets
`LIBVA_DRIVER_NAME=i965` automatically unless you pin it yourself.

### NVIDIA (proprietary drivers)

Install the [NVIDIA Container Toolkit](https://docs.nvidia.com/datacenter/cloud-native/container-toolkit/) on the host:

```bash
sudo nvidia-ctk runtime configure --runtime=docker
sudo systemctl restart docker
```

Host driver **580 or newer** is required. Install it from the `.run` file downloaded directly from NVIDIA
(distribution-packaged drivers frequently cause problems; on Unraid, use the production branch of the NVIDIA Driver
Plugin).

- **Driver 595.80 and newer (recommended):** no kernel parameters and no dummy plug are needed. The only host
  requirement is that `/dev/nvidia-modeset` exists; on some systems you may need to run this once (or at boot) to
  activate the device:

  ```bash
  sudo nvidia-modprobe --modeset
  ```

  Then force bind-mount `/dev/nvidia-modeset` alongside the GPU as shown below.

- **Driver 580 to 594:** works, with host preparation:
  - **Kernel parameters:** add `nvidia-drm.modeset=1 nvidia_drm.fbdev=1` to the host bootloader. On GRUB systems, add
    them to `GRUB_CMDLINE_LINUX_DEFAULT` in `/etc/default/grub`, then run `sudo update-grub` and reboot. On Unraid,
    add them to the `append` line in `/boot/syslinux/syslinux.cfg`.
  - **Dummy plug:** on truly headless hosts, a physical dummy plug may be needed so DRM initializes properly.
  - Still force bind-mount `/dev/nvidia-modeset` alongside the GPU as shown below.

Always pass `--device /dev/nvidia-modeset` (or bind-mount `/dev/nvidia-modeset:/dev/nvidia-modeset` in Compose); it is
required for proper Vulkan support. `NVIDIA_DRIVER_CAPABILITIES=all` is already set inside the image.

Docker run:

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

Compose:

```yaml
services:
  emuserver:
    image: ghcr.io/emuforge/emuserver:latest
    container_name: emuserver
    runtime: nvidia
    environment:
      - PUID=1000
      - PGID=1000
      - TZ=Etc/UTC
    devices:
      - /dev/nvidia-modeset:/dev/nvidia-modeset
    deploy:
      resources:
        reservations:
          devices:
            - driver: nvidia
              count: all
              capabilities: [compute, video, graphics, utility]
    volumes:
      - /path/to/emuserver/config:/config
      - /path/to/roms:/roms:ro
    ports:
      - 8443:8443
    restart: unless-stopped
```

For deeper host troubleshooting and Unraid notes, see the upstream
[Selkies GPU Acceleration](https://docs.linuxserver.io/selkies/user-guide/gpu/) guide.

## WebTransport (optional, low-latency UDP streaming)

By default, every stream and co-op room runs over **WebSockets** on TCP port 8443. If you want lower latency and
packet-loss resilience over Wi-Fi or the internet, opt in to **WebTransport** (QUIC / HTTP/3 over UDP with Reed-Solomon
FEC video datagrams and unreliable Opus audio datagrams).

### Direct connection (same port `8443`)

Enable `EMUSERVER_WEBTRANSPORT=true` and publish `8443/udp` alongside `8443/tcp`:

```yaml
services:
  emuserver:
    image: ghcr.io/emuforge/emuserver:latest
    container_name: emuserver
    environment:
      - PUID=1000
      - PGID=1000
      - TZ=Etc/UTC
      - EMUSERVER_WEBTRANSPORT=true
    volumes:
      - /path/to/emuserver/config:/config
      - /path/to/roms:/roms:ro
    ports:
      - 8443:8443/tcp
      - 8443:8443/udp
    restart: unless-stopped
```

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

For remote play, forward both TCP and UDP port `8443` in your router (or forward `443/tcp` and `443/udp` to `8443` on
the host).

### Behind a reverse proxy (dedicated UDP port)

HTTP reverse proxies (Caddy, nginx, SWAG, Traefik, Nginx Proxy Manager) only proxy TCP/HTTP and WebSockets. To offer
WebTransport alongside a reverse proxy, set `EMUSERVER_WEBTRANSPORT_PORT` (for example `8443`), publish that UDP port
directly on `emuserver`, and forward it in your router:

```yaml
services:
  emuserver:
    image: ghcr.io/emuforge/emuserver:latest
    container_name: emuserver
    environment:
      - PUID=1000
      - PGID=1000
      - TZ=Etc/UTC
      - EMUSERVER_PUBLIC_URL=https://games.example.com
      - EMUSERVER_TRUSTED_PROXIES=caddy
      - EMUSERVER_WEBTRANSPORT_PORT=8443
    ports:
      - 8443:8443/udp
    volumes:
      - /path/to/emuserver/config:/config
      - /path/to/roms:/roms:ro
    restart: unless-stopped
```

Setting `EMUSERVER_WEBTRANSPORT_PORT` enables WebTransport automatically and tells clients to open QUIC/UDP directly to
`games.example.com:8443` while keeping the web interface, sign-in, and WebSocket fallback behind your proxy on TCP 443.

### How clients use it

- **Automatic UDP smoke test:** When a browser or the native app connects to a WebTransport-enabled server, it tests
  real QUIC/UDP datagram round-trips (`POST /api/webtransport/probe`) before showing the **Transport** (`WebSockets` /
  `WebTransport`) setting in **Menu -> Streaming**.
- **Safe fallback:** Browsers without WebTransport (such as Safari/iOS), networks blocking UDP, or CGNAT tunnels
  (Cloudflare Tunnel / Tailscale Serve) fail the probe quietly, keep the setting hidden, and stay on WebSockets.
- **No CA certificate required for QUIC:** `emuserver` rotates an ephemeral 13-day ECDSA certificate pinned by SHA-256
  hash (`serverCertificateHashes`), so WebTransport works even when your HTTPS endpoint uses a self-signed certificate.
- **Single-encode Co-op:** WebTransport and WebSocket participants share the same room and the same single encode.
  Anyone on TCP fallback is tagged `WebSockets` (`WS`) on their tile and in the People list.

See [How games stream from the server](streaming.md#transports-websockets-webtransport-webrtc) for protocol details.

## What to back up

`/config`. It has the saves of everybody, the profiles and keys, your own names and pictures, and the settings. What
can be had again is in `web-cores`, `cores`, `cache`, `docs_cache` and `pictures`. Stop the container first, or use a
snapshot, as its databases are written to while it runs.

## What can be set

| Variable | What it does |
|---|---|
| `PUID`, `PGID` | The user that emuserver runs as. |
| `TZ` | The time zone. |
| `EMUSERVER_PUBLIC_URL` | The address that people open, for keys, QR codes and links. Without it, it is the one that you opened. |
| `EMUSERVER_TRUSTED_PROXIES` | The [reverse proxy](reverse-proxy.md#what-to-add) in front of it, by name or address. |
| `EMUSERVER_BAN_SECONDS` | How long an address that guesses keys is [banned](internet.md#bans): an hour, without it. |
| `EMUSERVER_CORE_DOWNLOADS` | `off`: no emulators are downloaded, and browser/native cores in `/config/own-cores` are used. |
| `EMUSERVER_STREAM_CPU` | `true`: streams are encoded on the CPU even where there is a GPU. |
| `DRI_NODE` | Optional: DRM render node (for example `/dev/dri/renderD129`) used for hardware video encoding on multi-GPU hosts. |
| `EMUSERVER_WEBTRANSPORT` | `true`: enables the opt-in QUIC/HTTP/3 WebTransport UDP streaming listener (publish `8443:8443/udp`). |
| `EMUSERVER_WEBTRANSPORT_PORT` | Optional explicit UDP port for WebTransport (enables WebTransport and advertises this port to clients). |
| `CLOUDFLARED_TOKEN`, `CLOUDFLARED_QUICK_TUNNEL` | Built-in [Cloudflare Tunnel](tunnels.md#cloudflare-tunnel) for CGNAT breakout. |
| `TAILSCALE_AUTHKEY`, `TAILSCALE_HOSTNAME`, `TAILSCALE_FUNNEL` | Built-in [Tailscale](tunnels.md#tailscale) HTTPS Serve / Funnel for CGNAT breakout. |

Those for signing in are in [Sign in with an account](signin.md#every-setting). Each can be read from a file too:
`FILE__EMUSERVER_PUBLIC_URL=/run/secrets/address`.
