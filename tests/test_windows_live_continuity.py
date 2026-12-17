"""Windows Live must never join two audio segments or play local commands twice."""
import asyncio
from unittest.mock import AsyncMock, Mock

from freefall.live.openai import OpenAIRealtimeBackend
from freefall.live.windows_keys import KeyStream, explicit_dictation, final_actions, stream_action
from freefall.live.windows_session import WindowsLiveAgent


def make_agent():
    session = Mock()
    session.emit = AsyncMock()
    agent = WindowsLiveAgent(session, OpenAIRealtimeBackend(api_key="test"), None, None)
    session.live = agent
    agent.keys = Mock(active=False, total=0)
    agent.start_pumps = Mock()
    return agent


def test_after_type_microphone_ready_while_cloud_is_pending(monkeypatch):
    async def run():
        a = make_agent()
        a.s.desktop_task, a.s.mode, a.s.consent = True, "drive", True
        for name in ("FREEFALL_AFTER_TYPE", "FREEFALL_DESKTOP_FULL", "FREEFALL_LIVE_MIC_ONLY"):
            monkeypatch.setenv(name, "1")
        device = Mock()
        monkeypatch.setattr("freefall.live.windows_session.WindowsAudio", Mock(return_value=device))
        monkeypatch.setattr("freefall.live.windows_keys.KeyStream", Mock(return_value=a.keys))
        a._connect = asyncio.Event().wait
        a._emit_audio_status = Mock()
        await asyncio.wait_for(a.start(), .8)
        try:
            device.start.assert_called_once()
            assert a._local_only
            a.start_pumps.assert_not_called()
        finally:
            for task in a.loops:
                task.cancel()
            await asyncio.gather(*a.loops, return_exceptions=True)
    asyncio.run(run())


def test_deferred_handshake_does_not_flush_local_audio():
    async def run():
        a = make_agent()
        a._local_only = True
        for _ in range(100):
            a.feed_audio(b"\x00\x30" * 480)
        assert a.audio_q.empty() and not a.failure
        a.keys.active = True
        join = asyncio.create_task(a._join_cloud(asyncio.create_task(asyncio.sleep(0))))
        await asyncio.sleep(.05)
        a.start_pumps.assert_not_called()
        a.keys.active = False
        for _ in range(40):
            a.feed_audio(bytes(960))
        await asyncio.wait_for(join, .4)
        a.start_pumps.assert_called_once()
        assert a.audio_q.empty() and not a._local_only
        a.keys.discard.assert_called_once_with(reset_clock=True)
        a.feed_audio(bytes(960))
        assert a.audio_q.qsize() == 1
    asyncio.run(run())


def test_gap_disarms_old_command_and_rejoins_only_after_capture():
    async def run():
        a = make_agent()
        a._failed = Mock()
        a.keys.active = True
        a._cue_item = "old"
        a._cue_confirmed = True
        a.audio_q.put_nowait(bytes(960))
        a._emit_audio_status("Переподключаю микрофон…")
        a.feed_audio(bytes(960))
        assert not a._cue_confirmed and a._cue_item is None
        assert a._expired and a.audio_q.empty()
        a._failed.assert_not_called()
        a.keys.discard.assert_called_once()
        a._emit_audio_status("Слушаю")
        a._failed.assert_called_once_with("live session closed")
    asyncio.run(run())


def test_cancelled_decode_cannot_leak_into_next_phrase(monkeypatch):
    class Decoder:
        def __init__(self):
            self.bytes = bytearray()
        def accept(self, pcm):
            self.bytes.extend(pcm)
        def finish(self):
            self.bytes.clear()
            return {}

    async def run():
        monkeypatch.setattr("freefall.live.windows_keys.KeyRecognizer", Decoder)
        s = KeyStream()
        try:
            s.feed(b"x" * 960)
            s.begin(0)
            s.end_detailed().cancel()
            s.feed(b"x" * 960)
            s.discard(reset_clock=True)
            assert s.total == 0 and not s.buffers and not s.active
            await asyncio.wrap_future(s.pool.submit(lambda: None))
            assert not s.decoder.bytes
        finally:
            s.close()
    asyncio.run(run())


def test_incomplete_or_negated_replacement_never_runs():
    for text in ("замени весь текст на слова", "замени весь текст на фразу",
                 "замени весь текст на слова тихий дом но", "не замени весь текст на сад"):
        data = {"text": text, "result": [{"word": w, "conf": 1} for w in text.split()]}
        assert stream_action(data, editor=True, calculator=False) is None
        assert final_actions(text, "editor") is None


def test_explicit_dictation_requires_literal_and_unchanged_intent():
    text = "напиши текст красный парус"
    data = {"text": text, "result": [{"word": w, "conf": 1} for w in text.split()]}
    data["result"][0]["conf"] = .88
    assert stream_action(data, editor=True, calculator=False) == 'type "красный парус"'
    assert stream_action(data, editor=False, calculator=False) is None
    data["result"][-1]["conf"] = .95
    assert stream_action(data, editor=True, calculator=False) is None
    for rejected in ("не " + text, text + " остановись", text + " но", "напиши текст", "красный парус"):
        assert explicit_dictation(rejected, "editor") is None
    assert explicit_dictation(text, "calculator") is None


def test_joined_speech_must_be_finished_before_local_action(monkeypatch):
    async def run():
        import time
        a = make_agent()
        a.s.desktop_task = a.s.consent = a.keys._local_vad = True
        a.s.mode = "drive"
        a.s.turn_busy.return_value = False
        a.s.state = {"ax_focus": {"role": "editor", "window": 14}}
        a.s.state_t = time.monotonic()
        a.tool_act = AsyncMock(return_value={"ok": True})
        args = ('type "белый снег"', "введи текст белый снег")
        pause = a._pause
        a._quiet = 48 * 380
        task = asyncio.create_task(a._offline_navigation(asyncio.sleep(0, result=args), 0, 14, "editor", pause))
        await asyncio.sleep(.01)
        a.tool_act.assert_not_awaited()
        a.feed_audio(b"\x00\x40" * 480)
        await task
        a.tool_act.assert_not_awaited()
        a._quiet = 48 * 700
        a._pause.set()
        await a._offline_navigation(asyncio.sleep(0, result=args), 0, 14, "editor", a._pause)
        a.tool_act.assert_awaited_once_with([args[0]])
    monkeypatch.setenv("FREEFALL_DESKTOP_FULL", "1")
    asyncio.run(run())
