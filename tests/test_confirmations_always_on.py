"""Confirmations cannot be turned off.

`confirmations = false` in a config file, `freefall run --no-confirm` and
session.create `confirmations: false` are accepted (old clients and scripts
send them) but do nothing: a risky line (a delete button, typed text with a
line break, a send shortcut, a pay or post target) still asks.
"""

from __future__ import annotations

import asyncio

import pytest

from brain_host import as_brain_host
from test_elements import payload
from test_gate_floor import FILES, el
from test_server import client, send, until

from freefall.cli import main
from freefall.commands import parse_line
from freefall.config import load_config
from freefall.decide.fake import FakeDecider
from freefall.elements import parse_table
from freefall.safety.gate import SafetyGate

CHAT = [el(1, "AXTextField", "Message", 2, 80, w=80), el(2, "AXButton", "Pay now", 2, 10), el(3, "AXButton", "Post", 40, 10)]


def gate_off(platform="macos"):
    return SafetyGate(FakeDecider({"risk": 0}), live=True, platform=platform, confirmations=False)


async def in_order(gate, lines, elements=None):
    return [await gate.check(parse_line(line, elements=elements)) for line in lines]


@pytest.mark.parametrize(
    "elements, lines",
    [
        (FILES, ["press #15"]),  # button "Delete selected"
        (CHAT, ['type #1 "see you soon\\n"']),  # a line break sends it
        (CHAT, ["press #2"]),  # button "Pay now"
        (CHAT, ["press #3"]),  # button "Post"
        (None, ["press cmd+return"]),  # a send shortcut
        (None, ["hold cmd", "press return"]),
        (None, ["press cmd+delete"]),
        (None, ["press cmd+q"]),
    ],
)
def test_gate_with_confirmations_off_still_asks(monkeypatch, elements, lines):
    as_brain_host(monkeypatch, "macos")
    table = parse_table(payload(*elements)) if elements else None
    gate = gate_off()
    assert gate.confirmations is True
    last = asyncio.run(in_order(gate, lines, table))[-1]
    # Asked, and nobody answered: a refusal, never "allow".
    assert last.action == "deny" and last.reason.endswith("(not confirmed)"), (lines, last)


def test_windows_send_shortcut_still_asks(monkeypatch):
    as_brain_host(monkeypatch, "windows")
    last = asyncio.run(in_order(gate_off("windows"), ["press ctrl+enter"]))[-1]
    assert last.action == "deny" and last.reason.startswith("sends:")


def test_dry_run_gate_reports_would_ask(monkeypatch):
    as_brain_host(monkeypatch, "macos")
    gate = SafetyGate(FakeDecider({"risk": 0}), live=False, platform="macos", confirmations=False)
    assert asyncio.run(gate.check(parse_line("press cmd+delete"))).action == "confirm"


def test_turning_it_off_on_a_gate_is_ignored(monkeypatch):
    as_brain_host(monkeypatch, "macos")
    gate = SafetyGate(FakeDecider({"risk": 0}), live=True, platform="macos")
    gate.confirmations = False
    assert gate.confirmations is True
    assert asyncio.run(gate.check(parse_line("press cmd+delete"))).action == "deny"


def test_config_cannot_turn_it_off(tmp_path):
    cfg = load_config(None, {"confirmations": False})
    assert cfg.confirmations is True
    path = tmp_path / "freefall.toml"
    path.write_text("confirmations = false\n", encoding="utf-8")
    assert load_config(path).confirmations is True


def test_no_confirm_flag_is_accepted_and_warns(monkeypatch, capsys):
    from freefall import cli
    from freefall.config import ConfigError

    def stop(_args):
        raise ConfigError("stop here")

    monkeypatch.setattr(cli, "_config_from_args", stop)
    assert main(["run", "--no-confirm", "--text", "delete the report"]) == 2
    err = capsys.readouterr().err
    assert "--no-confirm is ignored" in err and "cannot be turned off" in err


@pytest.mark.parametrize(
    "elements, line",
    [
        (FILES, "press #15"),
        (CHAT, 'type #1 "see you soon\\n"'),
        (CHAT, "press #2"),
        (CHAT, "press #3"),
        (None, "press cmd+return"),
    ],
)
def test_session_create_confirmations_false_still_asks(monkeypatch, elements, line):
    as_brain_host(monkeypatch, "macos")

    async def run():
        async with client("background", confirmations=False, target_app="FixtureApp", platform="macos") as (ws, s):
            assert s.confirmations is True
            if elements:
                await send(ws, "ax.elements", **payload(*elements))
                await asyncio.sleep(0.05)
            work = asyncio.create_task(s.call("act", lines=[line]))
            q = await until(ws, "confirm.request")
            await send(ws, "confirm.reply", confirm_id=q["confirm_id"], approved=False)
            result = await work
            assert "denied" in result[-1], result

    asyncio.run(run())
