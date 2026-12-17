"""Local Russian speech for Drive. Audio never enters the model provider."""
from collections import deque
from concurrent.futures import ThreadPoolExecutor
import os
from queue import Empty, Full, Queue
import tempfile
import threading
from pathlib import Path

from .native_audio import rms_absolute


class Segmenter:
    """Endpoint 20 ms PCM frames with pre-roll. Never dispatch a truncated utterance."""
    def __init__(self, recognizer):
        self.decoder = recognizer
        self.pre = deque(maxlen=16)
        self.active = False
        self.voiced = self.quiet = 0
        self.noise = 55.0

    def feed(self, frame):
        energy = rms_absolute(frame)
        voice = energy >= max(240, min(1050, self.noise * 3))
        if not self.active:
            self.pre.append(frame)
            if not voice:
                self.voiced = 0
                self.noise = .97 * self.noise + .03 * min(energy, 350)
                return None
            self.voiced += 1
            if self.voiced < 2:
                return None
            self.active = True
            self.decoder.accept(b"".join(self.pre))
            self.pre.clear()
            return None
        self.decoder.accept(frame)
        if voice:
            self.voiced += 1
            self.quiet = 0
        else:
            self.quiet += 1
        if self.quiet < 32:
            return None
        enough = self.voiced >= 5
        self.active = False
        self.voiced = self.quiet = 0
        result = self.decoder.finish()
        return result.get("text", "").strip() if enough else ""


def command(job, text):
    if (not job.get("live") or job.get("mode") != "drive" or job.get("consent") is not True
            or job.get("sheet") or job.get("liveModel") not in ("GigaAM v4", "Vosk")):
        raise ValueError("Local speech requires explicit Drive consent")
    return dict(job, task=text, live=False, liveVoice=False, liveModel="", sheet=None)


def listen(job, cancelled, run, *, audio_factory=None, decoder=None):
    command(job, "")
    if decoder is None:
        if job["liveModel"] == "Vosk":
            from .windows_keys import KeyRecognizer
            decoder = KeyRecognizer()
        else:
            from .gigaam import GigaAMRecognizer
            decoder = GigaAMRecognizer()
    if audio_factory is None:
        from .windows_audio import WindowsAudio
        audio_factory = WindowsAudio
    segments = Segmenter(decoder)
    queue = Queue(maxsize=100)
    lost = threading.Event()

    def feed(frame):
        try:
            queue.put_nowait(frame)
        except Full:
            # Fail closed rather than lose a negation or send stale input.
            lost.set()

    def emit(text):
        print(text, flush=True)

    def execute(text, stop):
        original = dict(os.environ)
        try:
            with tempfile.TemporaryDirectory(prefix="windive-turn-", ignore_cleanup_errors=True) as tmp:
                return run(command(job, text), stop, Path(tmp))
        finally:
            os.environ.clear()
            os.environ.update(original)

    audio = audio_factory(playback=False, input_device=job.get("micDevice", -1),
                          on_level=lambda n: emit(f"live.level: {n}"), auto_recover=False)
    pending = None
    stop = threading.Event()
    pool = ThreadPoolExecutor(max_workers=1)
    try:
        audio.start(feed)
        emit("live: Слушаю")
        while not cancelled.is_set():
            if lost.is_set() or audio.error:
                emit("live.error: Прерван поток звука. Запустите Live снова.")
                return 1
            if pending and pending.done():
                code = pending.result()
                if code == 2 and not stop.is_set():
                    return 2
                if code and not stop.is_set():
                    emit("live.error: Проверьте подключение и доступность модели.")
                    return 1
                pending = None
                emit("live: Слушаю")
            try:
                chunk = queue.get(timeout=.03)
            except Empty:
                continue
            text = segments.feed(chunk)
            if not text or cancelled.is_set() or lost.is_set():
                continue
            emit("Вы: " + " ".join(text.split()))
            if pending:
                stop.set()
                # Never overlap two controllers, or replay a queue of actions.
                try:
                    pending.result(timeout=4)
                except TimeoutError:
                    emit("live.error: Не удалось остановить прошлую задачу.")
                    return 1
                pending = None
            if text.casefold().strip(" .!?") in ("стоп", "отмена", "остановись", "отмени"):
                emit("live: Слушаю")
                continue
            if cancelled.is_set() or lost.is_set():
                continue
            stop = threading.Event()
            emit("live: Выполняю")
            pending = pool.submit(execute, text, stop)
        return 2
    finally:
        stop.set()
        audio.close()
        pool.shutdown(wait=True, cancel_futures=True)
