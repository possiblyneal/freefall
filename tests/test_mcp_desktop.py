"""Real owner handshake and MCP control socket, synthetic Linux client."""

import asyncio
import sys
from contextlib import asynccontextmanager
from pathlib import Path

import pytest
from websockets.asyncio.client import connect
from websockets.asyncio.server import serve

from brain_host import as_brain_host
from freefall import mcp, server
from freefall.config import Config
from test_server import ack, frame, send, until
from ws_test_server import APP_OWNER_TOKEN, owner_fields, socket_dir

pytestmark = pytest.mark.skipif(sys.platform != "linux", reason="Linux desktop")


@asynccontextmanager
async def desktop(url, seq=17, *, target=None, consent=True, mode="dry-run"):
    async with connect(url, proxy=None) as ws:
        await send(
            ws,
            "session.create",
            mode=mode,
            modes=["dry-run", "drive"] if mode == "drive" or not consent else ["dry-run"],
            platform="linux",
            drive_consent=consent,
            **({"target_app": target} if target else {}),
            **owner_fields(),
        )
        await until(ws, "session.created")
        await until(ws, "computer.label.updated", label="Listening")
        if seq is not None:
            await ws.send(frame(seq))
            await send(ws, "media.frame.meta", seq=seq, display=7)
        yield ws


@asynccontextmanager
async def running(monkeypatch):
    as_brain_host(monkeypatch, "linux")
    with socket_dir() as directory:
        path = Path(directory) / "control.sock"
        monkeypatch.setattr(mcp, "socket_path", lambda port: path if port == 8770 else pytest.fail("wrong session"))
        hub = server.Hub(Config(provider="fake", decider="fake"), owner_token=APP_OWNER_TOKEN)
        bridge = mcp.Bridge(require_app=True, port=8770)
        with pytest.raises(ValueError, match="connected"):
            await bridge.call("observe")
        async with await server._start_unix_control(hub, path), serve(hub.websocket, "127.0.0.1", 0) as listener:
            url = f"ws://127.0.0.1:{listener.sockets[0].getsockname()[1]}/v1/session"
            yield bridge, url
        assert bridge.local is None


def test_actions_require_a_current_observation_and_approval(monkeypatch):
    async def run():
        async with running(monkeypatch) as (bridge, url):
            async with desktop(url, mode="drive") as ws:
                await bridge.call("set_mode", mode="dry-run")
                seen = await bridge.call("observe")
                with pytest.raises(ValueError, match="Observe"):
                    await bridge.call("act", lines=["press tab"])
                assert seen["seq"] == 17 and seen["mode"] == "dry-run"
                with pytest.raises(ValueError, match="unavailable"):
                    await bridge.call("set_mode", mode="background")
                assert await bridge.call("set_mode", mode="drive") == {"mode": "drive"}
                with pytest.raises(ValueError, match="stale"):
                    await bridge.call("act", lines=["press tab"], observation=seen["observation"])
                snapshot = (await bridge.call("observe"))["observation"]
                action = asyncio.create_task(bridge.call("act", lines=["press tab"], observation=snapshot))
                cmd = (await until(ws, "computer.commands"))["cmds"][0]
                assert cmd["seq"] == 17 and cmd["line"] == "press tab"
                with pytest.raises(ValueError, match="busy"):
                    await bridge.call("set_mode", mode="dry-run")
                await ack(ws, cmd)
                await action
                with pytest.raises(ValueError, match="stale"):
                    await bridge.call("act", lines=["press tab"], observation=snapshot)
                snapshot = (await bridge.call("observe"))["observation"]
                danger = asyncio.create_task(bridge.call("act", lines=["press shift+delete"], observation=snapshot))
                q = await until(ws, "confirm.request")
                await send(ws, "confirm.reply", confirm_id=q["confirm_id"], approved=False)
                assert "denied" in (await danger)[0]
                snapshot = (await bridge.call("observe"))["observation"]
                pending = asyncio.create_task(bridge.call("act", lines=["press shift+delete"], observation=snapshot))
                await until(ws, "confirm.request")
                pending.cancel()
                with pytest.raises(asyncio.CancelledError):
                    await pending
                await until(ws, "computer.label.updated", label="Listening")
                snapshot = (await bridge.call("observe"))["observation"]
                await ws.send(frame(18, "blue"))
                await send(ws, "bad")
                await until(ws, "error")
                with pytest.raises(ValueError, match="stale"):
                    await bridge.call("act", lines=["press tab"], observation=snapshot)
                await send(ws, "client.state", frames_held="Sharing paused")
                await send(ws, "bad")
                await until(ws, "error")
                with pytest.raises(ValueError, match="Sharing paused"):
                    await bridge.call("observe")
                with pytest.raises(ValueError, match="fresh frame"):
                    await bridge.call("run_task", text="hello")

    asyncio.run(run())


