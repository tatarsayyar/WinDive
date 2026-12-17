"""Offline tests, no user credentials or capture."""
import asyncio
import base64
import hashlib
import importlib.util
import json
import sys
import time
from pathlib import Path

import httpx
import jwt
import pytest
from cryptography.hazmat.primitives.asymmetric import rsa

from freefall import windive_auth as auth
from freefall.live.local_voice import Segmenter, command
from freefall.providers import get_provider
from freefall.types import Message


def test_pkce_state_and_issuer_binding(monkeypatch):
    reg = {"host": "urn:uuid:test"}
    request, secret = auth.auth_request(reg, "http://127.0.0.1:3456/auth/callback")
    assert request["client_id"] == auth.DYNAMIC
    assert request["code_challenge"] == base64.urlsafe_b64encode(
        hashlib.sha256(secret.encode()).digest()).decode().rstrip("=")
    second, _ = auth.auth_request(dict(reg, client_id="issued"), request["redirect_uri"])
    assert "agent_name_hint" not in second
    assert second["nonce"] != request["nonce"] and second["state"] != request["state"]
    signing = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    public = json.loads(jwt.algorithms.RSAAlgorithm.to_jwk(signing.public_key()))
    monkeypatch.setattr(auth, "discovery", lambda: {"jwks_uri": auth.ISSUER + "/keys"})
    monkeypatch.setattr(auth.httpx, "get", lambda *a, **kw: httpx.Response(
        200, request=httpx.Request("GET", a[0]), json={"keys": [dict(public, kid="a")]}))
    data = dict(iss=auth.ISSUER, sub="fixture", aud="issued", iat=int(time.time()),
                nonce=request["nonce"], exp=int(time.time()) + 100)
    token = jwt.encode(data, signing, algorithm="RS256", headers={"kid": "a"})
    assert auth.validate_identity(token, "issued", request["nonce"]) == "fixture"
    with pytest.raises(ValueError):
        auth.validate_identity(token, "issued", "wrong")
    with pytest.raises(jwt.InvalidAudienceError):
        auth.validate_identity(token, "other", request["nonce"])


@pytest.mark.skipif(sys.platform != "win32", reason="Windows DPAPI")
def test_windows_encrypted_login_refresh_and_logout(tmp_path, monkeypatch):
    monkeypatch.setattr(auth, "home", lambda: tmp_path)
    session = dict(client_id="fixture", subject="test", access_token="first-test-token", refresh_token="test-refresh",
                   scope=auth.SCOPE, expires=10)
    auth.write("chatgpt-plan.dpapi", session)
    assert b"first-test-token" not in (tmp_path / "chatgpt-plan.dpapi").read_bytes()
    calls = []

    def submit(url, data, **kwargs):
        calls.append(data)
        return httpx.Response(200, request=httpx.Request("POST", url), json=dict(
            access_token="second", expires_in=900, refresh_token="rotated"))
    monkeypatch.setattr(auth.httpx, "post", submit)
    monkeypatch.setattr(auth, "discovery", lambda: {"revocation_endpoint": auth.ISSUER + "/revoke"})
    assert auth.access_token() == "second"
    assert auth.access_token() == "second" and len(calls) == 1
    assert calls[0]["refresh_token"] == "test-refresh"
    auth.logout()
    assert calls[-1]["token"] == "rotated"
    assert not auth.read("chatgpt-plan.dpapi")


def test_plan_transport(monkeypatch):
    monkeypatch.setenv("FREEFALL_CHATGPT_PLAN", "1")
    monkeypatch.setattr(auth, "access_token", lambda: "fixture-token")
    provider = get_provider("chatgpt-plan:fixture")

    def server(request):
        body = json.loads(request.content)
        assert str(request.url) == auth.API + "/responses"
        assert request.headers["Authorization"] == "Bearer fixture-token"
        assert body["stream"] and not body["store"] and "max_output_tokens" not in body
        assert body["input"][0]["role"] == "developer"
        return httpx.Response(200, text='data: {"type":"response.output_text.delta","delta":"ok"}\n'
                                        'data: {"type":"response.completed","response":{}}\n')

    async def execute():
        async with httpx.AsyncClient(transport=httpx.MockTransport(server)) as client:
            monkeypatch.setattr(provider, "_client", lambda: client)
            assert [s async for s in provider.stream([Message("system", "test")])] == ["ok"]
    asyncio.run(execute())


@pytest.mark.skipif(sys.platform != "win32", reason="desktop worker")
def test_desktop_route(monkeypatch):
    path = Path(__file__).parents[1] / "clients/windows/desktop/session.py"
    spec = importlib.util.spec_from_file_location("worker", path)
    worker = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(worker)
    monkeypatch.setenv("OPENAI_API_KEY", "unrelated")
    job = dict(mode="drive", consent=True, vendor="openai-compatible", endpoint="https://example.test/v1",
               key="fixture", live=True, liveModel="GigaAM v4")
    with pytest.raises(ValueError):
        command(dict(job, consent=False), "test")
    with pytest.raises(ValueError):
        command(dict(job, liveModel="unknown"), "тест")
    vosk = command(dict(job, vendor="openrouter", liveModel="Vosk"), "тест")
    assert not vosk["live"] and vosk["task"] == "тест"
    route = worker.provider_env(vosk)
    assert route["OPENROUTER_API_KEY"] == "fixture" and "FREEFALL_LIVE_PROVIDER" not in route
    local = command(job, "тест")
    env = worker.provider_env(local)
    assert not local["live"] and "key" not in local
    assert "OPENAI_API_KEY" not in env and "FREEFALL_LIVE_PROVIDER" not in env
    official = dict(local, key="test", endpoint="https://api.openai.com/v1")
    assert worker.model_vendor(official) == "openai"
    assert worker.provider_env(official)["OPENAI_API_KEY"] == "test"
    other = dict(local, key="test", endpoint="https://api.openai.com.example.test/v1")
    assert worker.model_vendor(other) == "openai-compatible"
    assert "OPENAI_API_KEY" not in worker.provider_env(other)
    assert env["FREEFALL_OPENAI_COMPATIBLE_BASE_URL"] == job["endpoint"]
    assert env["OPENAI_COMPATIBLE_API_KEY"] == "fixture"
    plan = worker.provider_env(dict(job, live=False, vendor="chatgpt-plan", key=""))
    assert plan["FREEFALL_CHATGPT_PLAN"] == "1" and "OPENAI_API_KEY" not in plan


def test_pause_inside_utterance():
    class Decoder:
        def accept(self, _):
            pass

        def finish(self):
            return {"text": "от одного до двадцати"}
    segments = Segmenter(Decoder())
    speech, silence = b"\x00\x08" * 480, bytes(960)
    frames = [speech] * 7 + [silence] * 29 + [speech] * 7 + [silence] * 40
    assert [result for frame in frames if (result := segments.feed(frame))] == ["от одного до двадцати"]
