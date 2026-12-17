"""Stream text commands from the OpenAI Responses SSE endpoint."""

import asyncio
import base64
from contextlib import AsyncExitStack
import json
import os
from dataclasses import asdict

import httpx

from ._http import _safe_error_text
from .base import Frame, Message, ProviderError, StreamTiming


def image_part(frame: Frame):
    data = base64.b64encode(frame.jpeg).decode("ascii")
    return {"type": "input_image", "image_url": "data:image/jpeg;base64," + data}


def inputs(messages, images):
    items = [{"role": m.role, "content": m.content} for m in messages]
    if images:
        if not items or items[-1]["role"] != "user":
            items.append({"role": "user", "content": ""})
        text = items[-1]["content"]
        parts = [{"type": "input_text", "text": text}] if text else []
        items[-1]["content"] = parts + [image_part(f) for f in images]
    return items


class OpenAIResponses:
    supports_images = True
    supports_audio_in = False
    plan = False

    def __init__(self, model="gpt-6-luna", *, api_key=None, base_url="https://api.openai.com/v1"):
        self.model = model
        self.name = f"openai:{model}"
        self.api_key = api_key
        self.base_url = base_url.rstrip("/")
        self._pool: tuple[asyncio.AbstractEventLoop, httpx.AsyncClient] | None = None

    def _client(self) -> httpx.AsyncClient:
        """Reuse one httpx.AsyncClient per instance & event loop so TLS
        sessions stay warm across turns, grounder calls, and checks."""
        loop = asyncio.get_running_loop()
        if self._pool is not None and self._pool[0] is loop and not self._pool[1].is_closed:
            return self._pool[1]
        c = httpx.AsyncClient(timeout=60)
        self._pool = (loop, c)
        return c

    async def stream(self, messages: list[Message], *, images=(), tools=(), max_tokens=800):
        self.timing = StreamTiming()
        body = {
            "model": self.model,
            "input": inputs(messages, images),
            "stream": True,
            "store": False,
            "max_output_tokens": max_tokens,
        }
        if self.model == "gpt-6.2-sol" or self.model.startswith("gpt-6.2-sol-"):
            body["reasoning"] = {"effort": "low"}
            body["max_output_tokens"] = max(1024, max_tokens)
        if tools:
            body["tools"] = [{"type": "function", **asdict(t)} for t in tools]
        key = self.api_key or os.environ.get("OPENAI_API_KEY")
        if self.plan:
            from ..windive_auth import API, access_token

            if self.base_url != API or tools:
                raise ProviderError("ChatGPT plan requires the public Responses endpoint and text actions")
            body.pop("max_output_tokens", None)
            for item in body["input"]:
                if item["role"] == "system":
                    item["role"] = "developer"
            try:
                key = await asyncio.to_thread(access_token)
            except Exception:
                raise ProviderError("Войдите в ChatGPT заново в настройках WinDive.") from None
        if not key:
            raise ProviderError("no OpenAI API key (set OPENAI_API_KEY)")
        client = self._client()
        async with AsyncExitStack() as stack:
            # Retry only a failed connection or stale keep-alive before any event.
            # Never replay a response stream: it may already have caused desktop input.
            for attempt in range(4):
                try:
                    response = await stack.enter_async_context(client.stream(
                        "POST", f"{self.base_url}/responses",
                        headers={"Authorization": f"Bearer {key}"}, json=body,
                    ))
                    break
                except (httpx.ConnectError, httpx.ConnectTimeout, httpx.RemoteProtocolError):
                    if attempt == 3:
                        raise
                    await asyncio.sleep(0.25 if attempt == 0 else 2 ** (attempt - 1))
            self.timing.mark_headers()
            host = httpx.URL(self.base_url).host
            if self.plan and not response.is_success:
                hint = "Проверьте лимиты подписки в настройках ChatGPT." if response.status_code == 429 else "Проверьте вход и доступность модели."
                raise ProviderError(f"ChatGPT HTTP {response.status_code}. {hint}")
            if not response.is_success:
                # The body says why (invalid_api_key, model_not_found,
                # rate_limit_exceeded); keys are scrubbed from it.
                reason = _safe_error_text(await response.aread(), limit=200)
                raise ProviderError(f"HTTP {response.status_code} from {host}" + (f": {reason}" if reason else ""))
            saw_event = False
            text_part = None
            async for line in response.aiter_lines():
                if not line.startswith("data:"):
                    continue
                data = line[5:].strip()
                if self.plan and data == "[DONE]":
                    raise ProviderError("ChatGPT stream ended before response.completed")
                if data == "[DONE]":
                    self.timing.mark_done()
                    return
                try:
                    event = json.loads(data)
                except json.JSONDecodeError:
                    raise ProviderError(f"{host} sent a reply that is not valid JSON") from None
                saw_event = True
                kind = event.get("type") if isinstance(event, dict) else None
                if kind == "response.output_text.delta":
                    part = (event.get("output_index"), event.get("content_index"))
                    if text_part is not None and part != text_part:
                        yield "\n"
                    text_part = part
                    self.timing.mark_token()
                    yield event["delta"]
                elif kind == "response.completed":
                    self.timing.mark_done()
                    usage = event["response"].get("usage") or {}
                    self.timing.input_tokens = usage.get("input_tokens")
                    self.timing.output_tokens = usage.get("output_tokens")
                    return
                elif kind in (
                    "error",
                    "response.failed",
                    "response.incomplete",
                    "response.refusal.done",
                ):
                    raise ProviderError(f"OpenAI Responses: {kind}" + _event_reason(event))
            if not saw_event:
                kind = response.headers.get("content-type", "").split(";")[0] or "no content type"
                raise ProviderError(f"{host} sent no stream events (reply type {kind})")
            raise ProviderError("Responses stream ended prematurely")


def _event_reason(event: dict) -> str:
    """ ": <code>: <message>" of an error event, scrubbed, or ""."""
    err = event.get("error")
    if not isinstance(err, dict):
        response = event.get("response")
        err = response.get("error") or response.get("incomplete_details") if isinstance(response, dict) else None
    if not isinstance(err, dict):
        return ""
    text = _safe_error_text(json.dumps({"error": err}).encode(), limit=200)
    return f": {text}" if text else ""


def create(model, config):
    return OpenAIResponses(
        model,
        api_key=config.api_key("openai"),
        base_url=config.base_url("openai") or "https://api.openai.com/v1",
    )
