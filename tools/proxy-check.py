#!/usr/bin/env python3
"""Runs the setups of docs/reverse-proxy.md, docs/signin.md and docs/stack.md in Docker, from the very files that the
pages show, and goes through each with Chromium and curl.

    tools/proxy-check.py --image IMAGE --cores FOLDER --roms FOLDER [SETUP...]

IMAGE is what tools/image.sh made; --cores has the native cores (`<emulator>/<file>.so`), and --roms a
folder of games for each system. Of the files, only this is changed: the image, the folder of games, the
digest of a password, and the certificate, which an authority made up for the run signs. The containers
are in a network that reaches nothing outside and publish no port. Keys, passwords and certificates are
in a temporary folder that goes with the run.

It needs Playwright for Python, `cryptography`, Chromium, curl and openssl.
"""

import argparse
import datetime
import json
import os
import pathlib
import re
import secrets
import shutil
import subprocess
import sys
import tempfile
import time
import traceback

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from playwright.sync_api import sync_playwright

stream_check = __import__("stream-check")
REPO = pathlib.Path(__file__).resolve().parent.parent
GAMES, AUTH = "games.example.com", "auth.example.com"
URL = f"https://{GAMES}"
ARGS = None


def run(*command, check=True, **more):
    done = subprocess.run([str(c) for c in command], capture_output=True, text=True, **more)
    if check and done.returncode:
        raise RuntimeError(f"{' '.join(map(str, command))[:200]}: {done.stderr[-1500:]}")
    return done.stdout


# ---- The files of the pages.

def blocks():
    """Every code block of the pages that starts with a comment: (its comment, its text)."""
    found = []
    for page in ("reverse-proxy.md", "signin.md", "stack.md"):
        text = (REPO / "docs" / page).read_text()
        for body in re.findall(r"^```\w*\n(.*?)^```", text, re.M | re.S):
            first, _, rest = body.partition("\n")
            if first.startswith("# "):
                found.append((first[2:], rest))
    return found


def block(name, having=""):
    """The one block of that name (with a word in it, where several have the name)."""
    found = [text for first, text in blocks() if first == name and having in text]
    assert len(found) == 1, f"the pages have {len(found)} blocks {name!r} with {having!r}"
    return found[0]


def in_place_of_caddy(compose, service, name):
    return compose[: compose.index("\n  caddy:") + 1].replace("PROXIES=caddy", f"PROXIES={name}") + service


def at_emuserver(compose, lines):
    """Adds lines at the end of the service emuserver."""
    end = compose.index("    restart: unless-stopped\n")
    return compose[:end] + lines + compose[end:]


def with_forward_auth(compose):
    """The compose file with the lines of forward-auth in place of those of OpenID Connect."""
    kept = [line for line in compose.splitlines(True) if "EMUSERVER_OIDC" not in line]
    at = next(i for i, line in enumerate(kept) if "EMUSERVER_ADMIN_GROUP" in line)
    return "".join(kept[:at]) + block("compose.yaml, forward-auth, at emuserver") + "".join(kept[at:])


# ---- Certificates.

def certificates(folder):
    """An authority made up for the run, and a certificate of it for the names."""
    def make(name, issuer=None, signer=None, names=()):
        key = ec.generate_private_key(ec.SECP256R1())
        subject = x509.Name([x509.NameAttribute(x509.NameOID.COMMON_NAME, name)])
        now = datetime.datetime.now(datetime.timezone.utc)
        made = (x509.CertificateBuilder().subject_name(subject).issuer_name(issuer or subject)
                .public_key(key.public_key()).serial_number(x509.random_serial_number())
                .not_valid_before(now - datetime.timedelta(hours=1)).not_valid_after(now + datetime.timedelta(days=9))
                .add_extension(x509.BasicConstraints(ca=not names, path_length=None), critical=True))
        if names:
            made = made.add_extension(x509.SubjectAlternativeName([x509.DNSName(n) for n in names]), critical=False)
        else:
            usage = dict.fromkeys(["digital_signature", "key_cert_sign", "crl_sign"], True)
            usage |= dict.fromkeys(["content_commitment", "key_encipherment", "data_encipherment", "key_agreement",
                                    "encipher_only", "decipher_only"], False)
            made = made.add_extension(x509.KeyUsage(**usage), critical=True)
        return subject, key, made.sign(signer or key, hashes.SHA256())

    def write(path, cert, key):
        path.with_suffix(".pem").write_bytes(cert.public_bytes(serialization.Encoding.PEM))
        path.with_suffix(".key").write_bytes(key.private_bytes(
            serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()))

    folder.mkdir()
    name, key, cert = make("emuserver proxy-check")
    write(folder / "ca", cert, key)
    _, own, leaf = make(GAMES, name, key, [GAMES, AUTH, f"emuserver.{GAMES.partition('.')[2]}"])
    write(folder / "cert", leaf, own)


