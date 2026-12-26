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
# These site-only changes landed after their corresponding Windows tags.
# Use the tagged docs for every subsequent release.
SITE_REVISIONS = {
    "v2.0.1": "a201ff1cafbf44fa09cc40615c9c0d526fadec33",
    "v2.0.2": "bb1952138bd04b91f62b9dc7d9a1f9ef0c25545a",
    "v2.0.3": "249f19a523f97b5254048673f7614ff1a04624e9",
    "v2.0.6": "07633b2183322980186962e08c47050402397ee7",
    "v3.0.0": "cc7d26c3b2bd8bf1e6a58aae09b1cba53b8be80b",
    "v5.2.15": "8bd4caca4c17be1f3e5a419eaaaeb5b79cb21d56",
}
TAG = r"v(?:0|[1-9]\d{0,4})\.(?:0|[1-9]\d{0,4})\.(?:0|[1-9]\d{0,4})"
PAGES = ("index.html", "ru/index.html", "en/index.html")
STATIC = ("ru/share.png", "en/share.png", "fonts/onest-cyrillic.woff2",
          "fonts/onest-latin.woff2", "fonts/OFL.txt", "site.js", "site.css",
          "voice-ring.webp", "mark.svg", "robots.txt", "sitemap.xml")
OPTIONAL_STATIC = ("ru/opencode-go-flow.png", "ru/api-paste-guide.png")
MIB = 1024 ** 2


class Rejected(Exception):
    pass


class ReleaseChanged(Rejected):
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
    revision = sha(json.dumps([tag, assets, body, main_head_sha(), sha(Path(__file__).read_bytes())],
                              sort_keys=True).encode())[:16]
    return tag, assets, body, revision


def main_head_sha():
    try:
        ref = json.loads(get("https://api.github.com/repos/" + REPO + "/git/ref/heads/main", 65536))
        sha_hex = ref.get("object", {}).get("sha", "")
        return sha_hex if re.fullmatch(r"[0-9a-f]{40}", sha_hex) else ""
    except Exception:
        return ""


def download(tag, assets, name):
    _, size, digest = assets[name]
    data = get(f"{GH}/releases/download/{tag}/{name}", size)
    check(len(data) == size and (not digest or digest == "sha256:" + sha(data)), "asset mismatch")
    return data


def release_help(body, tag, ru, local_notes=""):
    # Accept both localized headings and unstructured bilingual release notes.
    # Only plain text reaches the page. The link always points to the verified tag.
    groups = (
        (r"Что нового|Изменения|Примечания к (?:релизу|выпуску)", r"Первый запуск|Как начать|Установка"),
        (r"What['’]s new|Changes|Release notes", r"First launch|Getting started|Installation"),
    )
    news, setup = groups[0 if ru else 1]
    items = []
    active = False
    has_news = False
    structured = any(re.search(r"^#{1,4} +(?:" + pattern + r")\s*$", body, re.M | re.I)
                     for pair in groups for pattern in pair)
    for line in body.splitlines():
        line = line.strip()
        if line.startswith("#"):
            heading = line.lstrip("# ").strip()
            is_news = bool(re.fullmatch(news, heading, re.I))
            active = is_news or bool(re.fullmatch(setup, heading, re.I))
            has_news |= is_news
            continue
        if not line or line.startswith(("[", "<", "!", "|")) or (structured and not active):
            continue
        line = re.sub(r"\[([^]]+)\]\([^)]*\)", r"\1", line)
        line = re.sub(r"^(?:\d+[.)]|[-*])\s+", "", line).replace("**", "").replace("`", "")
        if not structured:
            if bool(re.search(r"[А-Яа-яЁё]", line)) != ru or not re.search(r"[a-zа-яё]{2}", line, re.I):
                continue
            has_news = True
        if 0 < len(line) <= 600 and "://" not in line and "<" not in line:
            items.append("<p>" + html.escape(line) + "</p>")
    # A release may only have notes in one language. Never copy a previous
    # release's translation, or interpolate release HTML into the site.
    if not items and local_notes:
        items = ["<p>" + html.escape(html.unescape(t)) + "</p>"
                 for t in re.findall(r"<p>([^<>]{1,600})</p>", local_notes)]
        has_news = bool(items)
    if not items:
        hint = ("Скачайте WinDive.exe или выберите «Проверить обновления» в приложении." if ru else
                "Download WinDive.exe or choose Check for updates in WinDive.")
        items.append("<p>" + hint + "</p>")
    caption = "Первый запуск" if ru else "First launch"
    if has_news or not items:
        caption = "Что нового" if ru else "What's new"
    more = "Открыть выпуск на GitHub" if ru else "Open release on GitHub"
    url = GH + "/releases/tag/" + tag
    link = f'<a href="{url}" rel="noopener noreferrer" target="_blank">{more} ↗</a>'
    return (f'<details id="release" class="release-help"><summary>{caption} · {tag[1:]}<span aria-hidden="true"></span>'
            f'</summary>{"".join(items[:12])}{link}</details>')


