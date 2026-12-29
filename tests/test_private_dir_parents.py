"""A folder made inside ~/.freefall before ~/.freefall exists must not leave
~/.freefall open to the group: the brain refuses to start on such a folder."""

import os
import stat
import sys
from pathlib import Path

import pytest

from freefall.private_dir import ensure_private_dir, make_private_dir

pytestmark = pytest.mark.skipif(sys.platform == "win32", reason="POSIX modes")


@pytest.fixture
def base(tmp_path):
    # User private groups (Debian, Ubuntu, Fedora): new folders get 0775.
    old = os.umask(0o002)
    yield tmp_path / ".freefall"
    os.umask(old)


def mode(path):
    return stat.S_IMODE(path.stat().st_mode)


def test_missing_parents_are_private_too(base):
    make_private_dir(base / "a" / "b")
    assert [mode(p) for p in (base, base / "a", base / "a" / "b")] == [0o700] * 3
    ensure_private_dir(base, "~/.freefall")  # what serve checks at start


def test_existing_folders_keep_their_mode(base):
    base.mkdir()
    base.chmod(0o751)
    make_private_dir(base / "catalog")
    make_private_dir(base / "catalog")  # again: nothing to do
    assert (mode(base), mode(base / "catalog")) == (0o751, 0o700)


def test_a_file_in_the_way_is_an_error(base):
    base.write_text("not a folder")
    with pytest.raises(FileExistsError):
        make_private_dir(base)
    with pytest.raises(NotADirectoryError):
        make_private_dir(base / "catalog")


def test_the_model_catalog_cache_keeps_the_data_folder_private(base):
    from freefall.catalog import _write_cache, cache_path
    from freefall.config import Config

    _write_cache(cache_path(Config(data_dir=str(base)), "openrouter"), 0.0, [])
    assert mode(base) == 0o700
    ensure_private_dir(base, "~/.freefall")


def test_a_relative_path_ends_at_the_current_folder(base, monkeypatch):
    # Python 3.14: exists() is False when the current folder can't be searched.
    monkeypatch.chdir(base.parent)
    monkeypatch.setattr(Path, "exists", lambda self, **kwargs: False)
    make_private_dir("new")
    assert mode(base.parent / "new") == 0o700


@pytest.mark.parametrize("shared", [False, True])
def test_speech_models_are_private_unless_the_user_chose_the_folder(base, monkeypatch, shared):
    from freefall.audio import local_speech

    class Stop(Exception):
        pass

    def stop(*args, **kwargs):
        raise Stop

    root = base / "models"
    monkeypatch.setattr(local_speech, "models_root", lambda: root)
    if shared:
        monkeypatch.setenv("FREEFALL_MODELS_DIR", str(root))
    else:
        monkeypatch.delenv("FREEFALL_MODELS_DIR", raising=False)
    monkeypatch.setattr(local_speech, "other_copies", stop)  # the folder is made before the first copy
    with pytest.raises(Stop):
        local_speech.install(next(iter(local_speech.MODELS)))
    assert mode(root) == (0o775 if shared else 0o700)