# What Caddy is told besides the page's Caddyfile: to sign with the authority of the run.
CADDY = """{
	local_certs
	skip_install_trust
	pki {
		ca local {
			root {
				cert /check/ca.pem
				key /check/ca.key
			}
		}
	}
}
"""


# ---- The setups: each writes its files into a folder, and says its proxy's service.

class Setup:
    """A setup that runs."""

    def __init__(self, name):
        self.name = name
        self.project = f"{ARGS.name}-{name}"
        self.dir = pathlib.Path(tempfile.mkdtemp(prefix=f"{self.project}-"))
        certificates(self.dir / "check")
        self.passwords = {who: secrets.token_urlsafe(12) for who in ("alice", "bob")}
        self.more = {}
        self.proxy = "caddy"

    def write(self, name, text):
        path = self.dir / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def caddyfile(self, text):
        self.write("Caddyfile", CADDY + text)

    def authelia(self):
        """The files of the page's Authelia, with two people."""
        run("bash", "-e", "-c", block("secrets"), cwd=self.dir)
        self.write("authelia/configuration.yml", block("authelia/configuration.yml"))
        page = block("authelia/users.yml")
        users = page
        for who, groups in (("alice", "admins"), ("bob", "players")):
            digest = run("docker", "run", "--rm", "authelia/authelia:4", "authelia", "crypto", "hash", "generate",
                         "argon2", "--password", self.passwords[who]).strip().removeprefix("Digest: ")
            one = re.sub(r"password: '.*'", lambda _: f"password: '{digest}'", page)
            if who == "alice":
                users = one
            else:
                users += one.partition("\n")[2].replace("alice", who).replace("Alice", "Bob").replace("admins", groups)
        self.write("authelia/users.yml", users)

    def compose(self, text):
        text = text.replace("ghcr.io/emuforge/emuserver:latest", ARGS.image)
        text = text.replace("/path/to/roms", str(pathlib.Path(ARGS.roms).resolve()))
        text = text.replace("PUID=1000", f"PUID={os.getuid()}").replace("PGID=1000", f"PGID={os.getgid()}")
        self.write("compose.yaml", text)
        services = {
            "emuserver": {
                "environment": {
                    "EMUSERVER_CORE_DOWNLOADS": "off", "EMUSERVER_STREAM_CPU": "true",
                    "EMUSERVER_NATIVE_CORES_DIR": "/cores", "EMUSERVER_OIDC_CA_FILE": "/check/ca.pem",
                },
                "volumes": [f"{pathlib.Path(ARGS.cores).resolve()}:/cores:ro", "./check:/check:ro"],
            },
        }
        services.setdefault(self.proxy, {}).update({
            "volumes": ["./check:/check:ro"],
            "networks": {"default": {"aliases": [GAMES, AUTH]}},
        })
        for name, more in self.more.items():
            services.setdefault(name, {}).update(more)
        # No port of this computer is taken: the browser goes to the proxy's address in its network.
        for name in re.findall(r"^  (\w+):\n(?=(?:    .*\n|\n)*?    ports:)", text, re.M):
            services.setdefault(name, {})["ports"] = "NONE"
        override = {"services": services, "networks": {"default": {"internal": True}}}
        self.write("override.yaml", json.dumps(override, indent=1).replace('"NONE"', "!reset []"))

    def docker(self, *command, **more):
        return run("docker", "compose", "-p", self.project, "-f", "compose.yaml", "-f", "override.yaml",
                   *command, cwd=self.dir, **more)

    def up(self):
        self.docker("up", "-d", "--quiet-pull")
        box = self.docker("ps", "-q", self.proxy).strip()
        seen = json.loads(run("docker", "inspect", box))[0]
        self.address = next(iter(seen["NetworkSettings"]["Networks"].values()))["IPAddress"]

    def curl(self, path, *more, url=URL):
        """The status and the body of an answer, over the proxy."""
        out = run("curl", "-s", "-m", "20", "--cacert", self.dir / "check/ca.pem", *(["-k"] if self.name.startswith("traefik") else []),
                  "--resolve", f"{GAMES}:443:{self.address}", "--resolve", f"{AUTH}:443:{self.address}",
                  "-w", "\n%{http_code}", *more, url + path, check=False)
        body, _, status = out.rpartition("\n")
        return int(status or 0), body

    def until(self, what, ready, seconds=180):
        end = time.time() + seconds
        while not (got := ready()):
            if time.time() > end:
                raise AssertionError(f"it did not happen: {what}")
            time.sleep(0.5)
        return got

    def root(self):
        return self.docker("exec", "-T", "emuserver", "cat", "/config/root_key").strip()

    def down(self):
        if (self.dir / "override.yaml").exists():
            if ARGS.logs:
                print(self.docker("logs", "--no-color", check=False)[-12000:])
            self.docker("down", "-v", "--remove-orphans", "-t", "2", check=False)
        # Some of what the containers wrote is root's.
        run("docker", "run", "--rm", "--name", f"{self.project}-clean", "--network", "none", "-v", f"{self.dir}:/it",
            "--entrypoint", "sh", "caddy:2", "-c", "rm -rf /it/* /it/.[!.]*", check=False)
        shutil.rmtree(self.dir, ignore_errors=True)


