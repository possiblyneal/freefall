"""Public #3394: in Background mode the app behind the window in front can
change without a pixel changing. A click whose effect shows only in the
client's element table, read for a frame captured after the click, is not
refused as "did not take effect": step_done judges the done, and its question
carries that table. A table change alone is never a success: without
verification, without a post-action frame, with a table read before that
frame or an unchanged table, the no-change refusal stands.

Fake planner and decider, dry-run backend: no model, screen or input.
"""

import asyncio

import pytest

from freefall.act.executor import ExecResult
from freefall.decide.fake import FakeDecider
from freefall.elements import ElementStore
from freefall.types import Frame
from brain_host import as_brain_host
from test_brain import DISPLAY, _live
from test_elements import RESULT, table

SIZE = (1280, 831)
REFUSED = "did not take effect"
# The label the click lands on (746, 519), and a clock elsewhere in the window.
LABEL = dict(RESULT, x=700, y=500, w=100, h=40)
CLOCK = dict(n=5, role="AXStaticText", value="10:41", id="clock", x=4, y=34, w=80, h=14)


def run(
    *,
    p=0.9,
    captured=1.6,
    push_frame=True,
    new_table="changed",
    verify_done=True,
    linux=False,
    read_t=None,
    verified=False,
    writes=None,
    follow_up=None,
):
    """A click, then done in the same turn. After the click the client sends a
    frame with the same pixels (captured on the client clock; the click was
    posted at 1.5) and an element table: `changed` (the result label now says
    "3 results"), `unchanged` (an `unchanged` update for the same table),
    `stale` (new contents, but read for a frame before the post-action one)
    or None (no table update), or `elsewhere` (only an unrelated control in
    the window changed: not tied to the click, as reviewed).
    The label the click lands on is what changes in the other cases."""
    decider = FakeDecider({"risk": 0, "step_done": p})
    line = 'type #4 "result"' if verified else "press #4" if linux else "click 746 519"
    brain, planner, _, _ = _live(
        [line + "\n", follow_up + '\ndone "opened"\n']
        if follow_up
        else [f'{line}\ndone "opened"\n', 'done "already open"\n'],
        decider=decider,
        early_done_threshold=None,
        background=True,
        platform="linux" if linux else None,
        verify_done=verify_done,
    )
    brain.elements = ElementStore()
    # AT-SPI buttons expose a name as their title, without a text value.
    label = dict(LABEL, role="button", id=None, title="Search", value=None) if linux else LABEL
    if verified:
        label.update(role="field", value="old")
    if new_table == "updated":
        label.update(title="Name")
    if new_table == "billing":
        label.update(title=None, label="Shipping city")
    changed = dict(label, title="3 results") if linux else dict(label, value="3 results")
    other = dict(CLOCK, role="button", id=None, title="Inbox", value=None) if linux else CLOCK
    elsewhere = dict(other, title="New mail") if linux else dict(other, value="10:42")
    brain.elements.put(table(label, other, seq=1, size=SIZE))
    original = brain.executor.execute

    async def execute(cmd, frame):
        res = ExecResult(cmd) if cmd.verb in ("el_press", "el_type") else await original(cmd, frame)
        if cmd.verb in ("click", "el_press", "el_type"):
            if verified:
                if writes is not None:
                    writes.append(cmd.args["text"])
                res.via = "ax-insert" if new_table == "updated" else "ax-value"
                res.observed = {"verified": True}
            t = brain.clock.now()
            seq = brain.ring.seq
            if push_frame:
                meta = {"captured": captured}
                brain.ring.push(Frame(frame.jpeg, *SIZE, t, display=DISPLAY, changed=False, meta=meta))
            after = brain.ring.seq
            if new_table == "changed":
                updated = table(changed, other, table="t2", seq=after, size=SIZE)
                updated.read_t = read_t
                brain.elements.put(updated)
            elif new_table == "elsewhere":
                brain.elements.put(table(label, elsewhere, table="t2", seq=after, size=SIZE))
            elif new_table in ("renumbered", "updated", "rounded", "billing", "another"):
                field = dict(label, n=6)
                if new_table == "updated":
                    field.update(n=4, value="oldresult")
                if new_table == "rounded":
                    field.update(x=701, y=499, w=99, h=41)
                if new_table == "billing":
                    field.update(label="Billing city")
                if new_table == "another":
                    field.update(x=900)
                brain.elements.put(table(field, other, table="t2", seq=after, size=SIZE))
            elif new_table == "stale":
                brain.elements.put(table(changed, other, table="t2", seq=seq, size=SIZE))
            elif new_table == "unchanged":
                brain.elements.receive(dict(table="t1", frame_seq=after, frame=list(SIZE), unchanged=True))
            res.posted_client_t, res.posted_t = 1.5, t + 0.05
        return res

    brain.executor.execute = execute
    task = "Append result to Name then open Inbox" if new_table == "updated" else "open search results"
    result = asyncio.run(brain.run(task))
    second = planner.calls[1]["messages"][-1].content if len(planner.calls) > 1 else ""
    judged = [c["text"] for c in decider.calls if "step_done" in c["questions"]]
    return result, planner, second, judged


