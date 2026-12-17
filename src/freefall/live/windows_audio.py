"""Windows Live capture with optional playback. No per-chunk subprocesses.

One worker owns the WinMM handles and pinned buffers. Its callback receives
24 kHz, mono, little-endian signed PCM16; the event loop never waits for the
speaker to finish. Passing a raw PCM file explicitly replaces BOTH devices.
"""

from __future__ import annotations

import ctypes as C
import math
import threading
import time
from collections import deque
from contextlib import ExitStack, contextmanager, suppress

from . import native_audio

_RATE = 24000
_CHUNK = _RATE * 2 // 50  # 20 ms
_DONE = 1
_MAPPER = 0xFFFFFFFF  # Windows default recording / playback devices
_U32, _U16, _PTR = C.c_uint32, C.c_uint16, C.c_void_p
_START_TIMEOUT = 5.0
# The input ring holds 200 ms. A second without a single completion means
# even silent PCM is missing. Keep all three reopens inside startup's budget.
_INPUT_TIMEOUT = 0.9
_CLOSE_TIMEOUT = 1.0
# A Remote Audio driver can block in waveInReset for the lifetime of a
# disconnected virtual channel. An explicit stop must still return promptly.
_DRIVER_RECOVERY_TIMEOUT = 12.0
_START_DELAYS = (0.2,) * 3
# AUDIO_INPUT can disappear for 6–9 seconds while RDP itself stays up.
# Even immediate open failures allow 11.7 s of recovery. All waits happen
# with both handles closed and are interrupted by request_stop().
_RESUME_DELAYS = (0.2, 0.5, 1.0) + (2.0,) * 5
_STABLE_BYTES = _RATE * 2  # one second of actual input, not just one packet
# Never layer another capture on top of a delayed WinMM shutdown. Only the
# device thread releases this lock, after the last handle has been closed.
_CAPTURE = threading.Lock()


class _Format(C.Structure):
    _pack_ = 1
    _fields_ = [
        ("tag", _U16), ("channels", _U16), ("rate", _U32), ("bytes_sec", _U32),
        ("align", _U16), ("bits", _U16), ("extra", _U16),
    ]


class _Header(C.Structure):
    _fields_ = [
        ("data", _PTR), ("length", _U32), ("recorded", _U32), ("user", _PTR),
        ("flags", _U32), ("loops", _U32), ("next", _PTR), ("reserved", _PTR),
    ]


class _WaveInCapsW(C.Structure):
    _pack_ = 1
    _fields_ = [
        ("mid", _U16), ("pid", _U16), ("driver_ver", _U32),
        ("pname", C.c_wchar * 32), ("formats", _U32), ("channels", _U16), ("reserved", _U16),
    ]


def _driver():
    api = C.WinDLL("winmm")
    for side in ("waveIn", "waveOut"):
        getattr(api, side + "GetNumDevs").argtypes = []
        getattr(api, side + "Open").argtypes = [C.POINTER(_PTR), _U32, C.POINTER(_Format), _PTR, _PTR, _U32]
        for name in ("Reset", "Close"):
            getattr(api, side + name).argtypes = [_PTR]
        for name in ("PrepareHeader", "UnprepareHeader", "AddBuffer" if side == "waveIn" else "Write"):
            getattr(api, side + name).argtypes = [_PTR, C.POINTER(_Header), _U32]
    api.waveInStart.argtypes = [_PTR]
    return api


def device_counts() -> tuple[int, int]:
    """Count available devices without opening either device."""
    api = _driver()
    return api.waveInGetNumDevs(), api.waveOutGetNumDevs()


def list_input_devices() -> list[tuple[int, str]]:
    """Return `[(device_id, name), ...]` for available WinMM recording devices."""
    try:
        api = _driver()
        api.waveInGetDevCapsW.argtypes = [C.c_size_t, C.POINTER(_WaveInCapsW), _U32]
        count = int(api.waveInGetNumDevs())
    except Exception:
        return []
    out: list[tuple[int, str]] = []
    for idx in range(count):
        caps = _WaveInCapsW()
        try:
            if api.waveInGetDevCapsW(idx, C.byref(caps), C.sizeof(caps)) == 0:
                name = caps.pname.strip() or f"Microphone {idx + 1}"
                out.append((idx, name))
        except Exception:
            continue
    return out


def _check(code, operation):
    if code:
        raise OSError(f"{operation} (WinMM {code})")


def _level_percent(pcm: bytes) -> int:
    """Fast 0..100 visual voice level from a 20 ms PCM16 chunk."""
    if len(pcm) < 8:
        return 0
    rms = native_audio.rms(pcm)
    if rms <= 0.002:
        return 0
    # Logarithmic perceptual curve so quiet speech is clearly visible.
    scaled = int(min(100, max(1, (math.log10(rms * 500.0 + 1.0) / math.log10(501.0)) * 100.0)))
    return scaled


