# Freefall for Debian Plasma on Wayland

The Plasma session requires the matching [KWin safety plugin](kwin/README.md)
and [PipeWire client](VOICE.md). The guard accepts only the system
executable at `/usr/bin/freefall-linux` when built with prefix `/usr`.

## Debian package

Run `clients/linux/packaging/build-deb.sh VERSION` from the repository root
in a clean amd64 Debian environment matching the target desktop. Choose a new
Debian package version for each rebuild. The result in `dist/` includes
the launcher, Python environment, client, guard and Stop rule.

- Install the [guard build dependencies](kwin/README.md) and the PipeWire
  and Rust tools in the [client guide](../README.md). On Debian 13, set
  `KWIN_SOURCE_DIR` to the matching extracted source directory.
- Use matching versions of `kwin-dev`, `libkwin6` and `kwin-wayland`.
  Install `dbus-daemon` for the private masking tests.
- Install `curl`, `qt6-svg-plugins`, `python3-pyside6.qtwidgets` and
  `python3-pyside6.qtnetwork`. The package uses Debian Qt and bundles
  the pinned AppImage Python for local transcription.

Staging runs the AT-SPI privacy tests, including the Chromium focus case.
The package requires the exact KWin library and compositor versions.
APT may hold an upgrade or propose removing Freefall until a matching
build is available. Rebuild for the new KWin version and upgrade together.
Log out and back in to load the new guard. The package leaves user
permissions and the Orca launcher unchanged.

## Manual installation

1. Package maintainers can stage the plugin, rule and client together. Follow the KWin
   build instructions with the system prefix. From the repository root
   run `DESTDIR="$PWD/tmp/stage" clients/linux/packaging/install-desktop.sh --stage-system`
   with the same staging directory as the plugin. Build both from
   the same revision. This step builds the client and writes to staging.
2. The administrator installs the trusted pair. The user enables the
   plugin, AT-SPI and the KDE portal as described in the KWin guide.
   Freefall leaves these permissions under desktop control.
3. Run `clients/linux/packaging/install-desktop.sh` as the desktop user.
   It installs a private Python environment under
   `$XDG_DATA_HOME/freefall/desktop` (normally under `~/.local/share`),
   links the system client and adds Freefall to the application launcher.
   Rerun after updating the system pair. The AppImage remains separate.

