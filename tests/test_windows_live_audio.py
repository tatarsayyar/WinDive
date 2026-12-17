"""Windows Live duplex tests. These never open the host's audio devices."""

import ctypes as C
import random
import struct
import threading
import time

import pytest

from freefall.live import windows_audio as audio


def test_status_output_failure_never_kills_recovery():
    def broken(message):
        message.encode("ascii")
    device = audio.WindowsAudio(playback=False, on_status=broken)
    device._status("Слушаю")
    assert not device._stop.is_set()


class FakeWinMM:
    """Accept native WinMM structures, but require explicit playback reset."""

    def __init__(self):
        self.pending = []
        self.events = []
        self.output = []
        self.capture = True
        self.write = threading.Event()
        self.read = threading.Event()
        self.reset = threading.Event()

    def __getattr__(self, name):
        def call(*args):
            self.events.append(name)
            if name.endswith("Open"):
                fmt = args[2]._obj
                assert (fmt.tag, fmt.channels, fmt.rate, fmt.bits, fmt.bytes_sec) == (1, 1, 24000, 16, 48000)
                assert args[1] == 0xFFFFFFFF
                args[0]._obj.value = 1 if name == "waveInOpen" else 2
            elif name.endswith("GetNumDevs"):
                return 1
            elif name.endswith("PrepareHeader"):
                assert args[1]._obj.length == 960
                args[1]._obj.flags |= 2
            elif name == "waveInAddBuffer":
                header = args[1]._obj
                assert header.flags == 2 and header.recorded == 0
                self.pending.append(header)
            elif name == "waveInStart" and self.capture:
                assert len(self.pending) == 10
                for n in (1, 2):
                    header = self.pending.pop(0)
                    C.memset(header.data, n, header.length)
                    header.recorded = header.length
                    header.flags |= 1
            elif name == "waveOutWrite":
                assert args[0].value == 2
                header = args[1]._obj
                assert header.flags == 2
                self.output.append(C.string_at(header.data, header.length))
                if len(self.output) == 4:
                    self.write.set()
                if len(self.output) == 5:
                    self.read.set()
            elif name == "waveOutReset":
                self.reset.set()
            elif name == "waveInReset":
                self.pending.clear()
            return 0

        return call


def test_duplex_interrupt_reclaims_hardware_and_drops_backlog(monkeypatch):
    api = FakeWinMM()
    monkeypatch.setattr(audio, "_driver", lambda: api)
    assert audio.device_counts() == (1, 1)
    stream = audio.WindowsAudio()
    captured = []
    try:
        stream.start(captured.append)
        stream.play(b"x" * 9600)
        assert api.write.wait(2)
        stream.interrupt()
        stream.play(b"ab" * 13)
        assert api.reset.wait(2)
        assert api.read.wait(2)
        assert api.output == [b"x" * 960] * 4 + [b"ab" * 13]
        assert captured == [b"\x01" * 960, b"\x02" * 960]
        assert stream.output_bytes == 9626
    finally:
        stream.close()
        stream.close()
    assert not stream._thread.is_alive()
    assert stream.error is None
    for side in ("waveIn", "waveOut"):
        assert api.events.count(side + "Close") == 1
        assert api.events.count(side + "PrepareHeader") == api.events.count(side + "UnprepareHeader")
        assert api.events.index(side + "Reset") < api.events.index(side + "UnprepareHeader")


def test_file_mode_pacing_silence_stop_and_no_hardware(monkeypatch, tmp_path):
    monkeypatch.setattr(audio, "_driver", lambda: pytest.fail("No physical device expected"))
    p = tmp_path / "fixture.pcm"
    p.write_bytes(b"a" * 960 + b"bc")
    captured = []
    got = threading.Event()

    def consume(chunk):
        captured.append(chunk)
        if len(captured) == 4:
            got.set()

    stream = audio.WindowsAudio(pcm_file=p)
    started = time.monotonic()
    try:
        stream.start(consume)
        stream.play(b"ab")
        stream.interrupt()
        assert got.wait(2)
        assert time.monotonic() - started >= 0.05
    finally:
        stream.close()
    assert captured[:4] == [b"a" * 960, b"bc" + bytes(958), bytes(960), bytes(960)]
    assert stream.output_bytes == 2
    assert not stream._thread.is_alive()
    with pytest.raises(RuntimeError):
        stream.start(consume)
    p.write_bytes(b"!")
    with pytest.raises(ValueError):
        audio.WindowsAudio(pcm_file=p).start(consume)


