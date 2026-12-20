# Install it and sign in

emuserver is a container for x86-64 and arm64. Choose a folder for what it keeps, and name the folder that
your games are in. It only reads the games.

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

`PUID` and `PGID` are the numbers of a user who can read your games: `id` says yours.

## The first sign-in

1. Open `https://yourhost:8443`. The server made its certificate itself, so the browser asks if you trust it.
2. Get the root key, which is the admin's:

   ```bash
   docker exec emuserver cat /config/root_key
   ```

3. Paste it into the page. Your games are there, and get their names while you look.

Keep the root key for yourself. Other people and devices get [keys of their own](people.md).

## A certificate of your own

Put it in place of the one in `/config/ssl`, as `cert.pem` (with its chain) and `cert.key`. It is used within
a minute, and after it is renewed too.

With a certificate that the browser trusts, the page can be installed as an app: **Install** in the address
bar, or **Add to Home Screen** on a phone.

## Behind a reverse proxy

A proxy that does not check the certificate can be given `https://emuserver:8443`. For another one, there is
plain HTTP on port 8000 inside of the container: put the proxy in the same Docker network, give it
`http://emuserver:8000`, and do not publish that port. The proxy has to send `X-Forwarded-Proto` and `Host` (or
`X-Forwarded-Host`). emuserver can also be in a folder of a site.

## Updates

```bash
docker compose pull emuserver && docker compose up -d emuserver
```

Everything that is yours is in `/config` and stays. The emulators are newer by themselves
([the emulators](cores.md)).

## What can be set

| Variable | What it does |
|---|---|
| `PUID`, `PGID` | The user that emuserver runs as. |
| `TZ` | The time zone. |
| `EMUSERVER_PUBLIC_URL` | The address that keys and QR codes are for. Without it, it is the one that you opened. |
| `EMUSERVER_CORE_DOWNLOADS` | `off`: no emulators are downloaded, and those in `/config/own-cores` are used. |
