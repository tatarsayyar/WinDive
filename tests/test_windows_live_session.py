"""Windows Live always requires the authenticated desktop opt-in."""
import asyncio
import importlib.util
from pathlib import Path
import sys
import time
from contextlib import nullcontext
from unittest.mock import AsyncMock, Mock

import pytest

from freefall.commands import parse_all
from freefall.live.base import LiveEvent
from freefall.live.openai import OpenAIRealtimeBackend
from freefall.live.windows_session import WindowsLiveAgent, voice_conflict
from freefall.live.windows_keys import key_command
from freefall.server.dispatch import windows_line


@pytest.mark.skipif(sys.platform != "win32", reason="Windows desktop entry point")
def test_live_credentials_and_client_request(monkeypatch):
    src = Path(__file__).parents[1] / "clients/windows/desktop/session.py"
    spec = importlib.util.spec_from_file_location("job", src)
    w = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(w)
    monkeypatch.setenv("FREEFALL_DESKTOP_LIVE", "1")
    job = dict(task="", key="test", mode="drive", consent=True, full=False, live=True)
    req = w.request(job, 8999, "s")
    assert req["live"] and req["task"] == "" and "key" not in req
    assert "FREEFALL_DESKTOP_LIVE" not in w.provider_env(dict(job, live=False))
    assert w.provider_env(dict(job))["FREEFALL_GROUNDER"] == "openai:gpt-6.2-sol"
    assert w.provider_env(dict(job, liveVoice=False))["FREEFALL_LIVE_MIC_ONLY"] == "1"
    assert "FREEFALL_LIVE_MIC_ONLY" not in w.provider_env(dict(job, liveVoice=True))
    assert w.provider_env(dict(job, liveVoice=False, vendor="gemini"))["FREEFALL_LIVE_MIC_ONLY"] == "1"
    assert w.provider_env(dict(job, vendor="gemini"))["FREEFALL_LIVE_PROVIDER"] == "gemini-live:gemini-3.8-live"
    assert w.provider_env(dict(job, liveModel="gpt-realtime-2.1-mini"))["FREEFALL_LIVE_PROVIDER"] == "openai-realtime:gpt-realtime-2.1-mini"
    assert w.provider_env(dict(job, micDevice=1))["FREEFALL_LIVE_MIC_DEVICE"] == "1"
    assert "FREEFALL_LIVE_MIC_DEVICE" not in w.provider_env(dict(job, micDevice=-1))
    assert w.provider_env(dict(job, model="chosen"))["FREEFALL_GROUNDER"] == "openai:chosen"
    assert w.provider_env(dict(job, vendor="gemini", model="gemini-3.8-flash"))["FREEFALL_GROUNDER"] == "gemini:gemini-3.8-flash"
    for bad in [dict(mode="guide"), dict(consent=False), dict(vendor="anthropic"), dict(sheet="file")]:
        with pytest.raises(ValueError):
            w.provider_env(dict(job, **bad))
    for vendor in ("openai", "gemini"):
        env = w.provider_env(dict(job, vendor=vendor))
        assert env["FREEFALL_DESKTOP_LIVE"] == "1"
        assert env["FREEFALL_GROUNDER"].startswith(vendor + ":")
        assert env["FREEFALL_LIVE_PROVIDER"].startswith(vendor + "-")
        assert "FREEFALL_DESKTOP_FULL" not in env


def test_windows_scroll_has_correct_direction_and_no_overflow():
    for original, result in [("0 660", "0 -6"), ("110 -1", "-1 1"), ("-450 0", "4 0")]:
        assert windows_line(parse_all("scroll 200 100 " + original)[0]) == "scroll 200 100 " + result


def test_retry_handshake_opens_the_microphone_only_once(monkeypatch):
    async def run():
        backend = OpenAIRealtimeBackend(api_key="test")
        backend.connect = AsyncMock(side_effect=[ConnectionResetError(), None])
        backend.wait_ready = AsyncMock()
        agent = WindowsLiveAgent(Mock(), backend, None, None)
        agent.start_pumps = Mock()
        device = Mock()
        monkeypatch.setattr("freefall.live.windows_session.WindowsAudio", lambda **kw: device)
        await agent.start()
        assert backend.connect.await_count == 2
        device.start.assert_called_once()
        await agent.close()
        device.close.assert_called_once()
    asyncio.run(run())


def test_changed_editor_focus_prevents_local_dictation():
    async def run():
        s = Mock()
        s.state = {"ax_focus": {"role": "field"}}
        s.turn_busy.return_value = False
        a = WindowsLiveAgent(s, OpenAIRealtimeBackend(api_key="test"), None, None)
        a.utterance = "t1"
        s.live = a
        a.editor_at_start = True
        a.tool_act = AsyncMock()
        result = await a._one_key(asyncio.sleep(0, result='type "hello"'), "t1")
        assert result["ok"] is False
        a.tool_act.assert_not_awaited()
    asyncio.run(run())