def test_open_error_releases_prepared_microphone(monkeypatch):
    api = FakeWinMM()
    api.waveOutOpen = lambda *_: 5
    monkeypatch.setattr(audio, "_driver", lambda: api)
    with pytest.raises(OSError, match="WinMM 5"):
        audio.WindowsAudio().start(lambda _: None)
    assert api.events[-1] == "waveInClose"
    assert api.events.count("waveInUnprepareHeader") == 10
    assert "waveInStart" not in api.events


def test_disconnected_output_propagates(monkeypatch):
    api = FakeWinMM()
    api.waveOutWrite = lambda *_: 7
    monkeypatch.setattr(audio, "_driver", lambda: api)
    failed = threading.Event()
    stream = audio.WindowsAudio(on_error=lambda exc: failed.set())
    stream.start(lambda _: None)
    try:
        stream.play(b"ab")
        assert failed.wait(2)
        assert "waveOutWrite" in str(stream.error)
    finally:
        stream.close()


def test_capture_only_never_touches_output(monkeypatch):
    api = FakeWinMM()
    monkeypatch.setattr(audio, "_driver", lambda: api)
    stream = audio.WindowsAudio(playback=False)
    got = threading.Event()
    try:
        stream.start(lambda pcm: got.set())
        assert got.wait(1)
        stream.play(bytes(960))
        stream.interrupt()
        assert stream.output_bytes == 0 and not stream._queue
    finally:
        stream.close()
    assert not any(name.startswith("waveOut") for name in api.events)
    assert api.events.count("waveInClose") == 1
    assert not stream._watchdog.is_alive()


def test_idle_interrupt_does_not_reset_speaker(monkeypatch):
    api = FakeWinMM()
    monkeypatch.setattr(audio, "_driver", lambda: api)
    stream = audio.WindowsAudio()
    try:
        stream.start(lambda _: None)
        stream.interrupt()
        stream.interrupt()
    finally:
        stream.close()
    assert "waveOutReset" not in api.events
    assert api.events.index("waveInClose") < api.events.index("waveOutClose")


def test_rdp_stops_delivering_buffers(monkeypatch):
    api = FakeWinMM()
    monkeypatch.setattr(audio, "_driver", lambda: api)
    monkeypatch.setattr(audio, "_INPUT_TIMEOUT", 0.05)
    failed = threading.Event()
    stream = audio.WindowsAudio(playback=False, on_error=lambda _: failed.set())
    try:
        stream.start(lambda _: None)
        assert failed.wait(2)
        assert isinstance(stream.error, TimeoutError)
        stream._thread.join(1)
        assert not stream._thread.is_alive()
        assert api.events.count("waveInClose") == 1
    finally:
        stream.close()


def test_rdp_open_timeout_does_not_start_late_capture(monkeypatch):
    api = FakeWinMM()
    original = api.waveInOpen
    unblock = threading.Event()
    opened = threading.Event()

    def delayed(*args):
        opened.set()
        unblock.wait(3)
        return original(*args)

    api.waveInOpen = delayed
    monkeypatch.setattr(audio, "_driver", lambda: api)
    monkeypatch.setattr(audio, "_START_TIMEOUT", 0.15)
    monkeypatch.setattr(audio, "_CLOSE_TIMEOUT", 0.05)
    stream = audio.WindowsAudio()
    try:
        with pytest.raises(TimeoutError):
            stream.start(lambda _: pytest.fail("Unexpected PCM"))
        assert opened.is_set()
        stream.close()
        assert stream._thread.is_alive()
        with pytest.raises(OSError, match="микрофон"):
            audio.WindowsAudio().start(lambda _: None)
    finally:
        unblock.set()
        stream._thread.join(1)
    assert not stream._thread.is_alive()
    assert api.events.count("waveInClose") == 1
    assert "waveInStart" not in api.events


def test_silent_buffers_keep_capture_alive(monkeypatch):
    api = FakeWinMM()
    api.capture = False
    original = api.waveInAddBuffer

    def silence(*args):
        original(*args)
        header = api.pending.pop()
        header.flags |= 1
        header.recorded = header.length
        return 0

    api.waveInAddBuffer = silence
    monkeypatch.setattr(audio, "_driver", lambda: api)
    monkeypatch.setattr(audio, "_INPUT_TIMEOUT", 0.1)
    stream = audio.WindowsAudio(playback=False)
    got = threading.Event()
    try:
        stream.start(lambda pcm: got.set() if pcm == bytes(960) else None)
        assert got.wait(1)
        assert not stream._stop.wait(0.25)
        assert stream.error is None
    finally:
        stream.close()


