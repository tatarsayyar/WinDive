"""Exercise OpenAI turn binding with local synthetic protocol events only."""

import asyncio
import json
from unittest.mock import AsyncMock, Mock

from freefall.live.base import LiveEvent
from freefall.live.openai import OpenAIRealtimeBackend


def _stream(*messages):
    backend = OpenAIRealtimeBackend(api_key="test")
    backend._ws = Mock(recv=AsyncMock(side_effect=map(json.dumps, messages)), send=AsyncMock())
    return backend, backend.events()


def _start(item):
    return dict(type="input_audio_buffer.speech_started", item_id=item, audio_start_ms=200)


def _stop(item):
    return dict(type="input_audio_buffer.speech_stopped", item_id=item, audio_end_ms=800)


def _response(rid):
    return dict(type="response.created", response={"id": rid})


def _call(rid, cid):
    item = dict(
        type="function_call",
        id="output-item",
        status="completed",
        name="act",
        arguments=json.dumps({"lines": ["press ctrl+a"]}),
        call_id=cid,
    )
    return dict(type="response.output_item.done", response_id=rid, item=item)


def test_old_response_cannot_act_or_interrupt_new_speech():
    async def run():
        backend, events = _stream(
            _start("one"),
            _stop("one"),
            _response("r1"),
            _start("two"),
            _stop("one"),
            _stop("two"),
            _response("r2"),
            _response("r1"),  # replay of old response.created
            _call("r1", "stale"),
            _call("unknown", "unbound"),
            dict(type="response.output_text.delta", response_id="r1", delta="stale"),
            dict(type="response.done", response={"id": "r1", "status": "cancelled", "usage": {"input_tokens": 3}}),
            _call("r2", "fresh"),
        )
        for item in ("one", "two"):
            assert await anext(events) == LiveEvent("activity", active=True, args={"item_id": item, "audio_start_ms": 200})
            assert await anext(events) == LiveEvent("activity", active=False, args={"item_id": item, "audio_end_ms": 800})
        usage = await anext(events)
        assert usage.kind == "usage" and usage.usage.in_text == 3
        call = await anext(events)
        assert (call.kind, call.call_id, call.item_id, call.response_id) == ("tool_call", "fresh", "two", "r2")
        assert call.args == {"lines": ["press ctrl+a"]}
        await backend.send_tool_result("fresh", "act", {"ok": True})
        assert [json.loads(c.args[0])["type"] for c in backend._ws.send.await_args_list] == [
            "conversation.item.create",
            "response.create",
        ]

    asyncio.run(run())


def test_late_tool_result_does_not_request_response_after_barge_in():
    async def run():
        backend, events = _stream(_start("one"), _stop("one"), _response("r1"), _call("r1", "x"), _start("two"))
        for _ in range(3):
            await anext(events)
        async with backend._lock:
            task = asyncio.create_task(backend.send_tool_result("x", "act", {"ok": True}))
            await asyncio.sleep(0)
            assert (await anext(events)).args["item_id"] == "two"
        await task
        await backend.send_tool_result("x", "act", {"ok": True})
        backend._ws.send.assert_not_awaited()

    asyncio.run(run())


def test_delayed_response_creation_during_new_speech_does_not_bind_to_it():
    async def run():
        _, events = _stream(
            _start("one"),
            _stop("one"),
            _start("two"),
            _response("delayed"),
            _stop("two"),
            _call("delayed", "old"),
            dict(type="response.done", response={"id": "delayed", "status": "cancelled"}),
            _response("new"),
            _call("new", "current"),
        )
        for _ in range(4):
            assert (await anext(events)).kind == "activity"
        assert (await anext(events)).call_id == "current"

    asyncio.run(run())


def test_call_id_reused_by_a_later_turn_is_not_reexecuted():
    async def run():
        _, events = _stream(
            _start("one"),
            _stop("one"),
            _response("r1"),
            _call("r1", "x"),
            _start("two"),
            _stop("two"),
            _response("r2"),
            _call("r2", "x"),
            _call("r2", "y"),
        )
        for expected in ("x", "y"):
            await anext(events)
            await anext(events)
            assert (await anext(events)).call_id == expected

    asyncio.run(run())


def test_partial_and_final_transcript_keep_original_audio_item():
    async def run():
        _, events = _stream(
            dict(type="conversation.item.input_audio_transcription.delta", item_id="i", delta="go"),
            dict(type="conversation.item.input_audio_transcription.completed", item_id="i", transcript="go"),
        )
        assert (await anext(events)).args == (await anext(events)).args == {"item_id": "i"}

    asyncio.run(run())


def test_idless_backend_keeps_original_payload():
    async def run():
        msg = _call(None, "c")
        del msg["response_id"]
        _, events = _stream(msg)
        assert await anext(events) == LiveEvent("tool_call", name="act", call_id="c", args={"lines": ["press ctrl+a"]})

    asyncio.run(run())
