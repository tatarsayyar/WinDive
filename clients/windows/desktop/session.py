"""GUI worker. Secrets and the job arrive on a private, short-lived pipe.

Supports warm standby: FreefallOpenAI.exe may spawn session.py ahead of time
with no credentials so Python modules and the local Vosk acoustic model warm
in RAM while idle. When a job arrives on stdin, the brain starts in-process in
<15 ms (eliminating the second Python spawn and 3-5 s cold start) and exits
completely once the single job finishes so no credentials persist in memory.
"""
import asyncio
import json
import os
import re
import secrets
import socket
import subprocess
import sys
import tempfile
import threading
import time
from contextlib import suppress
from pathlib import Path
from urllib.parse import urlsplit

from freefall.redact import redact
from freefall.server import OWNER_APP_ROLE, OWNER_BRAIN_ROLE, owner_proof

ROOT = Path(__file__).resolve().parent
CLIENT = ROOT / 'bin' / 'freefall-windows.exe'
HIDDEN = subprocess.CREATE_NO_WINDOW
KEYS = {"openai": "OPENAI_API_KEY", "gemini": "GEMINI_API_KEY", "anthropic": "ANTHROPIC_API_KEY",
        "deepseek": "DEEPSEEK_API_KEY", "gigachat": "GIGACHAT_API_KEY",
        "openai-compatible": "OPENAI_COMPATIBLE_API_KEY", "chatgpt-plan": None,
        "openrouter": "OPENROUTER_API_KEY", "ollama": None, "lmstudio": None, "vllm": None}
LIVE = {"openai": ("openai-realtime:gpt-realtime-2.1", "openai:gpt-6.2-sol"),
        "gemini": ("gemini-live:gemini-3.8-live", "gemini:gemini-3.8-flash")}
_MODEL_RE = re.compile(r"^[a-zA-Z0-9][a-zA-Z0-9_.:/-]{0,127}$")


async def check_vision(job):
    """Run a fixed one-image probe. No desktop, user-supplied prompt, or fallback target."""
    import base64
    from freefall.config import Config
    from freefall.providers import get_provider
    from freefall.types import Frame, Message

    model = job["model"]
    if not _MODEL_RE.fullmatch(model) or ".." in model:
        return "invalid"
    raw = base64.b64decode(job["image"], validate=True)
    if len(raw) > 131072 or not raw.startswith(b"\xff\xd8"):
        return "invalid"
    probe = dict(vendor="openai-compatible", key=job["key"], endpoint=job["endpoint"])
    original = dict(os.environ)
    try:
        env = provider_env(probe)
        os.environ.clear()
        os.environ.update(env)
        provider = get_provider(model_vendor(probe) + ":" + model, Config())
        text = Message("user", "Прочитай четыре цифры на картинке. Верни только эти цифры без пояснений.")
        frame = Frame(raw, 512, 164, 0)
        # Some providers count reasoning against this limit before emitting digits.
        reply = "".join([s async for s in provider.stream([text], images=[frame], max_tokens=512)])
        return "ok" if reply.strip() == "3168" else "mismatch"
    except Exception as exc:
        status = re.search(r"HTTP (\d{3})", str(exc))
        return {"401": "auth", "403": "auth", "402": "funds", "429": "funds"}.get(
            status[1] if status else "", "error")
    finally:
        os.environ.clear()
        os.environ.update(original)


def model_vendor(job):
    vendor = job.get("vendor", "openai")
    if vendor == "openai-compatible" and job.get("endpoint", "").rstrip("/") == "https://api.openai.com/v1":
        return "openai"
    return vendor