class _Buffer:
    def __init__(self):
        self.memory = C.create_string_buffer(_CHUNK)
        self.header = _Header(C.addressof(self.memory), _CHUNK)
        self.queued = False

    def submit(self, fn, handle, name):
        self.header.flags &= ~_DONE
        self.header.recorded = 0
        _check(fn(handle, C.byref(self.header), C.sizeof(_Header)), name)
        self.queued = True


@contextmanager
def _device(api, side, count, stop, device_id=_MAPPER):
    if stop.is_set():
        raise InterruptedError("Audio session closed")
    handle = _PTR()
    fmt = _Format(1, 1, _RATE, _RATE * 2, 2, 16, 0)
    result = getattr(api, side + "Open")(C.byref(handle), device_id, C.byref(fmt), None, None, 0)
    _check(result, "Не удалось открыть " + ("микрофон" if side == "waveIn" else "аудиовыход"))
    prepared = []
    try:
        for _ in range(count):
            if stop.is_set():
                raise InterruptedError("Audio session closed")
            buf = _Buffer()
            _check(getattr(api, side + "PrepareHeader")(handle, C.byref(buf.header), C.sizeof(_Header)), side)
            prepared.append(buf)
        yield handle, prepared
    finally:
        # WinMM owns the backing arrays until reset returns all queued buffers.
        if any(buf.queued and not buf.header.flags & _DONE for buf in prepared):
            getattr(api, side + "Reset")(handle)
        for buf in prepared:
            getattr(api, side + "UnprepareHeader")(handle, C.byref(buf.header), C.sizeof(_Header))
        getattr(api, side + "Close")(handle)


class _EchoGuard:
    """Suppress near-identical speaker echoes, without muting during a reply.

    Compare 1 ms amplitude envelopes at varying device latencies. Require a
    strong match in the current block. This is conservative, not full AEC;
    headphones remain preferable with loud speakers or reverberant rooms.
    """

    def __init__(self):
        self.history = deque(maxlen=500)
        self.tail = b""
        self.until = 0.0

    @staticmethod
    def envelope(pcm):
        samples = memoryview(pcm).cast("h")
        return [sum(map(abs, samples[i:i + 24])) for i in range(0, len(samples) - 23, 24)]

    def push(self, pcm):
        now = time.monotonic()
        if now > self.until:
            self.history.clear()
            self.tail = b""
        pcm = self.tail + pcm
        n = len(pcm) // 48 * 48
        self.history.extend(self.envelope(pcm[:n]))
        self.tail = pcm[n:]
        self.until = now + 0.6

    def filter(self, pcm):
        if time.monotonic() > self.until or len(pcm) != _CHUNK or not self.history:
            return pcm
        matched = native_audio.echo(pcm, self.history)
        if matched is not None:
            return bytes(len(pcm)) if matched else pcm
        x = self.envelope(pcm)
        n = len(x)
        sx = sum(x)
        if sx < n * 24 * 12:
            return pcm
        xx = n * sum(v * v for v in x) - sx * sx
        if xx < (n * 24 * 30) ** 2:
            return pcm
        y = list(self.history)
        thresh = 0.94 ** 2 * xx
        for i in range(len(y) - n, -1, -1):
            window = y[i:i + n]
            sy = sum(window)
            if sx > sy or not sy:
                continue
            xy = n * sum(a * b for a, b in zip(x, window)) - sx * sy
            if xy > 0:
                yy = n * sum(v * v for v in window) - sy * sy
                if xy * xy > thresh * yy:
                    return bytes(len(pcm))
        return pcm