@pytest.mark.parametrize("recover", [False, True])
def test_blocked_requeue_drops_pcm_and_closes_after_driver_returns(monkeypatch, recover):
    api = FakeWinMM()
    original = api.waveInAddBuffer
    unblock = threading.Event()
    failed = threading.Event()

    def block(*args):
        if captured:
            unblock.wait(3)
        return original(*args)

    api.waveInAddBuffer = block
    monkeypatch.setattr(audio, "_driver", lambda: api)
    monkeypatch.setattr(audio, "_INPUT_TIMEOUT", 0.1)
    monkeypatch.setattr(audio, "_CLOSE_TIMEOUT", 0.05)
    monkeypatch.setattr(audio, "_DRIVER_RECOVERY_TIMEOUT", 0.1)
    stream = audio.WindowsAudio(playback=False, auto_recover=recover, on_error=lambda _: failed.set())
    captured = []
    try:
        stream.start(captured.append)
        assert failed.wait(1)
        assert isinstance(stream.error, TimeoutError)
        stream.close()
        assert stream._thread.is_alive()
        assert api.events.count("waveInOpen") == 1
        with pytest.raises(OSError, match="микрофон"):
            audio.WindowsAudio(playback=False).start(lambda _: None)
    finally:
        stream.close()
        unblock.set()
        stream._thread.join(1)
    assert not stream._thread.is_alive()
    assert captured == [b"\x01" * 960]
    assert api.events.count("waveInClose") == 1


def test_remote_driver_resumes_after_close_deadline_without_overlapping_capture(monkeypatch):
    api = FakeWinMM()
    original = api.waveInAddBuffer
    release = threading.Event()
    stalled = threading.Event()
    restored = threading.Event()
    captured = []
    def add(*args):
        if captured and not stalled.is_set():
            stalled.set()
            release.wait(2)
        return original(*args)
    api.waveInAddBuffer = add
    monkeypatch.setattr(audio, "_driver", lambda: api)
    monkeypatch.setattr(audio, "_INPUT_TIMEOUT", 0.07)
    monkeypatch.setattr(audio, "_CLOSE_TIMEOUT", 0.03)
    monkeypatch.setattr(audio, "_DRIVER_RECOVERY_TIMEOUT", 1)
    stream = audio.WindowsAudio(playback=False, auto_recover=True,
                                on_status=lambda msg: restored.set() if msg == "Слушаю" else None)
    try:
        stream.start(captured.append)
        assert stalled.wait(1)
        time.sleep(.25)
        assert stream.error is None and api.events.count("waveInOpen") == 1
        release.set()
        assert restored.wait(1)
        assert api.events.index("waveInClose") < api.events.index("waveInOpen", api.events.index("waveInOpen")+1)
    finally:
        release.set()
        stream.close()
    assert not stream._thread.is_alive()


def test_rdp_recovery_waits_for_audio_and_survives_missing_output(monkeypatch):
    api = FakeWinMM()
    outputs = iter([1, 0, 1])
    api.waveOutGetNumDevs = lambda: next(outputs)
    started = threading.Event()
    original = api.waveInStart

    def begin(*args):
        rc = original(*args)
        api.capture = False
        if api.events.count("waveInStart") == 2:
            started.set()
        return rc

    api.waveInStart = begin
    monkeypatch.setattr(audio, "_driver", lambda: api)
    monkeypatch.setattr(audio, "_INPUT_TIMEOUT", 0.2)
    monkeypatch.setattr(audio, "_RESUME_DELAYS", (0.01,) * 2)
    status = []
    resumed = threading.Event()

    def update(message):
        status.append(message)
        if message == "Слушаю":
            resumed.set()

    stream = audio.WindowsAudio(on_status=update, auto_recover=True)
    try:
        stream.start(lambda _: None)
        assert started.wait(2)
        assert "Слушаю" not in status
        stream.play(bytes(960))
        assert not stream._queue and not api.output
        assert [event for event in api.events if event in ("waveInOpen", "waveInClose")] == [
            "waveInOpen", "waveInClose", "waveInOpen",
        ]
        buf = api.pending.pop(0)
        buf.recorded = buf.length
        buf.flags |= 1
        assert resumed.wait(1)
        assert status.count("Слушаю") == 1
        assert stream._recoveries == 2  # one packet does not prove a stable stream
        assert stream.error is None
    finally:
        stream.close()
    assert api.events.count("waveInClose") == 2
    assert api.events.count("waveOutClose") == 2


