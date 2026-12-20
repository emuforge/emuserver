# The app with your server

The [emuforge app](https://emuforge.org/frontend/) for Windows, macOS, Linux and Android has its own library, from folders
on the device. Paired with a server, it shows that library too, with the server's pictures, people and saves, and plays
it with its native emulators. So N64 and Xbox games play there as well.

![The app on a phone, with the server's library](pictures/phone-dark.webp)

## Pairing

1. On the server, in a browser: **Settings → Server → Create Key**, with the name of the device
   ([for another person](people.md#keys), switch to their profile first).
2. In the app:
   - **On a phone,** scan the QR code with the camera, or open a picture of it.
   - **On a computer,** copy the key's text, and choose **Settings → Server → Pair Server**.
3. The app shows the fingerprint of the server's certificate if nobody vouches for it, and asks once. Nothing is sent
   before you accept, the key neither. If the server ever has another certificate, it asks again.

An app can be paired with several servers. **Settings → Server** switches between them and the local library.

## Playing from the server

- **A disc** is [streamed](discs.md): the game starts at once, and what it reads is kept on the device.
- **Everything else** is fetched whole, which takes a moment, and is kept too.
- **The cache** takes up to 64 GB, and then the games that were not played for longest make room. **Settings → Server →
  Clear Cache** empties it. Your saves are not in it.

## Taking games with you

**Actions → Download to Local Library** puts a server's game into the app's own library, for playing without the server:

- It goes into your own folder for that console, or into a new one, or on Android into the app's.
- All of its files come: each track of a disc, all discs of the game, and the sets that an arcade game needs.
- They come under other names first, and take their places together at the end. A download that you stop or that breaks
  leaves nothing behind. A connection that is gone for a moment goes on where it was.

The local copy plays on with the same save as the server's game did on this device. What you reach without the server
goes there when you next start the game from the server's library.

## When the server is away

A game that runs goes on, and waits where it needs a part of a disc that it does not have. A save that could not be
brought stays on the device, and goes to the server the next time. At the start, the app says that the server does not
answer, asks it again by itself, and offers your other libraries.