@pytest.mark.parametrize("playback", [True, False])
def test_duplex_audio_plays_and_stops_before_next_action(monkeypatch, playback):
    async def run():
        s = Mock()
        s.clock.now.return_value = 1.0
        s.emit = AsyncMock()
        s.turn_busy.return_value = True
        s.stop = AsyncMock()
        s.label = AsyncMock()
        b = OpenAIRealtimeBackend(api_key="test")
        b.connect = AsyncMock()
        b.wait_ready = AsyncMock()
        b.send_tool_result = AsyncMock()
        device = Mock()
        factory = Mock(return_value=device)
        monkeypatch.setattr("freefall.live.windows_session.WindowsAudio", factory)
        monkeypatch.setenv("FREEFALL_LIVE_MIC_ONLY", "0" if playback else "1")
        a = WindowsLiveAgent(s, b, None, None, speak=True)
        a.start_pumps = Mock()
        await a.start()
        assert b.speak is playback
        assert factory.call_args.kwargs["playback"] is playback
        assert b.session_update("", [])["session"]["output_modalities"] == (["audio"] if playback else ["text"])
        assert b.silence_ms == 300 and b.max_fps == 2
        audio = b.session_update("", [])["session"]["audio"]["input"]
        assert b.session_update("", [])["session"]["reasoning"] == {"effort": "minimal"}
        assert audio["turn_detection"]["prefix_padding_ms"] == 500
        assert "вычти" in audio["transcription"]["prompt"]
        b.wait_ready.assert_awaited_once()
        device.start.assert_called_once()
        await a._on_event(LiveEvent("tool_call", call_id="a", name="act", args={"lines": ["press a"]}))
        assert not b.send_tool_result.await_args.args[2]["ok"]
        await a._on_event(LiveEvent("audio_out", audio=b"ab"))
        await a._on_event(LiveEvent("activity", active=True))
        device.interrupt.assert_called_once()
        s.stop.assert_awaited_once()
        await a._on_event(LiveEvent("audio_out", audio=b"cd"))
        device.play.assert_called_once_with(b"ab")
        await a._on_event(LiveEvent("activity", active=False))
        await a._on_event(LiveEvent("audio_out", audio=b"ef"))
        device.play.assert_called_with(b"ef")
        await a.close()
        device.close.assert_called_once()
    asyncio.run(run())


def test_spoken_question_is_not_an_input_grant():
    async def run():
        s = Mock()
        s.emit = AsyncMock()
        s.clock.now.return_value = 1.0
        s.turn_busy.return_value = False
        b = OpenAIRealtimeBackend(api_key="test")
        b.send_tool_result = AsyncMock()
        a = WindowsLiveAgent(s, b, None, None, speak=True)
        a.device = Mock()
        a.tool_act = AsyncMock(return_value={"ok": True})
        for index, text in enumerate(["Назови код по цифрам.", "Read aloud the number.", "Введи код."]):
            await a._on_event(LiveEvent("activity", active=True, args={"item_id": str(index)}))
            await a._on_event(LiveEvent("activity", active=False))
            tool = LiveEvent("tool_call", name="act", call_id=str(index), args={"lines": ["type \"56\""]})
            pending = asyncio.create_task(a._tool(tool))
            await a._on_event(LiveEvent("transcript_in", final=True, text="Введи код.", args={"item_id": "old"}))
            assert not a.transcribed.is_set()
            await a._on_event(LiveEvent("transcript_in", final=True, text=text, args={"item_id": str(index)}))
            await pending
            assert a.tool_act.await_count == int(index == 2)
    asyncio.run(run())


def test_voice_batch_constraints():
    assert voice_conflict("Не нажимай ввод.", 'type "новый текст"\npress return')
    assert voice_conflict("Вычти двадцать.", ["press shift+=", "press 2", "press 0"])
    assert voice_conflict("Прибавь два.", ["press -"])
    assert not voice_conflict("Вычти двадцать.", ["press -", "press 2", "press 0", "press enter"])
    assert not voice_conflict("Вычти и прибавь.", ["press shift+=", "press -"])
    assert voice_conflict("Не нажимай клавишу Энтер.", ['type "закат"', "press return"])
    assert voice_conflict("without pressing Enter", ["press ctrl+enter"])
    assert not voice_conflict("Без нажатия ввода", ['type "press enter"'])


def test_local_keys_require_whole_confident_commands():
    def decode(text, confidence=1):
        return key_command({"text": text, "result": [
            {"word": w, "conf": confidence} for w in text.split()]})
    assert decode("клавиша семь") == "press 7"
    assert decode("нажми цифру ноль") == "press 0"
    assert decode("клавиша влево") == "press left"
    assert decode("клавиша семь", .74) is None
    for t in ("семь", "не нажимай семь", "клавиша энтер", "не нажми цифру два",
              "напиши клавиша семь", "нажми цифру вниз", "клавиша семь восемь"):
        assert decode(t) is None


