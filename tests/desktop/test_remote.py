"""Desktop worker against an isolated TLS brain with synthetic devices."""

import asyncio
import json
import os
import shutil
import ssl
import subprocess

import pytest
from websockets.asyncio.server import serve
from websockets.exceptions import ConnectionClosed


@pytest.mark.skipif(
    not os.environ.get("FREEFALL_TEST_CLIENT") or not shutil.which("openssl"), reason="needs worker and OpenSSL"
)
@pytest.mark.parametrize("decision", ["untrusted", "decline", "allow"])
def test_remote_sharing(tmp_path, decision):
    key, cert = tmp_path / "key.pem", tmp_path / "cert.pem"
    subprocess.run(
        [
            "openssl",
            "req",
            "-x509",
            "-newkey",
            "rsa:2048",
            "-nodes",
            "-keyout",
            key,
            "-out",
            cert,
            "-days",
            "1",
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=IP:127.0.0.1",
            "-addext",
            "basicConstraints=critical,CA:FALSE",
        ],
        check=True,
        capture_output=True,
    )
    context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    context.load_cert_chain(cert, key)

    async def exercise():
        received = []
        frame = asyncio.Event()

        async def brain(ws):
            try:
                received.append(json.loads(await ws.recv()))
                await ws.send(
                    json.dumps(
                        {
                            "type": "session.created",
                            "session": "s",
                            "data": {
                                "session": "s",
                                "brain": "fixture",
                                "provider": "openai:gpt",
                                "decider": "fake",
                                "stt": "fake",
                                "voice_local": True,
                            },
                        }
                    )
                )
                async for msg in ws:
                    received.append(msg)
                    if isinstance(msg, bytes):
                        frame.set()
                        await ws.close()
                        return
            except ConnectionClosed:
                pass

        async with serve(brain, "127.0.0.1", 0, ssl=context) as server:
            url = f"wss://127.0.0.1:{server.sockets[0].getsockname()[1]}/v1/session"
            env = {"XDG_SESSION_TYPE": "wayland"}
            if decision != "untrusted":
                env["SSL_CERT_FILE"] = str(cert)
            proc = await asyncio.create_subprocess_exec(
                os.environ["FREEFALL_TEST_CLIENT"],
                "desktop",
                "--brain",
                url,
                "--fake",
                stdin=asyncio.subprocess.PIPE,
                stdout=asyncio.subprocess.PIPE,
                env=env,
            )

            def send(**data):
                proc.stdin.write(json.dumps(data).encode() + b"\n")

            async def event(kind):
                while True:
                    msg = json.loads(await proc.stdout.readline())
                    if msg["type"] == kind:
                        return msg
                    assert msg["type"] != "error", msg

            try:
                send(type="start", mode="dry-run")
                if decision == "untrusted":
                    assert "certificate" in (await event("error"))["message"].lower()
                    assert not received
                    return
                prompt = await event("consent")
                assert url in prompt["message"] and "openai" in prompt["message"].lower()
                assert received[0]["type"] == "session.create"
                assert "owner_proof" not in received[0]["data"]
                send(type="ptt", down=True)
                assert "Connecting" in (await event("error"))["message"]
                assert len(received) == 1
                send(type="consent", id=prompt["id"], allow=decision == "allow")
                if decision == "decline":
                    await proc.wait()
                    assert len(received) == 1
                else:
                    await frame.wait()
                    await event("reconnecting")
                    assert (await event("consent"))["id"] != prompt["id"]
            finally:
                if proc.returncode is None:
                    proc.kill()
                await proc.wait()

    asyncio.run(asyncio.wait_for(exercise(), 15))
