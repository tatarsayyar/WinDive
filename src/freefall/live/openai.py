"""OpenAI Realtime backend for the always-on session (gpt-realtime-2.1).

One persistent WebSocket with server VAD (barge-in cancels the reply), audio
in at 24 kHz, screen frames as still `input_image` conversation items, and
function calling. Realtime has no video input, so every frame is a separate
image item that stays in the context: we send changed regions when they are
small and delete old image items so the 128K context does not fill up.
"""

from __future__ import annotations

import asyncio
import base64
import json
import ssl
from typing import Any, AsyncIterator, Sequence
from urllib.parse import urlencode

import certifi
from websockets.asyncio.client import connect
from websockets.exceptions import ConnectionClosed

from ..config import ws_proxy
from ..providers.base import ProviderError
from ..types import Frame, ToolSpec
from .base import LiveEvent, Usage


def usage_from(u: dict[str, Any]) -> Usage:
    i = u.get("input_token_details") or {}
    o = u.get("output_token_details") or {}
    out = Usage(
        in_text=int(i.get("text_tokens") or 0),
        in_audio=int(i.get("audio_tokens") or 0),
        in_image=int(i.get("image_tokens") or 0),
        out_text=int(o.get("text_tokens") or 0),
        out_audio=int(o.get("audio_tokens") or 0),
    )
    if not i and u.get("input_tokens"):
        out.in_text = int(u["input_tokens"])
    if not o and u.get("output_tokens"):
        out.out_text = int(u["output_tokens"])
    return out