def provider_env(job):
    vendor = job.get("vendor", "openai")
    field = KEYS[vendor]
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith("FREEFALL_")
           and not k.upper().endswith(("_API_KEY", "_BASE_URL", "_API_BASE"))}
    key = job.pop("key")
    if vendor == "openai-compatible":
        from freefall.providers.openai_compatible import validate_endpoint
        env["FREEFALL_OPENAI_COMPATIBLE_BASE_URL"] = validate_endpoint(job.get("endpoint") or "")
        if model_vendor(job) == "openai":
            field = "OPENAI_API_KEY"
    if vendor == "chatgpt-plan":
        if key or job.get("sheet"):
            raise ValueError("Use Sign in with ChatGPT")
        env["FREEFALL_CHATGPT_PLAN"] = "1"
    if field:
        if not key:
            raise ValueError("missing provider key")
        env[field] = key
    if job.get("full") is True and job.get("mode") == "drive" and job.get("consent") is True:
        env["FREEFALL_DESKTOP_FULL"] = "1"
    if job.get("sheet") and job.get("mode") == "drive" and job.get("consent") is True:
        env["FREEFALL_DESKTOP_SHEET"] = job["sheet"]
    if job.get("live") is True:
        if (job.get("mode") != "drive" or job.get("consent") is not True
                or vendor not in LIVE or job.get("sheet")):
            raise ValueError("Live requires explicit Drive consent and a supported service")
        env["FREEFALL_DESKTOP_LIVE"] = "1"
        if job.get("liveVoice") is False:
            env["FREEFALL_LIVE_MIC_ONLY"] = "1"
            if job.get("afterType") is True and vendor == "openai":
                env["FREEFALL_AFTER_TYPE"] = "1"
        live_spec, grounder_spec = LIVE[vendor]
        live_model = (job.get("liveModel") or "").strip()
        if live_model:
            if not _MODEL_RE.fullmatch(live_model) or ".." in live_model:
                raise ValueError("invalid live model")
            prefix = "openai-realtime:" if vendor == "openai" else "gemini-live:"
            live_spec = live_model if live_model.startswith(prefix) else prefix + live_model
        env["FREEFALL_LIVE_PROVIDER"] = live_spec
        env["FREEFALL_GROUNDER"] = (vendor + ":" + job["model"]) if job.get("model") else grounder_spec
        mic_device = job.get("micDevice")
        if isinstance(mic_device, int) and not isinstance(mic_device, bool) and mic_device >= 0:
            env["FREEFALL_LIVE_MIC_DEVICE"] = str(mic_device)
    return env


def source_url(text):
    """An explicit HTTPS address on its own line, never from model output."""
    urls = [s.strip() for s in text.splitlines() if s.strip().startswith("https://")]
    if len(urls) != 1:
        return None
    url = urls[0]
    parsed = urlsplit(url)
    if (not parsed.hostname or "." not in parsed.hostname or parsed.username is not None
            or parsed.password is not None or any(c in url for c in '"\\')
            or not url.isprintable() or any(c.isspace() for c in url)):
        raise ValueError("invalid source URL")
    return url


def open_source(job, cancelled):
    if not (job.get("mode") == "drive" and job.get("consent") is True and
            job.get("full") is True and job.get("sheet")):
        return
    url = source_url(job["task"])
    if not url:
        return
    for var in ("ProgramFiles(x86)", "ProgramFiles"):
        exe = Path(os.environ.get(var, "")) / "Microsoft/Edge/Application/msedge.exe"
        if exe.is_absolute() and exe.is_file():
            if cancelled.is_set():
                return
            browser_env = {k: v for k, v in os.environ.items()
                           if not k.upper().endswith("_API_KEY") and not k.upper().startswith("FREEFALL_")}
            # Only the URL from the task is an argument. No credentials,
            # existing tab or command shell is passed to the browser.
            subprocess.Popen([str(exe), "--new-window", url], cwd=exe.parent, env=browser_env,
                             stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                             close_fds=True)
            print("Открываю источник в новом окне Edge.")
            cancelled.wait(2)
            return


def request(job, port, token):
    mode = job["mode"]
    consent = job.get("consent") is True
    if mode not in ("dry-run", "background", "drive", "guide") or (mode == "drive") != consent:
        raise ValueError("invalid mode")
    app = None if consent else job["target"].strip()
    if not consent and not app:
        raise ValueError("missing app")
    nonce = secrets.token_hex(32)
    return dict(url=f"ws://127.0.0.1:{port}/v1/session", mode=mode, app=app, apps=job.get("apps", {}) if consent else {},
                task=job["task"].strip(), live=job.get("live") is True, drive_consent=consent, nonce=nonce,
                app_proof=owner_proof(token, OWNER_APP_ROLE, nonce),
                brain_proof=owner_proof(token, OWNER_BRAIN_ROLE, nonce))


