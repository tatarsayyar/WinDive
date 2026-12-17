"""Short Russian Live commands + fast local endpointing. Never accept partial ASR."""

import asyncio
import ctypes as C
import json
import math
import re
import sys
import threading
from collections import deque
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from ..commands import quote

_KEYS = {word: str(i) for i, word in enumerate(
    "ноль один два три четыре пять шесть семь восемь девять".split())}
_KEYS.update({"вверх": "up", "вниз": "down", "влево": "left", "вправо": "right"})
_PREFIX = ("клавиша", "нажми клавишу", "нажми цифру")
_SHORTCUTS = {
    "выдели все": "ctrl+a",
    "выдели весь текст": "ctrl+a",
    "выделить весь текст": "ctrl+a",
    "выделите весь текст": "ctrl+a",
    "открой поиск": "ctrl+f",
    "открой поиск по странице": "ctrl+f",
    "на страницу вверх": "pageup",
    "на страницу вниз": "pagedown",
    "страница вверх": "pageup",
    "страница вниз": "pagedown",
    "прокрути страницу вверх": "pageup",
    "прокрути страницу вниз": "pagedown",
    "прокрути вверх": "pageup",
    "прокрути вниз": "pagedown",
    "листай вверх": "pageup",
    "листай вниз": "pagedown",
    "следующее слово": "ctrl+right",
    "предыдущее слово": "ctrl+left",
    "скопируй текст": "ctrl+c",
    "вставь текст": "ctrl+v",
    "вырежи текст": "ctrl+x",
    "отмени действие": "ctrl+z",
    "верни действие": "ctrl+y",
    "сохрани файл": "ctrl+s",
    "следующая вкладка": "ctrl+tab",
    "предыдущая вкладка": "ctrl+shift+tab",
    "новая вкладка": "ctrl+t",
    "обнови страницу": "ctrl+r",
    "страница назад": "alt+left",
    "страница вперед": "alt+right",
    "увеличь масштаб": "ctrl+=",
    "уменьши масштаб": "ctrl+-",
    "сбрось масштаб": "ctrl+0",
}
for _phrase, _chord in (("в начало строки", "home"), ("в конец строки", "end"),
                        ("в начало документа", "ctrl+home"), ("в конец документа", "ctrl+end")):
    for _lead in ("", "перейди ", "перемести курсор "):
        _SHORTCUTS[_lead + _phrase] = _chord

# Only short single instructions. Anything else goes through ordinary Live.
_SWITCH = re.compile(r"переключись на ([а-яёa-z]{2,24}(?: [а-яёa-z]{2,24}){0,2})")
_DICTATE = re.compile(r"(?:напечатай(?:те)?(?: текст)?|введи(?:те)? текст|напиши(?:те)? текст) ([а-яё]{2,18}(?: [а-яё]{2,18}){0,4})")
_REJECT = re.compile(
    r"\b(?:не|нет|нельзя|никогда|без|стоп|останов\w*|подожд\w*|погоди\w*|отмена|если|или|затем|теперь|потом|сначала|еще|ещё|"
    r"пожалуйста|пожалуй|ну|вот|ладно|давай|да|мне|это|там|тут|сюда|сейчас|просто|только|"
    r"запущенн\w*|открыт\w*|окно|приложение|программ\w*|друго\w*|следующ\w*|предыдущ\w*|"
    r"наж\w*|жми|выдел\w*|напечат\w*|напиш\w*|переключ\w*|отправ\w*|ввод\w*|введ\w*|"
    r"сохран\w*|закро\w*|откро\w*|удал\w*|очист\w*|встав\w*|замен\w*|скопир\w*|отмен\w*|"
    r"клавиш\w*|строку|строки|пробел|энтер|ентер|парол\w*|логин|код|ключ|команд\w*|"
    r"текст|слово|слова|фразу|цифр\w*|число|букв\w*|точк\w*|запят\w*|кавыч\w*|"
    r"enter|return|delete|send|not|and|or|https?|www|exe|cmd|powershell|терминал)\b"
)
_MAX_BYTES = 48_000 * 7
_BATCH_BYTES = 48_000 * 80 // 1000
# Process-wide cache of loaded Vosk models so Live reconnects take <5 ms.
_MODEL_LOCK = threading.Lock()
_MODEL_CACHE: dict[Path, tuple[C.CDLL, int]] = {}


