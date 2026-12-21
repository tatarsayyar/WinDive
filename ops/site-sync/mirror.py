"""Publish the latest stable WinDive release. No repository credentials or code execution."""
import base64
import hashlib
import html
import io
import json
import os
from pathlib import Path
import re
import shutil
import sys
import tempfile
import urllib.request
import xml.etree.ElementTree as ET
import zipfile

from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.asymmetric import padding, rsa

ROOT = Path("/srv/sites/windive-mirror")
PUB = Path(__file__).with_name("updates.pub")
PRODUCT = "WinDive-Rust-Windows-x64"
PUBLISHER = "2a8620eabd5b1c6944c3c29423850a6c84775e1283ae88434e3acb38ee04ff1d"
REPO = "tatarsayyar/WinDive"
GH = "https://github.com/" + REPO
API = "https://api.github.com/repos/" + REPO + "/releases/latest"
# The bilingual guide was published just after v2.0.1. Subsequent tags contain it.
BOOTSTRAP = "a201ff1cafbf44fa09cc40615c9c0d526fadec33"
TAG = r"v(?:0|[1-9]\d{0,4})\.(?:0|[1-9]\d{0,4})\.(?:0|[1-9]\d{0,4})"
PAGES = ("index.html", "ru/index.html", "en/index.html")
STATIC = ("ru/share.png", "en/share.png", "fonts/onest-cyrillic.woff2",
          "fonts/onest-latin.woff2", "fonts/OFL.txt", "site.js", "site.css",
          "voice-ring.webp", "mark.svg", "robots.txt", "sitemap.xml")
MIB = 1024 ** 2


class Rejected(Exception):
    pass


def check(condition, reason):
    if not condition:
        raise Rejected(reason)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def get(url, limit):
    req = urllib.request.Request(url, headers={"User-Agent": "WinDive-site-mirror/1"})
    with urllib.request.urlopen(req, timeout=35) as response:
        check(response.status == 200 and response.url.startswith("https://"), "bad HTTP response")
        data = response.read(limit + 1)
    check(0 < len(data) <= limit, "unexpected download size")
    return data


def version(tag):
    check(re.fullmatch(TAG, tag, re.ASCII), "not a stable tag")
    return tuple(map(int, tag[1:].split(".")))


def authenticate(tag, exe, feed, sums, key):
    key = key.strip()
    check(sha(key) == PUBLISHER, "publisher mismatch")
    pub = ET.fromstring(key)

    def number(name):
        return int.from_bytes(base64.b64decode(pub.findtext(name), validate=True), "big")

    rsa_key = rsa.RSAPublicNumbers(number("Exponent"), number("Modulus")).public_key()
    digest = sha(exe).upper()
    manifest = json.loads(feed)
    check(manifest["product"] == PRODUCT and manifest["version"] == tag[1:] and
          manifest["sha256"] == digest, "manifest mismatch")
    check(exe.startswith(b"MZ"), "not a Windows executable")
    for name, data in (("WinDive.exe", exe), ("WinDive-Rust.json", feed)):
        check((sha(data) + "  " + name).lower() in sums.decode("utf-8-sig").lower().splitlines(),
              "checksum mismatch")
    signed = f"{PRODUCT}\n{tag[1:]}\n{digest}".encode("ascii")
    rsa_key.verify(base64.b64decode(manifest["signature"], validate=True),
                   signed, padding.PKCS1v15(), hashes.SHA256())


def release_info():
    info = json.loads(get(API, MIB))
    tag = info["tag_name"]
    version(tag)
    check(not info["draft"] and not info["prerelease"] and info["published_at"], "not published")
    assets = {}
    for name, limit in (("WinDive.exe", 15*MIB), ("WinDive-Rust.json", 65536), ("SHA256SUMS.txt", 65536)):
        item, = [a for a in info["assets"] if a["name"] == name]
        check(item["state"] == "uploaded" and 0 < item["size"] <= limit, "invalid asset")
        assets[name] = (item["id"], item["size"], item.get("digest"))
    body = info.get("body") or ""
    revision = sha(json.dumps([tag, assets, body, sha(Path(__file__).read_bytes())],
                              sort_keys=True).encode())[:16]
    return tag, assets, body, revision


