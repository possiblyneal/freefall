# Freefall clients for Windows and Linux

Rust workspace: `core` (shared, OS-neutral), `windows`, `linux`. The macOS
client is the Swift package in `app/` (moving to `clients/macos/`). Layout,
technology choice and first tasks: `MONOREPO.md`.

```
make test-clients       # every Rust test, plus end-to-end runs against the real brain with the fake model
make test-windows       # Windows crate only
make check-windows      # type-check the real Windows backends from any OS (needs the msvc target in rustup)
make test-linux         # Linux crate only
make check-linux        # type-check the Linux backends for x86_64 Linux from any OS (rustup target)
make e2e-linux          # Linux only: real backends against Xvfb, at-spi2-core and GTK windows
FREEFALL_QT_E2E=1 make e2e-linux  # also check a Qt 6 QLineEdit (Ubuntu: python3-pyqt6, qt6-qpa-plugins)
make appimage-linux     # Linux x86_64 only: AppImage with the bundled brain (the release workflow builds the published one)
make build-clients      # release binaries
```

The Windows client's real backends, its fixture app, end-to-end test and MSI
packaging: `windows/README.md`.

Every test runs on any OS: the OS seams (`core/src/backend.rs`: capture,
accessibility, input, process identity) have fakes (`core/src/fakes.rs`) that
never capture the real screen or touch the real pointer or keyboard. The
end-to-end tests start the brain with the scripted fake model
(`scripts/fake_brain.py`, loopback only, no key) when `FREEFALL_PYTHON` points
at a Python with the brain installed; `make test-clients` sets it.

Try a client against a local brain, with the fakes:

```
cargo run --manifest-path clients/Cargo.toml -p freefall-linux -- --fake --text "show me a dry run"
```

Modes: dry-run (the default), background (needs `--private`: it acts only on
the bound app), guide (explain, point and draw; the client refuses every
acting command itself) and drive (needs the app's consent flow, so the
headless binaries refuse it).

During a Background task the clients normally capture about once a second.
After a successful click, keystroke or accessibility action they check for
the result after about 250 ms. For actions in quick succession, they allow
about 500 ms for the last change to appear while continuing to listen for
commands and stops.

## Linux client

For the native Plasma tray, command box and Settings, see [Freefall for Debian Plasma](linux/DESKTOP.md).

Dry-run prints each planned or refused step in order. It shows coordinates,
field numbers and text lengths, and hides typed values, key names and open
targets. No input reaches the app.

```
freefall-linux [--brain URL] [--text TEXT] [--mode dry-run|background|guide] [--private NAME|pid:N]
               [--max-width N]
freefall-linux stop     stop the running client (see "Stop on any desktop")
```

The Linux and Windows clients take `--text` and `--private` once per run; given
twice, the run stops with an error instead of dropping the first one. For
several tasks, put them in one `--text` as a numbered list, one task per line.
Indent list entries under a task ending in a colon to keep them in its text.

The client waits for the queued tasks to finish. A stopped item makes
the run fail even when you ask it to keep going after a failure.
For completed tasks, the client prints the planner’s final note as
`answer` when it differs from what the task already said.

### Dry runs and planner keys

A dry run of local commands such as `scroll down` followed by `scroll up`
needs no planner key. If any item requires a planner, the server checks
for its key before starting the list.

### Screen capture and input