def test_remote_action_cannot_duplicate_local_key():
    async def run():
        s = Mock()
        s.turn_busy.return_value = False
        b = OpenAIRealtimeBackend(api_key="test")
        a = WindowsLiveAgent(s, b, None, None)
        s.live = a
        a.utterance = "turn"
        a.tool_act = AsyncMock(return_value={"ok": True})
        a._reply = AsyncMock()
        a.key_turn = asyncio.create_task(a._one_key(asyncio.sleep(0, result="press 7"), "turn"))
        ev = LiveEvent("tool_call", name="act", args={"lines":["press 7"]}, call_id="a")
        await a._tool(ev)
        await a._tool(ev)
        a.tool_act.assert_awaited_once_with(["press 7"])
        assert (await a._one_key(asyncio.sleep(0, result="press 8"), "stale")) is None
        a.tool_act.assert_awaited_once()
    asyncio.run(run())


def test_mic_burst_is_coalesced_without_losing_audio():
    async def run():
        b = OpenAIRealtimeBackend(api_key="test")
        b.send_audio = AsyncMock()
        a = WindowsLiveAgent(Mock(), b, None, None)
        chunks = [bytes([i]) * 960 for i in range(7)]
        for p in chunks:
            a.feed_audio(p)
        a.audio_q.put_nowait(None)
        await asyncio.wait_for(a._audio(), 1)
        assert [c.args[0] for c in b.send_audio.await_args_list] == [b"".join(chunks[:4]), b"".join(chunks[4:])]
        assert a.metrics.audio_s == pytest.approx(.14)
    asyncio.run(run())


def test_local_barge_in_mutes_without_authorizing_tools():
    async def run():
        a = WindowsLiveAgent(Mock(), OpenAIRealtimeBackend(api_key="test"), None, None)
        a.device = Mock()
        audio = LiveEvent("audio_out", audio=bytes(48000))
        await a._on_event(audio)
        for _ in range(4):
            a.feed_audio(bytes(960))
        for _ in range(3):
            a.feed_audio(b"\x00\x10" * 480)
        a.device.interrupt.assert_not_called()
        a.feed_audio(b"\x00\x10" * 480)
        a.device.interrupt.assert_called_once()
        await a._on_event(audio)
        a.device.play.assert_called_once()
        assert not a.received_speech and not a.transcribed.is_set()
    asyncio.run(run())


def test_overrun_fails_closed_without_issuing_a_fragment():
    async def run():
        s = Mock()
        a = WindowsLiveAgent(s, OpenAIRealtimeBackend(api_key="test"), None, None)
        s.live = a
        a._end = AsyncMock()
        for _ in range(51):
            a.feed_audio(bytes(960))
        await asyncio.sleep(0)
        assert a.failure
        a._end.assert_awaited_once()
    asyncio.run(run())


def test_verification_uses_only_fresh_screen():
    async def run():
        s, resolver = Mock(), Mock()
        s.ring.wait_for = AsyncMock()
        frame = Mock(t=3)
        s.ring.newest.return_value = frame
        async def stream(messages, *, images, max_tokens):
            assert images == [frame] and messages[-1].content == "Какое число?"
            yield "7"
            yield "12"
        resolver.grounder.provider.stream = stream
        a = WindowsLiveAgent(s, Mock(), resolver, None, speak=True)
        a.last_act_t = 3
        assert not (await a.tool_check("Какое число?"))["ok"]
        frame.t = 4
        assert (await a.tool_check("Какое число?"))["answer"] == "712"
    asyncio.run(run())


def test_resolve_russian_windows_uia_and_no_spin_without_elements():
    from freefall.live.resolve import Resolver, match_ax

    cands = [
        {"role": "button", "title": "Сохранить", "x": 100, "y": 50, "w": 80, "h": 30},
        {"role": "button", "title": "Отмена", "x": 200, "y": 50, "w": 80, "h": 30},
        {"role": "field", "title": "Поиск по документам", "x": 300, "y": 10, "w": 240, "h": 32},
    ]
    found = match_ax("нажми кнопку Сохранить", cands)
    assert found is not None and found[0]["title"] == "Сохранить"
    field = match_ax("поле поиск", cands)
    assert field is not None and field[0]["role"] == "field"
    second = match_ax("вторую кнопку", cands)
    assert second is not None and second[0]["title"] == "Отмена"

    async def run():
        query = AsyncMock(return_value=cands)
        resolver = Resolver(query, None, lambda: None, elements=None)
        hit = await resolver.find("несуществующий элемент", wait_s=1.5)
        assert hit is None
        # Must not stall polling for 1.5s when there is no pushed ElementStore.
        assert query.await_count == 1
    asyncio.run(run())