def download(tag, assets, name):
    _, size, digest = assets[name]
    data = get(f"{GH}/releases/download/{tag}/{name}", size)
    check(len(data) == size and (not digest or digest == "sha256:" + sha(data)), "asset mismatch")
    return data


def release_help(body, tag, ru):
    # Only plain text from the localized first-launch section. No remote HTML or links.
    heading = r"Первый запуск|Как начать|Установка" if ru else r"First launch|Getting started|Installation"
    block = re.search(r"^#{1,4} +(?:" + heading + r")[ \t]*\r?\n(.*?)(?=^#|\Z)", body, re.M | re.S | re.I)
    items = []
    if block:
        for line in block[1].splitlines():
            line = line.strip()
            if not line or line.startswith(("[", "<", "!", "|")):
                continue
            line = re.sub(r"\[([^]]+)\]\([^)]*\)", r"\1", line)
            line = re.sub(r"^(?:\d+[.)]|[-*])\s+", "", line).replace("**", "").replace("`", "")
            if len(line) <= 600 and "://" not in line and "<" not in line:
                items.append("<p>" + html.escape(line) + "</p>")
    caption = "Первый запуск" if ru else "First launch"
    more = "Описание выпуска на GitHub" if ru else "Release notes on GitHub"
    url = GH + "/releases/tag/" + tag
    link = f'<a href="{url}" rel="noopener noreferrer" target="_blank">{more} ↗</a>'
    if not items:
        return f'<p class="mirror">{link}</p>'
    return (f'<details class="release-help"><summary>{caption} · {tag[1:]}<span aria-hidden="true"></span>'
            f'</summary>{"".join(items[:6])}{link}</details>')


def page(text, tag, size, digest, body, ru):
    v = tag[1:]
    label = f"{size/1_000_000:.1f}"
    label = label.replace(".", ",") + " МБ" if ru else label + " MB"
    direct = f"https://windive.sayyar.space/downloads/{tag}/WinDive.exe"
    original = re.search(r'class="version"[^>]*><i></i>WinDive (\d+\.\d+\.\d+)', text)[1]
    text = text.replace("WinDive "+original, "WinDive "+v).replace("· "+original+"<", "· "+v+"<")
    text = re.sub(r'https://windive\.sayyar\.space/downloads/(?:v[\d.]+/)?WinDive\.exe', direct, text)
    text, mirrors = re.subn(r'(<div class="mirror">WinDive [\d.]+ · )[\d.,]+ (?:MB|МБ)',
                            lambda m: m[1]+label, text)
    check(mirrors >= 1 and text.count(direct) >= 4, "missing download links")
    text = text.replace("blob/main/clients/windows/PORTABLE.", f"blob/{tag}/clients/windows/PORTABLE.")
    def metadata(match):
        data = json.loads(match[1])
        data.update(softwareVersion=v, fileSize=str(size), downloadUrl=direct)
        return '<script type="application/ld+json">' + json.dumps(
            data, ensure_ascii=False, separators=(",", ":")) + '</script>'
    text, count = re.subn(r'<script type="application/ld\+json">(\{"@context".*?"@type":"SoftwareApplication".*?\})</script>',
                          metadata, text)
    check(count == 1 and 'id="guide-install"' in text and 'class="steps"' in text, "missing guide")
    text = text.replace('<div class="steps">',release_help(body, tag, ru)+'\n<div class="steps">',1)
    text = re.sub(r'(walkthrough/(?:ru|en)-(?:home|setup|settings)\.png|site\.(?:css|js))(?:\?[^"]*)?"',
                  lambda m: m[1]+'?v='+digest[:12]+'"', text)
    return text


def put(directory, name, data):
    p = directory / name
    p.parent.mkdir(exist_ok=True, parents=True)
    p.write_bytes(data)


