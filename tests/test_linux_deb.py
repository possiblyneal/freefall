"""Debian staging must fail before packaging an unverified client or guard."""

import os
import shlex
import subprocess
import sys
from pathlib import Path

import pytest

pytestmark = pytest.mark.skipif(sys.platform != "linux", reason="Linux desktop packaging")
PACKAGING = Path(__file__).resolve().parents[1] / "clients/linux/packaging"


def executable(path, body):
    path.write_text("#!/bin/sh\nset -eu\n" + body)
    path.chmod(0o755)


@pytest.mark.parametrize("failure", ["missing", "failed", "passed"])
def test_stage_requires_chromium_test(tmp_path, failure):
    executable(
        tmp_path / "cargo",
        """
case "$1" in
    test)
        case "$*" in
            *'--features pipewire'*'atspi_dbus::privacy_tests::'*'--include-ignored'*) ;;
            *) exit 2 ;;
        esac
        if [ "$RESULT" != missing ]; then
            echo 'test atspi_dbus::privacy_tests::chromium_frame_requires_unique_focus_and_exact_kwin_bounds ... ok'
        fi
        [ "$RESULT" != failed ] ;;
    build)
        mkdir -p "$CARGO_TARGET_DIR/release"
        echo verified > "$CARGO_TARGET_DIR/release/freefall-linux" ;;
    *) exit 2 ;;
esac
""",
    )
    env = {
        **os.environ,
        "PATH": f"{tmp_path}:{os.environ['PATH']}",
        "CARGO_TARGET_DIR": str(tmp_path / "target"),
        "DESTDIR": str(tmp_path / "stage"),
        "RESULT": failure,
    }
    result = subprocess.run([PACKAGING / "install-desktop.sh", "--stage-system"], env=env, timeout=10)
    assert (result.returncode == 0) == (failure == "passed")
    assert (tmp_path / "target").exists() == (failure == "passed")
    assert (tmp_path / "stage/usr/bin/freefall-linux").exists() == (failure == "passed")


@pytest.mark.parametrize("mismatch", ["kwin-wayland", "libkwin6"])
def test_debian_build_requires_matching_kwin(tmp_path, mismatch):
    executable(tmp_path / "dpkg", 'if [ "$1" = --print-architecture ]; then echo amd64; fi')
    executable(tmp_path / "g++", "echo x86_64-linux-gnu")
    executable(
        tmp_path / "dpkg-query",
        'if [ "$3" = "$MISMATCH" ]; then echo "installed 4:6.7.4-3"; else echo "installed 4:6.7.4-2"; fi',
    )
    executable(tmp_path / "cmake", "exit 99")
    result = subprocess.run(
        [PACKAGING / "build-deb.sh", "1.0-1"],
        env={**os.environ, "PATH": f"{tmp_path}:{os.environ['PATH']}", "MISMATCH": mismatch},
        capture_output=True,
        text=True,
        timeout=10,
    )
    assert result.returncode == 1
    assert f"KWin mismatch: {mismatch} is 4:6.7.4-3, expected 4:6.7.4-2" in result.stderr


@pytest.mark.parametrize("builder", ["build-deb.sh", "build-appimage.sh"])
def test_runtime_download_has_a_deadline(builder):
    """Both builders fetch the same pinned archive. A stalled transfer must terminate."""

    downloads = [
        shlex.split(line)
        for line in (PACKAGING / builder).read_text().splitlines()
        if line.lstrip().startswith("curl ")
    ]
    assert downloads
    for args in downloads:
        assert "--max-time" in args
        assert 0 < int(args[args.index("--max-time") + 1]) <= 900