def _rms(pcm: bytes) -> float:
    if len(pcm) < 8:
        return 0.0
    samples = memoryview(pcm).cast("h")
    sub = samples[::4]
    return math.sqrt(sum(x * x for x in sub) / len(sub)) / 32768.0 if sub else 0.0


def _text(result, minimum, max_words=7, *, last_minimum=0.92):
    if not isinstance(result, dict) or not isinstance(result.get("result"), list):
        return None
    words = result["result"]
    if not 2 <= len(words) <= max_words:
        return None
    for word in words:
        if not isinstance(word, dict) or not isinstance(word.get("word"), str):
            return None
        score = word.get("conf")
        if (not word["word"].isalpha() or type(score) not in (float, int)
                or not minimum <= score <= 1):
            return None
    text = " ".join(w["word"] for w in words)
    if text == result.get("text") and words[-1]["conf"] >= last_minimum:
        return text.lower()
    return None


def raw_transcript(result) -> str:
    """Return full decoded final text from Vosk (for fast safety checks)."""
    if not isinstance(result, dict):
        return ""
    text = result.get("text")
    return text.strip() if isinstance(text, str) else ""


def key_command(result):
    text = _text(result, 0.78)
    if not text:
        return None
    prefix, _, word = text.rpartition(" ")
    key = _KEYS.get(word)
    if prefix not in _PREFIX or not key or (prefix == "нажми цифру" and not key.isdigit()):
        return None
    return "press " + key


_CALC = re.compile(r"(?:набери|введи|напечатай)(?:те)? в калькуляторе (?:число )?(.+)")
_SMALL = ("ноль один два три четыре пять шесть семь восемь девять десять одиннадцать "
          "двенадцать тринадцать четырнадцать пятнадцать шестнадцать семнадцать "
          "восемнадцать девятнадцать").split()
_TENS = "двадцать тридцать сорок пятьдесят шестьдесят семьдесят восемьдесят девяносто".split()


def _number(words: str) -> str | None:
    if re.fullmatch(r"[0-9]{1,12}", words):
        return words
    if words in _SMALL:
        return str(_SMALL.index(words))
    tens, sep, ones = words.partition(" ")
    if tens in _TENS and (not sep or ones in _SMALL[1:10]):
        return str(20 + 10 * _TENS.index(tens) + (_SMALL.index(ones) if sep else 0))
    return None


def _calculator(text: str) -> str | None:
    if (m := _CALC.fullmatch(text)) and (digits := _number(m[1])):
        return "type " + quote(digits)
    return None


def command(result, editor=False, calculator=False) -> str | None:
    """Return at most one action for the normal Live dispatcher, never raw ASR."""
    key = key_command(result)
    if key:
        return key
    text = _text(result, 0.93)
    if not text:
        return None
    if calculator is True and (number := _calculator(text)):
        return number
    chord = _SHORTCUTS.get(text.replace("ё", "е"))
    if chord:
        return "press " + chord
    if match := _SWITCH.fullmatch(text):
        name = match[1]
        if not _REJECT.search(name):
            # WinInput::focus only switches to one already running window.
            return "open " + quote("Switch to " + name)
    if editor is True and (match := _DICTATE.fullmatch(text)):
        literal = match[1]
        if len(literal) <= 32 and not _REJECT.search(literal) and not _INCOMPLETE.search(literal):
            return "type " + quote(literal)
    return None


_INCOMPLETE = re.compile(r"(?:^| )(?:и|но|а|или|затем|потом|на|в|к|для|по|из|с|без|что|чтобы)$", re.I)
_WRITE = re.compile(
    r"(напечатай(?:те)?(?: текст)?|введи(?:те)? текст|напиши(?:те)? текст|"
    r"замени(?:те|ть)?(?: мне)? весь текст на(?: слова| фразу| текст)?)"
    r"[: ]+([«\"]?)([а-яё]{2,18}(?: [а-яё]{2,18}){0,4})([»\"]?)", re.I)