def relay_interrupts(source, target, marker):
    """An out-of-band pulse reaches TypingWatch even during synchronous typing.

    Discard all other brain output. Stop uses EOF on the same client pipe.
    """
    valid = (marker + b"\n", marker + b"\r\n")
    try:
        while line := source.readline(4096):
            if line in valid:
                target.write(b"\x01")
                target.flush()
            else:
                # A suffix of an oversized diagnostic is never a command.
                while line and not line.endswith(b"\n"):
                    line = source.readline(4096)
    except (OSError, ValueError):
        pass  # Normal during Stop and client shutdown.
    finally:
        # Losing the interrupt channel must stop further input too.
        try:
            target.close()
        except (OSError, ValueError):
            pass


def _start_inprocess_brain(port, cfg, token):
    """Start the WebSocket brain on a dedicated asyncio thread.

    Returns (ready_event, stop_fn, thread, error_box). Binds in ~5-10 ms with
    zero subprocess cold start.
    """
    from freefall.server import Hub, _start_windows_control, socket_path, ws_logger
    from websockets.asyncio.server import serve as ws_listen

    ready = threading.Event()
    err: list[str] = []
    state: dict[str, object] = {}

    async def serve_loop():
        loop = asyncio.get_running_loop()
        stop_ev = asyncio.Event()
        state["loop"] = loop
        state["stop"] = stop_ev
        try:
            hub = Hub(cfg, owner_token=token)
            path = socket_path(port)
            async with ws_listen(hub.websocket, "127.0.0.1", port, max_size=8 << 20, origins=[None], logger=ws_logger()):
                if sys.platform == "win32":
                    control = await _start_windows_control(hub, path)
                else:
                    control = await asyncio.start_unix_server(hub.control, path)
                async with control:
                    ready.set()
                    await stop_ev.wait()
        except BaseException as exc:
            if not isinstance(exc, asyncio.CancelledError):
                err.append(" ".join(redact(f"{type(exc).__name__}: {exc}").split())[:240])
            ready.set()

    thread = threading.Thread(target=lambda: asyncio.run(serve_loop()), name="WinDiveBrain", daemon=True)
    thread.start()

    def stop():
        loop = state.get("loop")
        stop_ev = state.get("stop")
        if loop is not None and stop_ev is not None:
            with suppress(Exception):
                loop.call_soon_threadsafe(stop_ev.set)

    return ready, stop, thread, err


