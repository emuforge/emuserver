# Development

## Layout

| Folder | What it has |
|---|---|
| `server/` | The program: the library, people and keys, saves, metadata, and the files of the page. |
| `web-ui/` | The frontend's screens as WebAssembly, for the page. |
| `web/` | The page around them: input, the cores' workers, sound and pictures. `tools/icons.sh` makes `web/icons/` from the logo. |
| `root/`, `Dockerfile`, `Dockerfile.aarch64` | The container. |
| `tools/` | Building, packaging and checks. |

forge and the frontend have to be beside this repository, as `../forge` and `../frontend`:
`tools/deps.sh` puts them there, at the commits of `deps.txt`. After a change that needs newer ones,
`tools/deps.sh --update` writes the commits that are there into it.

## Build and run

```sh
cargo build --release -p emuserver
cargo build --release -p emuserver-web --target wasm32-unknown-unknown
cp target/wasm32-unknown-unknown/release/emuserver_web.wasm ../forge/crates/forge-wasm/js/emuforge-wasm.mjs web/

EMUSERVER_ROMS_DIR="$HOME/Roms" ./target/release/emuserver
```

| Variable | Default | |
|---|---|---|
| `EMUSERVER_BIND` | `0.0.0.0:8000` | Plain HTTP. |
| `EMUSERVER_HTTPS_BIND` | none | HTTPS, with the next two. |
| `EMUSERVER_CERT`, `EMUSERVER_KEY` | `ssl/cert.pem`, `ssl/cert.key` in the data folder | Read again when they change. |
| `EMUSERVER_DATA_DIR` | `~/.local/share/emuserver` | Everything that it keeps, with the root key and other secrets: never a folder of a repository. |
| `EMUSERVER_ROMS_DIR` | `./roms` | Game folders, with `:` between them. |
| `EMUSERVER_CORES_DIR` | `./cores` | Cores of your own (`<id>.wasm`), in place of the hub's. |
| `EMUSERVER_WEB_DIR` | `./web` | The page. |
| `EMUSERVER_PUBLIC_URL` | the request's | The address that keys are for. |
| `EMUSERVER_CORE_DOWNLOADS` | on | `off`: nothing comes from the hub. |

Browsers want HTTPS, or this computer, for gamepads, for clipboards and for sound with little delay.

## Test

```sh
cargo test -p emuserver                       # the server over HTTP and HTTPS, and the app's screens against it
python3 tools/browser-check.py --roms FOLDER  # the page in Chromium (needs Playwright for Python)
```

`browser-check.py` starts a server of its own with a temporary data folder. It only reads the folder
of games, and looks nothing up online.

## The container

```sh
tools/package.sh                    # dist/emuserver-<arch>-linux.tar.gz
docker build -t emuserver:local .   # on arm64: -f Dockerfile.aarch64
tools/check-image.sh emuserver:local
```

It is built as LinuxServer.io's are: the same base, `root/` with the services of s6, and the program
runs as `abc`, with the player's `PUID` and `PGID`. The two Dockerfiles differ in the base's tag and in
the package. The base is Ubuntu, as NVIDIA's runtime needs it.

## Releases

Each push to `main` builds and tests everything, and makes a pre-release by the commit's name and the
images `dev` and `<commit>`.

For a stable one, write it into `releases.md`, set the version in `Cargo.toml`, and push an annotated
tag `0.0.0` whose message is the release notes. Its images are `0.0.0` and `latest`.