def test_a_click_shown_only_in_a_new_table_is_judged_not_refused():
    result, planner, second, judged = run()
    assert result.status == "done" and result.verified_p == 0.9
    assert len(planner.calls) == 1 and REFUSED not in second
    # The verifier was asked with the new table it judged by.
    assert judged and "3 results" in judged[-1]


def test_a_new_table_alone_is_no_success_when_the_verifier_says_not_done():
    result, planner, second, judged = run(p=0.1)
    assert result.status != "done"
    assert judged and "3 results" in judged[0]
    assert "Verifier thinks the task is not done yet" in second


def test_an_unchanged_table_keeps_the_refusal():
    result, planner, second, judged = run(new_table="unchanged")
    assert len(planner.calls) == 2 and REFUSED in second
    assert not judged  # the refused done was never put to the verifier


def test_no_table_update_keeps_the_refusal():
    result, planner, second, judged = run(new_table=None)
    assert len(planner.calls) == 2 and REFUSED in second and not judged


def test_a_table_read_before_the_post_action_frame_keeps_the_refusal():
    result, planner, second, judged = run(new_table="stale")
    assert len(planner.calls) == 2 and REFUSED in second and not judged


def test_a_frame_captured_before_the_click_backs_nothing():
    # Never judged; with no frame after the click, no new plan either (#2840).
    result, planner, second, judged = run(captured=1.4)
    assert len(planner.calls) == 1 and result.status == "unverified" and not judged


def test_no_post_action_frame_backs_nothing():
    """A done with no frame after the click: the table cannot be tied to the
    click's effect, so the done is refused as before."""
    result, planner, second, judged = run(push_frame=False)
    assert len(planner.calls) == 2 and REFUSED in second and not judged


def test_without_verification_a_new_table_never_passes_a_done():
    result, planner, second, judged = run(verify_done=False)
    assert len(planner.calls) == 2 and REFUSED in second and not judged


def test_a_table_change_elsewhere_than_the_click_keeps_the_refusal():
    """As reviewed: a clock, a list refreshing or a notification in
    the same table is not the click's effect. The done is refused as on main
    and never put to the verifier."""
    result, planner, second, judged = run(new_table="elsewhere")
    assert len(planner.calls) == 2 and REFUSED in second and not judged


def test_linux_background_press_requires_a_fresh_change_on_the_target(monkeypatch):
    as_brain_host(monkeypatch, "linux")
    result, planner, _, judged = run(linux=True)
    assert result.status == "done" and len(planner.calls) == 1
    assert judged and "3 results" in judged[-1]
    for update in ("stale", "elsewhere"):
        result, _, second, judged = run(linux=True, new_table=update)
        assert result.status != "done" and REFUSED in second and not judged


def test_linux_background_press_needs_a_post_action_frame_even_with_a_fresh_read(monkeypatch):
    as_brain_host(monkeypatch, "linux")
    # Even a fresh table cannot make pre-action pixels evidence that the
    # click worked. Do not judge those pixels or repeat the action.
    for read_t in (None, 1.4, 1.5, 1.8):
        result, planner, _, judged = run(linux=True, captured=1.2, read_t=read_t)
        assert result.status == "unverified" and not judged
        assert "no screen captured after" in result.error
        assert len(planner.calls) == 1