def render(stage, tag, size, digest, body, source):
    # Only copy explicitly named website files. Never extract or run a release archive.
    with zipfile.ZipFile(io.BytesIO(source)) as bundle:
        def asset(name):
            path, = [p for p in bundle.namelist() if p.partition("/")[2] == "docs/" + name]
            check(bundle.getinfo(path).file_size <= 5*MIB, "oversized site asset")
            return bundle.read(path)

        for name in STATIC:
            data = asset(name)
            if name == "site.css":
                data += b"""
.release-help{font-size:16px;margin:26px 0 0;line-height:1.6;max-width:760px}
.release-help summary{color:#ff6371;cursor:pointer}
.release-help p{padding:0;margin:12px 0;color:#dfdfe4}
.release-help a{text-decoration:underline;text-underline-offset:4px}
.release-help a{display:inline-block;margin-bottom:18px}
"""
            put(stage, name, data)
        for name in PAGES:
            page_html = page(asset(name).decode("utf-8"), tag, size, digest, body, name.startswith("ru/"))
            put(stage, name, page_html.encode())
        images = "walkthrough" if tag == "v2.0.1" else "screens"
        if images == "screens":
            gallery = asset("screens/gallery.txt").decode("utf-8-sig").splitlines()
            check(gallery[0].split()[0] == tag[1:], "screenshots belong to another release")
        for lang in ("ru", "en"):
            for view in ("home", "setup", "settings"):
                name = f"{lang}-{view}.png"
                data = asset(f"{images}/{name}")
                check(data.startswith(b"\x89PNG\r\n\x1a\n"), "invalid screenshot")
                if images == "screens":
                    check(sha(data).upper() + "  " + name in gallery, "screenshot mismatch")
                put(stage, "walkthrough/" + name, data)


def activate(root, stage, name, previous):
    dest = root / name
    check(not dest.exists(), "duplicate snapshot")
    stage.chmod(0o755)
    stage.rename(dest)
    swap = root / ".next"
    swap.unlink(missing_ok=True)
    swap.symlink_to(name)
    swap.replace(root / "current")
    # Never prune hand-managed releases, or the most recent rollback.
    for old in root.iterdir():
        if (old.name not in (name, previous) and re.fullmatch(TAG+r"-[a-f0-9]{16}-[a-z0-9_]{8}", old.name)
                and old.is_dir() and not old.is_symlink()):
            shutil.rmtree(old)


def publish():
    os.umask(0o022)
    tag, assets, body, rev = release_info()
    current = ROOT / "current"
    previous = current.readlink().as_posix() if current.is_symlink() else ""
    if previous:
        check(re.fullmatch(TAG+r"-[a-f0-9]{16}-[a-z0-9_]{8}", previous), "unexpected current path")
        old_tag, old_rev, _ = previous.split("-")
        check(version(tag) >= version(old_tag), "downgrade rejected")
        if tag == old_tag and rev == old_rev:
            installed = current / "downloads" / tag / "WinDive.exe"
            digest = assets["WinDive.exe"][2]
            if installed.is_file() and installed.stat().st_size == assets["WinDive.exe"][1] and (
                    not digest or "sha256:"+sha(installed.read_bytes()) == digest):
                print("Already current", tag)
                return
    feed = download(tag, assets, "WinDive-Rust.json")
    sums = download(tag, assets, "SHA256SUMS.txt")
    exe = download(tag, assets, "WinDive.exe")
    authenticate(tag, exe, feed, sums, PUB.read_bytes())
    ref = BOOTSTRAP if tag == "v2.0.1" else "refs/tags/"+tag
    source = get(f"https://codeload.github.com/{REPO}/zip/{ref}", 48*MIB)
    with tempfile.TemporaryDirectory(prefix=".build-", dir=ROOT) as tmp:
        stage = Path(tmp)
        render(stage, tag, len(exe), sha(exe), body, source)
        put(stage, f"downloads/{tag}/WinDive.exe", exe)
        os.link(stage / "downloads" / tag / "WinDive.exe", stage / "downloads/WinDive.exe")
        if previous and tag != old_tag:
            # One previous permalink for tabs opened immediately before the swap.
            old = current / "downloads" / old_tag / "WinDive.exe"
            if old.is_file():
                (stage / "downloads" / old_tag).mkdir()
                os.link(old, stage / "downloads" / old_tag / "WinDive.exe")
        check(release_info()[-1] == rev, "latest changed during download")
        activate(ROOT, stage, tag+"-"+rev+"-"+stage.name[-8:], previous)
    print("Verified and published", tag, len(exe), sha(exe))


if __name__ == "__main__":
    try:
        publish()
    except Exception as error:
        # Do not log redirect URLs, remote payloads, or environment variables.
        reason = str(error) if isinstance(error, Rejected) else ""
        print("Mirror failed:", type(error).__name__, reason[:80], file=sys.stderr)
        sys.exit(1)