def swag(setup, text):
    """SWAG with its own nginx files, and with the part left out that asks for a certificate."""
    setup.proxy = "swag"
    setup.write("swag/nginx/proxy-confs/emuserver.subdomain.conf", text)
    setup.write("no-certificate", "#!/bin/sh\nexit 0\n")
    (setup.dir / "no-certificate").chmod(0o755)
    (setup.dir / "swag/keys").mkdir()
    for ours, theirs in (("cert.pem", "cert.crt"), ("cert.key", "cert.key")):
        shutil.copy(setup.dir / "check" / ours, setup.dir / "swag/keys" / theirs)
    return f"""  swag:
    image: lscr.io/linuxserver/swag:latest
    environment:
      - PUID={os.getuid()}
      - PGID={os.getgid()}
      - URL=example.com
      - VALIDATION=http
    volumes:
      - ./swag:/config
      - ./no-certificate:/etc/s6-overlay/s6-rc.d/init-certbot-config/run:ro
"""


# ---- What is checked.

class Browser:
    """Chromium, which finds the names at the setup's proxy."""

    def __init__(self, play, setup):
        rules = ", ".join(f"MAP {name} {setup.address}" for name in (GAMES, AUTH))
        self.browser = play.chromium.launch(
            executable_path=ARGS.chromium, ignore_default_args=["--use-angle=swiftshader-webgl"],
            args=[*stream_check.GPU, f"--host-resolver-rules={rules}", "--ignore-certificate-errors", "--no-proxy-server"])

    def page(self):
        page = self.browser.new_context(viewport={"width": 1280, "height": 800}, ignore_https_errors=True).new_page()
        page.add_init_script("navigator.getGamepads = () => []")
        page.errors, page.log = [], []
        page.on("pageerror", lambda e: page.errors.append(str(e)))
        page.on("requestfailed", lambda q: page.log.append(f"failed {q.url[:120]} {q.failure}"))
        page.on("response", lambda a: a.status >= 400 and page.log.append(f"{a.status} {a.url[:120]}"))
        page.on("websocket", lambda w: w.on("close", lambda _: page.log.append("closed " + w.url.split("?")[0])))
        return page


def said(what, right, detail=""):
    if not right:
        raise AssertionError(f"{what}: {detail}")
    print("ok  ", what)


def me(page):
    return page.evaluate("fetch('/api/me').then(r => r.json())")


def ready(page, seconds=60):
    """Waits until the page is signed in and connected."""
    try:
        page.wait_for_function("window.__emuserver?.connected()", timeout=seconds * 1000)
    except Exception:
        waits = page.evaluate("""performance.getEntriesByType('resource').map(e => `${e.name.slice(0, 80)} ${e.responseEnd | 0}`)""")
        raise AssertionError(f"the page did not connect: {page.url} {page.errors} {page.log} {waits[-12:]} "
                             f"{page.inner_text('body')[:300]!r}")


def arrives(setup, root):
    """How requests reach the server, and what a visitor may not say."""
    key = ["-H", f"Authorization: Bearer {root}"]
    forged = ["-H", "X-Forwarded-For: 203.0.113.9", "-H", "Remote-User: alice", "-H", "Remote-Groups: admins",
              "-H", "X-Emuserver-Peer: 127.0.0.1"]
    _, body = setup.curl("/api/server/signin", *key, *forged)
    arrival = json.loads(body)["arrival"]
    said("the server knows the proxy, HTTPS and the public address",
         arrival["trusted"] and arrival["https"] and arrival["request_url"] == URL, arrival)
    said("and the visitor's own address, whatever they write", arrival["client"] not in ("203.0.113.9", arrival["peer"]), arrival)
    status, body = setup.curl("/api/games", *forged)
    said("made-up headers sign nobody in", status == 401, (status, body[:200]))
    games = json.loads(setup.curl("/api/games", *key)[1])
    game = games[0]["id"]
    part = setup.dir / "part"
    status, _ = setup.curl(f"/api/games/{game}/rom", *key, "-H", "Range: bytes=16-47", "-o", part)
    said("a part of a file is a part", status == 206 and part.stat().st_size == 32, status)
    big = setup.dir / "big"
    big.write_bytes(os.urandom(12 << 20))
    status, body = setup.curl(f"/api/games/{game}/saves?kind=battery", *key, "-X", "POST", "--data-binary", f"@{big}")
    said("a save of 12 MB goes up", status in (200, 201), (status, body[:200]))
    status, _ = setup.curl("/api/library/rescan", "-X", "POST", "-H", "Origin: https://evil.example")
    said("a page of another site is refused", status == 403, status)