def test_verified_linux_write_never_prompts_for_another_copy(monkeypatch):
    as_brain_host(monkeypatch, "linux")
    _, _, second, judged = run(linux=True, verified=True, new_table="unchanged")
    assert "then type again" not in second and REFUSED not in second
    assert judged


def test_verified_linux_edit_does_not_prove_the_task_complete(monkeypatch):
    as_brain_host(monkeypatch, "linux")
    for update in ("updated", "unchanged", "elsewhere"):
        for verify in (True, False):
            result, _, _, _ = run(linux=True, verified=True, new_table=update, verify_done=verify, p=0.5)
            assert result.status == "unverified", update
        result, _, _, _ = run(linux=True, verified=True, new_table=update, p=0.9)
        assert result.status == "done", update


def test_verified_linux_edit_is_not_dispatched_twice_on_the_same_observation(monkeypatch):
    as_brain_host(monkeypatch, "linux")
    for text, line in (("result", 'type #4 "result"'), ("result", "type #4 'result'"), ("other", 'type #4 "other"')):
        writes = []
        run(linux=True, verified=True, new_table="unchanged", writes=writes, follow_up=line)
        assert writes == (["result"] if text == "result" else ["result", "other"])


@pytest.mark.parametrize(
    "update,number,count",
    [
        ("elsewhere", 4, 1),
        ("renumbered", 6, 1),
        ("updated", 4, 1),
        ("rounded", 6, 1),
        ("another", 6, 2),
        ("billing", 6, 2),
    ],
)
def test_verified_linux_edit_survives_unrelated_refresh_and_field_renumbering(monkeypatch, update, number, count):
    as_brain_host(monkeypatch, "linux")
    writes = []
    run(linux=True, verified=True, new_table=update, writes=writes, follow_up=f'type #{number} "result"')
    assert writes == ["result"] * count


@pytest.mark.parametrize(("count", "split"), [(1, 0), (1, 1), (2, 0), (2, 2), (3, 0), (3, 1), (3, 2), (3, 3)])
def test_linux_local_binding_only_prepares_a_replacement(monkeypatch, count, split):
    as_brain_host(monkeypatch, "linux")
    replace = count == 3
    lines = ["focus #4\n", "press ctrl+a\n", 'type #4 "result"\n'][:count] + ['done "Finished"\n']
    turns = ["".join(lines[:split]), "".join(lines[split:])] if split else ["".join(lines)]
    brain, _, _, _ = _live(
        turns,
        decider=FakeDecider({"risk": 0, "step_done": 0.9}),
        background=True,
        platform="linux",
        early_done_threshold=0.8 if split else None,
        verify_done=bool(split),
        max_turns=2,
    )
    brain.elements = ElementStore()
    label = dict(LABEL, role="field", id=None, title="Search", value="old")
    brain.elements.put(table(label, seq=1, size=SIZE))
    issued = []
    original = brain.executor.execute

    async def execute(cmd, frame):
        if cmd.verb == "done":
            return await original(cmd, frame)
        res = ExecResult(cmd)
        res.via = {"el_focus": "ax-bind", "press": "ax-bind-all", "el_type": "ax-value"}[cmd.verb]
        issued.append(res.via)
        res.observed = {"via": res.via, "verified": cmd.verb == "el_type"}
        t = brain.clock.now()
        captured = 1.6 if cmd.verb == "el_type" else 1.4
        brain.ring.push(Frame(frame.jpeg, *SIZE, t, display=DISPLAY, changed=False, meta={"captured": captured}))
        brain.elements.receive(dict(table="t1", frame_seq=brain.ring.seq, frame=list(SIZE), unchanged=True))
        res.posted_client_t, res.posted_t = 1.5, t + 0.05
        return res

    brain.executor.execute = execute
    result = asyncio.run(brain.run("Replace the Search field" if replace else "Select the Search field"))
    assert issued == ["ax-bind", "ax-bind-all", "ax-value"][:count]
    if replace:
        assert result.status == ("done" if split else "unverified")
    else:
        assert result.status == "unverified"
        assert "manual" in result.error
