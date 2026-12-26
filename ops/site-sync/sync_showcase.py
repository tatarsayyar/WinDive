"""Deterministically sync WinDive READMEs, HISTORY.md, and docs/ metadata to a signed GitHub release.

Zero LLM tokens, stdlib-only (Python 3.11+). Runs either locally on MOEX-WIN
or inside a ~10s ubuntu-latest GitHub Action on `release: published`.
"""
import argparse
import datetime as dt
import hashlib
import json
import re
import sys
import urllib.request
from pathlib import Path

REPO = "tatarsayyar/WinDive"
API_LATEST = f"https://api.github.com/repos/{REPO}/releases/latest"
API_TAG = f"https://api.github.com/repos/{REPO}/releases/tags/{{tag}}"


def fetch_json(url: str, token: str = "") -> dict:
    headers = {"User-Agent": "WinDive-showcase-sync/1", "Accept": "application/vnd.github+json"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, headers=headers)
    with urllib.request.urlopen(req, timeout=30) as resp:
        return json.loads(resp.read().decode("utf-8"))


def fetch_bytes(url: str, token: str = "") -> bytes:
    headers = {"User-Agent": "WinDive-showcase-sync/1"}
    if token:
        headers["Authorization"] = f"Bearer {token}"
    req = urllib.request.Request(url, headers=headers)
    with urllib.request.urlopen(req, timeout=30) as resp:
        return resp.read()


def resolve_release(tag: str | None, token: str = "") -> dict:
    info = fetch_json(API_TAG.format(tag=tag) if tag else API_LATEST, token)
    tag_name = info["tag_name"]
    if not re.fullmatch(r"v\d+\.\d+\.\d+", tag_name):
        raise SystemExit(f"Unsupported tag format: {tag_name}")
    ver = tag_name[1:]
    assets = {a["name"]: a for a in info.get("assets", [])}
    exe_asset = assets.get("WinDive.exe")
    feed_asset = assets.get("WinDive-Rust.json")
    if not exe_asset or not feed_asset:
        raise SystemExit("Release is missing WinDive.exe or WinDive-Rust.json")
    feed = json.loads(fetch_bytes(feed_asset["browser_download_url"], token).decode("utf-8"))
    if feed.get("version") != ver:
        raise SystemExit(f"Manifest version mismatch: {feed.get('version')} != {ver}")
    sha256 = str(feed["sha256"]).upper()
    size = int(exe_asset["size"])
    published = (info.get("published_at") or dt.datetime.now(dt.timezone.utc).isoformat())[:10]
    target_sha = ""
    try:
        ref = fetch_json(f"https://api.github.com/repos/{REPO}/git/ref/tags/{tag_name}", token)
        obj = ref.get("object", {})
        if obj.get("type") == "tag":
            tag_obj = fetch_json(obj["url"], token)
            target_sha = tag_obj.get("object", {}).get("sha", "")
        else:
            target_sha = obj.get("sha", "")
    except Exception:
        pass
    return {
        "tag": tag_name,
        "version": ver,
        "series": ".".join(ver.split(".")[:2]),
        "size": size,
        "mb_en": f"{size / 1_000_000:.1f} MB",
        "mb_ru": f"{size / 1_000_000:.1f}".replace(".", ",") + " МБ",
        "sha256": sha256,
        "date": published,
        "commit": target_sha,
        "body": info.get("body") or "",
    }


def update_text(path: Path, fn) -> bool:
    raw = path.read_text(encoding="utf-8")
    eol = "\r\n" if "\r\n" in raw else "\n"
    normalized = raw.replace("\r\n", "\n")
    updated = fn(normalized)
    if updated == normalized:
        return False
    path.write_bytes(updated.replace("\n", eol).encode("utf-8"))
    return True


def sync_readme(text: str, rel: dict, ru: bool) -> str:
    v = rel["version"]
    series = rel["series"]
    mb = rel["mb_ru"] if ru else rel["mb_en"]
    sha = rel["sha256"]
    text = re.sub(r"WinDive \d+\.\d+(?=(?: for Windows| для Windows))", f"WinDive {series}", text)
    if ru:
        text = re.sub(
            r"\*\*\[Скачать WinDive \d+\.\d+\.\d+ \(`WinDive\.exe`, [\d.,]+ МБ\)\]",
            f"**[Скачать WinDive {v} (`WinDive.exe`, {mb})]",
            text,
        )
    else:
        text = re.sub(
            r"\*\*\[Download WinDive \d+\.\d+\.\d+ \(`WinDive\.exe`, [\d.,]+ MB\)\]",
            f"**[Download WinDive {v} (`WinDive.exe`, {mb})]",
            text,
        )
    text = re.sub(
        r"SHA-256 \(`WinDive\.exe`\): `[A-Fa-f0-9]{64}`",
        f"SHA-256 (`WinDive.exe`): `{sha}`",
        text,
    )
    return text


