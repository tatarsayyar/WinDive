"""Optional stateless WinDive PCM kernels. Do not search PATH for this DLL."""

from __future__ import annotations

import math
import sys
from array import array
from pathlib import Path


def _load(path: Path):
    if sys.platform != "win32" or sys.maxsize <= 2**32:
        return None
    try:
        import ctypes as c

        # The DLL is shipped beside this module. Its only dependencies are OS libraries.
        dll = c.CDLL(str(path.resolve()), winmode=0x800)  # LOAD_LIBRARY_SEARCH_SYSTEM32
        dll.windive_audio_abi.argtypes = []
        dll.windive_audio_abi.restype = c.c_uint32
        if dll.windive_audio_abi() != 1:
            return None
        frame = [c.c_char_p, c.c_size_t]
        dll.windive_rms.argtypes = frame
        dll.windive_rms.restype = c.c_double
        dll.windive_rms_absolute.argtypes = frame
        dll.windive_rms_absolute.restype = c.c_double
        dll.windive_resample.argtypes = [*frame, c.c_uint32, c.c_uint32, c.c_void_p, c.c_size_t]
        dll.windive_resample.restype = c.c_int32
        dll.windive_echo.argtypes = [*frame, c.c_void_p, c.c_size_t]
        dll.windive_echo.restype = c.c_int32
        return dll
    except (ImportError, AttributeError, OSError):
        return None


_dll = _load(Path(__file__).with_name("windive_audio.dll"))


def available() -> bool:
    return _dll is not None


def rms(pcm: bytes) -> float:
    """Energy over every fourth signed 16-bit sample, normalized to full scale."""
    if _dll is not None and type(pcm) is bytes and len(pcm) <= 0xFFFFFFFF and not len(pcm) % 2:
        return _dll.windive_rms(pcm, len(pcm))
    sub = memoryview(pcm).cast("h")[::4]
    return math.sqrt(sum(x * x for x in sub) / len(sub)) / 32768.0 if sub else 0.0


def rms_absolute(pcm: bytes) -> float:
    """Full-frame PCM16LE RMS, 0..32768. Ignore any trailing partial sample."""
    if _dll is not None and type(pcm) is bytes and len(pcm) <= 0xFFFFFFFF:
        return _dll.windive_rms_absolute(pcm, len(pcm))
    samples = array("h", pcm[: (len(pcm) // 2) * 2])
    if sys.byteorder != "little":
        samples.byteswap()
    return math.sqrt(sum(x * x for x in samples) / len(samples)) if samples else 0.0


def resample(pcm: bytes, src: int, dst: int) -> bytes | None:
    """Return None to request the portable path for nonstandard inputs."""
    if _dll is None or type(pcm) is not bytes or len(pcm) < 2:
        return None
    if type(src) is not int or type(dst) is not int or not (0 < src <= 0xFFFFFFFF and 0 < dst <= 0xFFFFFFFF):
        return None
    import ctypes as c

    samples = max(1, int((len(pcm) // 2) * dst / src))
    out = c.create_string_buffer(2 * samples)
    if _dll.windive_resample(pcm, len(pcm), src, dst, out, samples):
        return out.raw
    return None


def echo(pcm: bytes, history) -> bool | None:
    """Take an owned playback snapshot before releasing the GIL."""
    if _dll is None or type(pcm) is not bytes or len(pcm) != 960:
        return None
    bins = array("I", history)
    if not bins:
        return False
    address, count = bins.buffer_info()
    result = _dll.windive_echo(pcm, len(pcm), address, count)
    return None if result < 0 else bool(result)
