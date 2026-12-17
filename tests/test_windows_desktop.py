"""The Windows GUI is the only source of task-scoped desktop grants."""
import asyncio
import importlib.util
import sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import AsyncMock

import pytest

from freefall.commands import parse_all
from freefall.config import Config
from freefall.decide.local import LocalDecider
from freefall.safety.gate import Verdict
from freefall.server.dispatch import WireGate
from freefall.server.session import Session


def test_app_and_wait_stream_repair_is_narrow():
    cmds = parse_all('open "Excel"wait 10000\n')
    assert [v.verb for v in cmds] == ["open", "wait"]
    assert cmds[0].args == {"text": "Excel"}
    assert len(parse_all('open "App"click 1 2\n')) == 1
    assert len(parse_all('open "App"wait 10001\n')) == 1
    cmd, = parse_all('type "Freefall"type "Freefall"\n')
    assert cmd.args["text"] == "Freefall"
    assert len(parse_all('type "a"\ntype "a"\n')) == 2


def test_owner_full_mode_is_scoped_and_does_not_grant_deletes(monkeypatch):
    from brain_host import as_brain_host
    as_brain_host(monkeypatch, "windows")
    s = Session(Config())
    s.mode = "drive"
    s.platform = "windows"
    s.capabilities.add("windows.desktop.v1")
    gate = WireGate(s, None)
    check = lambda text: gate.ordered_verdict(parse_all(text)[0], Verdict("confirm")).action
    assert check('open "Paint"') == "confirm"
    monkeypatch.setenv("FREEFALL_DESKTOP_FULL", "1")
    assert check('open "Paint"') == "confirm"
    s.owner = True
    assert check('open "Paint"') == "allow"
    assert check('open "Switch to Paint"') == "allow"
    assert check('open "https://example.com"') == "confirm"
    assert check('press delete') == "confirm"
    assert check('press return') == "confirm"
    assert gate.ordered_verdict(parse_all('open "Paint"')[0], Verdict("deny")).action == "deny"
    s.mode = "background"
    assert check('open "Paint"') == "confirm"


def test_plain_enter_and_return_in_authenticated_full_windows_drive(monkeypatch):
    from brain_host import as_brain_host
    as_brain_host(monkeypatch, "windows")
    monkeypatch.delenv("FREEFALL_DESKTOP_FULL", raising=False)
    s = Session(Config())
    s.mode = "drive"
    s.platform = "windows"
    s.capabilities.add("windows.desktop.v1")
    gate = WireGate(s, LocalDecider())
    enter, ret = parse_all("press enter\npress return")
    v = asyncio.run(gate.assess(enter))
    assert v.action == "confirm" and v.reason == "the focused element is unknown"
    s.owner = True
    assert gate.ordered_verdict(enter, v).action == "confirm"
    monkeypatch.setenv("FREEFALL_DESKTOP_FULL", "1")
    s.owner = False
    assert gate.ordered_verdict(enter, v).action == "confirm"
    s.owner = True
    s.capabilities.clear()
    assert gate.ordered_verdict(enter, v).action == "confirm"
    s.capabilities.add("windows.desktop.v1")
    s.mode = "background"
    assert gate.ordered_verdict(enter, v).action == "confirm"
    s.mode = "drive"
    s.state["ax_focus"] = {"role": "text", "title": "Result", "after_cmd": "c_000000000001"}
    s.live = SimpleNamespace(request_text="Теперь вычти двадцать и нажми клавишу ввода.")
    s.cmd_id = "c_000000000002"
    gate.confirm = AsyncMock(return_value=False)
    for cmd in (enter, ret):
        assert asyncio.run(gate.check(cmd)).action == "allow"
    gate.confirm.assert_not_awaited()