def test_disconnect_and_reconnect_invalidate_observations_and_task_ids(monkeypatch):
    async def run():
        async with running(monkeypatch) as (bridge, url):
            async with desktop(url):
                seen = await bridge.call("observe")
            with pytest.raises(ValueError, match="connected"):
                await bridge.call("tasks")
            async with desktop(url, mode="drive") as ws:
                await bridge.call("set_mode", mode="dry-run")
                assert (await bridge.call("observe"))["seq"] == 17
                with pytest.raises(ValueError, match="stale"):
                    await bridge.call("act", lines=["press tab"], observation=seen["observation"])
                task = await bridge.call("run_task", text="hello")
                assert task["mode"] == "dry-run"
                await until(ws, "task.updated", state="active")
                assert (await bridge.call("observe"))["observation"] is None
                key = task["task_id"]
                assert (await bridge.call("task_status", id=key))["state"] == "active"
                assert (await bridge.call("stop"))["stopped"]
                await bridge.call("set_mode", mode="drive")
                done = await bridge.call("task_status", id=key)
                assert done["outcome"] == "stopped" and done["mode"] == "dry-run"
            async with desktop(url):
                with pytest.raises(ValueError, match="unknown task"):
                    await bridge.call("task_status", id=key)
            assert bridge.local is None

    asyncio.run(run())


def test_private_elements_follow_the_frame_and_table(monkeypatch):
    async def run():
        async with running(monkeypatch) as (bridge, url), desktop(url, target="Fixture") as ws:
            box = dict(x=1, y=2, w=20, h=10)
            rows = [
                dict(n=1, role="button", title="Apply", **box),
                dict(n=2, role="password", title="omitted", value="omitted", **box),
            ]

            async def table(name):
                await send(ws, "ax.elements", frame=[128, 96], frame_seq=17, table=name, elements=rows)
                await send(ws, "bad")
                await until(ws, "error")

            await table("a")
            result = await bridge.call("observe")
            assert "Apply" in str(result["elements"]) and "omitted" not in str(result)
            rows[0]["title"] = "Close"
            await table("b")
            with pytest.raises(ValueError, match="stale"):
                await bridge.call("act", lines=["press #1"], observation=result["observation"])
            await ws.send(frame(18))
            await send(ws, "bad")
            await until(ws, "error")
            assert (await bridge.call("observe"))["elements"] == []

    asyncio.run(run())


@pytest.mark.parametrize("http", [None, "127.0.0.1:8766"])
def test_cli_selects_app_for_both_transports(monkeypatch, http):
    from freefall import cli

    seen = []

    class Stub:
        def run(self):
            pass

        async def run_streamable_http_async(self):
            pass

    def build(bridge, *args, **kwargs):
        seen.append((bridge.require_app, bridge.port))
        return Stub()

    monkeypatch.setattr(mcp, "build", build)
    cli.main(["mcp", "--brain-port", "8770", *(["--http", http] if http else [])])
    assert seen == [(True, 8770)]


def test_app_only_requires_a_shared_frame_and_consent(monkeypatch):
    async def run():
        async with running(monkeypatch) as (bridge, url):
            with pytest.raises(ValueError, match="connected"):
                await bridge.call("tasks")
            async with desktop(url, seq=None, consent=False):
                with pytest.raises(ValueError, match="fresh frame"):
                    await bridge.call("run_task", text="hello")
                with pytest.raises(ValueError, match="consent"):
                    await bridge.call("set_mode", mode="drive")
                monkeypatch.setattr(mcp, "read_control_token", lambda path: "unrelated-fixture")
                with pytest.raises(ValueError, match="connected"):
                    await bridge.call("tasks")
                assert bridge.local is None

    asyncio.run(run())


def test_new_frame_during_approval_withdraws_the_old_action(monkeypatch):
    async def run():
        async with running(monkeypatch) as (bridge, url), desktop(url, mode="drive") as ws:
            await bridge.call("set_mode", mode="drive")
            snapshot = (await bridge.call("observe"))["observation"]
            pending = asyncio.create_task(bridge.call("act", lines=["press shift+delete"], observation=snapshot))
            question = await until(ws, "confirm.request")
            await ws.send(frame(18, "blue"))
            await send(ws, "confirm.reply", confirm_id=question["confirm_id"], approved=True)
            async with asyncio.timeout(3):
                assert "stale" in (await pending)[0]

    asyncio.run(run())


