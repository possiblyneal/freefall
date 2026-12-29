"""End-to-end Linux voice and resident session smoke test, using only local fakes."""

import asyncio
import json
import sys
from unittest.mock import patch

from websockets.asyncio.server import serve

from freefall.config import Config
from freefall.live.base import LiveEvent
from freefall.live.fake import FakeLiveBackend
from freefall.providers.fake import FakeProvider
from freefall.server import Hub


async def check(binary):
    token = "fixture-owner-token-00000000000000"
    hub = Hub(Config(provider="fake", decider="fake", stt="fake:fixture", grounder=""), owner_token=token)
    backend = FakeLiveBackend(script=[])
    backend.full_duplex = True  # Exercise spoken stop, including late tool rejection.
    planner = FakeProvider(script='done "finished"\n')
    with (
        patch("freefall.live.make_backend", return_value=backend),
        patch("freefall.server.session.get_provider", return_value=planner),
    ):
        async with serve(hub.websocket, "127.0.0.1", 0) as server:
            url = f"ws://127.0.0.1:{server.sockets[0].getsockname()[1]}/v1/session"
            child = await asyncio.create_subprocess_exec(
                binary,
                "desktop",
                "--fake",
                "--brain",
                url,
                stdin=asyncio.subprocess.PIPE,
                stdout=asyncio.subprocess.PIPE,
                env={"FREEFALL_OWNER_TOKEN": token, "FREEFALL_OWNER_BRAIN": url},
            )

            async def send(kind, **data):
                child.stdin.write(json.dumps(dict(type=kind, **data)).encode() + b"\n")
                await child.stdin.drain()

            async def until(kind, **fields):
                async with asyncio.timeout(10):
                    while True:
                        line = await child.stdout.readline()
                        assert line, f"desktop exited while waiting for {kind}"
                        event = json.loads(line)
                        assert event["type"] != "error", event
                        data = event.get("data", event)
                        if event["type"] == kind and fields.items() <= data.items():
                            return data

            try:
                await send("start", mode="dry-run")
                prompt = await until("consent")
                await send("consent", id=prompt["id"], allow=True)
                await until("ready", verified=True)
                (session,) = hub.sessions
                await send("ptt", down=True)
                await until("microphone", on=True)
                async with asyncio.timeout(3):
                    while not session.audio:
                        await asyncio.sleep(0.01)
                await send("ptt", down=False)
                first = await until("task.updated", title="fixture", state="done")
                await send("text", text="second")
                second = await until("task.updated", title="second", state="done")
                await send("text", text="1. list first\n2. list second")
                third = await until("task.updated", title="list first", state="done")
                fourth = await until("task.updated", title="list second", state="done")
                assert len({task["task_id"] for task in (first, second, third, fourth)}) == 4
                await send("live", on=True)
                prompt = await until("consent", live=True)
                await send("consent", id=prompt["id"], allow=True)
                await until("live.state", on=True)
                async with asyncio.timeout(5):
                    while not (session.live.metrics.audio_s and backend.frames_sent):
                        await asyncio.sleep(0.01)
                await backend.q.put(LiveEvent("transcript_in", text="stop", final=True))
                await until("live.activity", interrupted=True)
                assert session.live.heard_stop
                await send("cancel")
                await until("microphone", on=False)
                await until("live.state", on=False)
                assert not session.live and not session.audio
                child.stdin.close()
                await until("stopped")
                assert await child.wait() == 0
            finally:
                if child.returncode is None:
                    child.kill()
                    await child.wait()
    assert not hub.sessions


if __name__ == "__main__":
    asyncio.run(check(sys.argv[1]))