def final_actions(transcript: str, role: str) -> list[str] | None:
    """Parse a complete, single final utterance. Never infer actions from a prefix."""
    text = " ".join(transcript.strip().removesuffix(".").split())
    lower = text.lower()
    if role == "calculator" and (number := _calculator(lower)):
        return [number]
    if chord := _SHORTCUTS.get(lower.replace("ё", "е")):
        return ["press " + chord]
    if (switch := _SWITCH.fullmatch(lower)) and not _REJECT.search(switch[1]):
        return ["open " + quote("Switch to " + switch[1])]
    if role == "editor" and (match := _WRITE.fullmatch(text)):
        lead, left, literal, right = match.groups()
        if (left + right not in ("", "«»", '""') or len(literal) > 32
                or _REJECT.search(literal.lower()) or _INCOMPLETE.search(literal) or " и " in literal.lower()):
            return None
        prefix = ["press ctrl+a"] if lead.lower().startswith("замени") else []
        return prefix + ["type " + quote(literal)]
    return None


def explicit_dictation(text, role):
    """A complete short imperative with an explicit text marker, never a bare suffix."""
    if role != "editor" or not isinstance(text, str) or not re.fullmatch(
            r"(?:введи|напиши|напечатай)(?:те)? текст [а-яё]{2,18}(?: [а-яё]{2,18}){1,4}", text):
        return None
    lines = final_actions(text, role)
    return lines[0] if lines and len(lines) == 1 and lines[0].startswith("type ") else None


def stream_action(result, *, editor, calculator, dictation=False):
    """Only accept a complete decoder result, never a partial hypothesis."""
    line = command(result, editor=editor, calculator=calculator)
    if line:
        return line
    if editor and dictation and (literal := _text(result, 0.97, max_words=5)):
        # A short pause after a separately confirmed dictation cue. Only
        # literal multi-word text, never keyboard shortcuts or replacement.
        lines = final_actions("введи текст " + literal, "editor")
        if lines and len(lines) == 1 and lines[0].startswith("type "):
            return lines[0]
    text = _text(result, 0.80)
    if (text and _SHORTCUTS.get(text.replace("ё", "е")) == "ctrl+a"
            and all(w["conf"] >= 0.96 for w in result["result"][1:])):
        return "press ctrl+a"
    if (editor and text and result["result"][0]["conf"] >= 0.85
            and all(w["conf"] >= 0.98 for w in result["result"][1:])
            and (literal := explicit_dictation(text, "editor"))):
        return literal
    if editor and (text := _text(result, 0.96, max_words=11)):
        actions = final_actions(text, "editor")
        if actions and len(actions) == 2 and actions[0] == "press ctrl+a":
            return actions
    return None


def _retry_switch(result, decode):
    # Frame alignment can lower confidence in the last noun. Never turn a
    # different hypothesis, a negation, or an incomplete phrase into input.
    text = _text(result, 0.80, last_minimum=0.80)
    if not text or not (match := _SWITCH.fullmatch(text)) or _REJECT.search(match[1]):
        return None
    if any(w["conf"] < 0.97 for w in result["result"][:-1]):
        return None
    second = decode()
    if _text(second, 0.93) == text:
        return command(second)
    return None


def _verify_switch(result, alternatives):
    # Vosk can split the end of "переключись" into a separate "с".
    # Require agreement on the entire utterance, including the exact target.
    text = _text(result, 0.20)
    if not text:
        return None
    canonical = text.replace("переключи с на ", "переключись на ", 1)
    match = _SWITCH.fullmatch(canonical)
    if not match or _REJECT.search(match[1]):
        return None
    split = "переключи с на " + match[1]
    if text not in (canonical, split):
        return None
    tail = result["result"][2 if text == split else 1:]
    if not all(w["conf"] >= 0.97 for w in tail):
        return None
    options = alternatives()
    if not isinstance(options, list) or len(options) < 2:
        return None
    if not all(isinstance(item, dict) and item.get("text") in (canonical, split) for item in options):
        return None
    if {item["text"] for item in options} != {canonical, split}:
        return None
    return "open " + quote("Switch to " + match[1])