def test_unchanged_heartbeat_keeps_approval_and_other_actions_expire_observations(monkeypatch):
    async def run():
        async with running(monkeypatch) as (bridge, url), desktop(url, mode="drive") as ws:
            snapshot = (await bridge.call("observe"))["observation"]
            pending = asyncio.create_task(bridge.call("act", lines=["press shift+delete"], observation=snapshot))
            question = await until(ws, "confirm.request")
            await ws.send(frame(18))
            await send(ws, "media.frame.meta", seq=18, display=7)
            await send(ws, "confirm.reply", confirm_id=question["confirm_id"], approved=True)
            await ack(ws, (await until(ws, "computer.commands"))["cmds"][0])
            await pending
            snapshot = (await bridge.call("observe"))["observation"]
            monkeypatch.setenv("FREEFALL_PORT", "8770")
            legacy = asyncio.create_task(mcp.Bridge().call("act", lines=["press tab"]))
            await ack(ws, (await until(ws, "computer.commands"))["cmds"][0])
            await legacy
            with pytest.raises(ValueError, match="stale"):
                await bridge.call("act", lines=["press down"], observation=snapshot)
            await bridge.call("set_mode", mode="dry-run")
            seen = await bridge.call("observe")
            async with asyncio.timeout(3):
                assert (
                    "simulated" in (await bridge.call("act", lines=["press tab"], observation=seen["observation"]))[0]
                )
            await bridge.call("stop")
            await ws.send(frame(19))
            await send(ws, "media.frame.meta", seq=19, display=7)
            await send(ws, "bad")
            await until(ws, "error")
            assert (await bridge.call("run_task", text="hello"))["mode"] == "dry-run"

    asyncio.run(run())


def test_desktop_insert_retires_the_previous_observation(monkeypatch):
    async def run():
        async with running(monkeypatch) as (bridge, url), desktop(url, mode="drive") as ws:
            seen = await bridge.call("observe")
            await send(ws, "answer.insert", text="fixture")
            await ack(ws, (await until(ws, "computer.commands"))["cmds"][0])
            await until(ws, "computer.label.updated", label="Listening")
            async with asyncio.timeout(3):
                with pytest.raises(ValueError, match="stale"):
                    await bridge.call("act", lines=["press tab"], observation=seen["observation"])

    asyncio.run(run())


def test_switched_dry_run_simulates_private_controls(monkeypatch):
    async def run():
        async with running(monkeypatch) as (bridge, url), desktop(url, mode="drive", target="Fixture") as ws:
            await bridge.call("set_mode", mode="dry-run")
            rows = [dict(n=1, role="button", title="Apply", x=1, y=2, w=20, h=10)]
            await send(ws, "ax.elements", frame=[128, 96], frame_seq=17, table="a", elements=rows)
            await send(ws, "bad")
            await until(ws, "error")
            seen = await bridge.call("observe")
            assert "Apply" in str(seen["elements"])
            async with asyncio.timeout(3):
                result = await bridge.call("act", lines=["press #1"], observation=seen["observation"])
                assert "simulated" in result[0] and "(ok)" in result[0]

    asyncio.run(run())


@pytest.mark.parametrize(
    "change",
    [
        {"frontmost_app": "Other"},
        {"ax_focus": {"role": "field", "title": "Address"}},
        {"focus_changed": True},
        {"focus_role": "button"},
    ],
)
def test_reported_target_change_expires_observation_even_after_return(monkeypatch, change):
    async def run():
        async with running(monkeypatch) as (bridge, url), desktop(url, mode="drive") as ws:
            original = dict(frontmost_app="Fixture", ax_focus={"role": "field", "title": "Name"})

            async def report(state):
                await send(ws, "client.state", **state)
                await send(ws, "bad")
                await until(ws, "error")

            await report(original)
            seen = await bridge.call("observe")
            await report(original)
            assert (await bridge.call("observe"))["observation"] == seen["observation"]
            await report(original | change)
            await report(original)
            async with asyncio.timeout(3):
                with pytest.raises(ValueError, match="stale"):
                    await bridge.call("act", lines=["press tab"], observation=seen["observation"])

    asyncio.run(run())


def test_batch_can_continue_after_same_field_acknowledgement(monkeypatch):
    async def run():
        async with running(monkeypatch) as (bridge, url), desktop(url, mode="drive", target="Fixture") as ws:
            focus = dict(role="field", title="Name")
            await send(ws, "client.state", ax_focus=focus)
            await send(ws, "bad")
            await until(ws, "error")
            seen = await bridge.call("observe")
            async with asyncio.timeout(3):
                action = asyncio.create_task(
                    bridge.call("act", lines=["press a", "press b"], observation=seen["observation"])
                )
                cmd = (await until(ws, "computer.commands"))["cmds"][0]
                await ack(ws, cmd)
                await send(ws, "client.state", ax_focus=dict(focus, after_cmd=cmd["cmd_id"]))
                await ack(ws, (await until(ws, "computer.commands"))["cmds"][0])
                assert await action == ["press a (ok)", "press b (ok)"]

    asyncio.run(run())