def test_gemini_live_model_mapping_mic_only_and_tool_before_transcript():
    from freefall.live.gemini import GeminiLiveBackend

    b_alias = GeminiLiveBackend(api_key="test", model="gemini-live-1")
    assert b_alias.model == "gemini-3.8-live"
    b_alias.set_speak(False)
    assert b_alias.speak is False

    async def run():
        s = Mock()
        s.emit = AsyncMock()
        s.clock.now.return_value = 1.0
        s.turn_busy.return_value = False
        b = GeminiLiveBackend(api_key="test")
        b.send_tool_result = AsyncMock()
        a = WindowsLiveAgent(s, b, None, None, speak=True)
        a.device = Mock()
        a.received_speech = True
        a.tool_act = AsyncMock(return_value={"ok": True})
        ev = LiveEvent("tool_call", call_id="g1", name="act", args={"lines": ["press 7"]})
        await a._tool(ev)
        a.tool_act.assert_awaited_once_with(lines=["press 7"])
    asyncio.run(run())


def test_openai_transcript_authorizes_tool_call():
    async def run():
        s = Mock()
        s.emit = AsyncMock()
        s.clock.now.return_value = 1.0
        s.turn_busy.return_value = False
        b = OpenAIRealtimeBackend(api_key="test")
        b.send_tool_result = AsyncMock()
        a = WindowsLiveAgent(s, b, None, None, speak=True)
        a.device = Mock()
        a.received_speech = True
        a.request_text = "открой блокнот"
        a.transcribed.set()
        a.tool_act = AsyncMock(return_value={"ok": True})
        ev = LiveEvent("tool_call", call_id="o1", name="act", args={"lines": ['open "Блокнот"']})
        await asyncio.wait_for(a._tool(ev), 0.3)
        a.tool_act.assert_awaited_once_with(lines=['open "Блокнот"'])
    asyncio.run(run())


def test_expanded_russian_local_shortcuts():
    from freefall.live.windows_keys import command, raw_transcript

    def decode(text, confidence=1.0):
        return command({"text": text, "result": [
            {"word": w, "conf": confidence} for w in text.split()]})
    assert decode("скопируй текст") == "press ctrl+c"
    assert decode("вставь текст") == "press ctrl+v"
    assert decode("сохрани файл") == "press ctrl+s"
    assert decode("отмени действие") == "press ctrl+z"
    assert decode("обнови страницу") == "press ctrl+r"
    assert raw_transcript({"text": "привет мир"}) == "привет мир"


@pytest.mark.parametrize(("text", "role", "expected"), [
    ("Выделить весь текст.", "editor", ["press ctrl+a"]),
    ("Введи текст: «Белый парус».", "editor", ['type "Белый парус"']),
    ("Замени весь текст на слова тихое утро.", "editor", ["press ctrl+a", 'type "тихое утро"']),
    ("Переключись на Visual Studio Code.", "", ['open "Switch to visual studio code"']),
    ("Набери в калькуляторе число семьдесят три.", "calculator", ['type "73"']),
    ("Набери в калькуляторе число ноль.", "calculator", ['type "0"']),
    ("Набери в калькуляторе число 951.", "calculator", ['type "951"']),
    ("Набери в калькуляторе число сорок два.", "editor", None),
    ("Введи текст секрет.", "field", None),
    ("Введи текст цифры и отправь.", "editor", None),
    ("Замени весь текст на слова добрый день и нажми ввод.", "editor", None),
    ("Не выделяй весь текст.", "editor", None),
    ("Выдели весь текст?", "editor", None),
    ("Переключись на терминал.", "", None),
    ("Набери в калькуляторе число сто двадцать и закрой.", "calculator", None),
])
def test_short_final_utterances(text, role, expected):
    from freefall.live.windows_keys import final_actions
    assert final_actions(text, role) == expected


def _voice_turn():
    s = Mock()
    s.state = {"ax_focus": {"role": "editor"}}
    s.state_t = time.monotonic()
    s.turn_busy.return_value = False
    s.emit = AsyncMock()
    s.clock.now.return_value = 1.0
    a = WindowsLiveAgent(s, OpenAIRealtimeBackend(api_key="test"), None, None)
    s.live = a
    a.keys = Mock()
    a.keys.end_detailed.return_value = None
    a._start_role = "editor"
    a.utterance = "first"
    a.tool_act = AsyncMock(return_value={"ok": True})
    a._reply = AsyncMock()
    return a


@pytest.mark.parametrize("order", ["tool_first", "final_first", "no_tool", "local_first"])
def test_live_dispatches_once_for_each_order(order):
    async def run():
        a = _voice_turn()
        ev = LiveEvent("tool_call", name="act", args={"lines": ["press ctrl+a"]}, call_id="id")
        text = LiveEvent("transcript_in", text="Выдели весь текст.", final=True, args={"item_id": "first"})
        if order == "local_first":
            a._schedule(a._handle_local(asyncio.sleep(0, result=("press ctrl+a", "выдели весь текст")), 0))
            await a.key_turn
        if order == "tool_first":
            task = asyncio.create_task(a._tool(ev))
            await asyncio.sleep(0)
        await a._on_event(text)
        await a._on_event(text)
        if order == "tool_first":
            await asyncio.wait_for(task, 0.5)
        elif order != "no_tool":
            await a._tool(ev)
        await a.key_turn
        a.tool_act.assert_awaited_once_with(["press ctrl+a"])
    asyncio.run(run())