def room(browser, setup, host):
    """The host starts a room, a guest comes in by the link, and both stay while nothing is said."""
    stream_check.wait(host, "the games are identified",
                      "fetch('/api/games').then(r => r.json()).then(g => g.length && g.every(x => x.game || x.failed))", 90)
    stream_check.wait(host, "the library offers Co-op",
                      "window.__emuserver.inspect().elements.some(e => e.label === 'Co-op')", 60)
    stream_check.click(host, "Co-op")
    stream_check.wait(host, "the host's game is shown", "window.__emuserver.streamed()?.picture", 90)
    link = host.evaluate("""async () => {
        const [room] = await fetch('/api/rooms').then(r => r.json());
        const { links } = await fetch(`/api/rooms/${room.id}`).then(r => r.json());
        return `${location.origin}/#room=${room.id}&invite=${links.play}`; }""")
    guest = browser.page()
    guest.goto(link)
    stream_check.wait(guest, "a guest with the link sees it, with no account", "window.__emuserver.streamed()?.picture", 90)
    said("the guest is nobody here", not me(guest)["authenticated"])
    status = guest.evaluate("fetch('/api/games').then(r => r.status)")
    said("and does not see the library", status == 401, status)
    closed = lambda: [line for page in (host, guest) for line in page.log if line.startswith("closed ")]
    before = closed()
    frames = guest.evaluate("window.__emuserver.streamed().frames")
    guest.wait_for_timeout(ARGS.idle * 1000)
    now = guest.evaluate("window.__emuserver.streamed()?.frames || 0")
    said(f"after {ARGS.idle} quiet seconds, both are there and the picture goes on",
         now > frames + 30 and closed() == before
         and host.evaluate("window.__emuserver.room().members.length") == 2, (frames, now, host.log, guest.log))
    guest.context.close()


def signs_out(page):
    page.evaluate("fetch('/api/auth/logout', { method: 'POST' }).then(r => r.json())")
    said("signed out", not me(page)["authenticated"])


def by_root_key(browser, setup):
    """All of it, for somebody with the root key."""
    root = setup.root()
    arrives(setup, root)
    page = browser.page()
    page.goto(f"{URL}/#root")
    page.wait_for_selector("#key-signin:not(.hidden)", timeout=30000)
    page.fill("#key-input", root)
    page.click("#key-signin button[type=submit]")
    ready(page, 90)
    said("the root key signs in on the page, whose events come", me(page)["is_admin"])
    cookie = next(c for c in page.context.cookies() if c["name"] == "ef_session")
    said("its cookie is for HTTPS and no script's", cookie["secure"] and cookie["httpOnly"] and cookie["sameSite"] == "Strict", cookie)
    room(browser, setup, page)
    signs_out(page)


def authelia_form(page, setup, who):
    page.wait_for_selector("#username-textfield", timeout=60000)
    page.fill("#username-textfield", who)
    page.fill("#password-textfield", setup.passwords[who])
    page.click("#sign-in-button")


def keycloak_form(page, setup, who):
    page.wait_for_selector("#username", timeout=60000)
    page.fill("#username", who)
    page.fill("#password", setup.passwords[who])
    page.click("#kc-login")


def tinyauth_form(page, setup, who):
    page.wait_for_selector("input[name=username]", timeout=60000)
    page.fill("input[name=username]", who)
    page.fill("input[name=password]", setup.passwords[who])
    page.click("button[type=submit]")


def comes_back(page):
    """Waits for emuserver's page, and accepts what the provider asks on the way."""
    end = time.time() + 60
    while time.time() < end:
        if page.url.startswith(URL + "/") and "/api/" not in page.url:
            return
        for accept in ("#openid-consent-accept", "#accept-button", "button:has-text('Continue')"):
            if page.url.startswith(f"https://{AUTH}") and page.locator(accept).is_visible():
                page.click(accept)
        page.wait_for_timeout(250)
    raise AssertionError(f"the provider did not come back: {page.url} {page.errors} {page.log} {page.inner_text('body')[:400]!r}")


