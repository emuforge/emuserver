#!/usr/bin/env python3
"""Checks the page's sign-in with an OpenID Connect provider in Chromium, against the server and a
made-up provider on loopback that signs its ID tokens with ES256: the provider's button, a login that
comes back an admin, a new login that waits for an admin, `#root`, a refusal, and a page that goes to
the provider at once without going round in circles when the provider is away.

It needs Playwright for Python, `cryptography`, the server (`cargo build -p emuserver`) and the
page's wasm in `web/`. No games are needed.
"""
import argparse
import base64
import json
import os
import pathlib
import socket
import subprocess
import tempfile
import threading
import time
import urllib.parse
import urllib.request
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.hazmat.primitives.asymmetric.utils import decode_dss_signature
from playwright.sync_api import sync_playwright

REPO = pathlib.Path(__file__).resolve().parent.parent
CHROMIUM = None
KEY = ec.generate_private_key(ec.SECP256R1())
NUMS = KEY.public_key().public_numbers()


def b64(data):
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def free_port():
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


STATE = {"user": {"sub": "a-1", "preferred_username": "alice", "groups": ["admins"]}, "nonce": ""}


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass

    def answer(self, body, status=200, headers=()):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        for k, v in headers:
            self.send_header(k, v)
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        iss = f"http://127.0.0.1:{self.server.server_port}"
        url = urllib.parse.urlparse(self.path)
        q = dict(urllib.parse.parse_qsl(url.query))
        if url.path == "/.well-known/openid-configuration":
            self.answer({"issuer": iss, "authorization_endpoint": f"{iss}/authorize",
                         "token_endpoint": f"{iss}/token", "jwks_uri": f"{iss}/jwks",
                         "end_session_endpoint": f"{iss}/logout"})
        elif url.path == "/jwks":
            self.answer({"keys": [{"kty": "EC", "crv": "P-256", "kid": "k1", "alg": "ES256",
                                   "x": b64(NUMS.x.to_bytes(32, "big")), "y": b64(NUMS.y.to_bytes(32, "big"))}]})
        elif url.path == "/authorize":
            STATE["nonce"] = q["nonce"]
            back = f"{q['redirect_uri']}?code=abc&state={urllib.parse.quote(q['state'])}"
            self.answer({}, 302, [("location", back)])
        else:
            self.answer({}, 404)

    def do_POST(self):
        iss = f"http://127.0.0.1:{self.server.server_port}"
        self.rfile.read(int(self.headers.get("content-length", 0)))
        claims = dict(STATE["user"], iss=iss, aud="emuserver", exp=int(time.time()) + 300,
                      iat=int(time.time()), nonce=STATE["nonce"])
        head = b64(json.dumps({"alg": "ES256", "kid": "k1"}).encode())
        body = b64(json.dumps(claims).encode())
        r, s = decode_dss_signature(KEY.sign(f"{head}.{body}".encode(), ec.ECDSA(hashes.SHA256())))
        sig = b64(r.to_bytes(32, "big") + s.to_bytes(32, "big"))
        self.answer({"access_token": "at", "token_type": "Bearer", "id_token": f"{head}.{body}.{sig}"})


