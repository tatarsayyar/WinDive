"""Portable path and exact Rust parity. Set WINDIVE_TEST_AUDIO_DLL to the newly built DLL.

For a repeatable microbenchmark run python tests/test_native_audio.py in that environment.
No audio devices, models or network needed.
"""

import math
import os
import random
import statistics
import struct
import timeit
from pathlib import Path

import pytest

from freefall.live import native_audio as audio
from freefall.live.agent import voiced
from freefall.live.base import resample_pcm16
from freefall.live.windows_audio import _EchoGuard, _level_percent
from freefall.live.windows_keys import _rms


def _compiled():
    path = os.getenv("WINDIVE_TEST_AUDIO_DLL")
    if path:
        dll = audio._load(Path(path))
        assert dll is not None, "Cannot load test DLL"
        return dll
    return audio._dll


def _require_native():
    dll = _compiled()
    if dll is None:
        pytest.skip("Supply WINDIVE_TEST_AUDIO_DLL or run against the installed package")
    return dll


def test_missing_library_and_portable_path(monkeypatch, tmp_path):
    monkeypatch.setattr(audio, "_dll", audio._load(tmp_path / "does-not-exist.dll"))
    assert not audio.available()
    pulse = struct.pack("<4h", 0, -32768, 0, 0)
    assert audio.rms_absolute(b"") == 0
    assert audio.rms_absolute(pulse + b"!") == 16384
    assert audio.rms(pulse) == 0
    assert _rms(pulse) == 0
    assert not voiced(pulse + b"!")
    assert not voiced(b"\x00", -1)
    assert resample_pcm16(pulse, 24000, 16000) == struct.pack("<2h", 0, -16384)


def test_every_rate_pair_and_energy(monkeypatch):
    dll = _require_native()
    rng = random.Random(614)
    rates = [8000, 16000, 22050, 24000, 44100, 48000]
    frames = [rng.randbytes(n) for n in (0, 2, 3, 8, 318, 480, 640, 960, 961, 1920, 8000)]
    frames += [struct.pack("<h", x) * 480 for x in (0, 295, 328, 394, -32768, 32767)]
    for frame in frames:
        aligned = frame[: len(frame) // 2 * 2]
        samples = struct.unpack(f"<{len(aligned) // 2}h", aligned)
        monkeypatch.setattr(audio, "_dll", dll)
        assert audio.available()
        assert audio.rms_absolute(frame) == math.sqrt(sum(v * v for v in samples) / max(1, len(samples)))
        for path in (dll, None):
            monkeypatch.setattr(audio, "_dll", path)
            output = (
                audio.rms(aligned),
                _rms(aligned),
                _level_percent(aligned),
                voiced(frame, 0.009),
                voiced(frame, 0.012),
                [resample_pcm16(frame, a, b) for a in rates for b in rates],
            )
            if path is dll:
                reference = output
            else:
                assert output == reference


def test_echo_matches_portable_path(monkeypatch):
    dll = _require_native()
    rng = random.Random(3104)
    guard = _EchoGuard()
    guard.push(rng.randbytes(24000))
    guard.until = float("inf")
    for n in range(42):
        pcm = rng.randbytes(960) if n else bytes(960)
        guard.push(pcm)
        if n % 2:
            guard.push(rng.randbytes(18000))
        lowered = struct.pack("<480h", *(s // 2 for s in struct.unpack("<480h", pcm)))
        for frame in (pcm, lowered, rng.randbytes(960)):
            monkeypatch.setattr(audio, "_dll", None)
            reference = guard.filter(frame)
            monkeypatch.setattr(audio, "_dll", dll)
            assert guard.filter(frame) == reference


def benchmark():
    """Real Python call boundary included, 20 ms frames, median time per frame."""
    dll = _compiled()
    if dll is None:
        raise SystemExit("No native module. Supply WINDIVE_TEST_AUDIO_DLL")
    rng = random.Random(614)
    frame = rng.randbytes(960)
    guard = _EchoGuard()
    guard.push(rng.randbytes(24000))
    guard.until = float("inf")
    tasks = {
        "absolute RMS": lambda: audio.rms_absolute(frame),
        "Live VAD": lambda: voiced(frame, 0.009),
        "24k to 16k": lambda: resample_pcm16(frame, 24000, 16000),
        "echo 500 ms": lambda: guard.filter(frame),
    }
    original = audio._dll
    try:
        for name, task in tasks.items():
            count = 300 if name.startswith("echo") else 2500
            times = []
            for path in (None, dll):
                audio._dll = path
                samples = timeit.repeat(task, number=count, repeat=7)
                times.append(statistics.median(samples) * 1e6 / count)
            print(f"{name}: Python {times[0]:.3f} us, Rust {times[1]:.3f} us, {times[0]/times[1]:.2f}x")
    finally:
        audio._dll = original


if __name__ == "__main__":
    benchmark()