class WindowsAudio:
    def __init__(
        self,
        pcm_file=None,
        *,
        on_error=None,
        playback=True,
        input_device=_MAPPER,
        on_level=None,
        on_status=None,
        auto_recover=False,
    ):
        self._file = pcm_file
        self._on_error = on_error
        self._playback = playback
        self._input_device = _MAPPER if input_device is None or input_device < 0 else int(input_device)
        self._on_level = on_level
        self._on_status = on_status
        self._auto_recover = auto_recover
        self._stop = threading.Event()
        self._ready = threading.Event()
        self._wake = threading.Event()
        self._recover = threading.Event()
        self._lock = threading.Lock()
        self._queue = deque()
        self._online = False
        self._reset = False
        self._thread = None
        self._watchdog = None
        self._last_input = 0.0
        self._last_level_at = 0.0
        self._last_level_val = -1
        self._recoveries = 0
        self.error = None
        self.output_bytes = 0

    def start(self, on_pcm):
        """Wait for real input, not only a successful waveInStart call."""
        if self._thread is not None or self._stop.is_set():
            raise RuntimeError("Audio session already started or closed")
        self._thread = threading.Thread(target=self._run, args=(on_pcm,), name="WinDiveAudio", daemon=True)
        self._thread.start()
        if not self._ready.wait(_START_TIMEOUT):
            self._fail(TimeoutError("Нет ответа от аудиоустройства при подключении."), notify=False)
        if self.error is not None:
            raise self.error
        if self._stop.is_set():
            raise InterruptedError("Audio session closed")

    def _fail(self, exc, *, notify):
        with self._lock:
            if self._stop.is_set():
                return
            self.error = exc
            self._stop.set()
            self._queue.clear()
            notify = notify and self._ready.is_set()
            self._ready.set()
        self._wake.set()
        if notify and self._on_error is not None:
            self._on_error(exc)

    def _retry_delays(self):
        return _RESUME_DELAYS if self._ready.is_set() else _START_DELAYS

    def _status(self, text):
        # Rendering a status must never terminate the device or its watchdog.
        if self._on_status is not None:
            with suppress(Exception):
                self._on_status(text)

    def _watch(self):
        # A disconnected Remote Audio endpoint can silently stop completing
        # buffers, or block the WinMM thread inside a native call. When
        # auto_recover is enabled, try to reopen the RDP channel transparently
        # before giving up.
        while not self._stop.wait(min(0.1, _INPUT_TIMEOUT / 2)):
            elapsed = time.monotonic() - self._last_input
            if self._recover.is_set():
                # A blocked WinMM call cannot observe the reopen request.
                # Signal the owner, but keep the capture lock and pinned
                # buffers until the driver really returns.
                wait = _DRIVER_RECOVERY_TIMEOUT if self._ready.is_set() else _CLOSE_TIMEOUT
                if elapsed >= _INPUT_TIMEOUT + wait:
                    self._fail(TimeoutError("Аудиодрайвер не отвечает при переподключении."), notify=True)
                    return
                continue
            if elapsed >= _INPUT_TIMEOUT:
                if self._auto_recover and self._recoveries < len(self._retry_delays()):
                    self._recover.set()
                    self._discard_output()
                    self._wake.set()
                    self._status("Переподключаю микрофон…")
                    continue
                self._fail(TimeoutError("Микрофон перестал передавать звук. Проверьте подключение RDP."),
                           notify=True)
                return

    def _emit_level(self, pcm: bytes):
        if self._on_level is None:
            return
        now = time.monotonic()
        if now - self._last_level_at < 0.065:
            return
        lvl = _level_percent(pcm)
        if (abs(lvl - self._last_level_val) >= 2 or (lvl == 0 and self._last_level_val != 0)
                or now - self._last_level_at >= 1.0):
            self._last_level_at = now
            self._last_level_val = lvl
            self._on_level(lvl)

    def _discard_output(self):
        with self._lock:
            self._online = False
            self._queue.clear()

    def play(self, pcm_bytes):
        if not self._playback:
            return
        if len(pcm_bytes) % 2:
            raise ValueError("Expected PCM16")
        with self._lock:
            if self._stop.is_set() or not pcm_bytes:
                return
            if self._file is None and (not self._online or self._recover.is_set()):
                return
            self.output_bytes += len(pcm_bytes)
            if self._file is None:
                for i in range(0, len(pcm_bytes), _CHUNK):
                    self._queue.append(bytes(pcm_bytes[i:i + _CHUNK]))
                self._wake.set()

    def interrupt(self):
        """Discard queued speech and reset hardware on the device thread."""
        if not self._playback:
            return
        with self._lock:
            self._queue.clear()
            self._reset = True
        self._wake.set()

    def request_stop(self):
        """Signal capture immediately even while the network loop is unwinding."""
        self._stop.set()
        self._ready.set()
        self._wake.set()

    def close(self):
        self.request_stop()
        with self._lock:
            self._queue.clear()
        deadline = time.monotonic() + _CLOSE_TIMEOUT
        for worker in (self._thread, self._watchdog):
            if worker is not None and worker is not threading.current_thread() and worker.is_alive():
                worker.join(max(0.0, deadline - time.monotonic()))

    def _run(self, on_pcm):
        try:
            if self._file is None:
                if not _CAPTURE.acquire(blocking=False):
                    raise OSError("Предыдущий сеанс WinDive ещё освобождает микрофон.")
                try:
                    self._stream(on_pcm)
                finally:
                    _CAPTURE.release()
            else:
                self._replay(on_pcm)
        except Exception as exc:
            self._fail(exc, notify=self._ready.is_set())
        finally:
            self._ready.set()

    def _replay(self, on_pcm):
        with open(self._file, "rb") as f:
            if f.seek(0, 2) % 2:
                raise ValueError("Expected raw PCM16")
            f.seek(0)
            self._ready.set()
            next_at = time.monotonic()
            while not self._stop.is_set():
                chunk = f.read(_CHUNK).ljust(_CHUNK, b"\0")
                self._emit_level(chunk)
                on_pcm(chunk)
                next_at += 0.020
                # Windows events can wake a tick early. Do not emit the next frame early.
                while (remaining := next_at - time.monotonic()) > 0:
                    if self._stop.wait(remaining):
                        return

    def _stream(self, on_pcm):
        api = _driver()
        while not self._stop.is_set():
            try:
                if not api.waveInGetNumDevs():
                    raise OSError("Windows не видит микрофон. Проверьте устройство записи или перенаправление RDP.")
                if self._playback and not api.waveOutGetNumDevs():
                    raise OSError("Windows не видит аудиовыход. Проверьте устройство воспроизведения.")
                self._stream_once(api, on_pcm)
            except OSError:
                if self._stop.is_set():
                    return
                if self._watchdog is None or not self._auto_recover or self._recoveries >= len(self._retry_delays()):
                    raise
                self._discard_output()
                self._status("Переподключаю микрофон…")
            else:
                if self._stop.is_set() or not self._recover.is_set():
                    return
            # Only the device owner spends a retry, after both previous
            # handles are closed. Backoff must not count as another stall.
            delay = self._retry_delays()[self._recoveries]
            self._recoveries += 1
            self._last_input = time.monotonic() + delay
            self._recover.clear()
            if self._stop.wait(delay):
                return

    def _stream_once(self, api, on_pcm):
        echo = _EchoGuard()
        if self._stop.is_set():
            return
        # Release the mic before speaker teardown, which can stall on RDP.
        with ExitStack() as stack, _device(api, "waveIn", 10, self._stop, self._input_device) as (mic, inputs):
            speaker, outputs = None, ()
            if self._playback:
                speaker, outputs = stack.enter_context(_device(api, "waveOut", 4, self._stop))
            available = deque(outputs)
            playing = deque()
            recording = deque(inputs)
            for buf in recording:
                if self._stop.is_set():
                    return
                buf.submit(api.waveInAddBuffer, mic, "waveInAddBuffer")
            if self._stop.is_set():
                return
            _check(api.waveInStart(mic), "waveInStart")
            self._last_input = time.monotonic()
            if self._watchdog is None:
                self._watchdog = threading.Thread(target=self._watch, name="WinDiveMicMonitor", daemon=True)
                self._watchdog.start()
            received = 0
            while not self._stop.is_set() and not self._recover.is_set():
                self._wake.clear()
                # Only this worker owns the driver. A slow waveOut call on
                # Remote Audio must never hold the asyncio producer lock.
                with self._lock:
                    reset, self._reset = self._reset, False
                while playing and playing[0].header.flags & _DONE:
                    available.append(playing.popleft())
                if reset and playing:
                    _check(api.waveOutReset(speaker), "waveOutReset")
                    for buf in playing:
                        buf.queued = False
                    available.extend(playing)
                    playing.clear()
                    echo = _EchoGuard()
                while available:
                    with self._lock:
                        if self._stop.is_set() or self._recover.is_set() or self._reset or not self._queue:
                            break
                        pcm = self._queue.popleft()
                    buf = available.popleft()
                    buf.header.length = len(pcm)
                    C.memmove(buf.memory, pcm, len(pcm))
                    buf.submit(api.waveOutWrite, speaker, "waveOutWrite")
                    playing.append(buf)
                    echo.push(pcm)
                got_any = False
                for _ in range(len(recording)):
                    if self._stop.is_set() or self._recover.is_set() or not recording[0].header.flags & _DONE:
                        break
                    got_any = True
                    buf = recording.popleft()
                    pcm = buf.memory[:buf.header.recorded]
                    buf.submit(api.waveInAddBuffer, mic, "waveInAddBuffer")
                    recording.append(buf)
                    if pcm and not self._stop.is_set() and not self._recover.is_set():
                        # Silence is valid input. Only a missing buffer is a stall.
                        self._last_input = time.monotonic()
                        filtered = echo.filter(pcm) if self._playback else pcm
                        self._emit_level(filtered)
                        on_pcm(filtered)
                        if not received and not self._stop.is_set():
                            with self._lock:
                                self._online = True
                            self._ready.set()
                            if self._recoveries:
                                self._status("Слушаю")
                        received += len(pcm)
                        if self._recoveries and received >= _STABLE_BYTES:
                            self._recoveries = 0
                self._wake.wait(0.002 if got_any or playing else 0.005)