def test_final_action_cannot_cross_focus_or_utterance_boundary():
    async def run():
        a = _voice_turn()
        await a._on_event(LiveEvent("transcript_in", text="Напечатай синий маяк", final=False))
        assert a.key_turn is None
        a.s.state["ax_focus"]["role"] = "field"
        await a._on_event(LiveEvent("transcript_in", text="Напечатай синий маяк", final=True))
        assert not (await a.key_turn)["ok"]
        a = _voice_turn()
        task = asyncio.create_task(a._tool(LiveEvent("tool_call", name="act", call_id="x",
                                                   args={"lines": ["press ctrl+a"]})))
        await asyncio.sleep(0)
        a._turn += 1
        a.utterance = "second"
        a.request_text = "Другая команда"
        a.transcribed.set()
        await task
        await a._on_event(LiveEvent("transcript_in", text="Выдели всё", final=True, args={"item_id": "first"}))
        assert a.key_turn is None
        a.tool_act.assert_not_awaited()
    asyncio.run(run())


def test_local_decode_waits_for_end_before_typing_and_drops_resumed_phrase():
    async def run():
        for resumed in (True, False):
            a = _voice_turn()
            a.speaking = True
            a.editor_at_start = True
            a.keys.end_detailed.return_value = asyncio.sleep(0, result=('type "парус"', "напечатай парус"))
            a.feed_audio(b"\x00\x20" * 480)
            for _ in range(19):
                a.feed_audio(bytes(960))
            await asyncio.sleep(0)
            await asyncio.sleep(0)
            a.tool_act.assert_not_awaited()
            if resumed:
                a.feed_audio(b"\x00\x20" * 480)
            await a._on_event(LiveEvent("activity", active=False))
            await asyncio.wait_for(a.key_turn, 0.5)
            assert a.tool_act.await_count == (0 if resumed else 1)
    asyncio.run(run())


def test_calculator_shortcut_requires_full_confident_phrase_and_native_focus():
    from freefall.live.windows_keys import command
    text = "введи в калькуляторе число восемьдесят один"
    result = {"text": text, "result": [{"word": word, "conf": 1.0} for word in text.split()]}
    assert command(result, editor=True) is None
    assert command(result, calculator=True) == 'type "81"'
    result["result"][0]["conf"] = 0.2
    assert command(result, calculator=True) is None


def test_same_role_different_window_refuses_delayed_typing():
    async def run():
        a = _voice_turn()
        a._start_window = 101
        a.s.state["ax_focus"]["window"] = 102
        assert not (await a._dispatch_short(['type "текст"'], a._turn))["ok"]
        a.tool_act.assert_not_awaited()
    asyncio.run(run())


def test_stalled_transcript_cannot_grant_an_action_using_raw_words():
    async def run():
        a = _voice_turn()
        a.local_text = "не нажимай ввод"
        assert not await a._wait_for_transcript(0.001)
        a.speaking = True
        await a._on_event(LiveEvent("activity", active=False, args={"item_id": "different"}))
        assert a.speaking
        ev = LiveEvent("tool_call", name="act", call_id="stale", args={"lines": ["press enter"]})
        ev.item_id = "previous"
        await a._tool(ev)
        a.tool_act.assert_not_awaited()
    asyncio.run(run())


def test_offline_selection_is_adopted_without_double_execution():
    async def run():
        a = _voice_turn()
        a.s.state["ax_focus"]["window"] = 33
        async def finish(line):
            return await a._offline_navigation(asyncio.sleep(0, result=(line, "")), 0, 33, "editor")
        for line in ('type "test"', "press enter", "press ctrl+x", ['press ctrl+a', 'type "new"']):
            assert await finish(line) is None
        task = asyncio.create_task(finish("press ctrl+a"))
        a._offline.append((550, 2400, task, 33, "editor", 0))
        assert a._match_offline(3200) is None
        a.key_turn = a._match_offline(50)
        assert a.key_turn is task
        await a._tool(LiveEvent("tool_call", name="act", args={"lines": ["press ctrl+a"]}, call_id="late"))
        a.tool_act.assert_awaited_once_with(["press ctrl+a"])
    asyncio.run(run())


def test_native_calculator_receives_digit_keys_not_unicode_paste():
    async def run():
        a = _voice_turn()
        a._start_role = a.s.state["ax_focus"]["role"] = "calculator"
        await a._dispatch_short(['type "73"'], a._turn)
        a.tool_act.assert_awaited_once_with(["press 7", "press 3"])
    asyncio.run(run())


_CALCULATOR_TEXT = "набери в калькуляторе число сорок два"


def _calculator_turn():
    a = _voice_turn()
    a.s.state["ax_focus"] = {"window": 87, "role": "calculator"}
    a.device = Mock()
    a.keys.active = False
    a.keys.total = 48000
    return a


