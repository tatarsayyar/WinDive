"""Unit tests never download speech models and never touch the real profile."""

import hashlib
import json
import math
import sys
import zipfile
from types import SimpleNamespace

import pytest

from freefall.live import gigaam as g


@pytest.fixture
def pack(tmp_path, monkeypatch):
    monkeypatch.setenv("LOCALAPPDATA", str(tmp_path))
    filename = tmp_path / "test.zip"
    file = b"not executable"
    manifest = json.dumps({"network/test": hashlib.sha256(file).hexdigest()}).encode()
    with zipfile.ZipFile(filename, "w") as z:
        z.writestr("manifest.json", manifest)
        z.writestr("network/test", file)
    monkeypatch.setattr(g, "MANIFEST_SHA256", hashlib.sha256(manifest).hexdigest())
    monkeypatch.setattr(g, "PACK_SHA256", hashlib.sha256(filename.read_bytes()).hexdigest())
    return filename


def test_install_is_idempotent_and_checks_archive(pack):
    assert not g.available()
    g.install(pack)
    assert g.available()
    g.install(pack)
    pack.write_bytes(pack.read_bytes() + b"tampered")
    with pytest.raises(ValueError):
        g.install(pack)
    g._verify(g._folder())


@pytest.mark.parametrize("action", ["append", "replace", "remove", "manifest"])
def test_corrupt_and_unlisted_files_rejected_before_import(pack, action):
    g.install(pack)
    root = g._folder()
    if action == "append":
        (root / "numpy.py").write_bytes(b"untrusted")
    elif action == "replace":
        (root / "network/test").write_bytes(b"untrusted")
    elif action == "manifest":
        (root / "manifest.json").write_bytes(b"{}")
    else:
        (root / "network/test").unlink()
    with pytest.raises(ValueError):
        g._verify(root)


def test_missing_model_check(pack, monkeypatch, capsys):
    monkeypatch.setattr(sys, "argv", ["gigaam", "check"])
    assert g.main() == 2
    assert "not installed" in capsys.readouterr().out


def test_no_cross_utterance_context(monkeypatch):
    mock_np = SimpleNamespace(zeros=lambda *args, **kwargs: 0)
    monkeypatch.setattr(g, "_ENGINE", SimpleNamespace(np=mock_np, front_state=[], enc_state=[]))
    decoder = g.GigaAMRecognizer()
    calls = []
    decoder._step = calls.append
    with pytest.raises(ValueError):
        decoder.accept(b"X")
    for _ in range(8):
        decoder.accept(bytes(960))
    assert not calls
    decoder.accept(bytes(960))
    assert calls == [16]
    decoder.chars.extend([("д", math.log(.81)), ("а", 0.0), (" ", 0.0), ("я", math.log(.8))])
    assert decoder.partial == "да я"
    result = decoder.finish()
    assert calls == [16, 1]
    assert result["text"] == "да я"
    assert [word["conf"] for word in result["result"]] == pytest.approx([.9, .8])
    assert not decoder.pcm and not decoder.partial
    assert decoder.finish() == {"text": "", "result": []}