def sync_html(text: str, rel: dict, ru: bool) -> str:
    tag = rel["tag"]
    v = rel["version"]
    series = rel["series"]
    size = str(rel["size"])
    mb = rel["mb_ru"] if ru else rel["mb_en"]
    direct = f"https://windive.sayyar.space/downloads/{tag}/WinDive.exe"

    text = re.sub(r"WinDive \d+\.\d+(?= — )", f"WinDive {series}", text)
    m = re.search(r'class="version"[^>]*><i></i>WinDive (\d+\.\d+\.\d+)', text)
    if m:
        old = m.group(1)
        text = text.replace(f"WinDive {old}", f"WinDive {v}").replace(f"· {old}<", f"· {v}<")
    text = re.sub(r"https://windive\.sayyar\.space/downloads/(?:v[\d.]+/)?WinDive\.exe", direct, text)
    text = re.sub(
        r'(<div class="mirror">WinDive [\d.]+ · )[\d.,]+ (?:MB|МБ)',
        lambda match: match.group(1) + mb,
        text,
    )
    text = re.sub(
        r'("softwareVersion":")\d+\.\d+\.\d+(","fileSize":")\d+(")',
        rf'\g<1>{v}\g<2>{size}\g<3>',
        text,
    )
    text = re.sub(
        r'https://github\.com/tatarsayyar/WinDive/releases/tag/v\d+\.\d+\.\d+',
        f"https://github.com/tatarsayyar/WinDive/releases/tag/{tag}",
        text,
    )
    return text


def sync_history(text: str, rel: dict) -> str:
    v = rel["version"]
    if f"## {v} · " in text:
        return text
    commit_line = (
        f"[{rel['commit'][:7]}](https://github.com/{REPO}/commit/{rel['commit']})\n\n"
        if rel["commit"]
        else ""
    )
    bullets = []
    for line in rel["body"].splitlines():
        s = line.strip()
        if s.startswith("- ") and "SHA-256" not in s:
            bullets.append(s)
        if len(bullets) >= 3:
            break
    if not bullets:
        bullets = [f"- Signed stable release WinDive {v} (`WinDive.exe`, {rel['mb_en']})."]
    entry = (
        f"## {v} · {rel['date']}\n\n"
        f"{commit_line}"
        + "\n".join(bullets)
        + f"\n\nWinDive.exe SHA-256 `{rel['sha256']}`\n\n"
    )
    marker = re.search(r"^## \d+\.\d+\.\d+ · ", text, re.M)
    if marker:
        return text[: marker.start()] + entry + text[marker.start() :]
    return text.rstrip() + "\n\n" + entry


def verify_orbit(docs: Path) -> None:
    """Reject an old two-tab bundle before publishing the release snapshot."""
    player = (docs / "orbit.js").read_text(encoding="utf-8")
    ui = (docs / "site.js").read_text(encoding="utf-8")
    track = "orbit-15-squall.mp3"
    digest = "269a5c177b795edacda0b6a6cad25a296a56e6584aa54bb4d9e31f6ffee3cde1"
    if (track not in player or "player.handoff(" not in ui or "window.open(" in player
            or "createOrbit.pair" in ui or hashlib.sha256((docs / track).read_bytes()).hexdigest() != digest):
        raise ValueError("Orbit: missing track or obsolete cross-tab player")
    for folder in (docs, docs / "ru", docs / "en"):
        page = (folder / "index.html").read_text(encoding="utf-8")
        if not 0 < page.find("orbit.js?") < page.find("site.js?"):
            raise ValueError(f"Orbit: missing or misordered scripts in {folder.name}")


def main() -> int:
    parser = argparse.ArgumentParser(description="Sync WinDive README/docs/HISTORY to latest signed release")
    parser.add_argument("--repo-root", default=str(Path(__file__).resolve().parents[2]))
    parser.add_argument("--tag", default=None, help="Release tag (defaults to GitHub latest)")
    parser.add_argument("--token", default="", help="Optional GitHub token")
    args = parser.parse_args()

    root = Path(args.repo_root).resolve()
    rel = resolve_release(args.tag, args.token)
    changed = []
    targets = [
        (root / "README.md", lambda t: sync_readme(t, rel, False)),
        (root / "docs/README.ru.md", lambda t: sync_readme(t, rel, True)),
        (root / "docs/index.html", lambda t: sync_html(t, rel, False)),
        (root / "docs/en/index.html", lambda t: sync_html(t, rel, False)),
        (root / "docs/ru/index.html", lambda t: sync_html(t, rel, True)),
        (root / "docs/HISTORY.md", lambda t: sync_history(t, rel)),
    ]
    for path, updater in targets:
        if path.is_file() and update_text(path, updater):
            changed.append(path.relative_to(root).as_posix())
    verify_orbit(root / "docs")
    print(json.dumps({"tag": rel["tag"], "size": rel["size"], "sha256": rel["sha256"], "changed": changed}))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
