"""Probe only loopback fixtures. No session or screen data is needed."""

import asyncio
import socket

from websockets.asyncio.server import serve

from freefall import cli
from freefall.config import Config
from freefall.server import Hub


def test_doctor_identifies_the_brain_without_creating_a_session():
    async def check():
        hub = Hub(Config())
        async with serve(hub.websocket, "127.0.0.1", 0) as server:
            port = server.sockets[0].getsockname()[1]
            assert await cli.brain_status("127.0.0.1", port) == "running"
            assert not hub.sessions

    asyncio.run(check())


def test_doctor_distinguishes_unrelated_stalled_and_closed_ports():
    async def check():
        async def unrelated(reader, writer):
            writer.write(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            await writer.drain()
            writer.close()

        async with await asyncio.start_server(unrelated, "127.0.0.1", 0) as server:
            port = server.sockets[0].getsockname()[1]
            assert "unrecognized" in await cli.brain_status("127.0.0.1", port)
        with socket.socket() as stalled:
            stalled.bind(("127.0.0.1", 0))
            port = stalled.getsockname()[1]
            stalled.listen()
            async with asyncio.timeout(3):
                assert "timed out" in await cli.brain_status("127.0.0.1", port)
        assert await cli.brain_status("127.0.0.1", port) == "not running"

    asyncio.run(check())
