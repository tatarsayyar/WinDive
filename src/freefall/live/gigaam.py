"""Optional offline GigaAM v4 streaming ASR for WinDive (Windows CPython 3.13 x64).

Only signed-off model packs are accepted. No downloads or torch/pickle loading
at runtime. The ONNX stream protocol follows GigaAM, Copyright (c) 2026 Giga,
MIT, see scripts/gigaam.md and GigaAM-LICENSE in the model pack.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import math
import os
from pathlib import Path
import sys
import tempfile
import threading
import zipfile

PACK_SHA256 = "3b505499e4cdecd5cbc321016329c89429831d0d9979b9ee7012a6747081f26a"
MANIFEST_SHA256 = "2c2b70bef8e4c3e4580fe580316104dae0798aad19e6a7a3ec6315785fa9af89"
_LOCK = threading.Lock()
_ENGINE = None


def _folder():
    return Path(os.environ["LOCALAPPDATA"]) / "Freefall" / "Models" / "gigaam-v4"


def _manifest(path):
    if path.stat().st_size > 2_000_000:
        raise ValueError("Unexpected GigaAM manifest size")
    contents = path.read_bytes()
    if hashlib.sha256(contents).hexdigest() != MANIFEST_SHA256:
        raise ValueError("Unknown GigaAM manifest")
    return json.loads(contents)


def available() -> bool:
    try:
        _manifest(_folder() / "manifest.json")
        return True
    except (KeyError, OSError, ValueError):
        return False


def _verify(root):
    if root.is_symlink() or (hasattr(root, "is_junction") and root.is_junction()):
        raise ValueError("Model links are not allowed")
    manifest = _manifest(root / "manifest.json")
    for path in root.rglob("*"):
        if path.is_symlink() or (hasattr(path, "is_junction") and path.is_junction()):
            raise ValueError("Model links are not allowed")
        if path.is_dir() or path == root / "manifest.json":
            continue
        expected = manifest.pop(path.relative_to(root).as_posix(), None)
        with path.open("rb") as file:
            if not expected or hashlib.file_digest(file, "sha256").hexdigest() != expected:
                raise ValueError("Unexpected or altered GigaAM file")
    if manifest:
        raise ValueError("Missing GigaAM files")


def install(archive):
    root = _folder()
    root.parent.mkdir(parents=True, exist_ok=True)
    with Path(archive).open("rb") as file:
        if hashlib.file_digest(file, "sha256").hexdigest() != PACK_SHA256:
            raise ValueError("Unknown or altered GigaAM pack")
        with tempfile.TemporaryDirectory(dir=root.parent) as tmp:
            candidate = Path(tmp) / "new"
            with zipfile.ZipFile(file) as z:
                z.extractall(candidate)
            _verify(candidate)
            if root.exists():
                _verify(root)
                return
            candidate.rename(root)


def _session(ort, path):
    options = ort.SessionOptions()
    options.intra_op_num_threads = 2
    options.inter_op_num_threads = 1
    options.add_session_config_entry("session.intra_op.allow_spinning", "0")
    options.log_severity_level = 3
    session = ort.InferenceSession(str(path), sess_options=options, providers=["CPUExecutionProvider"])
    names = tuple(node.name for node in session.get_inputs())

    def infer(*arrays):
        return session.run(None, dict(zip(names, arrays, strict=True)))

    return infer


class _Engine:
    def __init__(self):
        if sys.platform != "win32" or sys.version_info[:2] != (3, 13) or sys.maxsize < 2**32:
            raise RuntimeError("GigaAM requires the WinDive Windows x64 Python 3.13 runtime")
        root = _folder()
        _verify(root)
        # Only unpacked, verified native dependencies. Do not load .pth files.
        path = str(root / "runtime")
        previous = sys.dont_write_bytecode
        sys.dont_write_bytecode = True
        sys.path.insert(0, path)
        try:
            import numpy as np
            import onnxruntime as ort
        finally:
            sys.path.remove(path)
            sys.dont_write_bytecode = previous
        self.np = np
        network = root / "network"
        self.window = np.load(network / "window.npy", allow_pickle=False)
        self.mel = np.load(network / "mel.npy", allow_pickle=False)
        self.vocab = json.loads((network / "raw.json").read_text(encoding="utf8"))
        cfg = json.loads((network / "streaming.json").read_text(encoding="utf8"))
        self.frontend = _session(ort, network / cfg["frontend"]["file"])
        self.encoder = _session(ort, network / cfg["step"]["file"])
        self.head = _session(ort, network / "v4_ctc_160ms_raw_ctc.onnx")
        self.front_state = [np.zeros(s["shape"], s["dtype"]) for s in cfg["frontend"]["states"]]
        self.enc_state = [np.zeros(s["shape"], s["dtype"]) for s in cfg["states"]]


class GigaAMRecognizer:
    """One utterance stream, 24 kHz signed 16-bit little endian mono input."""

    verified_switch = None

    def __init__(self):
        global _ENGINE
        with _LOCK:
            if _ENGINE is None:
                _ENGINE = _Engine()
            self.engine = _ENGINE
        self._reset()

    def _reset(self):
        self.pcm = bytearray()
        self.front = self.engine.front_state
        self.cache = self.engine.enc_state
        self.position = self.valid = self.engine.np.zeros(1, dtype="int64")
        self.last = None
        self.chars = []

    def accept(self, pcm: bytes):
        if len(pcm) % 2:
            raise ValueError("Incomplete 16-bit PCM input")
        # 16 x 10 ms feature frames plus 10 ms window overlap.
        self.pcm.extend(pcm)
        while len(self.pcm) >= 8160:
            self._step(16)
            del self.pcm[:7680]

    def _step(self, frames):
        from .base import resample_pcm16

        engine = self.engine
        np = engine.np
        samples = resample_pcm16(bytes(self.pcm[:8160]), 24000, 16000)
        wave = np.frombuffer(samples, dtype="<i2").astype(np.float32) / 32768
        windows = np.lib.stride_tricks.sliding_window_view(wave, 320)[::160][:frames]
        power = np.abs(np.fft.rfft(windows * engine.window)) ** 2
        mel = np.zeros((1, 64, 16), dtype=np.float32)
        mel[0, :, :frames] = np.log(np.clip(power @ engine.mel, 1e-9, 1e9)).T
        features, lengths, *self.front = engine.frontend(mel, np.array([frames], dtype=np.int64), *self.front)
        enc, count, self.position, self.valid, *self.cache = engine.encoder(
            features, lengths, self.position, self.valid, *self.cache
        )
        scores = engine.head(enc)[0][0, :int(count[0])]
        for row, label in zip(scores, scores.argmax(axis=1)):
            if label != self.last and label < len(engine.vocab):
                self.chars.append((engine.vocab[label], float(row[label])))
            self.last = label

    @property
    def partial(self):
        return "".join(char for char, _ in self.chars).strip()

    def finish(self):
        try:
            frames = max(0, len(self.pcm) // 480 - 1)
            if frames:
                self._step(frames)
            words = []
            word = []
            for char, score in [*self.chars, (" ", 0)]:
                if char != " ":
                    word.append((char, score))
                elif word:
                    # Geometric mean of emitted CTC character probabilities.
                    # An acoustic score, not a calibrated word probability.
                    words.append({"word": "".join(c for c, _ in word),
                                  "conf": math.exp(sum(s for _, s in word) / len(word))})
                    word.clear()
            return {"text": " ".join(w["word"] for w in words), "result": words}
        finally:
            self._reset()


def preload_model() -> bool:
    try:
        recognizer = GigaAMRecognizer()
        recognizer.accept(bytes(8160))
        recognizer.finish()
        return True
    except Exception:
        return False


def main():
    parser = argparse.ArgumentParser()
    sub = parser.add_subparsers(dest="action", required=True)
    sub.add_parser("install").add_argument("archive", type=Path)
    sub.add_parser("check")
    args = parser.parse_args()
    if args.action == "install":
        install(args.archive)
    elif not available():
        print("GigaAM not installed")
        return 2
    recog = GigaAMRecognizer()
    recog.accept(bytes(8160))
    recog.finish()
    print("GigaAM v4 CTC 160 ms CPU ready")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as exc:
        print(f"GigaAM check failed ({type(exc).__name__})", file=sys.stderr)
        sys.exit(1)
