"""Synthetic PCM exercises the Whisper window limit without loading weights."""

import asyncio

import pytest

from freefall.audio import local_speech
from freefall.audio.stt import make_stt
from freefall.config import Config


@pytest.mark.parametrize("spec", ["whisper:small", "whisper:turbo"])
def test_whisper_keeps_the_final_instruction(monkeypatch, spec):
    rate = 24000
    first = b"\xff\x07" * (rate * 25)
    last = b"\xff\x10" * (rate * 8)
    recording = first + bytes(rate * 4) + last
    seen = []

    class Decoder:
        def transcribe(self, pcm, sample_rate, hint):
            assert hint == "es" and sample_rate == rate
            assert len(pcm) <= 30 * rate * 2
            seen.append(pcm)
            return "draft" if pcm.startswith(first) else "do not send"

    decoder = Decoder()
    decoder.spec = spec
    monkeypatch.setattr(local_speech, "_model", decoder)
    engine = make_stt(spec, Config(stt_language="es"))
    assert asyncio.run(engine.transcribe(recording, rate)) == "draft do not send"
    assert b"".join(seen) == recording


@pytest.mark.parametrize("cancel", [True, False])
def test_no_partial_command_after_failure_or_stop(monkeypatch, cancel):
    import threading

    release = threading.Event()
    second = threading.Event()

    class Decoder:
        spec = "whisper:small"
        calls = 0

        def transcribe(self, pcm, rate, hint):
            self.calls += 1
            if self.calls == 1:
                return "send"
            second.set()
            assert release.wait(5)
            raise local_speech.LocalSpeechError("model failed")

    decoder = Decoder()
    monkeypatch.setattr(local_speech, "_model", decoder)

    async def run():
        engine = make_stt(decoder.spec, Config())
        task = asyncio.create_task(engine.transcribe(b"\x00\x08" * 80000, 1000))
        try:
            assert await asyncio.to_thread(second.wait, 3)
            if cancel:
                task.cancel()
        finally:
            release.set()
        with pytest.raises(asyncio.CancelledError if cancel else local_speech.LocalSpeechError):
            await task
        assert decoder.calls == 2

    asyncio.run(run())
