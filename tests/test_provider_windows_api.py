"""WinDive provider contract tests. Synthetic frames and credentials only."""

import asyncio
import json
import threading
from http.server import BaseHTTPRequestHandler, HTTPServer
from uuid import UUID

import httpx
import pytest

from freefall.config import Config
from freefall.providers import _http, get_provider, gigachat
from freefall.providers.base import Frame, Message, ProviderError
from freefall.providers.openai_compatible import validate_endpoint

FRAME = Frame(b"synthetic-image", 2, 2, 0)
MESSAGES = [Message("system", "system"), Message("user", "do it")]
SSE = (
    b'data: {"choices":[{"delta":{"content":"click "}}]}\n\n'
    b'data: {"choices":[{"delta":{"content":"1 2\\n"}}],"usage":{"prompt_tokens":42,"completion_tokens":4}}\n\n'
    b'data: [DONE]\n\n'
)


@pytest.fixture(autouse=True)
def clean_env(monkeypatch):
    for vendor in ("GIGACHAT", "OPENAI_COMPATIBLE", "DEEPSEEK"):
        monkeypatch.delenv(f"FREEFALL_{vendor}_BASE_URL", raising=False)
        monkeypatch.delenv(f"{vendor}_API_KEY", raising=False)
    monkeypatch.delenv("FREEFALL_GIGACHAT_SCOPE", raising=False)
    monkeypatch.setenv("OPENAI_API_KEY", "must-not-leak")


def read(provider, frames=(FRAME,)):
    async def run():
        try:
            return [item async for item in provider.stream(MESSAGES, images=frames)]
        finally:
            await _http.aclose_all()
    return asyncio.run(run())


@pytest.mark.parametrize("url", [
    "http://localhost:8000/v1", "http://127.0.0.1/v1", "http://[::1]/v1",
    "https://models.example/v1", "https://api.example:8443/openai/v1",
])
def test_compatible_accepts_safe_base(url):
    assert validate_endpoint(url + "/") == url


@pytest.mark.parametrize("url", [
    "http://public.example/v1", "http://localhost.example/v1",
    "https://name:private@example.org/v1", "https://example.org/?access_token=private",
    "https://example.org/#private", "https://user@example.org", "http://localhost:0/v1",
    "file:///api", "https://localhost:99999", "https://[::1", "https://a\nb",
    "http://127.0.0.1\\@private", "http://%6cocalhost/v1", "https://host:/v1", "",
])
def test_compatible_rejects_unsafe_base(monkeypatch, url):
    monkeypatch.setenv("FREEFALL_ALLOW_CLEARTEXT_BASE_URL", "1")
    with pytest.raises(ValueError) as caught:
        validate_endpoint(url)
    assert "private" not in str(caught.value)


