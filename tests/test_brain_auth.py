"""The brain's WebSocket asks for a bearer token and listens on loopback only.

`freefall serve` writes its token owner-only to token_path(port); every
handshake must carry `Authorization: Bearer <token>`, or it gets a bare 401
before any session exists. The token never shows in a log.
"""

from __future__ import annotations

import asyncio
import json
import logging
import os
import sys
from contextlib import asynccontextmanager
from pathlib import Path

import pytest
from ws_test_server import socket_dir

from freefall import server
from freefall.cli import build_parser
from freefall.config import Config
from freefall.server import auth

TOKEN = "brain-test-token-" + "x7Q2" * 8


@asynccontextmanager
async def running_brain(monkeypatch, *, token=TOKEN):
    """serve() on an ephemeral loopback port; yields (uri, port, hub)."""
    ready = asyncio.get_running_loop().create_future()
    hubs = []
    real_hub, real_listen = server.Hub, server.listen

    def hub(cfg):
        hubs.append(real_hub(cfg))
        return hubs[-1]

    @asynccontextmanager
    async def capture_port(*args, **kwargs):
        async with real_listen(*args, **kwargs) as listener:
            ready.set_result(listener.sockets[0].getsockname()[1])
            yield listener

    with socket_dir() as directory:
        monkeypatch.setattr(server, "listen", capture_port)
        monkeypatch.setattr(server, "Hub", hub)
        monkeypatch.setattr(server, "socket_path", lambda port: Path(directory) / "control.sock")
        cfg = Config(provider="fake", decider="fake", stt="fake:search")
        task = asyncio.create_task(server.serve("127.0.0.1", 0, cfg, token=token))
        try:
            port = await asyncio.wait_for(ready, 5)
            for _ in range(100):  # the token file is written right after the bind
                if auth.token_path(port).exists():
                    break
                await asyncio.sleep(0.01)
            yield f"ws://127.0.0.1:{port}/v1/session", port, hubs[0]
        finally:
            task.cancel()
            await asyncio.gather(task, return_exceptions=True)


async def _status(uri, headers=None):
    from websockets.asyncio.client import connect
    from websockets.exceptions import InvalidStatus

    try:
        async with connect(uri, proxy=None, additional_headers=headers or {}, open_timeout=5):
            return 101
    except InvalidStatus as exc:
        assert exc.response.body in (b"", None)  # no detail
        return exc.response.status_code


def test_missing_and_wrong_tokens_are_refused_before_any_session(monkeypatch):
    async def run():
        async with running_brain(monkeypatch) as (uri, _port, hub):
            assert await _status(uri) == 401
            assert await _status(uri, {"Authorization": "Bearer " + "y" * 40}) == 401
            assert await _status(uri, {"Authorization": TOKEN}) == 401  # no scheme
            assert await _status(uri, {"Authorization": "Bearer " + TOKEN[:-1]}) == 401
            assert not hub.sessions

    asyncio.run(run())


def test_the_right_token_opens_a_session(monkeypatch):
    from websockets.asyncio.client import connect

    async def run():
        async with running_brain(monkeypatch) as (uri, port, hub):
            headers = auth.auth_headers(port)  # read from the token file, as a client would
            assert headers == {"Authorization": f"Bearer {TOKEN}"}
            async with connect(uri, proxy=None, additional_headers=headers) as ws:
                await ws.send(json.dumps({"type": "session.create", "data": {"mode": "dry-run", "modes": ["dry-run"]}}))
                async with asyncio.timeout(5):
                    while True:
                        event = json.loads(await ws.recv())
                        if event["type"] == "session.created":
                            break
                assert len(hub.sessions) == 1

    asyncio.run(run())


def test_env_token_is_used_and_checked(monkeypatch):
    monkeypatch.setenv(auth.TOKEN_ENV, TOKEN)
    assert auth.brain_token() == TOKEN
    assert auth.read_token(1234) == TOKEN
    for bad in ("", "short", "a b" * 20, "é" * 40):
        monkeypatch.setenv(auth.TOKEN_ENV, bad)
        with pytest.raises(auth.TokenError) as error:
            auth.brain_token()
        if bad:
            assert bad not in str(error.value)
    monkeypatch.delenv(auth.TOKEN_ENV)
    made = auth.brain_token()
    assert len(made) >= 32 and made != auth.brain_token()