def by_provider(form):
    """OpenID Connect: an admin of the provider's, somebody new who waits, and a guest with a link."""
    def check(browser, setup):
        root = setup.root()
        arrives(setup, root)
        tested = json.loads(setup.curl("/api/server/signin/test", "-H", f"Authorization: Bearer {root}", "-H",
                                       "Content-Type: application/json", "-d", '{"mode":"oidc"}')[1])
        said("the server's own test of the provider passes", tested["ok"] and not tested.get("missing_scopes"), tested)

        def sign_in(who):
            page = browser.page()
            page.goto(URL)
            page.wait_for_selector("#oidc-signin:not(.hidden)", timeout=30000)
            page.click("#oidc-signin")
            form(page, setup, who)
            comes_back(page)
            page.wait_for_function("fetch('/api/me').then(r => r.json()).then(m => m.via === 'oidc')", timeout=30000)
            return page

        alice = sign_in("alice")
        seen = me(alice)
        said("alice signs in at the provider, and is an admin by the group", seen["authenticated"] and seen["is_admin"], seen)
        bob = sign_in("bob")
        bob.wait_for_selector("#login-wait:not(.hidden)", timeout=30000)
        said("bob is new, and waits", bob.evaluate("fetch('/api/games').then(r => r.status)") in (401, 403))
        ready(alice)
        logins = alice.evaluate("fetch('/api/server/signin').then(r => r.json()).then(s => s.logins)")
        held = next(one for one in logins if one["login"] == "bob")
        done = alice.evaluate("""id => fetch(`/api/server/profiles/${id}`, { method: 'PATCH',
            headers: { 'Content-Type': 'application/json' }, body: '{"approve":true}' }).then(r => r.status)""", held["profile_id"])
        said("alice lets bob in", done == 200 and bob.evaluate("fetch('/api/games').then(r => r.status)") == 200, done)
        said("bob is no admin", not me(bob)["is_admin"])
        room(browser, setup, alice)
        signs_out(bob)
        signs_out(alice)
    return check


def by_proxy(form):
    """Forward-auth: the proxy's person is believed, and nothing that a visitor writes."""
    def check(browser, setup):
        forged = ["-H", "Remote-User: alice", "-H", "Remote-Groups: admins"]
        status, body = setup.curl("/api/games", *forged)
        said("a made-up name does not get past the proxy", status in (302, 303, 307, 401), (status, body[:200]))

        def sign_in(who):
            page = browser.page()
            page.goto(URL)
            form(page, setup, who)
            comes_back(page)
            page.wait_for_function("fetch('/api/me').then(r => r.json()).then(m => m.via === 'proxy')", timeout=30000)
            return page

        alice = sign_in("alice")
        view = alice.evaluate("fetch('/api/server/signin').then(r => r.status === 200 ? r.json() : { refused: r.status })")
        groups = setup.name != "caddy-tinyauth"
        if groups:
            said("alice is signed in by the proxy, an admin by the group", me(alice)["is_admin"], me(alice))
            said("the check finds the proxy guarded", view["proxy"]["result"]["state"] == "guarded", view.get("proxy"))
            ready(alice)
        bob = sign_in("bob")
        seen = bob.evaluate("""fetch('/api/me', { headers: { 'Remote-User': 'alice', 'Remote-Groups': 'admins' } })
            .then(r => r.json())""")
        said("bob writes alice's name and the admins' group, and stays bob", seen.get("user") == "bob" and not seen["is_admin"], seen)
        status, _ = setup.curl("/api/games", "-H", f"Authorization: Bearer {setup.root()}")
        said("a key alone does not get past the proxy, as the page says", status in (302, 303, 307, 401), status)
        out = alice.evaluate("fetch('/api/auth/logout', { method: 'POST' }).then(r => r.json())")
        said("signing out says where the proxy's sign-in ends", str(out.get("logout_url", "")).startswith(f"https://{AUTH}/"), out)
    return check


def by_accounts(browser, setup):
    """The stack with VoidAuth: its first admin, somebody invited who chooses a password, and a guest."""
    root = setup.root()
    arrives(setup, root)
    link = setup.until("VoidAuth's log has the link for the first admin",
                       lambda: re.search(rf"https://{AUTH}/\S+", setup.docker("logs", "--no-log-prefix", "voidauth")))[0]

    def new_password(page, word):
        fields = page.locator("input[type=password]")
        fields.first.wait_for(timeout=60000)
        for i in range(fields.count()):
            fields.nth(i).fill(word)
        page.locator("button[type=submit]").first.click()

    def sign_in(page, who):
        page.goto(URL)
        page.wait_for_selector("#oidc-signin:not(.hidden)", timeout=30000)
        page.click("#oidc-signin")
        end = time.time() + 60
        while not page.url.startswith(URL + "/") or "/api/" in page.url:
            field = page.locator("input[formcontrolname=password]")
            if page.url.startswith(f"https://{AUTH}") and field.is_visible():
                page.fill("input[formcontrolname=email]", who)
                field.fill(setup.passwords[who])
                page.locator("button[type=submit]").first.click()
                page.wait_for_timeout(1500)
                skip = page.get_by_role("button", name="Skip")
                if skip.is_visible():
                    skip.click()
                    page.wait_for_timeout(1500)
            assert time.time() < end, f"the provider did not come back: {page.url} {page.log} {page.inner_text('body')[:300]!r}"
            page.wait_for_timeout(250)
        page.wait_for_function("fetch('/api/me').then(r => r.json()).then(m => m.via === 'oidc')", timeout=30000)
        return me(page)

    setup.passwords = {"auth_admin": secrets.token_urlsafe(18), "bob": secrets.token_urlsafe(18)}
    admin = browser.page()
    admin.goto(link)
    new_password(admin, setup.passwords["auth_admin"])
    admin.wait_for_timeout(2500)
    seen = sign_in(admin, "auth_admin")
    said("the first admin sets a password by the link, and is an admin here", seen["authenticated"] and seen["is_admin"], seen)

    # The invitation, as the page makes it.
    page = admin.context.new_page()
    page.goto(f"https://{AUTH}/admin/invitation")
    page.locator("input[formcontrolname=username]").fill("bob")
    page.locator("button[type=submit]").first.click()
    # It is in a field of its own then, to be copied.
    find = "[...document.querySelectorAll('input')].map(i => i.value).find(v => v.includes('challenge='))"
    page.wait_for_function(find, timeout=30000)
    bob = browser.page()
    bob.goto(page.evaluate(find))
    new_password(bob, setup.passwords["bob"])
    bob.wait_for_timeout(2500)
    seen = sign_in(bob, "bob")
    said("somebody invited chooses a password, and is let in with a profile", seen["authenticated"] and not seen["is_admin"], seen)
    said("and sees the library", bob.evaluate("fetch('/api/games').then(r => r.status)") == 200)
    ready(admin)
    room(browser, setup, admin)
    signs_out(bob)