Screenshots are scaled down by a whole factor to at most 1920 px wide.
`--max-width N` (320 to 7680) sets another cap. Both orientations also stay
within the server limit of 16 million pixels. A vision model on this
computer (Ollama, LM Studio, vLLM) can take over a minute to read a 1920 px
screenshot on a small GPU or the CPU; `--max-width 1280` sends 960 px on a
1920-wide screen and answers much sooner (public #1225). The brain gives a
model server on this computer up to 300 s per read, and a timeout with one
names this flag.

| Part | X11 | Wayland |
|---|---|---|
| Full screen (default) | root window, RandR monitors | ScreenCast monitor and PipeWire with the [KWin safety plugin](linux/kwin/README.md) |
| Private mode (fail closed) | the target's own window pixmaps (Composite) on a black frame; windows by `_NET_WM_PID` plus /proc start time; a window shows only after Damage reports the app redrew all of it since its pixmap was made (first redirect, map, resize) | Background defaults to controls only. [Private Guide and Drive](linux/DESKTOP.md#choosing-a-display) require a fresh KWin grant for isolated window pixels |
| Password manager windows (desktop apps) | the visible part blacked out of every frame, full screen and Private mode, by /proc name, executable or WM_CLASS, and the KDE wallet daemon's "KDE Wallet" and Seahorse's "Passwords and Keys" by exact WM_NAME (`privacy::is_password_manager`); a managed, non-32-bit window above covers it (`privacy::visible_vaults`); the list is read before and after each grab; `--show-password-managers` turns it off | masked before encoding from KWin geometry by default |
| Accessibility | AT-SPI over zbus, only connections whose pid (and start time) is the target, checked again for every bus name met while walking; password text never read (listed by role and frame only); full-screen runs never touch AT-SPI | AT-SPI focus and password geometry checks, plus verified Unicode insertion in Drive |
| Background mode | AT-SPI Action (a press-like action only, never "action 0"), EditableText, local field binding, pointer and keyboard untouched; verified control coordinates only | requires a verified Private target |
| Drive mode | XTest (refused while the user holds a modifier; the agent's own held keys do not count) | fresh RemoteDesktop grant for keyboard and pointer, visible Stop, verified focus and a bound emergency shortcut |
| Esc twice | XInput2 raw events; XTest input is tagged as the agent's | KWin input monitor and GlobalShortcuts shortcut (default Super+Esc), stops everything at once; counts only when the compositor reports the keys it bound |
| Stop on any desktop | `freefall-linux stop`, or `kill -USR1 <pid>` | same |

### Background controls

Share one app with `--private`. If the app has not registered with AT-SPI,
enable accessibility and restart the app. If it registered but the control
list is empty, open the view you want and retry. In both cases Freefall
stops before submitting the task.

On the Wayland CLI, Private Background requires one visible window. Freefall
sends a blank frame for window-relative control coordinates. It requests
no desktop pixels, activation or input grant. Reconnect if the window is
resized or replaced. Apps without usable controls require manual entry.

**Pressing a button** uses its listed action. For Chromium controls,
Freefall tries `doDefault` only when no more specific press action is
available. Linux waits at least 300 ms between accessibility
presses on the same listed button so GTK can finish the previous
activation. You can still stop the run during that wait.

**Targeted gestures** use coordinates in the current control list. A single
left click invokes one enabled button, checkbox, radio button, tab, link
or menu item. Freefall refuses stale, ambiguous and unsupported hits.

- Scroll along a scrollbar or slider in its native value units.
- Drag within one range to set a proportional value. Stop during validation
  cancels the write. Once sent, the single value change cannot be recalled.
- Use `focus #N` on a range followed by `press home` or `press end` to
  choose its minimum or maximum. Freefall never posts keyboard events.

These operations require AT-SPI Action or Value. General canvas gestures,
cross-control drops and arbitrary key combinations remain unavailable.

**Typing** with `type #8 "hello"` runs the offline safety check and
writes to field 8 only while the same list still applies. Check the number
again if the list changes. Freefall refuses ambiguous controls.

**Replacing text** takes three consecutive commands. Use `focus #8` to bind
an editable field, `press ctrl+a` to mark the entire value for replacement,
then `type #8 "new value"`. Select All stays local to Freefall so the
foreground app keeps its text selection. Freefall rechecks the complete
value through AT-SPI before writing once. A partial selection in the
target field blocks replacement. The window stays in the background.
Replacement requires a nonempty value shown in full to the planner
(up to 60 characters). Secure fields, hidden characters and whitespace
that would be collapsed in the list prevent replacement.

The local selection and refusal handling draw on Kyzcreig’s
[#1667](https://github.com/walidboulanouar/freefall/pull/1667) and
ahengLLL’s [#2948](https://github.com/walidboulanouar/freefall/pull/2948).
The window binding adapts jaytarr’s
[#2868](https://github.com/walidboulanouar/freefall/pull/2868).
Field checks draw on Theskr142’s
[#2621](https://github.com/walidboulanouar/freefall/pull/2621).
shineday999’s [#3057](https://github.com/walidboulanouar/freefall/pull/3057)
informed the field role comparison. Background never calls GrabFocus.

### When Background cannot finish a step

**Text entry** requires AT-SPI `EditableText`. If the app lacks that
interface or refuses insertion, enter the text manually. Freefall checks
that the field grew and reads back the inserted text. If it cannot
confirm the write, check the field before retrying.

**Instant input** that requires the pointer or keyboard is refused
before dispatch. Scroll or change tabs manually. Drive requires a consent
flow that the headless client does not provide.

### Stopping a run

If the Wayland stop shortcut is removed or loses its keys, the shortcut
session closes, or the portal restarts, the monitor stops the run. Rebinding
the shortcut to another key combination keeps the session alive.

Every run prints at its start which stops are active, for example
`stop: press the stop shortcut (Super+Escape); or run freefall-linux stop ...;
or run kill -USR1 4242`, and, on its own line, why one that usually works is
missing (`stop: not available: the stop shortcut: ...`, with the portal's
own words). The sharing line after the yes names the same ones.

`freefall-linux stop` (`Freefall.AppImage stop`, or `freefall stop` with the
one-line install) creates `~/.freefall/stop` (always as a new file, mode
0600, so a link put there is refused, never followed; `~/.freefall` is made
or tightened to 0700). A running client checks for it
every 100 ms, removes it and stops everything at once, like Esc twice. It
needs nothing from the desktop, so it works where the stop shortcut can not
be bound (public #820, #2297, #2417, #2392): GNOME before 48 (no
GlobalShortcuts portal), GNOME without an installed `.desktop` file for the
app id ("An app id is required"), and Hyprland, which ignores the proposed
keys and binds none. To stop with one key there, add a custom shortcut in
the desktop's own keyboard settings that runs `freefall-linux stop` (GNOME:
Settings > Keyboard > Custom Shortcuts; Hyprland: `bind = SUPER SHIFT,
Escape, exec, freefall stop`; use the full path of the AppImage or of
`freefall-linux` when it is not on the desktop's PATH), or run it from
another terminal. SIGUSR1 to the
client's process id (printed at start) does the same. A stop file left from
before a run is removed when the run starts, so it never stops a new run.
Ctrl+C in the client's terminal also ends the run. Esc twice on X11 and the
stop shortcut on Wayland keep working as before, next to it, and if any of
these watchers ends, the run stops. If the client loses permission to check
the stop file or a directory blocks its path, it prints the error and stops
the run. The Linux client sends no voice, so a spoken stop word does not
apply to it.

Background mode needs at least one working stop (Esc twice, a bound stop
shortcut, or the stop file): without any, only dry-run and guide run, and
the refusal names each reason.

### Wayland capture

Portal calls time out (10 s for a call, 120 s for a dialog answer). The
screen-share picker gets one wait of 60 s for all its steps (each later
step still gets at least 10 s): before it may open, the client prints what
to pick (`waiting for your desktop's share picker: pick the screen to
share ...`, or, when it sends a saved choice, what to pick if the picker
opens anyway), and when nobody answers in time it
closes the request and stops with `nobody answered the desktop's share
picker within 60 s`, without opening the picker again. Wayland needs KWin and accessibility for password masking.
Drive also requires RemoteDesktop. Only a screen-only session can reuse
a portal choice saved under `~/.freefall/portal-restore/`. Drive never
requests persistence or supplies a saved token. Cancellation ends the
request. See the [KDE safety checks](linux/kwin/README.md) for session
requirements and limitations.

In Drive both backends release held keys and buttons on Esc twice, takeover,
a failed post and exit. X11 moves a drag back to the press coordinates.
Wayland skips that move after user activity or when it cannot verify the
target. The client reports released input in `computer.input.nack`.
With `--private NAME` on X11 the session starts on the monitor that
shows most of the app's top window, as on Windows.

#### Frame timing

Wayland requires the stream's logical size to match one output. Freefall
waits up to 5 seconds for the first usable PipeWire frame. It checks
the presentation time and window changes before encoding. If the
screen is idle it waits for new damage. It withholds uncertain frames.
It uses the validated presentation timestamp to date the image. A frame
queued before a click cannot verify that click. Missing or invalid
timestamps prevent the image from being sent.

Background mode on X11 uses the synchronous frame time for the control
list. A fresh change to the targeted control can reach verification
when pixels stay the same. A test fixture covers buffered images whose
control lists have a separate read time. Wayland Private Background
defaults to control lists without capturing any pixels.

After posting an edit, Freefall polls the same field for the result.
It never resends the edit during that wait. If delivery or readback is
uncertain, it stops the batch and asks you to check the result. A
confirmed edit suppresses a duplicate typing suggestion even when the
frame stays blank. The task still needs separate completion evidence.

This uses the existing early frame refresh from Theskr142’s
[#549](https://github.com/walidboulanouar/freefall/pull/549).
We compared recovery with chrisbull’s
[#2934](https://github.com/walidboulanouar/freefall/pull/2934).
A click alone cannot prove that the intended change occurred.

#### Stream selection

The capture links only to the portal's own stream: by its `pipewire-serial`
(ScreenCast v6), or, from an older portal, by the node id that session
returned, and only when the portal's PipeWire remote lists that node. If it
does not, capture is refused; it never falls back to another node, such as
a camera.
Frames come as 32-bit RGB in shared memory or, for compositors that share
only DMA-BUFs and require a modifier (niri), as linear DMA-BUFs, which the
CPU reads directly. Tiled DMA-BUF layouts are not offered. If the compositor
and Freefall find no format in common, PipeWire's error ("no more input
formats") stops capture at once instead of after the 5 seconds.

### Selecting a private application

`--private NAME` matches /proc comm, the executable name, X11 WM_CLASS or the
AT-SPI application name; two running instances are refused (use `pid:N`).
The client sends `platform: "linux"` in session.create (the core derives it
from the client name).

### Linux test environments

- macOS: every pure part (pixels and JPEG, window ownership, paint tracking,
  the AT-SPI walk over a scripted bus, key maps, XInput2 mapping, portal
  parsing, target resolution, the stop-monitor rule) is unit-tested;
  `make check-linux` type-checks and clippy-checks all Linux code except the
  `pipewire` module.
- Real Linux (Ubuntu 24.04, Xvfb, throwaway machine): `scripts/e2e.sh`
  passes, and `pw.rs` type-checks against libpipewire. The AppImage script
  has run there (see the PR).
- Real Wayland, reported by the contributors of the first-frame fix (#967)
  on their branches: Hyprland 0.56.2 with PipeWire 1.6.8 (Arch/Omarchy),
  full-screen and window capture against a loopback stub; GNOME (Ubuntu), a
  full-screen dry run against the brain with the fake model. The Debian test below covers
  KWin. The wlroots and RemoteDesktop paths still need live runs.
- Debian KDE Wayland (Plasma and KDE portal 6.7.4,
  xdg-desktop-portal 1.22.1, PipeWire 1.6.12):
  Before the KWin safety checks landed, the portal and PipeWire reader returned a frame for
  every choice on an isolated OpenGL KWin compositor. Cancelling the picker
  returned a permission error without reopening it. Times below measure
  one run per choice from the return of `Portal::start` to the first usable
  frame. Virtual outputs exercise the portal and compositor without testing
  physical monitor layouts or every GPU driver.

  | Share choice | Frame size | First frame |
  | --- | --- | --- |
  | First display | 720 × 720 | 32.4 ms |
  | Second display | 720 × 720 | 27.0 ms |
  | Full workspace | 1440 × 720 | 27.0 ms |
  | Region | 420 × 370 | 24.9 ms |
  | Virtual screen | 1920 × 1080 | 55.2 ms |

- KDE safety changes are tested with fixtures. Earlier captures on other
  compositors predate the required KWin checks. Private Wayland capture
  remains unavailable without process ownership evidence.

### AppImage packaging and connections

The AppImage script remaps build paths in the binary (`--remap-path-prefix`),
drops pip's `direct_url.json`, and fails if the home or repo path appears in
the client, the brain or its metadata.

Hosted services (public #1250): the brain the AppImage or the Windows client
starts by itself keeps the shell's keys but runs with `serve
--only-named-hosted`, so the safety check and speech-to-text use a hosted
model only when you named one (`decider` / `stt` in the config file,
`FREEFALL_DECIDER` / `FREEFALL_STT`, `--decider` / `--stt`). Both
clients print at the start of every run which hosted services the brain sends
the screen, text or audio to, from its `session.created`; a job an older brain
does not report is printed as "an unknown service". A planner or safety check
on a server you run (Ollama, LM Studio, vLLM, Nemotron, OpenAI-compatible)
counts as this computer only when the brain reports `screen_local` true and
the address this shell sets, if any, is loopback; otherwise it is printed as
"the Ollama server at <host>", or "the Ollama server set in the brain's
config" when only the brain knows the address (an older brain, or one started
with its own `FREEFALL_OLLAMA_BASE_URL` or `base_urls`). An Ollama cloud
model (a tag ending in `:cloud` or `-cloud`) is printed as "Ollama's cloud
(<model>)" whatever the address. A brain on another machine (`--brain`
not on loopback) speaks of its own computer, so its `screen_local` is not
taken for this one: the line starts with "screen, text and audio go to the
brain at <host>, not this computer". `Freefall.AppImage brain`
and `freefall-brain` run by hand do not add the flag.

On Linux, if `--brain URL` selects an endpoint other than the default
`ws://127.0.0.1:8765/v1/session`, the AppImage connects the client directly.
Start the brain at that endpoint separately. The client says that brain is
not verified, as for any brain this launch did not start.

Consent before the first frame: a run without `--text` connects, prints
"connected, no screen sent" and exits. It sends no frame, and the client
builds no screen or input backend for it (on Wayland no screen-share dialog).
A real run with `--text` names those hosted services, and the brain itself
when `--brain` is on another machine, then waits for Enter before its first
frame (`--yes` accepts without asking; no terminal and no `--yes` sends no
frame). What is shared and how to stop is printed after the yes. The yes is
kept per recipient in `~/.freefall/client-consent.json`
(`%USERPROFILE%\.freefall` on Windows), and a run that names a service not
accepted yet asks again, as the Mac app's disclosure does. `--fake` runs send
the fixture frame and do not ask.

Owner proof: a launcher that starts the brain (AppRun, `freefall.cmd`, the
Windows client's own start) gives it a fresh 32-byte token in
`FREEFALL_OWNER_TOKEN`, and the client the same token with
`FREEFALL_OWNER_BRAIN` naming that brain's URL. The client proves the token
with HMAC-SHA256 over a fresh nonce in `session.create` and stops with "brain
not verified" before any frame unless the brain proves it back in
`session.created` (the Mac app's handshake, `core/src/owner.rs`). A brain the
launch did not start is used but named: "brain not verified: this launch did
not start the brain". The Windows client starts its brain on the next free
port when another program (not a Freefall brain) holds the asked one.
`FREEFALL_OWNER_BRAIN` names the brain the token is for, so a token in the
environment is never offered to a brain at another address. Until the proof
matches, the client acts on nothing the brain sends. A brain started with a
token serves only the Freefall that started it, so a second launch while it
runs (a second AppImage, Start menu entry or terminal run) is refused: the
client says another Freefall is running and to close it first, and exits 3.

## Dependencies

Dependencies are pinned exactly in `Cargo.toml` and fixed with checksums in
`Cargo.lock`; build with `--locked`. Add one only pinned, with a reason.
Linux: `x11rb` 0.13.2, `zbus` 5.19.3 (pure Rust), `jpeg-encoder` 0.6.1 (pure
Rust, all OSes), `rustix` 1.1.6 for the monotonic clock, and optional
`pipewire` 0.10.1 for typed buffer headers (needs libpipewire-0.3 and clang).
Freefall uses two dependencies of `zbus` directly to time out D-Bus startup,
`async-io` 2.6.0 and `futures-lite` 2.6.1.
