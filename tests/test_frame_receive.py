"""An identical screen heartbeat is a fresh observation of the same pixels."""

import asyncio
import json
import struct
from io import BytesIO
from unittest.mock import patch

import pytest
from PIL import Image

from freefall.capture import encode_jpeg
from freefall.config import Config
from freefall.privacy import FrameGuard
from freefall.server.session import HEADER, Session


@pytest.fixture
def session():
    s = Session(Config(log_sessions=False))
    try:
        yield s
    finally:
        s.tasks.close()


def packet(seq, jpeg):
    return HEADER.pack(1, seq / 4, seq) + jpeg


def test_heartbeat_reuses_only_the_jpeg(session):
    jpeg = encode_jpeg(Image.new("RGB", (160, 90), "blue"))
    with (
        patch.object(session.clock, "now", side_effect=[10.0, 11.0]),
        patch.object(Image, "open", wraps=Image.open) as decode,
    ):
        session.media(packet(1, jpeg))
        session.media(packet(2, jpeg))
    assert decode.call_count == 1

    meta = {"seq": 2, "display": 3, "changed_rect": []}
    asyncio.run(session.receive(json.dumps({"type": "media.frame.meta", "data": meta})))
    first, latest = session.ring.latest(2)
    assert (first.seq, first.t, first.changed) == (1, 10.0, True)
    assert (latest.seq, latest.t, latest.changed) == (2, 11.0, False)
    assert (latest.width, latest.height) == (160, 90)
    assert latest.jpeg is first.jpeg and latest.jpeg == jpeg
    assert first.meta == {"client_ts": 0.25, "display": 0}
    assert latest.meta == {"client_ts": 0.5, "display": 3, "changed_rect": [], "meta_received": True}
    assert (session.ring.changes, session.ring.last_changed_t) == (1, 10.0)


def test_only_consecutive_exact_matches_reuse_validation(session):
    jpeg = encode_jpeg(Image.new("RGB", (32, 32)))
    # A different JPEG comment can leave both the length and pixels unchanged.
    a = jpeg[:2] + b"\xff\xfe\x00\x03a" + jpeg[2:]
    b = jpeg[:2] + b"\xff\xfe\x00\x03b" + jpeg[2:]
    with patch.object(Image, "open", wraps=Image.open) as decode:
        for seq, data in enumerate((a, a, b, a), 1):
            session.media(packet(seq, data))
    assert decode.call_count == 3
    assert [f.changed for f in session.ring.latest(4)] == [True, False, True, True]
    with pytest.raises(OSError):
        session.media(packet(5, a[:-5]))
    assert session.ring.seq == 4


def test_heartbeat_still_checks_header_and_current_privacy_mask(session):
    jpeg = encode_jpeg(Image.new("RGB", (80, 60), "white"))
    session.media(packet(1, jpeg))
    with pytest.raises(ValueError, match="sequence"):
        session.media(packet(1, jpeg))
    with pytest.raises(ValueError, match="timestamp"):
        session.media(HEADER.pack(1, float("nan"), 2) + jpeg)

    session.frame_guard = FrameGuard([[0, 0, 10, 10]])
    session.media(packet(2, jpeg))
    assert session.frame_guard.tripped and session.frame_guard.blocked == 1
    assert session.ring.seq == 1


def test_dropped_jpeg_is_not_reused(session):
    jpeg = encode_jpeg(Image.new("RGB", (80, 60)))
    # The guard has not learned this window size yet.
    session.frame_guard = FrameGuard([])
    session.media(packet(1, jpeg))
    assert session.frame_guard.held == 1 and session.ring.newest() is None
    session.frame_guard = None
    with patch.object(Image, "open", wraps=Image.open) as decode:
        session.media(packet(2, jpeg))
    assert decode.call_count == 1
    assert session.ring.newest().changed


def delta(seq, rect, jpeg):
    return HEADER.pack(4, seq / 4, seq) + struct.pack(">4I", *rect) + jpeg


def test_a_screen_delta_is_pasted_into_the_last_whole_frame(session):
    session.capabilities.add("screen.delta")
    whole = encode_jpeg(Image.new("RGB", (64, 48), "white"))
    region = encode_jpeg(Image.new("RGB", (16, 16), "red"))
    session.media(packet(1, whole))
    session.media(delta(2, (20, 10, 16, 16), region))
    frame = session.ring.newest()
    assert (frame.seq, frame.width, frame.height) == (2, 64, 48)
    assert frame.changed
    with Image.open(BytesIO(frame.jpeg)) as im:
        im = im.convert("RGB")
        r, g, b = im.getpixel((25, 15))
        assert r > 200 and g < 60 and b < 60
        r, g, b = im.getpixel((2, 2))
        assert min(r, g, b) > 200


def test_a_delta_without_a_whole_frame_or_outside_it_is_refused(session):
    session.capabilities.add("screen.delta")
    region = encode_jpeg(Image.new("RGB", (8, 8), "red"))
    with pytest.raises(ValueError, match="without a whole frame"):
        session.media(delta(1, (0, 0, 8, 8), region))
    whole = encode_jpeg(Image.new("RGB", (32, 24), "white"))
    session.media(packet(1, whole))
    with pytest.raises(ValueError, match="outside the frame"):
        session.media(delta(2, (30, 0, 8, 8), region))
    with pytest.raises(ValueError, match="screen delta size"):
        session.media(delta(2, (0, 0, 4, 4), region))
    with pytest.raises(ValueError, match="short screen delta"):
        session.media(HEADER.pack(4, 0.5, 2) + struct.pack(">4I", 0, 0, 8, 8))
    assert session.ring.seq == 1