def is_open(browser, setup):
    """The mistake that the check is for: the proxy does not ask, and passes the headers on."""
    root = setup.root()
    status, body = setup.curl("/api/games", "-H", "Remote-User: alice", "-H", "Remote-Groups: admins")
    said("a proxy that forgot to ask makes nobody an admin", status == 401, (status, body[:200]))
    found = json.loads(setup.curl("/api/server/signin/test", "-H", f"Authorization: Bearer {root}", "-H",
                                  "Content-Type: application/json", "-d", '{"mode":"proxy"}')[1])
    said("and the check says so", found["result"]["state"] == "open", found)


# ---- The setups.

def caddy(s):
    s.caddyfile(block("Caddyfile"))
    s.compose(block("compose.yaml"))
    return by_root_key


def nginx(s):
    s.proxy = "nginx"
    s.write("games.conf", block("games.conf"))
    (s.dir / "ssl").mkdir()
    for name in ("cert.pem", "cert.key"):
        shutil.copy(s.dir / "check" / name, s.dir / "ssl" / name)
    s.compose(in_place_of_caddy(block("compose.yaml"), block("compose.yaml, in place of caddy", "nginx:"), "nginx"))
    return by_root_key


def swag_plain(s):
    s.compose(in_place_of_caddy(block("compose.yaml"), swag(s, block("emuserver.subdomain.conf")), "swag"))
    return by_root_key


def traefik(s):
    s.proxy = "traefik"
    text = in_place_of_caddy(block("compose.yaml"), block("compose.yaml, in place of caddy", "traefik:"), "traefik")
    s.compose(at_emuserver(text, block("compose.yaml, at emuserver")))
    return by_root_key


def npm(s):
    s.proxy = "npm"
    s.compose(in_place_of_caddy(block("compose.yaml"), """  npm:
    image: jc21/nginx-proxy-manager:latest
    volumes:
      - ./npm:/data
      - ./letsencrypt:/etc/letsencrypt
""", "npm"))

    def check(browser, setup):
        page = (REPO / "docs/reverse-proxy.md").read_text()
        fields = dict(re.findall(r"^\| ([\w /]+?) \| `?([^`|]+?)`? \|$", page[page.index("### Nginx Proxy Manager"):page.index("### Any other")], re.M))
        api = f"http://{setup.address}:81/api"
        ask = lambda method, path, *more: json.loads(run("curl", "-s", "-m", "30", "-X", method, *more, api + path) or "{}")
        setup.until("its page is there", lambda: run("curl", "-s", "-m", "5", api + "/", check=False).startswith("{"))
        kind = ["-H", "Content-Type: application/json"]
        who = {"identity": "admin@example.com", "secret": secrets.token_urlsafe(12)}
        ask("POST", "/users", *kind, "-d", json.dumps({
            "name": "Admin", "nickname": "Admin", "email": who["identity"], "roles": ["admin"], "is_disabled": False,
            "auth": {"type": "password", "secret": who["secret"]}}))
        key = ["-H", f"Authorization: Bearer {ask('POST', '/tokens', *kind, '-d', json.dumps(who))['token']}"]
        cert = ask("POST", "/nginx/certificates", *key, *kind, "-d", '{"nice_name":"made up","provider":"other"}')["id"]
        ask("POST", f"/nginx/certificates/{cert}/upload", *key, "-F", f"certificate=@{setup.dir}/check/cert.pem",
            "-F", f"certificate_key=@{setup.dir}/check/cert.key")
        made = ask("POST", "/nginx/proxy-hosts", *key, *kind, "-d", json.dumps({
            "domain_names": [fields["Domain Names"]], "forward_scheme": fields["Scheme"],
            "forward_host": fields["Forward Hostname / IP"], "forward_port": int(fields["Forward Port"]),
            "allow_websocket_upgrade": fields["Websockets Support"] == "on",
            "block_exploits": fields["Block Common Exploits"] == "on", "ssl_forced": fields["Force SSL"] == "on",
            "certificate_id": cert, "access_list_id": 0, "advanced_config": "", "meta": {}, "locations": []}))
        said("Nginx Proxy Manager takes the page's fields", made.get("id"), made)
        setup.until("emuserver answers through it", lambda: setup.curl("/api/auth/config")[0] == 200)
        by_root_key(browser, setup)
    check.early = True
    return check