@pytest.mark.parametrize("offline", [False, True])
def test_number_does_not_wait_for_cloud_endpoint_or_run_again(offline):
    async def run():
        a = _calculator_turn()
        start = LiveEvent("activity", active=True, args={"item_id": "number", "audio_start_ms": 0})
        ready, finish = asyncio.Event(), asyncio.Event()

        async def dispatch(lines):
            a.s.acting_owner = asyncio.current_task()
            a.s.turn_busy.return_value = True
            ready.set()
            await finish.wait()
            a.s.turn_busy.return_value = False
            return {"ok": True}

        a.tool_act.side_effect = dispatch
        a.keys.end_detailed.return_value = asyncio.sleep(0, result=('type "42"', _CALCULATOR_TEXT))
        if offline:
            a._onset = (500, 87, "calculator")
            a._offline_end()
        else:
            await a._on_event(start)
            a.feed_audio(b"\x00\x20" * 480)
            for _ in range(19):
                a.feed_audio(bytes(960))
        await asyncio.wait_for(ready.wait(), 0.25)
        assert a.keys.end_detailed.call_args.kwargs["calculator"] is True
        if offline:
            await a._on_event(start)
        a.s.stop.assert_not_called()
        finish.set()
        assert (await a.key_turn)["ok"] and a.speaking
        await a._on_event(LiveEvent("activity", active=False, args={"item_id": "number"}))
        await a._on_event(start)  # duplicated start cannot reset deduplication
        assert not a.speaking
        await a._on_event(LiveEvent("transcript_in", text=_CALCULATOR_TEXT,
                                   final=True, args={"item_id": "number"}))
        await a._tool(LiveEvent("tool_call", name="act", call_id="late", args={"lines": ["press 4"]}))
        a.tool_act.assert_awaited_once_with(["press 4", "press 2"])
    asyncio.run(run())


def test_offline_number_rejects_uncertain_mismatched_or_old_input():
    async def run():
        a = _calculator_turn()
        for line, raw in [('type "42"', "сорок два"), ('type "4"', _CALCULATOR_TEXT),
                          ('type "42"', _CALCULATOR_TEXT + " и нажми ввод"), ("press 4", _CALCULATOR_TEXT),
                          ("press enter", "нажми ввод"), (None, _CALCULATOR_TEXT)]:
            await a._offline_navigation(asyncio.sleep(0, result=(line, raw)), 0, 87, "calculator")
        for window, serial, age in [(88, 0, 0), (87, 1, 0), (87, 0, 2)]:
            a.s.state_t = time.monotonic() - age
            result = await a._offline_navigation(
                asyncio.sleep(0, result=('type "42"', _CALCULATOR_TEXT)), serial, window, "calculator")
            assert not result["ok"]
        a.tool_act.assert_not_awaited()
    asyncio.run(run())


def test_late_editor_transcript_preserves_focus_from_local_onset():
    async def run():
        a = _voice_turn()
        a.device = Mock()
        a.s.state["ax_focus"]["window"] = 88
        a.keys.total = 48000
        a._onset = (500, 87, "editor")
        a.keys.end_detailed.return_value = asyncio.sleep(0, result=(None, ""))
        a._offline_end()
        await a._on_event(LiveEvent("activity", active=True, args={"item_id": "new", "audio_start_ms": 0}))
        await a._on_event(LiveEvent("activity", active=False, args={"item_id": "new"}))
        await a._on_event(LiveEvent("transcript_in", text="Замени весь текст на парус",
                                   final=True, args={"item_id": "new"}))
        assert not (await a.key_turn)["ok"]
        a.tool_act.assert_not_awaited()
    asyncio.run(run())


def test_local_onset_invalidates_previous_delayed_server_transcript_and_tool():
    async def run():
        a = _voice_turn()
        a.keys.active = False
        a.keys.total = 48000
        a.keys._local_started = True
        a.keys.feed.side_effect = lambda pcm: setattr(a.keys, "active", True)
        a.feed_audio(b"\x00\x20" * 480)
        await a._on_event(LiveEvent("transcript_in", text="Замени весь текст на парус",
                                   final=True, args={"item_id": "first"}))
        await a._tool(LiveEvent("tool_call", name="act", call_id="late", args={"lines": ["press enter"]}))
        assert a._expired and a.key_turn is None
        a.tool_act.assert_not_awaited()
    asyncio.run(run())


@pytest.mark.parametrize("role,lines", [
    ("calculator", ['type "42"']), ("editor", ["press ctrl+a", 'type "новый текст"']),
])
def test_local_batch_rechecks_native_focus_before_second_line(role, lines):
    async def run():
        a = _calculator_turn()
        a._start_role = a.s.state["ax_focus"]["role"] = role
        a._start_window = 87
        del a.tool_act
        a.s.live_turn.return_value = nullcontext(True)

        async def change_focus(batch):
            a.s.state["ax_focus"]["window"] = 88
            return [batch[0] + " (ok)"]

        a.s.live_act = AsyncMock(side_effect=change_focus)
        result = await a._dispatch_short(lines, a._turn)
        assert not result["ok"] and "Focus" in result["error"]
        a.s.live_act.assert_awaited_once_with(["press 4" if role == "calculator" else "press ctrl+a"])
        assert not a._local_focus
    asyncio.run(run())


