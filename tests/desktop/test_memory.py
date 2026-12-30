import json
import pytest

pytest.importorskip("PySide6")
from freefall_desktop.memory import Memory


def test_private_preferences_survive_restart_with_limits(tmp_path):
    store = Memory(tmp_path)
    for i in range(15):
        store.record(f"I prefer {i} " + "short words " * 24)
    store.record("Remember that I use Kate")
    store.record("remember that I use Kate")
    for text in ("password abc", "type hello", "my token abc", "secret value", "key ABCDEFGHIJKLMNOPQRST1234"):
        store.record(text)
    fresh = Memory(tmp_path)
    assert fresh.context.startswith("Stated preferences: I use Kate | I prefer 14")
    assert len(fresh.context) == 1500
    assert len(fresh.tasks) == len(fresh.preferences) == 12
    assert max(map(len, fresh.preferences)) == 200
    assert "ABCDEFGHIJKLMNOPQRST" not in str(fresh.tasks)
    assert fresh.path.stat().st_mode & 0o777 == 0o600


@pytest.mark.parametrize("data", ["{", json.dumps(dict(version=2, tasks=[], preferences=[])), '{"version":1}'])
def test_preserve_unknown_memory(tmp_path, data):
    path = tmp_path / "memory.json"
    path.write_text(data)
    path.chmod(0o600)
    store = Memory(tmp_path)
    store.record("Open Mail")
    assert store.warning and not store.context and path.read_text() == data


def test_failed_replace_keeps_previous_memory(tmp_path, monkeypatch):
    store = Memory(tmp_path)
    store.record("Open Kate")

    def fail(*args):
        raise OSError

    monkeypatch.setattr("os.replace", fail)
    store.record("Open Mail")
    assert store.warning and list(Memory(tmp_path).tasks) == ["Open Kate"]


def test_external_update_pauses_recording_and_does_not_resurrect_entries(tmp_path):
    store = Memory(tmp_path)
    store.record("Open Calendar")
    other = Memory(tmp_path)
    other.clear()
    store.record("Open Mail")
    assert store.warning and not store.path.exists() and not store.context
    fresh = Memory(tmp_path)
    fresh.record("Open Kate")
    fresh.path.write_text('{"version": 2}')
    fresh.clear()
    assert fresh.warning and not fresh.context and fresh.path.read_text() == '{"version": 2}'


def test_memory_never_reloads_a_typing_request_or_invalidates_previous_entries(tmp_path):
    store = Memory(tmp_path)
    store.record("Open Calendar")
    store.record("Finish by typing tulips in the field")
    store.record("Show the " + "big " * 46 + "UI typefaces")
    assert "tulips" not in store.context
    fresh = Memory(tmp_path)
    assert not fresh.warning and "Open Calendar" in fresh.tasks
    assert fresh.context == store.context


def test_paste_payload_before_verb_is_not_recorded(tmp_path):
    store = Memory(tmp_path)
    store.record("Copy 'tulips' and paste")
    store.record("Sort files by type")
    assert list(Memory(tmp_path).tasks) == ["Sort files by type"]


def test_newly_excluded_entry_does_not_hide_safe_memory(tmp_path):
    store = Memory(tmp_path)
    store.record("Open Calendar")
    data = json.loads(store.path.read_text())
    data["tasks"].append(dict(data["tasks"][0], text="Resume typing practice"))
    store.path.write_text(json.dumps(data))
    fresh = Memory(tmp_path)
    assert fresh.filtered and not fresh.warning and list(fresh.tasks) == ["Open Calendar"]
    fresh.record("Open Mail")
    assert not fresh.filtered and "typing" not in fresh.path.read_text()