def frame_meta(seq, rect):
    meta = {"seq": seq, "display": 1, "changed_rect": rect}
    return json.dumps({"type": "media.frame.meta", "data": meta})


def test_a_heartbeat_after_a_delta_preserves_the_observation(session):
    session.capabilities.add("screen.delta")
    canvas = Image.new("RGB", (64, 48), "white")
    region = Image.new("RGB", (13, 13), "blue")
    for x in range(0, 13, 2):
        region.putpixel((x, 5), (255, 0, 0))
    session.media(packet(1, encode_jpeg(canvas)))
    session.media(delta(2, (0, 0, 13, 13), encode_jpeg(region)))
    asyncio.run(session.receive(frame_meta(2, [0, 0, 13, 13])))
    previous = session.ring.newest()
    token = session.observation(previous)
    canvas.paste(region, (0, 0))
    session.media(packet(3, encode_jpeg(canvas)))
    assert previous.jpeg != session.ring.newest().jpeg
    asyncio.run(session.receive(frame_meta(3, [])))
    assert not session.ring.newest().changed
    assert (session.ring.changes, session.ring.last_changed_t) == (2, previous.t)
    assert session.observation(session.ring.newest()) == token

    session.media(packet(4, encode_jpeg(Image.new("RGB", (64, 48), "red"))))
    asyncio.run(session.receive(frame_meta(4, [0, 0, 64, 48])))
    assert session.ring.changes == 3
    assert session.observation(session.ring.newest()) != token


def test_missing_or_late_metadata_cannot_hide_a_change(session):
    session.capabilities.add("screen.delta")
    session.media(packet(1, encode_jpeg(Image.new("RGB", (32, 24), "white"))))

    async def run():
        await session.receive(packet(2, encode_jpeg(Image.new("RGB", (32, 24), "blue"))))
        async with asyncio.timeout(1):
            while session.ring.changes < 2:
                await asyncio.sleep(0.01)
        await session.receive(frame_meta(2, []))
        assert session.ring.newest().changed
        assert session.ring.changes == 2

    asyncio.run(run())


def test_unnegotiated_screen_deltas_are_refused(session):
    whole = encode_jpeg(Image.new("RGB", (32, 24), "white"))
    session.media(packet(1, whole))
    assert session._last_screen is None
    with pytest.raises(ValueError, match="not negotiated"):
        session.media(delta(2, (0, 0, 32, 24), whole))


def test_rejected_pixels_never_seed_a_delta(session):
    session.capabilities.add("screen.delta")
    whole = encode_jpeg(Image.new("RGB", (32, 24), "white"))
    region = encode_jpeg(Image.new("RGB", (8, 8), "red"))
    session.media(packet(1, whole))

    class Reject:
        tripped = unknown = False

        def __call__(self, jpeg):
            return False

    session.frame_guard = Reject()
    session.media(delta(2, (0, 0, 8, 8), region))
    assert session.ring.seq == 1
    session.frame_guard = None
    with pytest.raises(ValueError, match="without a whole frame"):
        session.media(delta(3, (0, 0, 8, 8), region))
    session.media(packet(4, whole))
    session.media(delta(5, (0, 0, 8, 8), region))
    assert session.ring.seq == 5


def test_delta_chain_restarts_after_a_hold_or_gap(session):
    session.capabilities.add("screen.delta")
    whole = encode_jpeg(Image.new("RGB", (32, 24), "white"))
    crop = encode_jpeg(Image.new("RGB", (8, 8), "red"))
    session.media(packet(1, whole))
    session.note_frames_held(None)
    session.media(delta(2, (0, 0, 8, 8), crop))
    session.note_frames_held("paused")
    session.note_frames_held(None)
    with pytest.raises(ValueError, match="without a whole frame"):
        session.media(delta(3, (0, 0, 8, 8), crop))
    session.media(packet(4, whole))
    with pytest.raises(ValueError, match="missing its previous frame"):
        session.media(delta(6, (0, 0, 8, 8), crop))
    session.media(packet(7, whole))
    session.media(delta(8, (0, 0, 8, 8), crop))
    assert session.ring.seq == 8


@pytest.mark.parametrize("crop", [True, False])
def test_lossy_encoding_cannot_hide_a_reported_change(session, crop):
    session.capabilities.add("screen.delta")
    canvas = Image.new("RGB", (64, 48), "white")
    session.media(packet(1, encode_jpeg(canvas)))
    asyncio.run(session.receive(frame_meta(1, [0, 0, 64, 48])))
    token = session.observation(session.ring.newest())
    # A small difference can vanish when the whole screen is JPEG encoded.
    pixel = Image.new("RGB", (1, 1), (245, 255, 255))
    canvas.paste(pixel, (3, 3))
    area = [3, 3, 1, 1] if crop else [0, 0, 64, 48]
    session.media(delta(2, area, encode_jpeg(pixel)) if crop else packet(2, encode_jpeg(canvas)))
    asyncio.run(session.receive(frame_meta(2, area)))
    before, after = session.ring.latest(2)
    assert before.jpeg == after.jpeg
    assert after.changed and session.ring.changes == 2
    assert session.observation(after) != token