def run(job, cancelled, folder):
    token = secrets.token_hex(32)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    data = request(job, port, token)
    model = job["model"]
    vendor = model_vendor(job)
    # Capture the real user environment BEFORE overriding USERPROFILE for the
    # in-process brain's temporary control directory, so freefall-windows.exe
    # and any apps/browsers it launches inherit the real Windows user profile!
    real_client_env = {k: v for k, v in os.environ.items()
                       if not k.upper().endswith(("_API_KEY", "_BASE_URL", "_API_BASE"))
                       and not k.upper().startswith("FREEFALL_")}
    env = provider_env(job)
    env.update(USERPROFILE=str(folder), HOME=str(folder))
    os.environ.clear()
    os.environ.update(env)
    del env
    config = folder / "config.toml"
    config.write_text("log_sessions = false\nmax_tokens = 8192\n", encoding="utf8")

    from freefall.config import load_config
    from freefall.live.windows_session import release_capture, set_cancel_hook, set_interrupt_hook, set_level_hook

    cfg = load_config(str(config), {"provider": vendor + ":" + model, "decider": "local", "pointer": "none"})
    ready, stop_brain, brain_thread, brain_err = _start_inprocess_brain(port, cfg, token)
    del token
    stdout_lock = threading.Lock()
    out_pump = None

    def emit_line(line: str):
        with stdout_lock:
            sys.stdout.write(line + "\n")
            sys.stdout.flush()

    try:
        deadline = time.monotonic() + 15
        while not ready.is_set() and time.monotonic() < deadline:
            if cancelled.wait(0.02):
                return 2
        if not ready.is_set() or brain_err:
            detail = brain_err[0] if brain_err else "тайм-аут запуска сервера"
            emit_line(f"Не удалось запустить ядро WinDive: {detail}")
            return 1
        if cancelled.is_set():
            return 2
        open_source(job, cancelled)
        if cancelled.is_set():
            return 2
        with subprocess.Popen([str(CLIENT), "--window-session"], cwd=ROOT, env=real_client_env,
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                              creationflags=HIDDEN) as client:
            def pump_client():
                try:
                    for raw_line in client.stdout:
                        text = raw_line.decode("utf-8", errors="replace").rstrip("\r\n")
                        if text:
                            emit_line(text)
                except (OSError, ValueError):
                    pass

            out_pump = threading.Thread(target=pump_client, name="WinDiveClientOut", daemon=True)
            out_pump.start()
            stdin_lock = threading.Lock()
            if data["live"]:
                set_cancel_hook(cancelled.is_set)
                def pulse():
                    with stdin_lock:
                        with suppress(OSError, ValueError):
                            client.stdin.write(b"\x01")
                            client.stdin.flush()
                last_lvl = [-99, 0.0]

                def emit_lvl(lvl: int):
                    now = time.monotonic()
                    if abs(lvl - last_lvl[0]) >= 4 or (lvl == 0 and last_lvl[0] != 0) or now - last_lvl[1] >= 0.16:
                        last_lvl[0] = lvl
                        last_lvl[1] = now
                        emit_line(f"live.level: {lvl}")

                set_interrupt_hook(pulse)
                set_level_hook(emit_lvl)
            with stdin_lock:
                client.stdin.write(json.dumps(data, ensure_ascii=False).encode() + b"\n")
                client.stdin.flush()
            while client.poll() is None:
                if cancelled.wait(0.025):
                    if data["live"]:
                        release_capture()
                    with stdin_lock:
                        with suppress(OSError, ValueError):
                            client.stdin.close()
                    break
            code = client.wait()
            if out_pump is not None:
                out_pump.join(timeout=1.5)
            return 2 if cancelled.is_set() else code
    finally:
        release_capture()
        set_cancel_hook(None)
        set_interrupt_hook(None)
        set_level_hook(None)
        stop_brain()
        brain_thread.join(timeout=3)


def _prewarm():
    """Background module + local Vosk model warm-up while waiting in standby."""
    with suppress(Exception):
        import httpx  # noqa: F401
        import websockets  # noqa: F401
        import freefall.config  # noqa: F401
        import freefall.server  # noqa: F401
        import freefall.live.windows_session  # noqa: F401
        if "--gigaam" in sys.argv:
            from freefall.live.gigaam import preload_model
        else:
            from freefall.live.windows_keys import preload_model
        preload_model()


def main():
    if sys.argv[1:] == ["--check-vision"]:
        try:
            request_data = json.loads(sys.stdin.buffer.readline(262144))
            print(asyncio.run(check_vision(request_data)))
        except Exception:
            print("error")
        return 0
    # Start warming Python modules and local speech model immediately while
    # waiting for the JSON job line on stdin (zero credentials in standby).
    threading.Thread(target=_prewarm, name="WinDiveWarmup", daemon=True).start()
    # EOF is cancellation too, including a launcher crash. Keep the pipe
    # open after the job line so Stop works even before the hooks start.
    raw = sys.stdin.buffer.readline(8388608)
    if not raw or not raw.strip():
        return 0
    job = json.loads(raw.decode("utf-8-sig"))
    cancelled = threading.Event()

    def watch():
        try:
            os.read(sys.stdin.fileno(), 1)
        finally:
            cancelled.set()

    threading.Thread(target=watch, daemon=True).start()
    if job.get("live") and job.get("liveModel") in ("GigaAM v4", "Vosk"):
        from freefall.live.local_voice import listen
        return listen(job, cancelled, run)
    with tempfile.TemporaryDirectory(prefix="freefall-", ignore_cleanup_errors=True) as tmp:
        return run(job, cancelled, Path(tmp))


if __name__ == "__main__":
    sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    sys.stderr.reconfigure(encoding="utf-8", errors="replace")
    try:
        sys.exit(main())
    except Exception as exc:
        print("Не удалось выполнить задачу. " + redact(f"{type(exc).__name__}: {exc}")[:200])
        sys.exit(1)
