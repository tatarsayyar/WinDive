"""GigaChat vision via native /files attachments and streamed Chat Completions.

A GigaChat authorization key is exchanged only at the fixed OAuth endpoint.
The temporary bearer token is held in memory and sent only to api.giga.chat.
Images temporarily enter the GigaChat file store. Best-effort deletion cannot
guarantee removal after a crash, network failure or interrupted upload.
"""

from __future__ import annotations

import json
import logging
import os
import re
import ssl
import time
from functools import lru_cache
from typing import AsyncIterator, Sequence
from uuid import uuid4

import httpx

from ..commands import model_space
from ._http import DEFAULT_TIMEOUT, _sse_data
from .base import Frame, Message, ProviderError, StreamTiming, ToolSpec

OAUTH_URL = "https://ngw.devices.sberbank.ru:9443/api/v2/oauth"
API_URL = "https://api.giga.chat/v1"
SCOPES = {"GIGACHAT_API_PERS", "GIGACHAT_API_B2B", "GIGACHAT_API_CORP"}
log = logging.getLogger(__name__)


@lru_cache(maxsize=1)
def _tls() -> ssl.SSLContext:
    # Use Windows trust roots, including the Russian CA if already installed.
    # Never install certificates, suppress verification or trust a model URL.
    return ssl.create_default_context()


def _client() -> httpx.AsyncClient:
    return httpx.AsyncClient(
        verify=_tls(), follow_redirects=False, trust_env=False, timeout=DEFAULT_TIMEOUT
    )


def _secret(value: object) -> bool:
    return isinstance(value, str) and bool(value) and value.isascii() and value.isprintable() and " " not in value


def _data(response: httpx.Response) -> dict:
    try:
        obj = response.json()
    except ValueError:
        obj = None
    if not isinstance(obj, dict):
        raise ProviderError("Invalid GigaChat response")
    return obj


class GigaChatProvider:
    vendor = "gigachat"
    supports_images = True
    supports_audio_in = False

    def __init__(self, model: str, key: str | None, scope: str):
        if scope not in SCOPES:
            raise ProviderError("Unsupported GigaChat OAuth scope")
        self.model = model
        self.name = f"gigachat:{model}"
        self.coordinate_space = model_space(model)
        self.timing = StreamTiming()
        self._key = key
        self._scope = scope
        self._token = ""
        self._expires = 0.0

    def _check(self, response: httpx.Response, stage: str) -> None:
        if response.status_code == 401:
            self._token = ""
        if not response.is_success:
            # OAuth errors can echo the credential. Never relay the body.
            raise ProviderError(f"GigaChat {stage} HTTP {response.status_code}")

    async def _access(self, client: httpx.AsyncClient) -> str:
        if self._token and time.time() < self._expires - 60:
            return self._token
        if not _secret(self._key):
            raise ProviderError("Provide a GigaChat authorization key (GIGACHAT_API_KEY)")
        result = await client.post(
            OAUTH_URL,
            data={"scope": self._scope},
            headers={"RqUID": str(uuid4()), "Authorization": f"Basic {self._key}", "Accept": "application/json"},
        )
        self._check(result, "OAuth")
        data = _data(result)
        token, expires = data.get("access_token"), data.get("expires_at")
        if not _secret(token) or not isinstance(expires, (int, float)):
            raise ProviderError("Invalid GigaChat OAuth response")
        # Older replies use seconds, while newer ones can supply milliseconds.
        self._expires = expires / 1000 if expires > 1e11 else expires
        self._token = token
        return token

    async def _upload(self, client: httpx.AsyncClient, auth: dict[str, str], frame: Frame) -> str:
        reply = await client.post(
            API_URL + "/files",
            headers=auth,
            data={"purpose": "general"},
            files={"file": ("frame.jpg", frame.jpeg, frame.mime)},
        )
        self._check(reply, "upload")
        file_id = _data(reply).get("id")
        if not isinstance(file_id, str) or not re.fullmatch(r"[A-Za-z0-9_-]{1,128}", file_id):
            raise ProviderError("Invalid GigaChat file identifier")
        return file_id

    async def _remove(self, client: httpx.AsyncClient, auth: dict[str, str], file_id: str) -> None:
        try:
            reply = await client.post(f"{API_URL}/files/{file_id}/delete", headers=auth, timeout=5)
            if reply.is_success or reply.status_code == 404:
                return
        except httpx.HTTPError:
            pass
        log.warning("GigaChat could not confirm deletion of a temporary screenshot")

    async def stream(
        self,
        messages: list[Message],
        *,
        images: Sequence[Frame] = (),
        tools: Sequence[ToolSpec] = (),
        max_tokens: int = 800,
    ) -> AsyncIterator[str]:
        self.timing = StreamTiming()
        if (
            len(images) > 10
            or any(len(f.jpeg) > 15_000_000 for f in images)
            or sum(len(f.jpeg) for f in images) >= 80_000_000
        ):
            raise ProviderError("GigaChat screenshot limit exceeded")
        history = [{"role": m.role, "content": m.content} for m in messages]
        if images and (not history or history[-1]["role"] != "user"):
            history.append({"role": "user", "content": "Снимок экрана"})
        payload = {
            "model": self.model,
            "messages": history,
            "stream": True,
            "update_interval": 0,
            "temperature": 0.2,
            "max_tokens": max_tokens,
        }
        try:
            async with _client() as client:
                auth = {"Authorization": "Bearer " + await self._access(client)}
                uploaded = []
                try:
                    for frame in images:
                        uploaded.append(await self._upload(client, auth, frame))
                    if uploaded:
                        # The API permits only one image per message.
                        question = history.pop()
                        for i, file_id in enumerate(uploaded):
                            text = question["content"] if i == len(uploaded) - 1 else f"Снимок {i + 1}"
                            history.append({"role": "user", "content": text, "attachments": [file_id]})
                    async with client.stream(
                        "POST", API_URL + "/chat/completions", headers=auth, json=payload
                    ) as reply:
                        self.timing.mark_headers()
                        self._check(reply, "chat")
                        async for line in _sse_data(reply):
                            if not line:
                                continue
                            event = json.loads(line)
                            if not isinstance(event, dict) or "error" in event:
                                raise ProviderError("GigaChat stream error")
                            for choice in event.get("choices") or []:
                                if choice.get("finish_reason") == "blacklist":
                                    raise ProviderError("GigaChat filtered this response")
                                text = (choice.get("delta") or {}).get("content")
                                if text:
                                    self.timing.mark_token()
                                    yield text
                            if usage := event.get("usage"):
                                self.timing.input_tokens = usage.get("prompt_tokens")
                                self.timing.output_tokens = usage.get("completion_tokens")
                        if self.timing.first_token_at is None:
                            raise ProviderError("GigaChat returned no commands")
                        self.timing.mark_done()
                finally:
                    for file_id in uploaded:
                        await self._remove(client, auth, file_id)
        except httpx.HTTPError as error:
            if "CERTIFICATE_VERIFY_FAILED" in str(error):
                raise ProviderError("GigaChat TLS certificate not trusted by Windows") from None
            raise ProviderError("GigaChat connection failed") from None
        except (ValueError, TypeError, AttributeError):
            raise ProviderError("Invalid GigaChat stream") from None


def create(model: str, config) -> GigaChatProvider:
    if config.base_url("gigachat") != API_URL:
        raise ProviderError("GigaChat requires the official API endpoint")
    scope = os.environ.get("FREEFALL_GIGACHAT_SCOPE", "GIGACHAT_API_PERS")
    return GigaChatProvider(model, config.api_key("gigachat"), scope)