def page(text, tag, size, revision, body, ru):
    v = tag[1:]
    label = f"{size/1_000_000:.1f}"
    label = label.replace(".", ",") + " МБ" if ru else label + " MB"
    direct = f"https://windive.sayyar.space/downloads/{tag}/WinDive.exe"
    series = ".".join(v.split(".")[:2])
    text = re.sub(r"WinDive \d+\.\d+(?= — )", "WinDive " + series, text)
    original = re.search(r'class="version"[^>]*><i></i>WinDive (\d+\.\d+\.\d+)', text)[1]
    notes = re.search(r'<details id="release" class="release-help">.*?</details>', text, re.S)
    translation = notes[0] if notes and original == v and GH+"/releases/tag/"+tag+'"' in notes[0] else ""
    text = text.replace("WinDive "+original, "WinDive "+v).replace("· "+original+"<", "· "+v+"<")
    text = re.sub(r'https://windive\.sayyar\.space/downloads/(?:v[\d.]+/)?WinDive\.exe', direct, text)
    text, mirrors = re.subn(r'(<div class="mirror">WinDive [\d.]+ · )[\d.,]+ (?:MB|МБ)',
                            lambda m: m[1]+label, text)
    check(mirrors >= 1 and text.count(direct) >= 4, "missing download links")
    text = re.sub(r"blob/(?:main|v[\d.]+)/clients/windows/PORTABLE\.", f"blob/{tag}/clients/windows/PORTABLE.", text)
    def metadata(match):
        data = json.loads(match[1])
        data.update(softwareVersion=v, fileSize=str(size), downloadUrl=direct)
        return '<script type="application/ld+json">' + json.dumps(
            data, ensure_ascii=False, separators=(",", ":")) + '</script>'
    text, count = re.subn(r'<script type="application/ld\+json">(\{"@context".*?"@type":"SoftwareApplication".*?\})</script>',
                          metadata, text)
    check(count == 1 and 'id="guide-install"' in text and 'class="steps"' in text, "missing guide")
    # Replace the static Pages snapshot, including stale links from the previous release.
    text = re.sub(r'<details id="release" class="release-help">.*?</details>\s*', '', text, flags=re.S)
    text = text.replace('/screens/', '/walkthrough/')
    text = text.replace('<div class="steps">',release_help(body, tag, ru, translation)+'\n<div class="steps">',1)
    text = re.sub(r'(walkthrough/(?:ru|en)-(?:home|setup|settings)\.png|ru/(?:opencode-go-flow|api-paste-guide)\.png|site\.(?:css|js)|orbit\.js)(?:\?[^"]*)?"',
                  lambda m: m[1]+'?v='+revision[:12]+'"', text)
    return text


def put(directory, name, data):
    p = directory / name
    p.parent.mkdir(exist_ok=True, parents=True)
    p.write_bytes(data)


def render(stage, tag, size, revision, body, source):
    # Only copy explicitly named website files. Never extract or run a release archive.
    with zipfile.ZipFile(io.BytesIO(source)) as bundle:
        def asset(name):
            path, = [p for p in bundle.namelist() if p.partition("/")[2] == "docs/" + name]
            check(bundle.getinfo(path).file_size <= 5*MIB, "oversized site asset")
            return bundle.read(path)

        # Pre-loop tags have no shared score. Abort staging if newer markup and assets disagree.
        needs_score = b'orbit.js?' in asset("index.html")
        if needs_score:
            score = asset("orbit.js")
            if b"orbit-15-squall.mp3" in score:
                put(stage, "orbit-15-squall.mp3", asset("orbit-15-squall.mp3"))
            put(stage, "orbit.js", score)
            if b"/orbit-link.html" in score:
                relay = asset("orbit-link.html")
                check(b'src="/orbit.js?' in relay, "missing companion script")
                put(stage, "orbit-link.html", re.sub(rb'orbit\.js\?[^"]*', b"orbit.js?v=" + revision[:12].encode(), relay))
        for name in STATIC:
            data = asset(name)
            if name == "site.css" and b".release-help" not in data:
                data += b"""
.release-help{font-size:16px;margin:26px 0 0;line-height:1.6;max-width:760px}
.release-help summary{color:#ff6371;cursor:pointer}
.release-help p{padding:0;margin:12px 0;color:#dfdfe4}
.release-help a{text-decoration:underline;text-underline-offset:4px}
.release-help a{display:inline-block;margin-bottom:18px}
"""
            put(stage, name, data)
        for name in OPTIONAL_STATIC:
            matches = [p for p in bundle.namelist() if p.partition("/")[2] == "docs/" + name]
            if len(matches) == 1:
                check(bundle.getinfo(matches[0]).file_size <= 5*MIB, "oversized optional asset")
                put(stage, name, bundle.read(matches[0]))
        # Artwork follows UI changes, not every bugfix. Keep its true version
        # and verify all six images against the manifest from the same archive.
        images = "walkthrough" if tag == "v2.0.1" else "screens"
        screen_version = tag[1:]
        if images == "screens":
            gallery = asset("screens/gallery.txt").decode("utf-8-sig").splitlines()
            stamp = re.fullmatch(r"(\S+) [A-Fa-f0-9]{64}", gallery[0] if gallery else "")
            check(stamp is not None and len(gallery) == 7, "invalid gallery manifest")
            screen_version = stamp[1]
            check(version("v" + screen_version) <= version(tag), "gallery newer than release")
        for name in PAGES:
            ru = name.startswith("ru/")
            page_html = page(asset(name).decode("utf-8"), tag, size, revision, body, ru)
            if screen_version != tag[1:]:
                label = "Снимки из версии " if ru else "Screenshots from "
                page_html = re.sub(r'(<div class="kicker">[^<]*? · )' + re.escape(tag[1:]) + r'(?=</div>)',
                                   lambda m: m[1]+label+screen_version, page_html)
                page_html = page_html.replace('alt="WinDive '+tag[1:]+' · ', 'alt="WinDive '+screen_version+' · ')
            check(('orbit.js?' in page_html) == needs_score, "inconsistent audio bundle")
            put(stage, name, page_html.encode())
        for lang in ("ru", "en"):
            for view in ("home", "setup", "settings"):
                name = f"{lang}-{view}.png"
                data = asset(f"{images}/{name}")
                check(data.startswith(b"\x89PNG\r\n\x1a\n"), "invalid screenshot")
                if images == "screens":
                    check(sha(data).upper() + "  " + name in gallery, "screenshot mismatch")
                put(stage, "walkthrough/" + name, data)


