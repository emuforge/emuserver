# On the internet

emuserver's port is made to be opened to the internet. Forward it in your router, and your library is with you
everywhere, and friends can come in by a link. Nothing else is needed: no VPN and no reverse proxy.

1. **Forward a port** of your router, TCP 8443, to port 8443 of the computer with emuserver. The page, the
   game's picture and sound, the controllers, the webcams and the app all use this one port.
2. **Open `https://ADDRESS:8443`** on a phone with its Wi-Fi off. `ADDRESS` is your home's address on the internet, or a
   name that leads to it: a domain of yours, or a free one from a dynamic DNS service.

For an address without a number at its end, forward 443 to 8443.

## What protects it

- **Keys that nobody guesses.** There are no passwords. The root key and each device's key are 192 random bits, made by the
  server.
- **Who guesses is banned.** Five wrong root keys from one address within a minute, and it waits for the rest of that
  minute. Ten different wrong keys within an hour, and it gets nothing but a refusal for an hour, as
  [fail2ban](#bans) would do it.
- **Nothing without signing in.** The library, the games, the saves, the pictures and the rooms are only for who is signed
  in. Everybody else gets the sign-in page.
- **HTTPS always,** with the server's own certificate or [yours](#the-certificate).
- **A key for each device** ([people and devices](people.md)), so that you can end one alone. Keep the root key for
  yourself.
- **Your games are only read,** as the folder is given with `:ro`.

Publish port 8443 and never port 8000, which has no HTTPS and is for a proxy in the same Docker network. As with
everything that is on the internet, keep it [updated](install.md#updates).

## Bans

There is nothing to set up. `EMUSERVER_BAN_SECONDS` is how long a ban lasts: `86400` is a day, and `0` bans nobody.

- **Only addresses on the internet** are banned, and none of your home's network.
- **Who is signed in goes on,** also from a banned address, as everybody in a home has the same one on the internet.
- **The same wrong key again and again counts once.** An app that was paired with another server is no attack.
- **It needs the visitor's own address.** Docker Desktop and rootless Docker may give every visitor Docker's own, and nobody is
  banned then. **Settings → Server → Sign-in** shows the address that you came from.
- **You banned yourself?** Wait, or restart the server, which forgets its bans.

The log says `Banned ADDRESS for 3600 seconds`, and `A wrong key was refused from ADDRESS` for each wrong key at the
sign-in, for a fail2ban or CrowdSec of your own to read.

## The certificate

The server makes its own, which encrypts as any other. As nobody vouches for it, each browser asks once if you trust it,
and the app shows its fingerprint and asks once.

To have no question, for your friends either, take a name and a certificate for it, such as a free one from Let's
Encrypt, and [put it in `/config/ssl`](install.md#a-certificate-of-your-own). It is used within a minute, also each time
that it is renewed.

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

- **Your provider gives you no address of your own** (CGNAT). Forwarded ports do nothing then. Ask for a public address,
  or put emuserver on a rented server.
- **It opens from outside and not from your own network.** Some routers do not lead you back in. Set
  `EMUSERVER_PUBLIC_URL` as above, and use the computer's own address at home.

## If you have a reverse proxy already

Then emuserver can be one more site of it: [Behind a reverse proxy](reverse-proxy.md).