def _load_model(folder: Path):
    folder = folder.resolve()
    with _MODEL_LOCK:
        cached = _MODEL_CACHE.get(folder)
        if cached is not None:
            return cached
        api = C.CDLL(str(folder / "libvosk.dll"))
        ptr, string, number = C.c_void_p, C.c_char_p, C.c_int
        for name, result, args in (
            ("set_log_level", None, [number]),
            ("model_new", ptr, [string]),
            ("model_free", None, [ptr]),
            ("recognizer_new", ptr, [ptr, C.c_float]),
            ("recognizer_set_words", None, [ptr, number]),
            ("recognizer_set_max_alternatives", None, [ptr, number]),
            ("recognizer_accept_waveform", number, [ptr, string, number]),
            ("recognizer_final_result", string, [ptr]),
            ("recognizer_free", None, [ptr]),
        ):
            fn = getattr(api, "vosk_" + name)
            fn.restype, fn.argtypes = result, args
        api.vosk_set_log_level(-1)
        model = api.vosk_model_new(str(folder / "vosk-model-small-ru-0.22").encode())
        if not model:
            raise OSError("Russian speech model unavailable")
        _MODEL_CACHE[folder] = (api, model)
        return api, model


def preload_model(folder=None) -> bool:
    """Warm the local Russian Vosk model in memory during desktop standby."""
    try:
        folder = folder or Path(sys.executable).resolve().parents[2] / "speech"
        if not (Path(folder) / "vosk-model-small-ru-0.22").is_dir():
            return False
        _load_model(Path(folder))
        return True
    except Exception:
        return False


class KeyRecognizer:
    """Use the installed, pinned Vosk runtime only. FinalResult resets the decoder."""

    def __init__(self, folder=None):
        folder = folder or Path(sys.executable).resolve().parents[2] / "speech"
        self.api, self.model = _load_model(folder)
        self.rec = self.api.vosk_recognizer_new(self.model, 24000.0)
        if not self.rec:
            raise OSError("Cannot start local speech decoder")
        self.api.vosk_recognizer_set_words(self.rec, 1)
        self._audio = bytearray()
        self.verified_switch = None

    def __del__(self):
        if getattr(self, "rec", None):
            self.api.vosk_recognizer_free(self.rec)

    def accept(self, pcm):
        if len(self._audio) + len(pcm) <= _MAX_BYTES:
            self._audio.extend(pcm)
        if self.api.vosk_recognizer_accept_waveform(self.rec, pcm, len(pcm)) < 0:
            raise RuntimeError("Speech decoder failed")

    def finish(self):
        pcm, self._audio = self._audio, bytearray()
        result = json.loads(self.api.vosk_recognizer_final_result(self.rec) or b"{}")

        def alternatives():
            self.api.vosk_recognizer_set_max_alternatives(self.rec, 8)
            try:
                rc = self.api.vosk_recognizer_accept_waveform(self.rec, bytes(pcm), len(pcm))
                other = json.loads(self.api.vosk_recognizer_final_result(self.rec) or b"{}")
                return other.get("alternatives") if rc >= 0 else None
            finally:
                self.api.vosk_recognizer_set_max_alternatives(self.rec, 0)

        def realign():
            # Shift the analysis frames by 15 ms at 24 kHz, preserving every
            # input sample. Decode once, locally, without extending the stream.
            shifted = bytes(720) + pcm
            rc = self.api.vosk_recognizer_accept_waveform(self.rec, shifted, len(shifted))
            other = json.loads(self.api.vosk_recognizer_final_result(self.rec) or b"{}")
            return other if rc >= 0 else None

        self.verified_switch = None
        if pcm and not command(result):
            self.verified_switch = _verify_switch(result, alternatives)
            if not self.verified_switch:
                self.verified_switch = _retry_switch(result, realign)
        return result