def render_sayyar_view(stage, revision):
    """Build the same-document view from the final localized release pages."""
    view = stage / "sayyar-view"
    view.mkdir()
    js = (stage / "site.js").read_text(encoding="utf-8")
    check("function mountWinDive(host)" in js, "missing in-page WinDive support")
    pages = {}
    for lang in ("ru", "en"):
        source = (stage / lang / "index.html").read_text(encoding="utf-8")
        title = re.search(r"<title>([^<]+)</title>", source)
        body = re.search(r'<body id="top">(.*?)</body>', source, re.S)
        check(title and body and "<script" not in body[1].lower(), "invalid WinDive body")
        content = body[1].replace('src="../', 'src="/windive/live/')
        content = content.replace('href="../ru/"', 'href="/windive/ru/"')
        content = content.replace('href="../en/"', 'href="/windive/en/"')
        check('src="../' not in content and "WinDive.exe" in content, "missing WinDive resources")
        pages[lang] = {"title": html.unescape(title[1]), "body": content}
    # No download copies, tracking, second audio engine, or cross-site requests.
    module = ("export const pages=" + json.dumps(pages, ensure_ascii=False) + ";\n"
              "export const revision=" + json.dumps(revision) + ";\n"
              + js + "\nexport {mountWinDive};\n")
    put(view, "page.mjs", module.encode())
    for name in (*STATIC, *OPTIONAL_STATIC, *("walkthrough/" + f.name for f in (stage / "walkthrough").glob("*.png"))):
        if name.endswith((".woff2", ".png", ".svg", ".webp", ".css")) and (stage / name).is_file():
            (view / name).parent.mkdir(exist_ok=True, parents=True)
            os.link(stage / name, view / name)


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
    try:
        publish_current()
    except ReleaseChanged:
        # A new latest arrived while staging. Start over with fresh checksums.
        print("Latest changed during download, retrying once")
        publish_current()


def publish_current():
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
    main_sha = main_head_sha()
    refs = [SITE_REVISIONS[tag]] if tag in SITE_REVISIONS else ([main_sha, "refs/tags/"+tag] if main_sha else ["refs/tags/"+tag])
    with tempfile.TemporaryDirectory(prefix=".build-", dir=ROOT) as tmp:
        stage = Path(tmp)
        last_err = None
        for ref in refs:
            try:
                source = get(f"https://codeload.github.com/{REPO}/zip/{ref}", 48*MIB)
                render(stage, tag, len(exe), rev, body, source)
                last_err = None
                break
            except Exception as err:
                last_err = err
                for child in list(stage.iterdir()):
                    shutil.rmtree(child) if child.is_dir() else child.unlink()
        if last_err is not None:
            raise last_err
        render_sayyar_view(stage, rev)
        put(stage, f"downloads/{tag}/WinDive.exe", exe)
        os.link(stage / "downloads" / tag / "WinDive.exe", stage / "downloads/WinDive.exe")
        if previous and tag != old_tag:
            # One previous permalink for tabs opened immediately before the swap.
            old = current / "downloads" / old_tag / "WinDive.exe"
            if old.is_file():
                (stage / "downloads" / old_tag).mkdir()
                os.link(old, stage / "downloads" / old_tag / "WinDive.exe")
        if release_info()[-1] != rev:
            raise ReleaseChanged("latest changed during download")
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