def test_full_windows_enter_bypasses_no_specific_risk(monkeypatch):
    from brain_host import as_brain_host
    as_brain_host(monkeypatch, "windows")
    monkeypatch.setenv("FREEFALL_DESKTOP_FULL", "1")
    s = Session(Config())
    s.mode = "drive"
    s.platform = "windows"
    s.owner = True
    s.capabilities.add("windows.desktop.v1")
    gate = WireGate(s, LocalDecider())
    enter = parse_all("press enter")[0]
    unknown = asyncio.run(gate.assess(enter))
    assert gate.ordered_verdict(enter, unknown).action == "allow"
    for text in ("press ctrl+enter", "press shift+enter", "press space", "hold return"):
        cmd = parse_all(text)[0]
        assert gate.ordered_verdict(cmd, asyncio.run(gate.assess(cmd))).action == "confirm"
    for target in ("Send", "Pay", "Delete", "Password"):
        v = asyncio.run(gate.assess(enter, targets=[{"role": "button", "title": target}]))
        assert gate.ordered_verdict(enter, v).action == "confirm"
        s.state["ax_focus"] = {"role": "button", "title": target}
        assert gate.ordered_verdict(enter, unknown).action == "confirm"
    s.state["ax_focus"] = {"role": "field", "title": "Message"}
    assert gate.ordered_verdict(enter, unknown).action == "confirm"
    s.state.clear()
    for text in ("Отправь сообщение", "Pay", "Delete", "Password"):
        s.live = SimpleNamespace(request_text=text)
        assert gate.ordered_verdict(enter, unknown).action == "confirm"
    s.live = None
    for score in (None, gate.threshold, 1.0):
        assert gate.ordered_verdict(enter, Verdict("confirm", unknown.reason, score)).action == "confirm"
    assert gate.ordered_verdict(enter, Verdict("deny", unknown.reason, 0)).action == "deny"
    s.state["held"] = ["ctrl"]
    assert gate.ordered_verdict(enter, unknown).action == "confirm"
    s.state.clear()
    gate.typed_line = "send"
    assert gate.ordered_verdict(enter, unknown).action == "confirm"
    gate.typed_line = ""
    gate.typed_overflow = True
    assert gate.ordered_verdict(enter, unknown).action == "confirm"


@pytest.mark.skipif(sys.platform != "win32", reason="bundled Windows launcher")
def test_windows_job_credentials_and_scope(monkeypatch):
    path = Path(__file__).parents[1] / "clients/windows/desktop/session.py"
    spec = importlib.util.spec_from_file_location("ff_desktop", path)
    worker = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(worker)
    monkeypatch.setenv("OPENAI_API_KEY", "test")
    monkeypatch.setenv("FREEFALL_DESKTOP_FULL", "1")
    job = dict(task="test", target="notepad", mode="guide", vendor="gemini",
               consent=False, full=True, key="other", apps={"foo": "somewhere"})
    packet = worker.request(job, 9876, "secret")
    assert packet["apps"] == {} and "key" not in packet
    env = worker.provider_env(job)
    assert "OPENAI_API_KEY" not in env and "FREEFALL_DESKTOP_FULL" not in env
    assert env["GEMINI_API_KEY"] == "other"
    job.update(mode="drive", consent=True, vendor="ollama", key="")
    assert worker.provider_env(job)["FREEFALL_DESKTOP_FULL"] == "1"
    assert worker.source_url("read this\nhttps://example.org/data?a=1&b=2\nData.xlsx") == "https://example.org/data?a=1&b=2"
    assert worker.source_url("https://one.example/\nhttps://two.example/") is None
    assert worker.source_url("file:///private") is None
    for value in ['https://x.example/" --flags', 'https://user:pw@example.org', 'https://localhost/']:
        with pytest.raises(ValueError):
            worker.source_url(value)
    job.update(key="", sheet="test.table.json")
    assert worker.provider_env(job)["FREEFALL_DESKTOP_SHEET"] == "test.table.json"
    assert "FREEFALL_DESKTOP_SHEET" not in worker.provider_env(dict(job, mode="guide", consent=False, key=""))
    with pytest.raises(ValueError):
        worker.request(dict(job, consent=False), 9876, "secret")