def test_local_replacement_waits_for_end_and_does_not_replace_after_resumption():
    async def run():
        a = _voice_turn()
        a.speaking = True
        a.editor_at_start = True
        line = ["press ctrl+a", 'type "парус"']
        a.keys.end_detailed.return_value = asyncio.sleep(0, result=(line, "замени весь текст на парус"))
        a.feed_audio(b"\x00\x20" * 480)
        for _ in range(19):
            a.feed_audio(bytes(960))
        await asyncio.sleep(0)
        await asyncio.sleep(0)
        a.tool_act.assert_not_awaited()
        a.feed_audio(b"\x00\x20" * 480)
        await a._on_event(LiveEvent("activity", active=False))
        await asyncio.wait_for(a.key_turn, 0.5)
        a.tool_act.assert_not_awaited()
    asyncio.run(run())


def _vad_editor(monkeypatch, texts):
    from freefall.live import windows_keys
    queued = iter(texts)

    class Decoder:
        def accept(self, pcm):
            pass

        def finish(self):
            text = next(queued)
            return {"text": text, "result": [{"word": w, "conf": 1.0} for w in text.split()]}

    monkeypatch.setenv("FREEFALL_DESKTOP_FULL", "1")
    monkeypatch.setattr(windows_keys, "KeyRecognizer", Decoder)
    a = _voice_turn()
    a.utterance = None
    a.device = Mock()
    a.s.desktop_task = a.s.consent = True
    a.s.mode = "drive"
    a.s.state["ax_focus"]["window"] = 87
    a.keys = windows_keys.KeyStream(local_vad=True, on_local_end=a._offline_end)
    return a


def _pcm(a, frames, *, sound=False):
    for _ in range(frames):
        a.feed_audio(b"\x00\x20" * 480 if sound else bytes(960))
        a.audio_q.get_nowait()  # simulate the network sender draining its own queue


@pytest.mark.parametrize("first", ["выдели весь текст", "замени весь текст на слова добрый день"])
def test_late_server_start_in_silence_and_missing_stop_do_not_block_next_command(monkeypatch, first):
    async def run():
        second = "замени весь текст на слова синий маяк"
        a = _vad_editor(monkeypatch, [first, second])
        try:
            _pcm(a, 10, sound=True)
            _pcm(a, 12)  # the last syllable ended before server speech_started
            await a._on_event(LiveEvent("activity", active=True, args={"item_id": "one", "audio_start_ms": 0}))
            _pcm(a, 7)
            assert a.key_turn is not None
            _pcm(a, 13)
            assert (await asyncio.wait_for(a.key_turn, 0.4))["ok"] and a.speaking
            expected = ["press ctrl+a"] if first.startswith("выдели") else ["press ctrl+a", 'type "добрый день"']
            a.tool_act.assert_awaited_once_with(expected)

            _pcm(a, 550)  # 11 seconds on the PCM clock without a server stop
            start = a.keys.total // 48 - 500
            _pcm(a, 10, sound=True)
            _pcm(a, 32)
            assert a._expired and a.speaking
            task = a._offline[-1][2]
            assert (await asyncio.wait_for(task, 0.4))["ok"]
            assert a.tool_act.await_count == 2
            a.tool_act.assert_awaited_with(["press ctrl+a", 'type "синий маяк"'])
            for item, text in [("one", first), ("two", second)]:
                if item == "two":
                    await a._on_event(LiveEvent("activity", active=True,
                                               args={"item_id": item, "audio_start_ms": start}))
                    assert a.key_turn is task
                await a._on_event(LiveEvent("activity", active=False, args={"item_id": item}))
                await a._on_event(LiveEvent("transcript_in", text=text, final=True, args={"item_id": item}))
                await a._tool(LiveEvent("tool_call", name="act", call_id=item, args={"lines": ["press ctrl+a"]}))
            assert a.tool_act.await_count == 2
        finally:
            a.keys.close()
    asyncio.run(run())