def test_cancel_during_recovery_does_not_reopen_microphone(monkeypatch):
    api = FakeWinMM()
    monkeypatch.setattr(audio, "_driver", lambda: api)
    monkeypatch.setattr(audio, "_INPUT_TIMEOUT", 0.05)
    monkeypatch.setattr(audio, "_RESUME_DELAYS", (5.0,))
    closed = threading.Event()
    original = api.waveInClose

    def release(*args):
        rc = original(*args)
        closed.set()
        return rc

    api.waveInClose = release
    stream = audio.WindowsAudio(playback=False, auto_recover=True)
    try:
        stream.start(lambda _: None)
        assert closed.wait(1)
    finally:
        stream.close()
    assert not stream._thread.is_alive()
    assert not stream._watchdog.is_alive()
    assert api.events.count("waveInOpen") == 1
    assert not audio._CAPTURE.locked()


@pytest.mark.parametrize("capture", [False, True])
def test_recovery_budget_applies_once_per_reopen(monkeypatch, capture):
    api = FakeWinMM()
    api.capture = capture
    monkeypatch.setattr(audio, "_driver", lambda: api)
    monkeypatch.setattr(audio, "_INPUT_TIMEOUT", 0.06)
    monkeypatch.setattr(audio, "_START_DELAYS", (0.1,) * 2)
    monkeypatch.setattr(audio, "_RESUME_DELAYS", (0.1,) * 2)
    failures = []
    status = []
    stream = audio.WindowsAudio(playback=False, auto_recover=True, on_status=status.append,
                                on_error=failures.append)
    try:
        if capture:
            stream.start(lambda _: None)
            assert stream._stop.wait(2)
        else:
            with pytest.raises(TimeoutError):
                stream.start(lambda _: pytest.fail("Unexpected PCM"))
    finally:
        stream.close()
    assert isinstance(stream.error, TimeoutError)
    assert failures == ([stream.error] if capture else [])
    assert status.count("Слушаю") == (2 if capture else 0)
    assert api.events.count("waveInOpen") == api.events.count("waveInClose") == 3
    assert not audio._CAPTURE.locked()


def test_zero_buffer_startup_reopens_before_reporting_ready(monkeypatch):
    api = FakeWinMM()
    api.capture = False
    original = api.waveInStart

    def start(*args):
        rc = original(*args)
        api.capture = True
        return rc

    api.waveInStart = start
    monkeypatch.setattr(audio, "_driver", lambda: api)
    monkeypatch.setattr(audio, "_INPUT_TIMEOUT", 0.1)
    monkeypatch.setattr(audio, "_START_DELAYS", (0.01,) * 3)
    monkeypatch.setattr(audio, "_STABLE_BYTES", 960)
    stream = audio.WindowsAudio(playback=False, auto_recover=True)
    captured = []
    try:
        stream.start(captured.append)
        assert captured and api.events.count("waveInStart") == 2
    finally:
        stream.close()
    assert stream._recoveries == 0
    assert api.events.count("waveInClose") == 2


def test_established_stream_can_outlast_a_nine_second_rdp_gap(monkeypatch):
    assert sum(audio._RESUME_DELAYS[len(audio._START_DELAYS):]) >= 10
    assert sum(audio._START_DELAYS) + (len(audio._START_DELAYS) + 1) * (audio._INPUT_TIMEOUT + 0.1) < audio._START_TIMEOUT
    delays = audio._RESUME_DELAYS
    api = FakeWinMM()
    calls = []
    resumed = threading.Event()

    def devices():
        # Advance the simulated outage clock by the configured retry waits.
        elapsed = sum(delays[:len(calls)])
        calls.append(elapsed)
        return int(elapsed == 0 or elapsed >= 9)

    api.waveInGetNumDevs = devices
    monkeypatch.setattr(audio, "_driver", lambda: api)
    monkeypatch.setattr(audio, "_INPUT_TIMEOUT", 0.08)
    monkeypatch.setattr(audio, "_RESUME_DELAYS", tuple(x / 100 for x in delays))
    stream = audio.WindowsAudio(playback=False, auto_recover=True)
    try:
        stream.start(lambda _: resumed.set() if calls[-1] >= 9 else None)
        assert resumed.wait(1)
        assert stream.error is None
    finally:
        stream.close()
    assert len(calls) <= len(delays) + 1
    assert api.events.count("waveInOpen") == api.events.count("waveInClose") == 2
    assert not audio._CAPTURE.locked()


def test_echo_guard_passes_independent_speech():
    rng = random.Random(5)

    def samples():
        return [rng.randrange(-10000, 10000) * 2 for _ in range(480)]

    echo = audio._EchoGuard()
    spoken = samples()
    other = struct.pack("<480h", *samples())
    echo.push(struct.pack("<480h", *spoken))
    echo.push(other)
    assert echo.filter(struct.pack("<480h", *(s // 2 for s in spoken))) == bytes(960)
    fresh = struct.pack("<480h", *samples())
    assert echo.filter(fresh) == fresh