def caddy_authelia(s):
    s.authelia()
    s.caddyfile(block("Caddyfile, with Authelia"))
    s.compose(block("compose.yaml, with Authelia"))
    return by_provider(authelia_form)


def caddy_keycloak(s):
    client = secrets.token_urlsafe(24)
    groups = {"alice": "/admins", "bob": "/players"}
    s.write("home.json", json.dumps({
        "realm": "home", "enabled": True, "groups": [{"name": "admins"}, {"name": "players"}],
        "users": [{"username": who, "enabled": True, "firstName": who, "lastName": "Example", "email": f"{who}@example.com",
                   "emailVerified": True, "groups": [groups[who]], "credentials": [{"type": "password", "value": word}]}
                  for who, word in s.passwords.items()],
        "clients": [{
            "clientId": "emuserver", "secret": client, "publicClient": False, "standardFlowEnabled": True,
            "redirectUris": [f"{URL}/api/auth/oidc/callback"],
            "protocolMappers": [{
                "name": "groups", "protocol": "openid-connect", "protocolMapper": "oidc-group-membership-mapper",
                "config": {"claim.name": "groups", "full.path": "false", "id.token.claim": "true", "userinfo.token.claim": "true"}}],
        }]}))
    s.caddyfile(block("Caddyfile, with Authelia").replace("authelia:9091", "keycloak:8080"))
    text = block("compose.yaml, with Authelia").replace("FILE__EMUSERVER_OIDC_CLIENT_SECRET=/run/secrets/client", f"EMUSERVER_OIDC_CLIENT_SECRET={client}")
    text = text.replace("      - ./authelia/secrets/client:/run/secrets/client:ro\n", "").replace("ISSUER=https://auth.example.com", "ISSUER=https://auth.example.com/realms/home")
    text = text.replace("openid profile email groups", "openid profile email")
    start, end = text.index("  authelia:"), text.index("  caddy:")
    s.compose(text[:start] + """  keycloak:
    image: quay.io/keycloak/keycloak:26.4
    command: start-dev --import-realm
    environment:
      - KC_HOSTNAME=https://auth.example.com
      - KC_HTTP_ENABLED=true
      - KC_PROXY_HEADERS=xforwarded
    volumes:
      - ./home.json:/opt/keycloak/data/import/home.json:ro

""" + text[end:])
    return by_provider(keycloak_form)


def stack(s):
    """The whole stack of docs/stack.md, with another domain and without DuckDNS and Let's Encrypt."""
    here = lambda text: text.replace("{$NAME}.duckdns.org", "example.com").replace("${NAME}.duckdns.org", "example.com")
    page = block("Caddyfile, with VoidAuth")
    s.write("Caddyfile.page", page)
    s.caddyfile(here(page[page.index("\n}\n") + 3:]))
    s.write(".env", block(".env").replace("/path/to/roms", str(pathlib.Path(ARGS.roms).resolve())))
    run("bash", "-e", "-c", block("more of .env"), cwd=s.dir)
    s.more["duckdns"] = {"profiles": ["left out"]}
    s.compose(here(block("compose.yaml, with VoidAuth")))
    s.docker("build", "--quiet", "caddy")
    run("docker", "run", "--rm", "--network", "none", "-e", "NAME=example", "-e", "DUCKDNS_TOKEN=none", "-v",
        f"{s.dir}/Caddyfile.page:/etc/caddy/Caddyfile:ro", f"{s.project}-caddy", "caddy", "validate", "--config", "/etc/caddy/Caddyfile")
    said("Caddy is built with its DuckDNS module, and takes the page's Caddyfile", True)
    return by_accounts


def caddy_forward(s):
    s.authelia()
    s.caddyfile(block("Caddyfile, forward-auth"))
    s.compose(with_forward_auth(block("compose.yaml, with Authelia")))
    return by_proxy(authelia_form)


def caddy_open(s):
    s.authelia()
    s.caddyfile(block("Caddyfile, with Authelia"))
    s.compose(with_forward_auth(block("compose.yaml, with Authelia")))
    return is_open


