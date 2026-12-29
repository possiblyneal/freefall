# Freefall for Debian Plasma on Wayland

Run `clients/linux/packaging/install-desktop.sh` from a source checkout.
It builds the PipeWire client, installs a private Python environment in
`$XDG_DATA_HOME/freefall/desktop` (normally under `~/.local/share`), and
adds Freefall to the application launcher. Rerun to update. The Linux
command-line client and its AppImage remain separate.

Use the Rust and PipeWire build dependencies in the
[client guide](../README.md), Python with venv, `python3-gi`,
`libsecret-tools`, a Secret Service provider, `pulseaudio-utils` for
device selection, and the KDE desktop portal. Debian's
`python3-pyside6.qtwidgets` and `python3-pyside6.qtnetwork` are preferred
for Plasma theme integration. Otherwise the installer uses the pinned
Qt bindings in the desktop extra.

Open Freefall from the launcher or tray. A second launch opens the same
command box. Escape hides the box. It leaves the session running. Return
submits a request. **Stop** cancels the task, pending approval and Live.
The tray also opens History and [Settings](SETTINGS.md). History is kept
in memory for this run. Quit before removing the environment, application
entry and icon. Turn off **Open Freefall at login** before uninstalling.

## Session boundary

Qt owns one local brain when automatic startup is on. It starts the
matching `freefall-linux desktop --brain URL` directly and exchanges
newline-delimited JSON on pipes. The client owns shortcuts, capture,
voice, the WebSocket, approval enforcement and all automation including
[opening targets](OPEN.md). The Qt process never sends input itself.

- The sharing disclosure precedes launch. A `start` record carries mode,
  Drive permission, the optional Private target, speech and shortcut
  preferences and privacy settings. A separate `consent` question checks
  recipients before a session or new Live service is allowed.
- The command box sends `text`, `ptt`, `live`, `insert` and `cancel`.
  Only the final answer can be inserted. `task.updated`,
  `computer.label.updated`, `say.partial` and `say` update the panel.
- The non-activating **Freefall Controls** window displays Stop or the
  pending confirmation. Answer by request ID. A hold, disconnect or Stop
  cancels a pending approval. The control backend checks the window and
  permissions. Drive requires the KWin safety integration and explicit
  permission. Private sharing requires proof of the selected process.
  A portal without that proof cannot be used for Private actions.
- A settings change stops the old session. A stale wallet response cannot
  launch a replacement. Quit sends `stop` and closes the pipes.

## Verification

With the desktop extra and pytest installed, run
`QT_QPA_PLATFORM=offscreen pytest tests/desktop tests/test_linux_opener.py`.
Repeat on Wayland with `QT_SCALE_FACTOR=1.5`. The panel tests simulate
client events, palette changes and keyboard input. On a Plasma machine,
check tray activation, launcher re-entry, shortcut assignments, portal
permissions and the visibility of Stop before testing Drive. Use only
a disposable target and synthetic content.

The tray and launcher adapt the KDE conventions of
[PR 1916](https://github.com/walidboulanouar/freefall/pull/1916).
Freefall keeps individual safeguards and avoids logging raw requests.
The panel takes stale approval handling from
[PR 2405](https://github.com/walidboulanouar/freefall/pull/2405)
and normalizes numeric and string task IDs as in
[PR 3022](https://github.com/walidboulanouar/freefall/pull/3022).
It uses a single Qt shell and keeps Drive opt-in.
