"""Sign in with ChatGPT for local OSS clients. Never read Codex or browser credentials."""
import base64
import ctypes as c
import hashlib
import json
import os
import secrets
import sys
import tempfile
import time
import uuid
from http.server import BaseHTTPRequestHandler, HTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlencode, urlsplit

import httpx
import jwt

ISSUER = "https://auth.openai.com"
AUTH = ISSUER + "/api/accounts/authorize"
TOKEN = ISSUER + "/api/accounts/oauth/token"
API = "https://api.openai.com/v1"
DIRECT = "chatgpt.tokens.use.direct"
SCOPE = "openid profile email offline_access resource.invoke " + DIRECT
DYNAMIC = "dynamic_agent_client"


def home():
    return Path(os.environ["LOCALAPPDATA"]) / "Freefall" / "Desktop"


class Blob(c.Structure):
    _fields_ = [("size", c.c_uint32), ("ptr", c.c_void_p)]


def protect(data, decode=False):
    src = Blob(len(data), c.cast(c.c_char_p(data), c.c_void_p))
    dest = Blob()
    api = c.windll.crypt32
    fn = api.CryptUnprotectData if decode else api.CryptProtectData
    if not fn(c.byref(src), None, None, None, None, 1, c.byref(dest)):
        raise OSError("Windows DPAPI")
    try:
        return c.string_at(dest.ptr, dest.size)
    finally:
        c.memset(dest.ptr, 0, dest.size)
        c.windll.kernel32.LocalFree(c.c_void_p(dest.ptr))


def read(name):
    path = home() / name
    return json.loads(protect(path.read_bytes(), True)) if path.exists() else {}


def write(name, data):
    folder = home()
    folder.mkdir(parents=True, exist_ok=True)
    encrypted = protect(json.dumps(data).encode())
    with tempfile.NamedTemporaryFile(dir=folder, delete=False) as f:
        f.write(encrypted)
    try:
        os.replace(f.name, folder / name)
    finally:
        Path(f.name).unlink(missing_ok=True)


def checked(response):
    response.raise_for_status()
    return response.json()


def discovery():
    doc = checked(httpx.get(ISSUER + "/.well-known/openid-configuration", timeout=12))
    if doc.get("issuer", "").rstrip("/") != ISSUER:
        raise ValueError("issuer")
    return doc


def trusted(url):
    if not url.startswith(ISSUER + "/"):
        raise ValueError("endpoint")
    return url


def validate_identity(token, issued, nonce):
    jwks = checked(httpx.get(trusted(discovery()["jwks_uri"]), timeout=12))
    key = jwt.PyJWKSet.from_dict(jwks)[jwt.get_unverified_header(token)["kid"]]
    claims = jwt.decode(token, key.key, algorithms=["RS256"], audience=issued, issuer=ISSUER,
                        options={"require": ["sub", "exp", "iat", "nonce"]})
    if not secrets.compare_digest(claims["nonce"], nonce) or claims.get("azp", issued) != issued:
        raise ValueError("identity")
    return claims["sub"]


def auth_request(reg, redirect):
    verifier = secrets.token_urlsafe(48)
    params = dict(client_id=reg.get("client_id", DYNAMIC), response_type="code", redirect_uri=redirect,
                  resource=API, scope=SCOPE, ext_agent_host_id=reg["host"], state=secrets.token_urlsafe(32),
                  nonce=secrets.token_urlsafe(32), code_challenge_method="S256",
                  code_challenge=base64.urlsafe_b64encode(hashlib.sha256(verifier.encode()).digest()).decode().rstrip("="))
    if params["client_id"] == DYNAMIC:
        params["agent_name_hint"] = "WinDive"
    return params, verifier