class KeyStream:
    """Single worker. Supports server speech boundaries AND optional local VAD
    endpointing so short Russian commands run in ~0.3 s without US cloud RTT."""

    def __init__(self, *, local_vad: bool = False, on_local_end=None):
        self.decoder = KeyRecognizer()
        self.pool = ThreadPoolExecutor(1, thread_name_prefix="WinDiveKeys")
        # Server speech-start can arrive seconds late on a remote session.
        # Bound the pre-roll to the longest utterance accepted by this decoder.
        self.buffers = deque(maxlen=_MAX_BYTES // 960)
        self.batch = bytearray()
        self.pending = []
        self.active = False
        self.total = 0
        self.length = 0
        # Local VAD state (enabled only in live sessions that provide callback).
        self._local_vad = local_vad
        self._on_local_end = on_local_end
        self._local_started = False
        self._voiced_chunks = 0
        self._silent_chunks = 0

    def feed(self, pcm):
        self.total += len(pcm)
        if self._local_vad and not self.active:
            lvl = _rms(pcm)
            if lvl >= 0.018:
                self._voiced_chunks += 1
                self._silent_chunks = 0
                if self._voiced_chunks >= 3:
                    # Keep the quiet onset, including possible short negations.
                    pre = b"".join(list(self.buffers)[-25:]) + pcm
                    self.buffers.clear()
                    self.length = len(pre)
                    self.pending = [self.pool.submit(self.decoder.accept, pre)]
                    self.active = True
                    self._local_started = True
                    return
            else:
                self._voiced_chunks = 0
        if not self.active:
            self.buffers.append(pcm)
            return
        self.length += len(pcm)
        if self.length <= _MAX_BYTES:
            self.batch.extend(pcm)
            if len(self.batch) >= _BATCH_BYTES:
                self._flush()
        if self._local_vad and self._local_started:
            if _rms(pcm) < 0.012:
                self._silent_chunks += 1
                if self._silent_chunks >= 19 and self._on_local_end is not None:
                    self._local_started = False
                    self._voiced_chunks = 0
                    self._silent_chunks = 0
                    self._on_local_end()
            else:
                self._silent_chunks = 0

    def _flush(self):
        if self.batch:
            self.pending.append(self.pool.submit(self.decoder.accept, bytes(self.batch)))
            self.batch.clear()

    def discard(self, *, reset_clock=False):
        """Forget a discontinuous PCM segment, including unsubmitted pre-roll."""
        self.buffers.clear()
        self.pending.clear()
        self.batch.clear()
        self.length = self._silent_chunks = self._voiced_chunks = 0
        self.active = self._local_started = False
        if reset_clock:
            self.total = 0
        # Keep this job independent of any cancelled asyncio waiter. The pool
        # serializes it after all previous accepts and before any new samples.
        self.pool.submit(self.decoder.finish)

    def begin(self, start_ms):
        if self.active and self._local_started:
            # Local VAD already captured the start of this exact utterance cleanly!
            self._local_started = False
            return
        if self.active:
            self.end()
        data = b"".join(self.buffers)
        self.buffers.clear()
        if not isinstance(start_ms, int):
            return
        duration = self.total - start_ms * 48
        # Discard late turns with missing initial words (e.g. a negation).
        if not 0 < duration <= len(data) + 960:
            return
        chunk = data[-duration:]
        self.length = len(chunk)
        self.pending = [self.pool.submit(self.decoder.accept, chunk)]
        self.active = True

    def end_detailed(self, editor=False, calculator=False, dictation=False):
        """Return Future[(matched_command | None, raw_text)]."""
        if not self.active:
            return None
        self.active = False
        self._local_started = False
        self._voiced_chunks = 0
        self._silent_chunks = 0
        self._flush()
        jobs, self.pending = self.pending, []
        valid = self.length <= _MAX_BYTES

        def finish():
            result = self.decoder.finish()
            if valid and all(job.exception() is None for job in jobs):
                line = stream_action(result, editor=editor, calculator=calculator, dictation=dictation)
                return line or getattr(self.decoder, "verified_switch", None), raw_transcript(result)
            return None, ""

        return asyncio.shield(asyncio.wrap_future(self.pool.submit(finish)))

    def end(self, editor=False):
        """Return Future[matched_command | None] (backwards-compatible)."""
        fut = self.end_detailed(editor=editor)
        if fut is None:
            return None

        async def only_cmd():
            cmd, _ = await fut
            return cmd

        return asyncio.ensure_future(only_cmd())

    def close(self):
        self.buffers.clear()
        self.batch.clear()
        self.pool.shutdown(wait=True, cancel_futures=True)
