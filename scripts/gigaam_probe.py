"""Measure local ASR only. No microphone or computer control. Use dedicated test WAVs."""

import argparse
import json
from pathlib import Path
import statistics
import sys
import time
import wave


def probe():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("wav", type=Path)
    parser.add_argument("--seconds", type=float)
    parser.add_argument("--repeat", type=int, default=1)
    parser.add_argument("--expected")
    parser.add_argument("--source", action="store_true", help="Use this checkout instead of the installed module")
    args = parser.parse_args()
    if args.source:
        sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "src"))
    from freefall.live import native_audio
    from freefall.live.gigaam import GigaAMRecognizer

    with wave.open(str(args.wav)) as data:
        if (data.getsampwidth(), data.getnchannels(), data.getframerate()) != (2, 1, 24000):
            parser.error("Expected mono 24 kHz PCM16 WAV")
        pcm = data.readframes(int(args.seconds * 24000) if args.seconds else data.getnframes())
    if not pcm or args.repeat < 1:
        parser.error("Input and repeat count must be positive")
    start = time.perf_counter()
    decoder = GigaAMRecognizer()
    cold = time.perf_counter() - start
    tails, elapsed = [], []
    matched = 0
    for _ in range(args.repeat):
        start = time.perf_counter()
        for offset in range(0, len(pcm), 960):
            decoder.accept(pcm[offset:offset + 960])
        boundary = time.perf_counter()
        result = decoder.finish()
        end = time.perf_counter()
        tails.append(round((end - boundary) * 1000, 2))
        elapsed.append(round(end - start, 3))
        matched += result["text"] == args.expected
    print(json.dumps({
        "native_audio": native_audio.available(), "model_load_s": round(cold, 3),
        "duration_s": round(len(pcm) / 48000, 3), "inference_s": elapsed,
        "finalize_ms": tails, "median_finalize_ms": statistics.median(tails),
        "matches": matched if args.expected else None, "text": result["text"],
    }, ensure_ascii=False))
    return int(args.expected is not None and matched != args.repeat)


if __name__ == "__main__":
    sys.exit(probe())