def exchange(form, previous=None):
    tokens = checked(httpx.post(TOKEN, data={**form, "resource": API}, timeout=18))
    previous = previous or {}
    scopes = tokens.get("scope", previous.get("scope", ""))
    if not {DIRECT, "resource.invoke"}.issubset(scopes.split()):
        raise PermissionError("ChatGPT plan permission missing")
    if not tokens.get("access_token") or tokens.get("token_type", "Bearer").lower() != "bearer":
        raise ValueError("token")
    return dict(client_id=form["client_id"], access_token=tokens["access_token"],
                expires=time.time() + int(tokens["expires_in"]), scope=scopes,
                refresh_token=tokens.get("refresh_token") or previous.get("refresh_token"),
                id_token=tokens.get("id_token"), subject=previous.get("subject"))


def login():
    reg = read("chatgpt-host.dpapi") or {"host": uuid.uuid4().urn}
    write("chatgpt-host.dpapi", reg)
    result = {}

    class Handler(BaseHTTPRequestHandler):
        def setup(self):
            super().setup()
            self.connection.settimeout(4)

        def log_message(self, *_):
            pass

        def do_GET(self):
            path = urlsplit(self.path)
            query = parse_qs(path.query)
            if (self.headers.get("Host") != urlsplit(redirect).netloc or path.path != "/auth/callback"
                    or query.get("state") != [params["state"]]):
                self.send_error(400)
                return
            result.update(query)
            self.send_response(200)
            self.send_header("Cache-Control", "no-store")
            self.send_header("Content-Type", "text/plain; charset=utf-8")
            self.end_headers()
            self.wfile.write("Вернитесь в WinDive для проверки подключения.".encode())

    with HTTPServer(("127.0.0.1", 0), Handler) as server:
        server.timeout = 1
        server.socket.settimeout(1)
        redirect = f"http://127.0.0.1:{server.server_port}/auth/callback"
        params, verifier = auth_request(reg, redirect)
        # Only invoked when the user chooses Sign in in their own installation.
        os.startfile(AUTH + "?" + urlencode(params))
        deadline = time.monotonic() + 240
        while not result and time.monotonic() < deadline:
            server.handle_request()
    if "error" in result or len(result.get("code", [])) != 1:
        raise ValueError("cancelled")
    issued = result.get("client_id", [reg.get("client_id")])[0]
    if not issued or issued == DYNAMIC or issued != reg.get("client_id", issued):
        raise ValueError("registration")
    write("chatgpt-host.dpapi", dict(reg, client_id=issued))
    current = exchange(dict(grant_type="authorization_code", code=result["code"][0], client_id=issued,
                            redirect_uri=redirect, code_verifier=verifier))
    current["subject"] = validate_identity(current.pop("id_token"), issued, params["nonce"])
    write("chatgpt-plan.dpapi", current)


def access_token():
    session = read("chatgpt-plan.dpapi")
    if not session.get("subject") or DIRECT not in session.get("scope", "").split():
        raise PermissionError("Sign in with ChatGPT")
    if session["expires"] < time.time() + 90:
        if not session.get("refresh_token"):
            raise PermissionError("Sign in with ChatGPT")
        session = exchange(dict(client_id=session["client_id"], grant_type="refresh_token",
                                refresh_token=session["refresh_token"]), session)
        if session.get("id_token"):
            session.pop("id_token")
        write("chatgpt-plan.dpapi", session)
    return session["access_token"]


def catalog():
    response = checked(httpx.get(API + "/models", headers={"Authorization": "Bearer " + access_token()}, timeout=15))
    return [{"slug": m["slug"], "label": m.get("display_name") or m["slug"]}
            for m in response["models"] if m.get("visibility") == "list" and m.get("slug")]


def logout():
    session = read("chatgpt-plan.dpapi")
    try:
        if session.get("refresh_token"):
            httpx.post(trusted(discovery()["revocation_endpoint"]), timeout=10, data=dict(
                token=session["refresh_token"], token_type_hint="refresh_token",
                client_id=session["client_id"])).raise_for_status()
    finally:
        (home() / "chatgpt-plan.dpapi").unlink(missing_ok=True)


def main(action):
    try:
        if action == "logout":
            logout()
        elif action in ("login", "models"):
            if action == "login":
                login()
            models = catalog()
            if not models:
                return 3
            print(json.dumps(models))
        else:
            return 2
        return 0
    except PermissionError:
        return 4
    except Exception:
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1]))
