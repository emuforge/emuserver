# On the internet

emuserver listens for HTTPS on port 8443, and everything goes over it: the page, the game's picture and sound, the
controllers, the webcams and the app.

1. Forward TCP port 8443 of your router to port 8443 of the computer with emuserver. For an address without a port at
   its end, forward 443 to 8443.
   - If you also enabled opt-in [WebTransport](streaming.md#transports-websockets-webtransport-webrtc)
     (`EMUSERVER_WEBTRANSPORT=true`), forward UDP port 8443 alongside TCP (or forward UDP 443 to 8443 if you mapped
     443 to 8443). If you set `EMUSERVER_WEBTRANSPORT_PORT=<port>`, forward that UDP port instead. Without UDP
     forwarding, remote clients stay on WebSockets automatically.
2. Open `https://ADDRESS:8443` on a phone with its Wi-Fi off. `ADDRESS` is your home's address on the internet, or a name
   that leads to it.

With a reverse proxy, forward the proxy's port in place of this one ([Behind a reverse proxy](reverse-proxy.md)). Port 8000
has no HTTPS, and is for the proxy alone.

## Access

- The root key and the device keys are 192 random bits, made by the server.
- Without a sign-in, the server answers with the sign-in page. An invite link opens one room.
- An address that sends five wrong root keys within a minute waits for the rest of that minute. One that sends ten
  different wrong keys within an hour is [banned](#bans).
- The folder of games is read only (`:ro`).

## Bans

A banned address gets a refusal for every request, for an hour. `EMUSERVER_BAN_SECONDS` sets another time, and `0` bans
nobody.

- **Only addresses on the internet** are banned, and none of your home's network.
- **Who is signed in goes on,** also from a banned address, as everybody in a home has the same one on the internet.
- **The same wrong key again and again counts once.** So does an app that was paired with another server.
- **It needs the visitor's own address.** Docker Desktop and rootless Docker may give every visitor Docker's own, and nobody is
  banned then. **Settings → Server → Sign-in** shows the address that you came from.
- **You banned yourself?** Wait, or restart the server, which forgets its bans.

The log says `Banned ADDRESS for 3600 seconds`, and `A wrong key was refused from ADDRESS` for each wrong key at the
sign-in, for a fail2ban or CrowdSec of your own to read.

## The certificate

The server makes its own certificate at its first start. Browsers and the app ask once whether to trust it. With a
certificate of a name that you have, nobody is asked: [put it in `/config/ssl`](install.md#a-certificate-of-your-own), or
let a reverse proxy hold it. [A stack with user names and passwords](stack.md) gets a free domain and a certificate for it.

## Invite a friend

A friend needs no account and no app to play with you: the server streams the game to their browser.

1. **Open emuserver by its address on the internet,** as the link names the address that you opened. Or set it once and for
   all, and open the server by any address you like:

   ```yaml
       environment:
         - EMUSERVER_PUBLIC_URL=https://games.example.com:8443
   ```

2. Pick a game, and press **Co-op**.
3. In the room's bar, turn the invite card over, and copy the **Player Invite Link**, or the **Viewer Invite Link** for
   somebody who only watches. Send it.
4. **What your friend sees:** the link opens the room in their browser, after the question about the certificate if it is the
   server's own. They choose a name, and are in the game, with their own gamepad or keyboard. You give them a controller
   from the bar.
5. The link opens that one room and nothing else: not your library, your saves or another room. It ends with the room.

[Playing together](coop.md) has the rest: the bar, webcams and voices, and who may do what.

**Whoever has a link can use it** while the room is open, so send it as you would a key. What it takes on your side is
upload: about the stream's bitrate for each guest ([streaming](streaming.md)).

A friend who comes often can have [a profile and a key](people.md) of their own, or [an account](signin.md). They
then have their own saves, and see the rooms that are open.

## When it does not open from outside

- **Your provider gives you no address of your own (CGNAT).** Forwarded ports do nothing then. Use the container's
  built-in **Cloudflare Tunnel** or **Tailscale** helper to break out with no open router ports
  ([Behind CGNAT](tunnels.md)).
- **It opens from outside and not from your own network.** Some routers do not lead you back in. Set
  `EMUSERVER_PUBLIC_URL` as above, and use the computer's own address at home.
