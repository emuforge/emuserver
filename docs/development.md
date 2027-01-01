# Development

## Layout

| Folder | What it has |
|---|---|
| `server/` | The program: the library, people and keys, saves, metadata, streaming/rooms registry, and the files of the page. |
| `session/` | `emuserver-session`: one streamed game, an emulator (`forge-c`) and a Selkies stream. |
| `web-ui/` | The frontend's screens as WebAssembly, for the page. |
| `web/` | The page around them: input, 16-locale chrome, the cores' workers, sound, WebTransport, and pictures. `tools/icons.sh` makes `web/icons/` from the logo. |
| `root/`, `Dockerfile` | The container. |
| `tools/` | Building, packaging and checks. |

forge and the frontend have to be beside this repository, as `../forge` and `../frontend`:
`tools/deps.sh` puts them there, at the commits of `deps.txt`. After a change that needs newer ones,
`tools/deps.sh --update` writes the commits that are there into it. Selkies is not beside it: the
session takes it from Selkies' own repository at the commit `session/Cargo.toml` pins.

## Build and run

```sh
cargo build --release -p emuserver
cargo build --release -p emuserver-web --target wasm32-unknown-unknown
cargo build --release --lib --manifest-path ../forge/crates/forge-stream/Cargo.toml --target wasm32-unknown-unknown --target-dir target
cp target/wasm32-unknown-unknown/release/{emuserver_web,forge_stream}.wasm ../forge/crates/forge-wasm/js/{emuforge-wasm,emuforge-gpu}.mjs web/

EMUSERVER_ROMS_DIR="$HOME/Roms" ./target/release/emuserver
```

| Variable | Default | |
|---|---|---|
| `EMUSERVER_BIND` | `0.0.0.0:8000` | Plain HTTP. |
| `EMUSERVER_HTTPS_BIND` | none | HTTPS, with the next two. |
| `EMUSERVER_CERT`, `EMUSERVER_KEY` | `ssl/cert.pem`, `ssl/cert.key` in the data folder | Read again when they change. |
| `EMUSERVER_DATA_DIR` | `~/.local/share/emuserver` | Everything that it keeps, with the root key and other secrets: never a folder of a repository. |
| `EMUSERVER_ROMS_DIR` | `./roms` | Game folders, with `:` between them. |
| `EMUSERVER_CORES_DIR` | `./cores` | Cores of your own (`<id>.wasm`, optional `<id>-gpu.mjs`, and native `lib<id>_libretro.so`), in place of the hub's. |
| `EMUSERVER_NATIVE_CORES_DIR` | none | Extra directory searched for native `forge-c` shared libraries when running `emuserver-session` locally. |
| `EMUSERVER_SESSION_BIN` | `emuserver-session` beside `emuserver` | Path to the `emuserver-session` binary. |
| `EMUSERVER_STREAM_CPU` | off | `true`: force CPU video encoding for streams even when a GPU is available. |
| `EMUSERVER_WEB_DIR` | `./web` | The page. |
| `EMUSERVER_PUBLIC_URL` | the request's | The address that keys are for. |
| `EMUSERVER_CORE_DOWNLOADS` | on | `off`: nothing comes from the hub. |
| `EMUSERVER_DOCS_BASE_URL` | GitHub raw `emuforge` | Base URL used by `/api/docs/{repo}/{path}` (useful for local doc proxy tests). |
| `EMUSERVER_WEBTRANSPORT` | off | `true`: enables the shared QUIC/HTTP/3 WebTransport UDP listener on the HTTPS port (`8443/udp` in Docker). |
| `EMUSERVER_WEBTRANSPORT_PORT` | none | Enables WebTransport on this UDP port and advertises it in offers (for reverse-proxy setups). |
| `EMUSERVER_ROOM_TIMES` | `120,60,600,60,10,25,300` | For tests, in seconds: how long someone at a room's door waits for the host, may not ask again after a no, and after being removed; how long a room with others in it waits for its host; how often a quiet socket is pinged, and how long one may be silent; how long a paused game waits for its host. |

Browsers want HTTPS, or this computer, for gamepads, for clipboards and for sound with little delay.

## Test

```sh
tools/check.sh                                # full CI-parity precheck: deps.txt pins, shellcheck, JS syntax, 16-locale i18n, and --locked server/wasm/session checks
python3 tools/browser-check.py --roms FOLDER  # the page in Chromium (needs Playwright for Python)
python3 tools/signin-check.py                 # signing in on the page, with a made-up provider
```

`tools/check.sh` can also run individual steps (for example `tools/check.sh scripts i18n tests`). When local `../forge`
or `../frontend` is on a different commit than `deps.txt`, it stages temporary checkouts at the exact `deps.txt` pins
so `--locked` checks match CI.

```sh
python3 tools/media-check.py --roms FOLDER --cores FOLDER   # a room's webcams and voices, in three browsers
python3 tools/media-cpu.py --roms FOLDER --cores FOLDER     # and what they cost each of them
```

Both use Chromium's fake camera and microphone, never the computer's own. `media-cpu.py` opens a room of two and one of
four, and says the processor time of each browser, the session and the server with nothing on, the microphones, the
cameras and both; `--build CHECKOUT` measures another build to compare with, and `--threads` says where the time
goes. The fake devices are measured by themselves first. Where `perf` may count, it gives instructions too, which other
work on the computer does not change. A game that moves all the time makes the runs alike, as one that stands still sends no
pictures.

`browser-check.py` starts a server of its own with a temporary data folder. It only reads the folder
of games, and looks nothing up online.

## The container

```sh
tools/image.sh emuserver:local          # the image, from ../forge, ../frontend and this repository
tools/image.sh emuserver:local --dist   # and dist/emuserver-<arch>-linux.tar.gz
tools/check-image.sh emuserver:local
# the proxies and providers of the guide, in Docker, with the files that its pages show
python3 tools/proxy-check.py --image emuserver:local --cores FOLDER --roms FOLDER
```

The image is built in its own Ubuntu, so that what the programs link is what the image has: the
Dockerfile's first stage builds everything, and the image installs the packages of every library
they link or open (`tools/runtime-packages.sh`), with the GPU's drivers. It is built as LinuxServer.io's
are: the same base, `root/` with the services of s6, and the program runs as `abc`, with the player's
`PUID` and `PGID`. The base is Ubuntu, as NVIDIA's runtime needs it; its tag follows the processor.

## Releases

Each push to `main` builds and tests everything, and makes a pre-release by the commit's name and the
images `dev` and `<commit>`.

For a stable release, write the `## <VERSION>` section at the top of `docs/releases.md`, bump the
version in `Cargo.toml` and `session/Cargo.toml`, verify `tools/check.sh`, and cut the annotated tag
with `./harness release emuserver <VERSION>` (or `--with-main` to push `main` and the tag together).
CI publishes the GitHub Release with clean `SHA256SUMS`, build provenance attestations, showcase
media/demo archives, and the container images `<VERSION>` and `latest`.