class OpenAIRealtimeBackend:
    max_fps = 0.5  # every image is a separate item billed on each reply
    audio_rate = 24_000
    prefers_crops = True
    keep_images = 2
    vendor = "openai"
    function_call_event = "response.output_item.done"

    def __init__(
        self,
        model: str = "gpt-realtime-2.1",
        *,
        api_key: str | None,
        base_url: str = "https://api.openai.com/v1",
        silence_ms: int = 300,
        speak: bool = False,
        transcribe: str | None = "gpt-4o-mini-transcribe",
    ):
        if not api_key:
            raise ProviderError(f"no {self.vendor} API key")
        self.model = model
        self.name = f"{self.vendor}-realtime:{model}"
        self._key = api_key
        self.base_url = base_url.rstrip("/")
        self.silence_ms = silence_ms
        self.speak = speak
        self.transcribe = transcribe
        self.transcription_prompt = ""
        self.prefix_padding_ms = None
        self.reasoning_effort = None
        self._ws = None
        self._cm = None
        self._lock = asyncio.Lock()
        self._images: list[str] = []
        self._crops_since_full = 0
        self._seq = 0
        self.frames_sent = 0
        self.reconnects = 0
        self._last_audio = 0
        self._input_id: str | None = None
        self._speaking = False
        self._responses: dict[str, str | None] = {}
        self._calls: dict[str, str | None] = {}

    def _remember(self, owners: dict[str, str | None], key: str | None) -> None:
        # Only IDs are retained, never transcripts. A replay cannot reassign
        # an old response/call to the utterance in progress.
        if key:
            owners.setdefault(key, self._input_id)
            if len(owners) > 128:
                owners.pop(next(iter(owners)))

    def url(self) -> str:
        return self.base_url.replace("https://", "wss://", 1) + "/realtime?" + urlencode({"model": self.model})

    def session_update(self, system: str, tools: Sequence[ToolSpec]) -> dict:
        audio_in: dict[str, Any] = {
            "format": {"type": "audio/pcm", "rate": 24000},
            "turn_detection": {
                "type": "server_vad",
                "silence_duration_ms": self.silence_ms,
                "create_response": True,
                "interrupt_response": True,
            },
        }
        if self.transcribe:
            audio_in["transcription"] = {"model": self.transcribe}
            if self.transcription_prompt:
                audio_in["transcription"]["prompt"] = self.transcription_prompt
        if self.prefix_padding_ms is not None:
            audio_in["turn_detection"]["prefix_padding_ms"] = self.prefix_padding_ms
        session: dict[str, Any] = {
            "type": "realtime",
            "instructions": system,
            "output_modalities": ["audio"] if self.speak else ["text"],
            "audio": {"input": audio_in},
            "tools": [
                {"type": "function", "name": t.name, "description": t.description, "parameters": t.parameters}
                for t in tools
            ],
            "tool_choice": "auto",
        }
        if self.reasoning_effort:
            session["reasoning"] = {"effort": self.reasoning_effort}
        return {"type": "session.update", "session": session}

    async def connect(self, system: str, tools: Sequence[ToolSpec]) -> None:
        url = self.url()
        self._cm = connect(
            url,
            ssl=ssl.create_default_context(cafile=certifi.where()),
            additional_headers={"Authorization": f"Bearer {self._key}"},
            max_size=16 << 20,
            proxy=ws_proxy(url),
        )
        self._ws = await self._cm.__aenter__()
        self._input_id = None
        self._speaking = False
        self._responses.clear()
        self._calls.clear()
        await self._send(self.session_update(system, tools))
        self._images.clear()
        self._crops_since_full = 0
        self.prefers_crops = False  # no full screen in the new conversation yet

    async def wait_ready(self):
        """A WebSocket upgrade alone doesn't mean the service accepted our config."""
        async with asyncio.timeout(15):
            while True:
                msg = json.loads(await self._ws.recv())
                if msg.get("type") == "session.updated":
                    return
                if msg.get("type") == "error":
                    raise ProviderError("OpenAI Realtime: " + str((msg.get("error") or {}).get("code", "error")))

    async def _send(self, payload: dict, *, input_id: str | None = None) -> None:
        if self._ws is None:
            raise ProviderError("Realtime WebSocket is not connected")
        async with self._lock:
            # A larger screen frame can hold the lock across a barge-in.
            if input_id is not None and input_id != self._input_id:
                return
            await self._ws.send(json.dumps(payload))

    async def send_audio(self, pcm: bytes, rate: int) -> None:
        from .base import resample_pcm16

        await self._send(
            {"type": "input_audio_buffer.append", "audio": base64.b64encode(resample_pcm16(pcm, rate, 24000)).decode()}
        )

    def image_content(self, frame: Frame) -> dict:
        return {"type": "input_image", "image_url": f"data:{frame.mime};base64,{frame.b64()}"}

    async def send_frame(self, frame: Frame, note: str = "") -> bool:
        # A screen update is replaceable. Do not enqueue one behind
        # outstanding speech or an already backpressured socket.
        if self._lock.locked():
            return False
        pending = getattr(getattr(self._ws, "transport", None), "get_write_buffer_size", None)
        if callable(pending):
            size = pending()
            if isinstance(size, int) and size > 16 * 1024:
                return False
        crop = "crop" in frame.meta
        if crop and (not self._images or not self.prefers_crops):
            return False
        self._seq += 1
        item_id = f"img_{self._seq:06d}"
        content = [self.image_content(frame)]
        if note:
            content.insert(0, {"type": "input_text", "text": note})
        await self._send(
            {
                "type": "conversation.item.create",
                "item": {"id": item_id, "type": "message", "role": "user", "content": content},
            }
        )
        # Crops are relative to the previous update. Keep the whole chain
        # from its full screen, then replace it with a fresh full screen.
        rebase = self._crops_since_full > 0 and not crop
        while self._images and (rebase or len(self._images) >= self.keep_images):
            index = -1 if rebase else 0  # retire dependent crops before their base
            await self._send({"type": "conversation.item.delete", "item_id": self._images[index]})
            self._images.pop(index)
        self._images.append(item_id)
        self._crops_since_full = self._crops_since_full + 1 if crop else 0
        self.prefers_crops = self._crops_since_full + 1 < self.keep_images
        self.frames_sent += 1
        return True

    async def send_text(self, text: str) -> None:
        await self._send(
            {
                "type": "conversation.item.create",
                "item": {"type": "message", "role": "user", "content": [{"type": "input_text", "text": text}]},
            }
        )
        await self._send({"type": "response.create"})

    async def send_tool_result(self, call_id: str, name: str, result: dict) -> None:
        owner = self._calls.get(call_id)
        if owner != self._input_id:
            return
        await self._send(
            {
                "type": "conversation.item.create",
                "item": {"type": "function_call_output", "call_id": call_id, "output": json.dumps(result)},
            },
            input_id=owner,
        )
        # A barge-in while the output was being sent invalidates the
        # continuation. Do not start another reply to the superseded call.
        if owner == self._input_id:
            await self._send({"type": "response.create"}, input_id=owner)

    async def events(self) -> AsyncIterator[LiveEvent]:
        while True:
            try:
                ev = json.loads(await self._ws.recv())
            except ConnectionClosed as exc:
                yield LiveEvent("error", text=f"closed ({exc.code})")
                yield LiveEvent("closed")
                return
            kind = ev.get("type", "")
            response_id = ev.get("response_id")
            if kind == "response.created":
                # A reply that starts while the next utterance is still being
                # recorded cannot be an answer to that new utterance.
                if not self._speaking:
                    self._remember(self._responses, (ev.get("response") or {}).get("id"))
                continue
            # Audio, text and calls share their parent response. In a voice
            # session an unbound response ID must never inherit a later turn.
            # Legacy streams without response IDs retain their old behaviour.
            if (
                response_id
                and self.vendor == "openai"
                and self._input_id
                and self._responses.get(response_id) != self._input_id
            ):
                continue
            if kind in ("response.output_text.delta", "response.output_audio_transcript.delta"):
                yield LiveEvent("transcript_out", text=ev.get("delta", ""))
            elif kind == "response.output_audio.delta":
                yield LiveEvent("audio_out", audio=base64.b64decode(ev.get("delta", "")))
            elif kind == "conversation.item.input_audio_transcription.delta":
                yield LiveEvent("transcript_in", text=ev.get("delta", ""),
                                args={"item_id": ev["item_id"]} if ev.get("item_id") else {})
            elif kind == "conversation.item.input_audio_transcription.completed":
                yield LiveEvent("transcript_in", text=ev.get("transcript", ""), final=True,
                                args={"item_id": ev["item_id"]} if ev.get("item_id") else {})
            elif kind == "input_audio_buffer.speech_started":
                self._input_id = ev.get("item_id")
                self._speaking = True
                yield LiveEvent("activity", active=True,
                                args={k: ev[k] for k in ("item_id", "audio_start_ms") if k in ev})
            elif kind == "input_audio_buffer.speech_stopped":
                if self._input_id and ev.get("item_id") and ev["item_id"] != self._input_id:
                    continue
                self._speaking = False
                yield LiveEvent("activity", active=False,
                                args={k: ev[k] for k in ("item_id", "audio_end_ms") if k in ev})
            elif kind == self.function_call_event:
                if kind == "response.output_item.done":
                    # The argument stream can end even when the call is interrupted.
                    ev = ev.get("item") or {}
                    if ev.get("type") != "function_call" or ev.get("status") != "completed":
                        continue
                try:
                    args = json.loads(ev.get("arguments") or "{}")
                except ValueError:
                    args = {"_raw": ev.get("arguments")}
                call = LiveEvent("tool_call", call_id=ev.get("call_id", ""), name=ev.get("name", ""), args=args)
                self._remember(self._calls, call.call_id)
                if self._calls.get(call.call_id, self._input_id) != self._input_id:
                    continue
                # Keep transport metadata out of the tool's **kwargs. An
                # output item's own ID is not the input audio item ID.
                call.item_id = self._input_id  # type: ignore[attr-defined]
                call.response_id = response_id  # type: ignore[attr-defined]
                yield call
            elif kind == "response.done":
                resp = ev.get("response") or {}
                rid = resp.get("id")
                if rid and self.vendor == "openai" and self._responses.pop(rid, None) != self._input_id:
                    if resp.get("usage"):
                        yield LiveEvent("usage", usage=usage_from(resp["usage"]))
                    continue
                if resp.get("status") == "failed":
                    error = (resp.get("status_details") or {}).get("error") or {}
                    yield LiveEvent("error", text=str(error.get("code") or "response_failed"))
                if resp.get("status") == "cancelled":
                    yield LiveEvent("interrupted")
                if resp.get("usage"):
                    yield LiveEvent("usage", usage=usage_from(resp["usage"]))
                yield LiveEvent("turn_complete")
            elif kind == "error":
                err = ev.get("error") or {}
                yield LiveEvent("error", text=str(err.get("code") or err.get("message") or "error"))

    async def close(self) -> None:
        cm, self._cm, self._ws = self._cm, None, None
        if cm is not None:
            try:
                await cm.__aexit__(None, None, None)
            except Exception:
                pass


def create(model: str, config, **kw) -> OpenAIRealtimeBackend:
    return OpenAIRealtimeBackend(
        model or "gpt-realtime-2.1",
        api_key=config.api_key("openai"),
        base_url=config.base_url("openai") or "https://api.openai.com/v1",
        **kw,
    )
