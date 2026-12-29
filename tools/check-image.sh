#!/usr/bin/env bash
# Starts a container image with a folder of one made-up game, and checks what somebody who installs it
# does first: the key, the page, the library, https, that the game folder is only read, and that no key
# gets in the log.
#
#   tools/check-image.sh IMAGE
set -euo pipefail
image=$1
home=$(mktemp -d)
name="emuserver-check-$$"
end() {
  docker rm -f "$name" > /dev/null 2>&1 || true
  # What the container made belongs to its own user.
  docker run --rm -v "$home:/x" --entrypoint rm "$image" -rf /x/config /x/roms > /dev/null 2>&1 || true
  rmdir "$home" 2> /dev/null || true
}
trap end EXIT
# A root key is efr_ and its secret, a device's key efk_, its id and its secret.
secret='ef[a-z]_([0-9a-f]+_)?[0-9a-f]{32,}'
fail() { echo "FAIL $1" >&2; docker logs "$name" 2>&1 | tail -40 | sed -E "s/$secret/(a key)/g" >&2; exit 1; }

mkdir -p "$home/config" "$home/roms/nes"
{ printf 'NES\x1a\x01\x00'; head -c 16394 /dev/zero; } > "$home/roms/nes/Check (World).nes"
docker run -d --name "$name" -e PUID=1234 -e PGID=1234 -e EMUSERVER_CORE_DOWNLOADS=off \
  -p 127.0.0.1::8000 -p 127.0.0.1::8443 -v "$home/config:/config" -v "$home/roms:/roms:ro" "$image" > /dev/null
http="http://$(docker port "$name" 8000 | head -1)"
https="https://$(docker port "$name" 8443 | head -1)"
for _ in $(seq 60); do curl -fs "$http/api/me" > /dev/null 2>&1 && break; sleep 0.5; done
curl -fs "$http/api/me" > /dev/null || fail "it does not answer"
echo "ok   it answers"
curl -fsk "$https/api/me" > /dev/null || fail "no https"
echo "ok   over https too"
key=$(docker exec "$name" cat /config/root_key)
[[ "$key" =~ ^$secret$ ]] || fail "the root key does not look like one"
echo "ok   the root key is in its file"
[[ $(curl -fs --compressed "$http/") == *app.js* ]] || fail "no page"
head=$(curl -fs -H 'Accept-Encoding: gzip' -D - -o /dev/null "$http/emuserver_web.wasm")
[[ "${head,,}" == *"content-encoding: gzip"* ]] || fail "the page is not packed"
echo "ok   the page is there"
for _ in $(seq 40); do
  games=$(curl -fs --compressed -H "Authorization: Bearer $key" "$http/api/games")
  [[ "$games" == *"Check (World).nes"* ]] && break
  sleep 0.5
done
[[ "$games" == *"Check (World).nes"* ]] || fail "the game is not listed: $games"
echo "ok   the library has the game"
[[ $(docker exec "$name" stat -c %u /config/emuserver.sqlite) == 1234 ]] || fail "its files are not PUID's"
echo "ok   its files are the player's"
docker exec "$name" sh -c 'touch /roms/x 2>/dev/null' && fail "the games can be written to"
echo "ok   the games are only read"
docker stop -t 10 "$name" > /dev/null
[[ $(docker logs "$name" 2>&1) == *"emuserver stops"* ]] || fail "it was not stopped cleanly"
docker start "$name" > /dev/null
http="http://$(docker port "$name" 8000 | head -1)"
for _ in $(seq 60); do curl -fs "$http/api/me" > /dev/null 2>&1 && break; sleep 0.5; done
curl -fs -H "Authorization: Bearer $key" "$http/api/server/info" > /dev/null || fail "the key is another one after a restart"
echo "ok   it starts again with the same key"
curl -fs -o /dev/null -H 'Content-Type: application/json' -d "{\"key\":\"$key\"}" "$http/api/auth/login" || fail "the key does not sign in"
device=$(curl -fs -H "Authorization: Bearer $key" -H 'Content-Type: application/json' -d '{"name":"Check"}' "$http/api/server/keys")
[[ "$device" =~ $secret ]] || fail "no key for a device"
made_key='made the [a-z]+ key [0-9a-f]+'
for _ in $(seq 20); do
  log=$(docker logs "$name" 2>&1)
  [[ "$log" =~ $made_key ]] && break
  sleep 0.2
done
[[ "$log" =~ $secret ]] && fail "a key is in the log"
[[ "$log" =~ $made_key ]] || fail "the log does not say that a key was made"
echo "ok   no key is in the log"