def test_serve_refuses_a_short_env_token(monkeypatch, capsys):
    monkeypatch.setenv(auth.TOKEN_ENV, "too-short-token")
    monkeypatch.setattr("freefall.server.serve", lambda *a, **k: pytest.fail("must not start"))
    args = build_parser().parse_args(["serve", "--provider", "fake:demo", "--decider", "local"])
    assert args.func(args) == 2
    err = capsys.readouterr().err
    assert "FREEFALL_BRAIN_TOKEN" in err and "too-short-token" not in err


@pytest.mark.parametrize("host", ["0.0.0.0", "::", "192.168.1.5", "example.com", ""])
def test_serve_refuses_a_host_that_is_not_loopback(monkeypatch, capsys, host):
    with pytest.raises(ValueError):
        asyncio.run(server.serve(host, 0, Config(), token=TOKEN))
    monkeypatch.setattr("freefall.server.serve", lambda *a, **k: pytest.fail("must not start"))
    args = build_parser().parse_args(["serve", "--host", host, "--provider", "fake:demo", "--decider", "local"])
    assert args.func(args) == 2
    assert "--host must be one of" in capsys.readouterr().err


@pytest.mark.parametrize("host", ["127.0.0.1", "::1", "localhost"])
def test_loopback_hosts_are_allowed(host):
    assert auth.check_host(host) == host


def test_token_file_is_written_private_and_removed_on_shutdown(monkeypatch):
    seen = {}

    async def run():
        async with running_brain(monkeypatch) as (_uri, port, _hub):
            path = auth.token_path(port)
            seen["path"] = path
            assert path.read_text(encoding="utf-8") == TOKEN
            assert path.name == f"brain-{port}.token"
            assert not list(path.parent.glob("*.tmp"))  # written through a temp file, then replaced
            if sys.platform != "win32":
                assert path.stat().st_mode & 0o777 == 0o600
                assert path.parent.stat().st_mode & 0o777 == 0o700

    asyncio.run(run())
    assert not seen["path"].exists()


def test_shutdown_keeps_a_token_file_another_brain_rewrote(monkeypatch):
    async def run():
        async with running_brain(monkeypatch) as (_uri, port, _hub):
            auth.write_token(port, "n" * 40)  # a newer brain took the port's file over
            seen = port
        return seen

    port = asyncio.run(run())
    assert auth.token_path(port).read_text(encoding="utf-8") == "n" * 40


def test_token_path_per_platform(monkeypatch, tmp_path):
    monkeypatch.undo()  # the real token_dir, not the conftest temp folder
    monkeypatch.setattr(auth.sys, "platform", "win32")
    monkeypatch.setenv("LOCALAPPDATA", str(tmp_path / "Local"))
    assert auth.token_path(8765) == tmp_path / "Local" / "Freefall" / "brain-8765.token"
    monkeypatch.setattr(auth.sys, "platform", "darwin")
    expected = Path.home() / "Library" / "Application Support" / "Freefall" / "brain-8765.token"
    assert auth.token_path(8765) == expected
    monkeypatch.setattr(auth.sys, "platform", "linux")
    monkeypatch.setenv("XDG_RUNTIME_DIR", str(tmp_path / "run"))
    assert auth.token_path(9) == tmp_path / "run" / "freefall" / "brain-9.token"
    monkeypatch.delenv("XDG_RUNTIME_DIR")
    assert auth.token_path(9) == Path.home() / ".local" / "state" / "freefall" / "brain-9.token"


def test_the_token_never_reaches_a_log(monkeypatch, caplog):
    from freefall.redact import MARK
    from freefall.server import ws_logger

    caplog.set_level(logging.DEBUG)  # websockets logs every handshake header at debug
    ws_logger().setLevel(logging.DEBUG)

    async def run():
        async with running_brain(monkeypatch) as (uri, port, _hub):
            assert await _status(uri, {"Authorization": "Bearer " + "w" * 40}) == 401
            assert await _status(uri, auth.auth_headers(port)) == 101
            logging.getLogger("freefall.test").warning("echo %s", auth.read_token(port))

    try:
        asyncio.run(run())
    finally:
        ws_logger().setLevel(logging.NOTSET)
    text = caplog.text + "".join(str(r.__dict__) for r in caplog.records)
    assert TOKEN not in text
    assert MARK in text  # the echo above was scrubbed, not dropped
    assert os.environ.get(auth.TOKEN_ENV) is None
