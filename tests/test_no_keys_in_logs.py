"""No API key or brain token reaches a log line, a run log or doctor output.

A fake key is set in the environment; a provider call fails through a mock
transport (no network) with the key echoed in the URL and the body, and the
key must not show in what is logged, raised, written or printed.
"""

from __future__ import annotations

import asyncio
import json
import logging
from unittest.mock import AsyncMock

import httpx
import pytest

from freefall import cli
from freefall.config import Config
from freefall.redact import MARK, install_log_redaction, remember_secret

KEY = "sk-test-" + "Q9x7Lp2Vb8Nm4Kd6Rf3T"
GEMINI_KEY = "AIza" + "Sy" + "D3fakefakeKEY0123456789abcdEFGH"


@pytest.fixture
def keys(monkeypatch):
    monkeypatch.setenv("OPENAI_API_KEY", KEY)
    monkeypatch.setenv("GEMINI_API_KEY", GEMINI_KEY)
    install_log_redaction()


def _echoing_transport():
    """A server that fails and quotes the key back in its error."""

    def handle(request: httpx.Request) -> httpx.Response:
        body = {"error": {"message": f"Incorrect API key provided: {KEY}", "code": "invalid_api_key"}}
        return httpx.Response(401, json=body, request=request)

    return httpx.MockTransport(handle)


def test_a_failing_decider_call_never_logs_or_raises_the_key(monkeypatch, keys, caplog):
    from freefall.decide import openai_decisions
    from freefall.decide.base import Question

    # A base URL that carries the key too, as a misconfigured gateway would.
    base = f"https://decisions.invalid/v1?key={GEMINI_KEY}"
    monkeypatch.setattr(
        openai_decisions, "client", lambda base_url: httpx.AsyncClient(transport=_echoing_transport())
    )
    decider = openai_decisions.OpenAIDecisions(api_key=KEY, base_url=base)
    question = Question("risk", "score", "How risky is this?", levels=5)
    with pytest.raises(Exception) as error:
        asyncio.run(decider.decide([question], text="press cmd+delete", images=[]))
    assert KEY not in str(error.value) and GEMINI_KEY not in str(error.value)
    caplog.set_level(logging.DEBUG)
    logging.getLogger("freefall.brain").exception("decider failed: %s", error.value, exc_info=error.value)
    try:
        raise RuntimeError(f"wrapped: GET {base} Authorization: Bearer {KEY}") from error.value
    except RuntimeError:
        logging.getLogger("some.library").exception("request failed")
    text = caplog.text
    assert KEY not in text and GEMINI_KEY not in text
    assert MARK in text


def test_a_raw_httpx_error_in_a_traceback_is_scrubbed(keys, caplog):
    request = httpx.Request("GET", f"https://generativelanguage.invalid/v1beta/models?key={GEMINI_KEY}")
    response = httpx.Response(403, request=request)
    caplog.set_level(logging.WARNING)
    try:
        response.raise_for_status()
    except httpx.HTTPStatusError:
        logging.getLogger("websockets.server").error("connection handler failed", exc_info=True)
    assert GEMINI_KEY not in caplog.text and "key=" + MARK in caplog.text


def test_brain_token_is_scrubbed_from_logs(keys, caplog):
    token = "brain-" + "z" * 40
    remember_secret(token)
    caplog.set_level(logging.INFO)
    logging.getLogger("freefall.server.ws").info("header %s", token)
    logging.getLogger("other").warning("Authorization: Bearer %s", "q" * 40)
    assert token not in caplog.text and "q" * 40 not in caplog.text


def test_run_log_never_holds_a_key(keys, tmp_path):
    from freefall.telemetry import Telemetry

    from freefall.clock import SessionClock

    tele = Telemetry(tmp_path, SessionClock())
    tele.event("decision_error", error=f"HTTP 401 for https://x.invalid/v1?key={GEMINI_KEY}", nested={"k": [KEY]})
    tele.event("provider_error", detail=RuntimeError(f"Bearer {KEY}"))
    tele.close()
    text = tele.path.read_text(encoding="utf-8")
    assert KEY not in text and GEMINI_KEY not in text
    for line in text.splitlines():
        json.loads(line)  # still one JSON object per line


def test_doctor_ping_failure_prints_no_key(monkeypatch, capsys, keys):
    from freefall.providers import gemini

    cfg = Config(provider="gemini:selected", decider="local")
    monkeypatch.setattr(cli, "_config_from_args", lambda args: cfg)
    monkeypatch.setattr(cli, "_perm_checks", lambda: [])
    monkeypatch.setattr(cli, "_local_servers", AsyncMock(return_value=[]))
    monkeypatch.setattr(cli, "_port_open", lambda *args: True)
    monkeypatch.setattr(cli, "app_selection", lambda: (None, None))
    for check in ("pointer_check", "voice_check", "chatgpt_plan_check"):
        monkeypatch.setattr(cli, check, lambda cfg: ("ok", None))
    from freefall.capture import displays

    monkeypatch.setattr(displays, "list_displays", lambda: [])
    monkeypatch.setattr(displays, "cursor_position", lambda: (0, 0))

    async def stream(url, **kwargs):
        request = httpx.Request("POST", f"{url}?key={GEMINI_KEY}")
        raise httpx.HTTPStatusError(f"401 for {request.url} ({KEY})", request=request, response=httpx.Response(401))
        yield  # an async generator, like the real one

    monkeypatch.setattr(gemini, "sse_json", stream)
    cli.main(["doctor", "--ping"])
    captured = capsys.readouterr()
    out = captured.out + captured.err
    assert "FAIL" in out
    assert KEY not in out and GEMINI_KEY not in out


def test_doctor_prints_no_key(monkeypatch, capsys, keys):
    monkeypatch.setattr(cli, "_perm_checks", lambda: [])
    monkeypatch.setattr(cli, "_local_servers", AsyncMock(return_value=[]))
    monkeypatch.setattr(cli, "_port_open", lambda *args: False)
    monkeypatch.setattr(cli, "app_selection", lambda: (None, None))
    for check in ("pointer_check", "chatgpt_plan_check"):
        monkeypatch.setattr(cli, check, lambda cfg: ("ok", None))
    from freefall.capture import displays

    monkeypatch.setattr(displays, "list_displays", lambda: [])
    monkeypatch.setattr(displays, "cursor_position", lambda: (0, 0))
    cli.main(["doctor"])
    captured = capsys.readouterr()
    assert KEY not in captured.out + captured.err and GEMINI_KEY not in captured.out + captured.err


def test_a_secret_split_across_a_scan_boundary_is_still_scrubbed(keys):
    from freefall.redact import MAX_SCAN, redact_cached

    token = "bt" + "Q7xZp3Lm9Vr2Kd8Wn4Ty6Hs1Fg5Jc0Ab"  # bare, no key prefix: only the literal match catches it
    remember_secret(token)
    text = "x" * (MAX_SCAN - len(token) // 2) + token + " tail"
    out = redact_cached(text)
    assert token not in out
    assert token[: len(token) // 2] not in out[MAX_SCAN - 40 : MAX_SCAN + 40] or MARK in out