def swag_forward(s):
    s.authelia()
    conf = block("emuserver.subdomain.conf").replace("#include /config/nginx/authelia", "include /config/nginx/authelia")
    service = swag(s, conf)
    sample = run("docker", "run", "--rm", "--entrypoint", "cat", "lscr.io/linuxserver/swag:latest",
                 "/defaults/nginx/proxy-confs/authelia.subdomain.conf.sample")
    s.write("swag/nginx/proxy-confs/authelia.subdomain.conf", sample.replace("authelia.*", "auth.*"))
    s.compose(in_place_of_caddy(with_forward_auth(block("compose.yaml, with Authelia")), service, "swag"))
    return by_proxy(authelia_form)


def traefik_forward(s):
    s.proxy = "traefik"
    s.authelia()
    labels = block("compose.yaml, at emuserver") + block("compose.yaml, forward-auth with Traefik, at emuserver")
    text = at_emuserver(with_forward_auth(block("compose.yaml, with Authelia")), labels)
    s.more["authelia"] = {"labels": block("compose.yaml, at emuserver").replace("emuserver", "authelia").replace(GAMES, AUTH)
                          .replace("8000", "9091").partition("\n")[2].replace("      - ", "").strip().splitlines()}
    s.compose(in_place_of_caddy(text, block("compose.yaml, in place of caddy", "traefik:"), "traefik"))
    return by_proxy(authelia_form)


def caddy_tinyauth(s):
    users = []
    for who, word in s.passwords.items():
        digest = run("docker", "run", "--rm", "caddy:2", "caddy", "hash-password", "--plaintext", word).strip()
        users.append(f"{who}:{digest}")
    s.caddyfile(block("Caddyfile, forward-auth").replace("authelia:9091", "tinyauth:3000").replace("/api/authz/forward-auth", "/api/auth/caddy"))
    text = with_forward_auth(block("compose.yaml, with Authelia"))
    text = text.replace("      - ./authelia/secrets/client:/run/secrets/client:ro\n", "")
    s.more["tinyauth"] = {"environment": {"TINYAUTH_APPURL": f"https://{AUTH}", "TINYAUTH_AUTH_SECURECOOKIE": "true",
                                          "TINYAUTH_AUTH_USERS": ",".join(users).replace("$", "$$")}}
    start, end = text.index("  authelia:"), text.index("  caddy:")
    s.compose(text[:start] + """  tinyauth:
    image: ghcr.io/steveiliop56/tinyauth:v5

""" + text[end:])
    return by_proxy(tinyauth_form)


SETUPS = {
    "caddy": caddy, "nginx": nginx, "swag": swag_plain, "traefik": traefik, "npm": npm,
    "caddy-authelia": caddy_authelia, "caddy-keycloak": caddy_keycloak,
    "caddy-forward": caddy_forward, "swag-forward": swag_forward, "traefik-forward": traefik_forward,
    "caddy-tinyauth": caddy_tinyauth, "caddy-open": caddy_open, "stack": stack,
}


def main():
    global ARGS
    args = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    args.add_argument("setups", nargs="*", metavar="SETUP", help=f"one of {', '.join(SETUPS)} (default: all)")
    args.add_argument("--image", required=True)
    args.add_argument("--cores", required=True)
    args.add_argument("--roms", required=True)
    args.add_argument("--name", default="emuserver-check", help="what the containers' names start with")
    args.add_argument("--idle", type=int, default=75, help="how many seconds a room is left quiet")
    args.add_argument("--logs", action="store_true", help="print the containers' logs")
    args.add_argument("--chromium", default=shutil.which("chromium") or shutil.which("google-chrome"))
    ARGS = args.parse_args()
    unknown = set(ARGS.setups) - set(SETUPS)
    assert not unknown, f"no such setup: {unknown}"
    results = {}
    for name in ARGS.setups or SETUPS:
        print(f"== {name}", flush=True)
        setup = Setup(name)
        try:
            check = SETUPS[name](setup)
            setup.up()
            if not getattr(check, "early", False):
                setup.until("emuserver answers through the proxy", lambda: setup.curl("/api/auth/config")[0] in (200, 302, 303, 307, 401))
                if "-" in name:
                    path = "/realms/home" if name == "caddy-keycloak" else "/"
                    setup.until("the sign-in page answers", lambda: setup.curl(path, url=f"https://{AUTH}")[0] in (200, 301, 302, 307))
            # Chromium drops its connections while this computer's networks change, as with a new container.
            time.sleep(5)
            with sync_playwright() as play:
                browser = Browser(play, setup)
                check(browser, setup)
                browser.browser.close()
            results[name] = True
        except Exception as e:
            results[name] = False
            print(f"FAIL {name}: {e}")
            if ARGS.logs:
                traceback.print_exc()
        finally:
            setup.down()
        sys.stdout.flush()
    print("\n".join(f"{'ok  ' if right else 'FAIL'} {name}" for name, right in results.items()))
    sys.exit(0 if all(results.values()) else 1)


if __name__ == "__main__":
    main()