def test_compatible_real_loopback_vision(monkeypatch):
    received = []

    class Server(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            received.append((self.path, self.headers.get("Authorization"), body))
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.end_headers()
            self.wfile.write(SSE)

    with HTTPServer(("127.0.0.1", 0), Server) as server:
        thread = threading.Thread(target=server.serve_forever, args=(0.02,), daemon=True)
        thread.start()
        try:
            monkeypatch.setenv("FREEFALL_OPENAI_COMPATIBLE_BASE_URL", f"http://127.0.0.1:{server.server_port}/v1")
            monkeypatch.setenv("OPENAI_COMPATIBLE_API_KEY", "only-for-compatible")
            provider = get_provider("openai-compatible:example/model")
            assert read(provider) == ["click ", "1 2\n"]
        finally:
            server.shutdown()
            thread.join()
    path, auth, body = received[0]
    assert (path, auth) == ("/v1/chat/completions", "Bearer only-for-compatible")
    assert body["model"] == "example/model"
    assert body["messages"][-1]["content"][0]["image_url"]["url"] == FRAME.data_url()
    assert provider.timing.input_tokens == 42


@pytest.mark.parametrize("vendor", ["ollama", "lmstudio", "vllm"])
def test_local_vendors_never_inherit_other_server_credentials(monkeypatch, vendor):
    monkeypatch.setenv("OPENAI_COMPATIBLE_API_KEY", "other-service")
    p = get_provider(vendor + ":local", Config())
    assert "authorization" not in p.headers()


def test_deepseek_vision_key_isolation(monkeypatch):
    monkeypatch.setenv("OPENAI_COMPATIBLE_API_KEY", "other-service")
    monkeypatch.setenv("DEEPSEEK_API_KEY", "deepseek-test")
    provider = get_provider("deepseek:deepseek-flash")
    body = provider.payload(MESSAGES, [FRAME], 100)
    assert body["messages"][-1]["content"][0]["image_url"]["url"] == FRAME.data_url()
    assert provider.headers()["authorization"] == "Bearer deepseek-test"
    assert body["thinking"] == {"type": "disabled"}


@pytest.fixture
def giga(monkeypatch):
    calls, uploads, overrides = [], [], {}
    monkeypatch.setenv("GIGACHAT_API_KEY", "temporary-test-key")
    monkeypatch.setenv("FREEFALL_GIGACHAT_SCOPE", "GIGACHAT_API_B2B")

    def fake(request):
        calls.append(request)
        assert request.method == "POST"
        path = request.url.path
        if path in overrides:
            return overrides[path](request)
        if path == "/api/v2/oauth":
            assert str(request.url) == gigachat.OAUTH_URL
            assert request.headers["Authorization"] == "Basic temporary-test-key"
            assert UUID(request.headers["RqUID"]).version == 4
            assert request.content == b"scope=GIGACHAT_API_B2B"
            return httpx.Response(200, json={"access_token": "temporary-bearer-token", "expires_at": 9999999999999})
        assert str(request.url).startswith(gigachat.API_URL + "/")
        assert request.headers["Authorization"] == "Bearer temporary-bearer-token"
        assert b"temporary-test-key" not in request.content
        if path == "/v1/files":
            assert FRAME.jpeg in request.content
            assert b"general" in request.content and b"image/jpeg" in request.content
            uploads.append(str(len(uploads) + 1))
            return httpx.Response(201, json={"id": uploads[-1]})
        if path == "/v1/chat/completions":
            return httpx.Response(200, content=SSE)
        assert path.endswith("/delete")
        return httpx.Response(200, json={"deleted": True})

    monkeypatch.setattr(gigachat, "_client", lambda: httpx.AsyncClient(transport=httpx.MockTransport(fake)))
    return get_provider("gigachat:GigaChat-2-Pro"), calls, overrides


def test_gigachat_image_lifecycle_and_token_refresh(giga):
    p, calls, _ = giga
    assert read(p, [FRAME, FRAME]) == ["click ", "1 2\n"]
    assert [r.url.path for r in calls] == [
        "/api/v2/oauth", "/v1/files", "/v1/files", "/v1/chat/completions", "/v1/files/1/delete", "/v1/files/2/delete",
    ]
    payload = json.loads(calls[3].content)
    assert payload["model"] == "GigaChat-2-Pro"
    assert [m["attachments"] for m in payload["messages"][1:]] == [["1"], ["2"]]
    assert payload["messages"][-1]["content"] == "do it"
    assert p.timing.input_tokens == 42 and p.timing.done_at
    assert read(p, []) == ["click ", "1 2\n"]
    assert len(calls) == 7  # reused access token
    p._expires = 0
    read(p, [])
    assert calls[-2].url.path == "/api/v2/oauth"


def test_gigachat_no_key_fallback_or_redirect(monkeypatch, giga):
    _, calls, _ = giga
    monkeypatch.delenv("GIGACHAT_API_KEY")
    with pytest.raises(ProviderError, match="authorization key"):
        read(get_provider("gigachat:GigaChat-2-Pro"))
    monkeypatch.setenv("FREEFALL_GIGACHAT_BASE_URL", "https://other.example/v1")
    with pytest.raises(ProviderError, match="official"):
        get_provider("gigachat:GigaChat-2-Pro")
    assert not calls


def test_gigachat_oauth_rejects_redirect(giga):
    p, calls, rules = giga
    rules["/api/v2/oauth"] = lambda request: httpx.Response(307, headers={"location": "https://other.example"})
    with pytest.raises(ProviderError, match="HTTP 307"):
        read(p)
    assert len(calls) == 1


def test_gigachat_error_removes_attachments_and_drops_token(giga):
    p, calls, rules = giga
    rules["/v1/chat/completions"] = lambda r: httpx.Response(401, text="temporary-bearer-token")
    with pytest.raises(ProviderError, match="HTTP 401") as error:
        read(p)
    assert "temporary-bearer-token" not in str(error.value)
    assert calls[-1].url.path == "/v1/files/1/delete"
    assert not p._token


def test_gigachat_early_close_removes_attachments(giga):
    p, calls, _ = giga

    async def close_early():
        stream = p.stream(MESSAGES, images=[FRAME])
        assert await anext(stream) == "click "
        await stream.aclose()

    asyncio.run(close_early())
    assert calls[-1].url.path == "/v1/files/1/delete"


def test_gigachat_partial_upload_cleanup(giga):
    p, calls, rules = giga
    uploads = iter([httpx.Response(201, json={"id": "temporary-frame"}), httpx.Response(413)])
    rules["/v1/files"] = lambda request: next(uploads)
    with pytest.raises(ProviderError, match="HTTP 413"):
        read(p, [FRAME, FRAME])
    assert calls[-1].url.path == "/v1/files/temporary-frame/delete"
    assert not any(r.url.path.endswith("completions") for r in calls)


def test_gigachat_untrusted_file_id_is_not_a_url(giga):
    p, calls, rules = giga
    rules["/v1/files"] = lambda request: httpx.Response(201, json={"id": "../../elsewhere"})
    with pytest.raises(ProviderError, match="file identifier"):
        read(p)
    assert len(calls) == 2


def test_gigachat_disclosure_on_deletion_failure(giga, caplog):
    p, _, rules = giga
    rules["/v1/files/1/delete"] = lambda request: httpx.Response(503, text="temporary-bearer-token")
    assert read(p) == ["click ", "1 2\n"]
    assert "deletion" in caplog.text
    assert "temporary-bearer-token" not in caplog.text


def test_gigachat_upload_limit_applied_before_network(giga):
    p, calls, _ = giga
    with pytest.raises(ProviderError, match="limit"):
        read(p, [FRAME] * 11)
    assert calls == []