@pytest.mark.parametrize("reason", ["resumed", "focus", "consent", "mode", "incomplete", "negative", "weak"])
def test_offline_editor_requires_continuous_quiet_and_live_consent(monkeypatch, reason):
    async def run():
        text = "замени весь текст на слова белый парус"
        if reason == "incomplete":
            text = "замени весь текст на слова"
        if reason == "negative":
            text = "не " + text
        a = _vad_editor(monkeypatch, [text])
        try:
            if reason == "weak":
                finish = a.keys.decoder.finish

                def weak():
                    result = finish()
                    result["result"][-1]["conf"] = 0.7
                    return result

                a.keys.decoder.finish = weak
            _pcm(a, 10, sound=True)
            _pcm(a, 19)
            task = a._offline[-1][2]
            await asyncio.sleep(0.01)
            a.tool_act.assert_not_awaited()
            if reason == "focus":
                a.s.state["ax_focus"]["window"] = 88
            elif reason == "consent":
                a.s.consent = False
            elif reason == "mode":
                a.s.mode = "dry-run"
            elif reason == "resumed":
                _pcm(a, 1, sound=True)
            _pcm(a, 13)
            await asyncio.wait_for(task, 0.4)
            a.tool_act.assert_not_awaited()
        finally:
            a.keys.close()
    asyncio.run(run())


def test_server_start_before_any_buffer_adopts_later_local_result(monkeypatch):
    async def run():
        text = "выдели весь текст"
        a = _vad_editor(monkeypatch, [text])
        try:
            await a._on_event(LiveEvent("activity", active=True, args={"item_id": "one", "audio_start_ms": 0}))
            _pcm(a, 10, sound=True)
            _pcm(a, 19)
            assert a.key_turn is a._offline[-1][2]
            await asyncio.wait_for(a.key_turn, 0.4)
            await a._on_event(LiveEvent("activity", active=False, args={"item_id": "one"}))
            await a._on_event(LiveEvent("transcript_in", text=text, final=True, args={"item_id": "one"}))
            await a.key_turn
            a.tool_act.assert_awaited_once_with(["press ctrl+a"])
        finally:
            a.keys.close()
    asyncio.run(run())


def test_late_first_start_cannot_cancel_newer_offline_replacement(monkeypatch):
    async def run():
        a = _vad_editor(monkeypatch, ["выдели весь текст", "замени весь текст на слова новый парус"])
        try:
            _pcm(a, 10, sound=True)
            _pcm(a, 19)
            first = a._offline[-1][2]
            await asyncio.wait_for(first, 0.4)
            _pcm(a, 10, sound=True)
            _pcm(a, 19)
            pending = a._offline[-1][2]
            await a._on_event(LiveEvent("activity", active=True, args={"item_id": "old", "audio_start_ms": 0}))
            assert a._expired and a.key_turn is first
            await a._on_event(LiveEvent("activity", active=False, args={"item_id": "old"}))
            a.s.stop.assert_not_called()
            _pcm(a, 13)
            assert (await asyncio.wait_for(pending, 0.4))["ok"]
            a.tool_act.assert_awaited_with(["press ctrl+a", 'type "новый парус"'])
            assert a.tool_act.await_count == 2
        finally:
            a.keys.close()
    asyncio.run(run())


def test_short_dictation_pause_requires_two_decoders_and_same_window():
    from freefall.live.windows_keys import stream_action

    async def run():
        a = _voice_turn()
        a.s.state["ax_focus"]["window"] = a._start_window = 123
        a._start_role = "editor"
        a.local_text = "введи текст"
        a.request_text = "Введи текст:"
        a._end_ms = 3000
        a._next_cue(3050)
        assert a._cue_confirmed and a._cue_item == a.utterance
        a._next_cue(3500)
        assert not a._cue_confirmed
        a._end_ms = 3000
        a._next_cue(6000)
        assert not a._cue_confirmed
        a._end_ms = 3000
        a.request_text = "не вводи текст"
        a._next_cue(3050)
        assert not a._cue_confirmed
        a.request_text = "введи текст"
        a._end_ms = 3000
        a.s.state["ax_focus"]["window"] = 44
        a._next_cue(3050)
        assert a._cue_item is None
    asyncio.run(run())

    def action(text, score=1.0, editor=True, cue=True):
        data = {"text": text, "result": [{"word": w, "conf": score} for w in text.split()]}
        return stream_action(data, editor=editor, calculator=False, dictation=cue)
    assert action("медный всадник") == 'type "медный всадник"'
    assert action("медный всадник", score=0.9) is None
    assert action("медный всадник", editor=False) is None
    assert action("медный всадник", cue=False) is None
    assert action("нет не надо") is None
    assert action("отправь сообщение") is None


def test_local_replacement_must_be_complete_and_confident():
    from freefall.live.windows_keys import stream_action
    text = "заменить весь текст на слова красный парус"
    result = {"text": text, "result": [{"word": w, "conf": 1.0} for w in text.split()]}
    assert stream_action(result, editor=False, calculator=False) is None
    assert stream_action(result, editor=True, calculator=False) == ['press ctrl+a', 'type "красный парус"']
    result["result"][-1]["conf"] = .55
    assert stream_action(result, editor=True, calculator=False) is None


def test_openai_responses_reuses_pooled_client():
    from freefall.providers.openai_responses import OpenAIResponses

    async def run():
        p = OpenAIResponses(api_key="test")
        c1 = p._client()
        c2 = p._client()
        assert c1 is c2
        await c1.aclose()
    asyncio.run(run())