def start_server(env):
    port = free_port()
    data = tempfile.TemporaryDirectory(prefix="emuserver-signin-")
    for sub in ("library",):
        os.makedirs(os.path.join(data.name, sub), exist_ok=True)
    url = f"http://127.0.0.1:{port}"
    full = dict(os.environ, EMUSERVER_BIND=f"127.0.0.1:{port}", EMUSERVER_DATA_DIR=os.path.join(data.name, "data"),
                EMUSERVER_ROMS_DIR=os.path.join(data.name, "library"), EMUSERVER_CORES_DIR=str(REPO / "cores"),
                EMUSERVER_CORE_DOWNLOADS="off", EMUSERVER_PUBLIC_URL=url, **env)
    child = subprocess.Popen([str(REPO / "target/debug/emuserver")], env=full,
                             stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    for _ in range(300):
        try:
            urllib.request.urlopen(f"{url}/api/auth/config")
            break
        except Exception:
            time.sleep(0.05)
    root = open(os.path.join(data.name, "data/root_key")).read().strip()
    return child, url, root, data


def main():
    global CHROMIUM
    args = argparse.ArgumentParser(description=__doc__)
    args.add_argument("--chromium", help="the browser to run (default: Playwright's own)")
    args.add_argument("--web", default=str(REPO / "web"), help="the folder of the page")
    args = args.parse_args()
    CHROMIUM = args.chromium
    os.environ["EMUSERVER_WEB_DIR"] = args.web
    provider = ThreadingHTTPServer(("127.0.0.1", 0), Provider)
    threading.Thread(target=provider.serve_forever, daemon=True).start()
    issuer = f"http://127.0.0.1:{provider.server_port}"
    env = dict(EMUSERVER_OIDC_ISSUER=issuer, EMUSERVER_OIDC_CLIENT_ID="emuserver", EMUSERVER_OIDC_CLIENT_SECRET="s",
               EMUSERVER_OIDC_LABEL="Pocket ID", EMUSERVER_ADMIN_GROUP="admins")
    child, url, root, data = start_server(env)
    results = []

    def check(name, ok, detail=""):
        results.append((name, bool(ok)))
        print(("PASS " if ok else "FAIL ") + name + (f": {detail}" if detail and not ok else ""))

    try:
        with sync_playwright() as p:
            browser = p.chromium.launch(executable_path=CHROMIUM, args=["--use-gl=swiftshader", "--enable-unsafe-swiftshader"])

            def visible(page, sel):
                return page.locator(sel).is_visible()

            page = browser.new_context().new_page()
            page.goto(url)
            page.wait_for_selector("#oidc-signin:not(.hidden)", timeout=10000)
            check("the page offers the provider", page.locator("#oidc-signin").inner_text() == "Sign in with Pocket ID")
            check("the key's field is hidden while a provider is offered", not visible(page, "#key-signin"))
            page.click("#oidc-signin")
            page.wait_for_url(f"{url}/", timeout=10000)
            page.wait_for_timeout(1500)
            me = page.evaluate("fetch('api/me').then(r => r.json())")
            check("alice comes back signed in, an admin", me.get("authenticated") and me.get("is_admin") and me.get("via") == "oidc", me)
            try:
                page.wait_for_selector("#login-overlay", state="hidden", timeout=20000)
            except Exception:
                pass
            check("the sign-in screen is gone", not visible(page, "#login-overlay"))

            STATE["user"] = {"sub": "b-1", "preferred_username": "bob", "groups": ["players"]}
            page = browser.new_context().new_page()
            page.goto(url)
            page.click("#oidc-signin")
            page.wait_for_selector("#login-wait:not(.hidden)", timeout=10000)
            text = page.locator("#login-wait").inner_text()
            check("bob is told to wait for an admin", "has to let you in" in text and "bob" in text, text)
            check("a held login is offered to sign out", visible(page, "#login-again"))
            page.click("#login-again")
            page.wait_for_selector("#oidc-signin:not(.hidden)", timeout=10000)
            check("signed out, the provider is offered again", True)

            page = browser.new_context().new_page()
            page.goto(f"{url}/#root")
            page.wait_for_selector("#key-signin:not(.hidden)", timeout=10000)
            check("#root shows the key's field", visible(page, "#key-input"))
            page.fill("#key-input", root)
            page.click("#key-signin button[type=submit]")
            page.wait_for_timeout(1500)
            me = page.evaluate("fetch('api/me').then(r => r.json())")
            check("the root key signs in", me.get("profile_id") == "admin", me)

            # The admin lets bob in from the settings.
            page.wait_for_function("window.__emuserver?.connected()", timeout=30000)
            seen = lambda name: [t["rect"] for t in page.evaluate("window.__emuserver.inspect()")["texts"]
                                 if t["text"] == name and 90 < t["rect"][1] < page.viewport_size["height"] - 90]

            def press(name):
                for _ in range(100):
                    if found := seen(name):
                        x, y, w, h = found[-1]
                        page.mouse.click(x + w / 2, y + h / 2)
                        page.wait_for_timeout(500)
                        return
                    page.mouse.move(800, 400)
                    page.mouse.wheel(0, 300)
                    page.wait_for_timeout(100)
                raise AssertionError(f"there is no {name!r} on the screen")

            page.wait_for_timeout(1000)
            settings = [e for e in page.evaluate("window.__emuserver.inspect()")["elements"] if e.get("label") == "Settings"]
            x, y, w, h = settings[0]["rect"]
            page.mouse.click(x + w / 2, y + h / 2)
            page.wait_for_timeout(500)
            press("Server")
            press("Approve")
            bob = lambda: next(one for one in page.evaluate("fetch('api/server/signin').then(r => r.json())")["logins"]
                               if one["login"] == "bob")
            check("Approve in the settings lets bob in", not bob()["held"], bob())

            page = browser.new_context().new_page()
            page.goto(f"{url}/#signin-error=bound")
            page.wait_for_selector("#oidc-signin:not(.hidden)", timeout=10000)
            check("a refusal is said", "another account" in page.locator("#login-error").inner_text())
            browser.close()
    finally:
        child.terminate()
        child.wait()

    # A page that goes to the provider at once, with the provider away, comes back once and stays.
    child, url, root, data2 = start_server(dict(env, EMUSERVER_OIDC_ISSUER="http://127.0.0.1:1", EMUSERVER_AUTO_SIGN_IN="oidc"))
    try:
        with sync_playwright() as p:
            browser = p.chromium.launch(executable_path=CHROMIUM)
            page = browser.new_context().new_page()
            seen = []
            page.on("framenavigated", lambda f: f == page.main_frame and seen.append(f.url))
            page.goto(url)
            page.wait_for_selector("#login-error:has-text('could not be reached')", timeout=15000)
            page.wait_for_timeout(1500)
            check("auto sign-in went to the provider", any("api/auth/oidc/login" in u for u in seen), seen)
            check("and came back once, without a loop", sum("api/auth/oidc/login" in u for u in seen) == 1, seen)
            browser.close()
    finally:
        child.terminate()
        child.wait()
    provider.shutdown()
    passed = sum(ok for _, ok in results)
    print(f"{passed}/{len(results)} passed")
    raise SystemExit(0 if passed == len(results) else 1)


if __name__ == "__main__":
    main()
