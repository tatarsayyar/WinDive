import asyncio
from types import SimpleNamespace
from unittest.mock import AsyncMock

from freefall.config import Config
from freefall.server.session import Session


def test_only_authenticated_windows_gui_omits_task_budgets(monkeypatch):
    from brain_host import as_brain_host

    as_brain_host(monkeypatch, "windows")
    session = Session(Config(max_seconds=120))
    session.mode = "drive"
    session.platform = "windows"
    session.capabilities.add("windows.desktop.v1")
    assert session.brain(model=object()).cfg.max_seconds == 120
    session.owner = True
    cfg = session.brain(model=object()).cfg
    assert cfg.max_seconds is None and cfg.max_turns is None
    session.capabilities.clear()
    assert session.brain(model=object()).cfg.max_turns is not None


def test_session_timeout_reports_a_stopped_task_with_a_timeout_reason():
    async def run():
        session = Session(Config(max_seconds=0))
        session.emit = AsyncMock()
        task = session.tasks.add("offline test", activate=True)
        session.current = task.id

        async def wait_for_model(_):
            await asyncio.Event().wait()

        try:
            await session.plan(SimpleNamespace(run=wait_for_model), task)
            session.emit.assert_any_await("error", code="timeout", message="Task exceeded its time limit")
            assert session.describe(session.tasks.get(task.id))["state"] == "stopped"
            assert session.tasks.notes(task.id) == ["Task exceeded its time limit"]
            assert session.current is None
            assert session.status == "Listening"
        finally:
            await session.close()

    asyncio.run(run())