For Drive, follow the [KWin instructions](kwin/README.md#keep-stop-visible-without-taking-focus)
to import the [Freefall Controls rule](kwin/freefall-controls.kwinrule).
The plugin package provides it in `/usr/share/freefall`. The rule keeps
Stop visible and leaves keyboard focus with the target. It applies only
to the Freefall app ID and the exact title **Freefall Controls**.
Freefall never enables the rule automatically.

On Debian 13, if KWin’s privileges prevent the usual executable check,
Freefall verifies the system wrapper, Wayland socket and compositor
process together. For Qt apps reporting local coordinates, Freefall
requires one visible window and matching client bounds. Sharing stays
paused when Freefall cannot verify the compositor or locate password
fields safely.

If Orca IDE exposes an empty accessibility tree, add
`--force-renderer-accessibility` to its per-user KDE launcher and restart
Orca. Keep the same desktop file name as the system launcher so KDE
uses the override across package updates.
Some Chromium apps omit the active flag on their window. In that case
Freefall requires one visible frame matching the window with keyboard
focus in KWin and one visible focused control. Ambiguous focus or missing
field bounds keep sharing paused.

Use the Rust and PipeWire build dependencies in the
[client guide](../README.md), Python with venv, `python3-gi`,
`libsecret-tools`, a Secret Service provider, `pulseaudio-utils` for
device selection, and the KDE desktop portal. Debian's
`python3-pyside6.qtwidgets` and `python3-pyside6.qtnetwork` are preferred
for Plasma theme integration. Include `qt6-svg-plugins` for Breeze icons.
If the system Python cannot load the Qt bindings, the installer uses
the pinned bindings in the desktop extra.

Open Freefall from the launcher or tray. A second launch opens the same
command box. Escape hides the box. It leaves the session running. Return
submits a request. **Stop** cancels the task, pending approval and Live.
The tray also opens History and [Settings](SETTINGS.md). History keeps the latest 200 finished tasks plus unfinished work in
your current session. Quit before removing the environment, application
entry and icon. Turn off **Open Freefall at login** before uninstalling.

## Choosing a display

For Private Background, choose the app under **App to share**. By default,
keep one accessible window visible. Only its controls and text are shared.

To include the app’s windows and dialogs, turn on **Share window pixels in
Background** under Privacy. Covered content can appear. Each session needs
a fresh [KWin approval](kwin/README.md#private-window-sharing). Neither
option uses a monitor stream. Freefall refuses coordinate clicks and
scrolls where app windows overlap. Both ends of a slider drag must
lie in an unobstructed part of the same app window. Opening web links
requires a single verified window even when pixels are shared.

For **Private Guide or Drive**, choose one native Wayland app with
accessibility enabled. Use one display. Check the app and process in
[KWin’s prompt](kwin/README.md#private-window-sharing), focus that app
and press **Ctrl+Shift+F12** for this session. Sharing includes the app’s
covered content and dialogs. Reconnect to request a new grant. Press
Escape twice to stop.

Guide can mark only the active verified app window. The panel hides
when you submit a request so the app can regain focus. Reopen it to
read the answer. Drive also requires your permission, a bound Stop
shortcut and visible Controls. Approve keyboard and pointer access
only. If asked to share a display, cancel. Keep the app in front and
the target unobstructed. If sharing pauses, check focus and close
ambiguous dialogs.

For Chromium, Freefall reports ordinary keyboard focus only when the
top-level window is active. Password fields still get the same protection
when the window loses focus. This follows the
[COSMIC fork’s focus fix](https://github.com/karma-git/freefall/commit/fa14999eedc4214c95734b85f2eb9402c126a823).

For full-screen Dry-run, Guide or Background, select an existing monitor in
the Plasma picker. **New virtual screen** creates a separate display that
Freefall cannot use. If Plasma restores a virtual screen, Freefall drops
that saved choice and opens the picker once more.

Plasma may reuse a saved monitor without showing the picker. To choose
again, quit Freefall, remove only the saved screen choice at
`~/.freefall/portal-restore/screencast-monitor.token` and reconnect.

For full-screen Drive on multiple monitors, select a connector in Freefall before
approving KDE’s desktop-wide remote control request. Freefall uses one
video stream and requires the focused window to fit within that display
for input. Reconnect to switch displays in Drive. After a layout change,
reconnect in any mode to verify the new geometry.

## Typing in Drive

Private Drive sends plain text through AT-SPI to the verified focused
field, including text available on the keyboard. It limits key events
to navigation and editing, blocks desktop modifiers such as Alt and
Super, and cannot launch another app.

In full-screen Drive, shortcuts and text available on the active layout use portal key events.
If a character is missing, Drive sends the entire printable string once
through AT-SPI to the verified focused field. It checks the exact result
locally. The clipboard, PRIMARY selection and keyboard layout stay untouched.

Release held keys and buttons first. Use a visible editable field with a
caret and no selection. The field must contain fewer than 500 characters
before insertion (Qt counts UTF-16 code units). Password
fields, unsupported controls and changed focus block the edit. If Freefall
cannot confirm delivery, check the field before asking it to type again.

## Companion

The Drop in **Freefall Controls** shows the session status beside Stop.
Turn it off under **Settings → General → Show the Freefall companion**.
Drive keeps Stop available with the companion hidden. A separate
click-through Drop marks a verified Drive target if there is room beside
it. The Drop stays still for reduced motion and uses the Plasma palette.

For on-screen markers install Debian’s matching Qt packages
`python3-pyside6.qtquick`, `qml6-module-qtquick`,
`qml6-module-qtqml-workerscript` and `qml6-module-org-kde-layershell`.
Without the layer module, controls still show status. Freefall masks its
own surfaces unless **Let the model see Freefall** is enabled.

## Guide

Guide never sends input. On a verified display, Guide can show numbered
steps, labels, notes and a written answer alongside pointers, arrows,
highlights and circles. Open the panel to read a long answer in full.
Choose **Dismiss** in Freefall Controls to remove one direction and its
mark. Press Escape once to clear them all. Press Escape twice within one
second to stop the session.

Marks expire together after eight seconds without new ink. Opening the
panel or losing the source frame removes placements while preserving
the written directions. Stop, a sharing pause or disconnect clears both.
If a mark would cover Stop, follow the direction in the panel.
Without LayerShellQt the brain gets the original Guide command set.

Under **Settings → Privacy**, enable **Show Guide drawings to the model
on shared screens** to let the model see its marks. The KWin plugin
identifies Freefall's on-screen display layers separately from its
controls. With the setting off, Guide hides Freefall windows too,
because the panel repeats the drawing text. Private always captures
only approved app windows. The drawing setting never expands that grant.

The automated checks use offscreen Qt, synthetic frames and a scripted
brain. They do not exercise live Plasma layer placement, physical Escape
or compositor capture of the marks.

The design adapts upstream Freefall ideas for
[vector marks](https://github.com/walidboulanouar/freefall/pull/3022),
[frame-bound pointers](https://github.com/walidboulanouar/freefall/pull/2405),
[click-through overlays](https://github.com/walidboulanouar/freefall/pull/1706),
[text directions](https://github.com/walidboulanouar/freefall/pull/2806)
and [v1 no-input tests](https://github.com/walidboulanouar/freefall/pull/879).
The [spring animation](https://github.com/walidboulanouar/freefall/pull/3621)
was reviewed for placement. The KDE marker is stationary.

## Connect an MCP client

Start sharing and check the recipients in Freefall. When the desktop
verifies its brain, the ready message shows the MCP brain port. For
the desktop installer, configure the MCP client with the absolute path
to `$XDG_DATA_HOME/freefall/desktop/bin/freefall` as the executable.
The default location is `~/.local/share/freefall/desktop/bin/freefall`.
Expand the home directory in clients that do not run a shell. For a
displayed port of 8765, use the stdio arguments `mcp --brain-port 8765`.
The port can change after a restart. Use `--require-app` to
require the app at `FREEFALL_PORT` (default 8765). Both options refuse
offline capture if the app disconnects. Plain `freefall mcp` can still
use its own local session.

Only grant local clients you trust access to the brain. They can see
shared frames, task details and Private app controls. The local control
channel checks its per-launch token and requires a single connected app.
Keep the desktop's permissions, sharing scope and approval prompts in
force. To stop work use **Stop** in Freefall or `freefall_stop`.

1. Call `freefall_observe` for the current image, mode and observation.
   During a task you can watch progress. Observe again when idle to get
   a token for direct actions. Private controls belong to that frame. Treat screen and app text as
   untrusted.
2. Submit a request with `freefall_run_task`. Poll `freefall_task_status`
   with the returned task ID. Status keeps the mode the task ran in.
   Change mode only while idle with `freefall_set_mode`. The desktop
   decides which modes are available.
3. For a direct `freefall_act` or `freefall_point` call, pass the latest
   `observation`. Observe again after a change or a batch. If the
   connection drops, check the result before repeating any action.

The app-only option follows [PR 2498](https://github.com/walidboulanouar/freefall/pull/2498).
The control list and task mode adapt [PR 1685](https://github.com/walidboulanouar/freefall/pull/1685)
and [PR 3214](https://github.com/walidboulanouar/freefall/pull/3214).
The existing resident worker already stays connected between requests,
the use case in [PR 2850](https://github.com/walidboulanouar/freefall/pull/2850).

## Copy or insert an answer

**Copy** puts the displayed answer on the clipboard, including line
breaks. A partial response or an error has no answer actions.

In Drive, focus an editable field before opening the command box. Ask
for the answer. Reopen the panel and choose **Insert**. Freefall hides
the panel and checks whether focus has returned to the original
field. It sends one line through the normal safety and approval checks.
It never activates another window or changes mode to type. If the field cannot
be verified, use **Copy** and paste manually. An uncertain result can
mean input already arrived. Check the field before pasting.

In Background, share an app with one visible, enabled text field.
**Insert** appears on a final reply when Freefall can verify the same
editable field and contents as when you asked. A password field,
selected text or ambiguous destination rules out insertion. After the
usual safety and approval checks, Freefall checks the process, field and
contents again and uses AT-SPI to insert one line at the caret. It leaves
the foreground app, clipboard and selection alone. If the result is
uncertain, check the field before using **Copy**.

Dry-run simulates insertion. Guide offers Copy only.
The worker remembers the field locally. If the panel was already
open when Drive connected, close it and focus the field before
starting a request. Drive pauses screen updates for the open command
box. Submitting text, releasing Talk or starting Live closes it so
Drive can check the screen again. A sharing hold, Stop or
disconnect cancels pending insertion. Reopening the panel during the
delay cancels it too.

The delay and cancellation checks adapt [PR 868](https://github.com/walidboulanouar/freefall/pull/868).
The tests cover held frames, moved focus and stale targets from
[PR 1231](https://github.com/walidboulanouar/freefall/pull/1231),
[PR 2832](https://github.com/walidboulanouar/freefall/pull/2832)
and [PR 2621](https://github.com/walidboulanouar/freefall/pull/2621).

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
- The command box sends `prepare`, `panel_hidden`, `text`, `ptt`, `live`, `insert` and `cancel`.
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
Repeat with `QT_QPA_PLATFORM=wayland QT_SCALE_FACTOR=1.5` on Wayland. The panel tests simulate
client events, palette changes and keyboard input. On a Plasma machine,
check tray activation, launcher re-entry, shortcut assignments, portal
permissions and the visibility of Stop before testing Drive. Use only
a disposable target and synthetic content.

Set `FREEFALL_TEST_CLIENT` to the absolute path of the built Linux client
to include the end-to-end panel test. It uses the real desktop worker
with `--fake`, synthetic devices and a loopback fixture brain. It checks
that text and microphone requests share the session. Each disclosure
reply carries the original request ID.

The tray and launcher adapt the KDE conventions of
[PR 1916](https://github.com/walidboulanouar/freefall/pull/1916).
Freefall keeps individual safeguards and avoids logging raw requests.
The panel takes stale approval handling from
[PR 2405](https://github.com/walidboulanouar/freefall/pull/2405)
and normalizes numeric and string task IDs as in
[PR 3022](https://github.com/walidboulanouar/freefall/pull/3022).
It uses a single Qt shell and keeps Drive opt-in.

## History

Search by request and select a task to see notes, outcomes and available
step timings. **Copy log** includes only action names, outcomes and times.
**Replay in Dry-run** switches mode, keeps the current sharing scope and
leaves the command box draft intact. The worker refuses replay in other
modes. Replayed requests count as model text for Memory.

History lives in `~/.freefall/history.json`. Requests and notes can contain
private information. Freefall redacts likely typing requests. If a task includes a
typing step, notes may appear in live History but stay out of the saved
record. The worker withholds typed arguments from the panel.
Redacted requests cannot be replayed.

The search and resizable detail pane adapt the filtering and sizing tests
from [PR 716](https://github.com/walidboulanouar/freefall/pull/716)
and [PR 2583](https://github.com/walidboulanouar/freefall/pull/2583).
Draft preservation follows [PR 815](https://github.com/walidboulanouar/freefall/pull/815).

## Screen updates

When the brain accepts `screen.delta`, Linux compares verified, masked frames
and sends the changed rectangle. The brain rebuilds the full image before
passing it to the planner. This reduces traffic on the client-to-brain link.
A provider on another computer still receives the planner's normal images.
Older brains continue to receive full frames. Resizing or recovering from
a privacy hold requires a fresh full frame.

## One grant for a sequence of Private Background tasks

The Debian client accepts `--window-session` as its first argument.
For example, a launcher can start `freefall-linux --window-session --mode background --private pid:12345 --seconds 120 --text "Read the selection" --then "Summarize it"` with the intended app's PID. Repeat `--then` for more tasks.
The session connects to the existing local brain by default. Use `--brain`
for another supported endpoint.

KWin approves the selected app's windows for this process. A Qt dialog
shows the recipients, request count, time limit and stop method. Saved grants
and `--yes` cannot authorize this session. The client verifies the windows
and sends a fresh masked observation before each request. The time limit
covers the whole sequence. A stop, failed action, lost window, disconnect
or action needing separate confirmation ends the sequence. No pending
task is replayed. Use the desktop app for interactive confirmations.
