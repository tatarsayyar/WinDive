"""Run with Python 3.11+, cryptography and the public publisher key next to mirror.py."""
import json
from pathlib import Path
import tempfile
import unittest
import io
import zipfile
from unittest.mock import patch

from cryptography.exceptions import InvalidSignature

import mirror as m
import sync_showcase


class CurrentShowcaseTests(unittest.TestCase):
    def test_current_release_only(self):
        root = Path(__file__).resolve().parents[2]
        metadata = dict(version="99.1.2", series="99.1", size=4567000,
                        mb_en="4.6 MB", mb_ru="4,6 МБ", tag="v99.1.2", sha256="A"*64)
        for ru, doc, language in [(True, "docs/README.ru.md", "ru"), (False, "README.md", "en")]:
            old = (root/doc).read_text(encoding="utf-8")
            updated = sync_showcase.sync_readme(old, metadata, ru)
            self.assertEqual(updated.count("99.1.2"), 1)
            self.assertEqual(updated.count("4,6 МБ" if ru else "4.6 MB"), 1)
            self.assertEqual(sync_showcase.sync_readme(updated, metadata, ru), updated)
            page = (root/"docs"/language/"index.html").read_text(encoding="utf-8")
            page = sync_showcase.sync_html(page, metadata, ru)
            self.assertIn("/downloads/v99.1.2/WinDive.exe", page)
            self.assertNotIn("releases/tag/", page)
        self.assertNotIn("obsolete", sync_showcase.sync_history("obsolete", metadata))

    def test_one_tab_orbit_survives_release_refresh(self):
        docs = Path(__file__).resolve().parents[2] / "docs"
        archive = io.BytesIO()
        with zipfile.ZipFile(archive, "w") as bundle:
            for file in docs.rglob("*"):
                if file.is_file():
                    bundle.write(file, "release/docs/" + file.relative_to(docs).as_posix())
        with tempfile.TemporaryDirectory() as tmp:
            stage = Path(tmp)
            tag = "v" + (docs / "screens/gallery.txt").read_text(encoding="utf-8-sig").split()[0]
            m.render(stage, tag, 11753472, "a"*16, "", archive.getvalue())
            sync_showcase.verify_orbit(stage)
            m.render_sayyar_view(stage, "a"*16)
            view = stage / "sayyar-view"
            module = (view / "page.mjs").read_text(encoding="utf8")
            pages = json.loads(module.splitlines()[0].removeprefix("export const pages=")[:-1])
            for lang in ("ru", "en"):
                self.assertIn(f"/windive/live/walkthrough/{lang}-home.png", pages[lang]["body"])
                self.assertIn(f"/downloads/{tag}/WinDive.exe", pages[lang]["body"])
                self.assertIn('href="/windive/en/"', pages[lang]["body"])
                self.assertNotIn("orbit.js", pages[lang]["body"])
                self.assertTrue((view / "walkthrough" / f"{lang}-home.png").is_file())
            self.assertFalse((view / "orbit-15-squall.mp3").exists())
            self.assertTrue((view / "site.css").samefile(stage / "site.css"))
            self.assertFalse((stage / "orbit-link.html").exists())
            self.assertIn("player.handoff(", (stage / "site.js").read_text(encoding="utf8"))
            for page in m.PAGES:
                self.assertIn("orbit.js?v=aaaaaaaaaaaa", (stage / page).read_text(encoding="utf8"))
            (stage / "orbit-15-squall.mp3").write_bytes(b"")
            with self.assertRaisesRegex(ValueError, "Orbit"):
                sync_showcase.verify_orbit(stage)


class MirrorTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        commit = "40f5f06222340f28f19dd24b21590e2c47adbe89"
        cls.archive = m.get("https://codeload.github.com/"+m.REPO+"/zip/"+commit, 48*m.MIB)

    def test_stable(self):
        for bad in ("latest", "v2.0.2-rc1", "v3.1", "v2.0.2/..", "v2.00.2"):
            with self.assertRaises(m.Rejected):
                m.version(bad)
        self.assertGreater(m.version("v2.0.10"), m.version("v2.0.9"))

    def test_changed_instructions(self):
        body = ("### Первый запуск\r\n1. **Новый шаг**\r\n2. <script>unsafe()</script>\r\n"
                "### First launch\nUse [setup](https://invalid.example/).")
        r = m.release_help(body, "v2.1.0", True)
        e = m.release_help(body, "v2.1.0", False)
        self.assertIn("Новый шаг", r)
        self.assertNotIn("unsafe", r)
        self.assertNotIn("Новый шаг", e)
        self.assertIn("Use setup.", e)
        self.assertNotIn("invalid.example", e)

    def test_unstructured_bilingual_notes(self):
        body = ("WinDive для Windows x64. Обновление.\n- Панель сеанса.\n"
                "Windows x64 · Move the controls.\n<script>ignored</script>")
        ru = m.release_help(body, "v2.0.2", True)
        en = m.release_help(body, "v2.0.2", False)
        self.assertIn("Панель сеанса", ru)
        self.assertNotIn("Move the controls", ru)
        self.assertIn("Move the controls", en)
        self.assertNotIn("Панель", en)
        self.assertNotIn("script", en)

    def test_orbit_control_channel_and_bilingual_updates(self):
        raw = m.get("https://codeload.github.com/"+m.REPO+"/zip/"+m.SITE_REVISIONS["v2.0.3"], 48*m.MIB)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            notes = "### WinDive 2.0.3\nДлинные ответы\n### English\nLong replies"
            m.render(root, "v2.0.3", 11753472, "a"*16, notes, raw)
            self.assertIn('src="/orbit.js?v=aaaaaaaaaaaa"', (root/"orbit-link.html").read_text())
            for lang, text in (("ru", "Длинные ответы"), ("en", "Long replies")):
                page = (root/lang/"index.html").read_text(encoding="utf8")
                self.assertIn("orbit.js?v=aaaaaaaaaaaa", page)
                self.assertIn("/downloads/v2.0.3/WinDive.exe", page)
                self.assertIn(text, page)

    def test_orbit_and_localized_notes_survive_refresh(self):
        raw = m.get("https://codeload.github.com/"+m.REPO+"/zip/"+m.SITE_REVISIONS["v2.0.2"], 48*m.MIB)
        body = ("### Что нового\n- Наша версия\n### Первый запуск\nОткройте программу.\n"
                "### What's new\n- Our version\n### First launch\nOpen the app.")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            m.render(root, "v2.0.2", 11785728, "5"*16, body, raw)
            for name in m.PAGES:
                text = (root/name).read_text(encoding="utf-8")
                self.assertEqual(text.count('id="release"'), 1)
                self.assertEqual(text.count("data-orbit"), 2)
                self.assertEqual(text.count("data-h="), 12)
                self.assertIn("orbit.js?v=555555555555", text)
                self.assertTrue((root/"orbit.js").is_file())
                self.assertIn('class="maker" href="https://sayyar.space/"', text)
                self.assertIn("Наша версия" if name.startswith("ru/") else "Our version", text)
                self.assertNotIn("Our version" if name.startswith("ru/") else "Наша версия", text)
                self.assertIn("walkthrough/", text)
                self.assertIn("site.js?v=555555555555", text)
                refreshed = m.page(text, "v2.0.3", 11800000, "6"*16,
                                   "### Что нового\nДругой выпуск\n### Changes\nNext update", name.startswith("ru/"))
                self.assertNotIn("2.0.2", refreshed)
                self.assertNotIn("Our version", refreshed)
                self.assertNotIn("Наша версия", refreshed)
                self.assertEqual(refreshed.count('id="release"'), 1)
                self.assertIn("site.js?v=666666666666", refreshed)

    def test_new_tag(self):
        # Render only. No synthetic update or test feed is ever published.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            raw = self.archive
            with m.zipfile.ZipFile(m.io.BytesIO(raw)) as archive:
                for name in m.PAGES:
                    entry, = [f for f in archive.namelist() if f.endswith("/docs/"+name)]
                    src = archive.read(entry).decode()
                    out = m.page(src, "v2.1.3", 12345678, "0"*64, "### First launch\nExample", name.startswith("ru/"))
                    self.assertNotIn("2.0.1", out)
                    self.assertIn("12,3 МБ" if name.startswith("ru/") else "12.3 MB", out)
                    self.assertIn('"softwareVersion":"2.1.3"', out)
                    self.assertIn("downloads/v2.1.3/WinDive.exe", out)
            m.render(root, "v2.0.1", 11701760, "0"*64, "", raw)

    def test_translation_only_for_matching_release(self):
        raw = m.get("https://codeload.github.com/"+m.REPO+"/zip/"+m.SITE_REVISIONS["v2.0.6"], 48*m.MIB)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for tag in ("v2.0.6", "v2.0.7", "v3.0.0"):
                m.render(root, tag, 11855872, "6"*16, "## Диктовка\nНовая команда.", raw)
                en = (root/"en/index.html").read_text(encoding="utf-8")
                ru = (root/"ru/index.html").read_text(encoding="utf-8")
                self.assertIn("<title>WinDive "+tag[1:4]+" — ", en)
                self.assertIn("Новая команда.", ru)
                self.assertNotIn("Новая команда.", en)
                self.assertIn("Check for updates", en)
                self.assertEqual("mixes Latin and Cyrillic" in en, tag == "v2.0.6")
                self.assertIn("/downloads/"+tag+"/WinDive.exe", en)

    def test_old_gallery_can_ship_with_signed_patch_release(self):
        # The actual tag that stalled production contained the 2.0.3 gallery.
        raw = m.get("https://codeload.github.com/"+m.REPO+"/zip/refs/tags/v2.0.6", 48*m.MIB)
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            m.render(root, "v2.0.6", 11855872, "6"*16, "Изменение", raw)
            for lang in ("ru","en"):
                text = (root/lang/"index.html").read_text(encoding="utf8")
                self.assertIn("/downloads/v2.0.6/WinDive.exe", text)
                self.assertIn('alt="WinDive 2.0.3 · ', text)
                self.assertIn("Снимки из версии 2.0.3" if lang=="ru" else "Screenshots from 2.0.3", text)
            with m.zipfile.ZipFile(m.io.BytesIO(raw)) as z:
                altered = m.io.BytesIO()
                with m.zipfile.ZipFile(altered, "w") as out:
                    for path in z.namelist():
                        if "/docs/" in path and not path.endswith("/"):
                            data = z.read(path)
                            out.writestr(path, data+b"x" if path.endswith("/screens/en-home.png") else data)
                with self.assertRaisesRegex(m.Rejected, "screenshot mismatch"):
                    m.render(root, "v2.0.6", 11855872, "6"*16, "", altered.getvalue())
            with self.assertRaisesRegex(m.Rejected, "gallery newer"):
                m.render(root, "v2.0.2", 11785728, "2"*16, "", raw)

    def test_fresh_screens(self):
        raw = self.archive
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            # Test a future gallery stamp without replacing any real release.
            with m.zipfile.ZipFile(m.io.BytesIO(raw)) as src:
                out = m.io.BytesIO()
                with m.zipfile.ZipFile(out, "w") as dst:
                    for f in src.namelist():
                        if "/docs/" not in f or f.endswith("/"):
                            continue
                        b = src.read(f)
                        if f.endswith("/screens/gallery.txt"):
                            b = b.replace(b"2.0.1 ", b"2.1.3 ", 1)
                        dst.writestr(f, b)
                m.render(root, "v2.1.3", 12345678, "1"*64, "", out.getvalue())
                screen, = [f for f in src.namelist() if f.endswith("/screens/ru-home.png")]
                self.assertEqual((root/"walkthrough/ru-home.png").read_bytes(), src.read(screen))

    def test_atomic_rollback_and_downgrade(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            old = "v2.1.1-"+"f"*16+"-abcdefgh"
            (root/old).mkdir()
            (root/"current").symlink_to(old)
            with patch.object(m, "ROOT", root), patch.object(m, "release_info",
                    return_value=("v2.1.0", {}, "", "a"*16)):
                with self.assertRaises(m.Rejected):
                    m.publish()
            self.assertEqual((root/"current").readlink(), Path(old))
            stage = root/"stage"
            stage.mkdir()
            new = "v2.2.1-"+"f"*16+"-ijklmnop"
            m.activate(root, stage, new, old)
            self.assertTrue((root/old).exists())
            self.assertEqual((root/"current").readlink(), Path(new))

    def test_switch_during_download(self):
        with patch.object(m, "publish_current", side_effect=[m.ReleaseChanged(), None]) as run:
            m.publish()
            self.assertEqual(run.call_count, 2)
        with patch.object(m, "publish_current", side_effect=m.ReleaseChanged()) as run:
            with self.assertRaises(m.ReleaseChanged):
                m.publish()
            self.assertEqual(run.call_count, 2)
        with patch.object(m, "publish_current", side_effect=m.Rejected("checksum mismatch")) as run:
            with self.assertRaises(m.Rejected):
                m.publish()
            run.assert_called_once()

    def test_real_release_and_corruption(self):
        tag, assets, _, _ = m.release_info()
        exe, data, sums = (m.download(tag, assets, name)
                           for name in ("WinDive.exe", "WinDive-Rust.json", "SHA256SUMS.txt"))
        pub = m.PUB.read_bytes()
        m.authenticate(tag, exe, data, sums, pub)
        with self.assertRaises(m.Rejected):
            m.authenticate(tag, exe[:-1], data, sums, pub)
        with self.assertRaises(m.Rejected):
            m.authenticate(tag, exe, data, b"", pub)
        feed = json.loads(data)
        feed["signature"] = m.base64.b64encode(bytes(len(m.base64.b64decode(feed["signature"])))).decode()
        bad = json.dumps(feed).encode()
        checks = (m.sha(exe)+"  WinDive.exe\n"+m.sha(bad)+"  WinDive-Rust.json").encode()
        with self.assertRaises(InvalidSignature):
            m.authenticate(tag, exe, bad, checks, pub)


if __name__ == "__main__":
    unittest.main()
