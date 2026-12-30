# Behind CGNAT: Cloudflare Tunnel and Tailscale

Many home internet providers, mobile networks, and apartment buildings put you behind Carrier-Grade NAT (CGNAT) or
block incoming ports, so port forwarding does nothing. emuserver includes built-in support for **Cloudflare Tunnel**
(`cloudflared`) and **Tailscale** (`tailscaled` + `tailscale serve` / `tailscale funnel`) right inside the container.

Everything emuserver serves (the web interface, game streaming, controllers, saves, and co-op rooms) runs over
HTTPS and WebSockets on one port, so neither helper needs UDP port forwarding, extra reverse proxies, or manual TLS
certificates. (Opt-in [WebTransport](streaming.md#transports-websockets-webtransport-webrtc) uses direct UDP and does
not traverse HTTP tunnels; if you enable `EMUSERVER_WEBTRANSPORT=true` for LAN use alongside a tunnel, remote tunnel
clients fail the UDP smoke test quietly and stay on WebSockets.)

When either helper is enabled, the container automatically trusts loopback (`127.0.0.1,::1`) in
`EMUSERVER_TRUSTED_PROXIES` so HTTPS detection, QR/invite links, and wrong-key [bans](internet.md#bans) work out of the
box.

## Cloudflare Tunnel

Cloudflare Tunnel connects out from the container to Cloudflare's edge and gives you a public HTTPS domain with a
trusted certificate and no open router ports.

### Named tunnel (permanent domain, recommended)

1. In [Cloudflare Zero Trust](https://one.dash.cloudflare.com/), open **Networks -> Connectors** (or **Networks ->
   Tunnels** in older dashboard layouts) and create a **Cloudflared** tunnel.
2. On the connector install screen, copy the tunnel token: the long `eyJ...` value right after `--token` (not a
   Cloudflare API key).
3. Add a **Public Hostname** on that tunnel pointing your domain (for example `games.example.com`) to service type
   **HTTP** and URL **`127.0.0.1:8000`**.
4. Pass `CLOUDFLARED_TOKEN` and `EMUSERVER_PUBLIC_URL` to emuserver:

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
      - CLOUDFLARED_TOKEN=your-cloudflare-tunnel-token
    volumes:
      - /path/to/emuserver/config:/config
      - /path/to/roms:/roms:ro
    ports:
      - 8443:8443 # optional: keep LAN access alongside the tunnel
    restart: unless-stopped
```

The token can also be loaded from a Docker secret or file with `FILE__CLOUDFLARED_TOKEN=/run/secrets/cf_token`.

### Quick tunnel (temporary URL, no account)

For a quick test or one-off co-op session without setting up a domain, enable a temporary `trycloudflare.com` tunnel:

```yaml
    environment:
      - CLOUDFLARED_QUICK_TUNNEL=true
```

Check `docker logs emuserver` for the generated `https://...trycloudflare.com` address. The address changes whenever
the container restarts.

### Cloudflare notes

- Point the tunnel's origin to **`http://127.0.0.1:8000`** (emuserver's plain internal HTTP port inside the container),
  not port 8443.
- Do not put Cloudflare Access in front of emuserver if you want the native app or guest co-op invite links to connect
  directly; use emuserver's own [keys](people.md) or [accounts](signin.md).
- Cloudflare's free plan caps single HTTP request bodies at 100 MB (saves and savestates are well under that limit).

## Tailscale

Tailscale builds an encrypted WireGuard mesh across your devices with a real Let's Encrypt HTTPS certificate on your
`*.ts.net` address. By default the container runs Tailscale in **userspace networking mode**, so it works in standard
unprivileged Docker with **no `--cap-add=NET_ADMIN` and no `/dev/net/tun`**.

### Before you start

In the [Tailscale admin console](https://login.tailscale.com/admin):

1. Enable **MagicDNS** and **HTTPS Certificates** under **DNS**.
2. Create an auth key under **Settings -> Keys** (reusable or one-off; state is persisted in `/config/tailscale`).
3. If you want **public internet access** for co-op friends who do not use Tailscale, enable **Funnel** in your
   tailnet's ACL/node attributes.

### Private tailnet HTTPS (default)

Only devices signed into your tailnet can reach `https://emuserver.<your-tailnet>.ts.net`:

```yaml
services:
  emuserver:
    image: ghcr.io/emuforge/emuserver:latest
    container_name: emuserver
    environment:
      - PUID=1000
      - PGID=1000
      - TZ=Etc/UTC
      - TAILSCALE_AUTHKEY=tskey-auth-...
      - TAILSCALE_HOSTNAME=emuserver
    volumes:
      - /path/to/emuserver/config:/config
      - /path/to/roms:/roms:ro
    ports:
      - 8443:8443 # optional: keep LAN access alongside Tailscale
    restart: unless-stopped
```

The container starts `tailscaled`, runs `tailscale serve --bg --https=443 http://127.0.0.1:8000`, and logs the live
`https://emuserver.<your-tailnet>.ts.net` URL. Once registered, state stays in `/config/tailscale/tailscaled.state`, so
you can remove `TAILSCALE_AUTHKEY` after the first start if you prefer.

### Public internet HTTPS (Tailscale Funnel)

Set `TAILSCALE_FUNNEL=true` to expose your `*.ts.net` address to the public internet so friends without Tailscale can
open co-op invite links:

```yaml
    environment:
      - TAILSCALE_AUTHKEY=tskey-auth-...
      - TAILSCALE_HOSTNAME=emuserver
      - TAILSCALE_FUNNEL=true
```

Set `EMUSERVER_PUBLIC_URL=https://emuserver.<your-tailnet>.ts.net` if you also open emuserver over your LAN and want
invite links and QR codes to always use the Tailscale address.

## Environment variables

All variables below also support the `FILE__<NAME>=/path/to/secret` convention.

| Variable | Default | What it does |
|---|---|---|
| `CLOUDFLARED_TOKEN` | _(unset)_ | Starts a named Cloudflare Tunnel (`cloudflared tunnel run`). Passed via `TUNNEL_TOKEN` so it never appears in process listings. |
| `CLOUDFLARED_QUICK_TUNNEL` | `false` | Set `true` to start a temporary `trycloudflare.com` quick tunnel when `CLOUDFLARED_TOKEN` is unset. |
| `CLOUDFLARED_EXTRA_ARGS` | _(unset)_ | Extra flags appended to the `cloudflared` command (for example `--protocol http2`). |
| `TAILSCALE_AUTHKEY` | _(unset)_ | Auth key used to join your tailnet on first start. State persists in `/config/tailscale`. |
| `TAILSCALE_HOSTNAME` | `emuserver` | Node name on your tailnet (`https://<hostname>.<tailnet>.ts.net`). |
| `TAILSCALE_FUNNEL` | `false` | `false`: private tailnet HTTPS (`tailscale serve`). `true`: public internet HTTPS (`tailscale funnel`). |
| `TAILSCALE_ENABLED` | _(auto)_ | Set `false` to disable Tailscale even if `/config/tailscale/tailscaled.state` exists, or `true` to start `tailscaled` for interactive login (`docker exec emuserver tailscale --socket=/run/tailscale/tailscaled.sock up`). |
| `TAILSCALE_USERSPACE` | `true` | `true`: unprivileged userspace networking (no `/dev/net/tun` or `NET_ADMIN` needed). Set `false` with `--device=/dev/net/tun --cap-add=NET_ADMIN` to use a kernel `tailscale0` interface. |
| `TAILSCALE_EXTRA_ARGS` | _(unset)_ | Extra flags passed to `tailscale up` (for example `--advertise-tags=tag:server`). |
