# Freefall on KDE Wayland

The KDE desktop client needs a matching KWin plugin, AT-SPI, PipeWire
and the KDE desktop portal. The plugin runs inside KWin. It is disabled by
default. Installing it and enabling it in KWin are administrator and user
choices. Freefall never loads it or changes accessibility settings.

For a Debian package, follow the [desktop build guide](../DESKTOP.md#debian-package).
The bridge supports the KWin 6.3 and 6.7 output and input APIs.
Build against the exact installed KWin development headers. On Debian this
uses kwin-dev, extra-cmake-modules, libxkbcommon-dev, libepoxy-dev, Qt 6 development files
and CMake. Debian 13 omits a11ykeyboardmonitor.h from kwin-dev. Unpack
the matching KWin source package under tmp/ with apt-get source kwin.
The example assumes version 6.3.6.
Package the module with the corresponding freefall-linux binary. For a
system prefix of /usr the plugin accepts calls only from /usr/bin/freefall-linux.
A relocated AppImage needs a matching trusted installation. Do not change the
check to accept arbitrary executables.

```sh
cmake -S clients/linux/kwin -B tmp/kwin -DCMAKE_INSTALL_PREFIX=/usr \
    -DKWIN_SOURCE_DIR="$PWD/tmp/kwin-6.3.6" \
    -DKDE_INSTALL_PLUGINDIR=lib/$(dpkg-architecture -qDEB_HOST_MULTIARCH)/qt6/plugins
cmake --build tmp/kwin
ctest --test-dir tmp/kwin
DESTDIR="$PWD/tmp/stage" cmake --install tmp/kwin
```

The module goes in the Qt plugin directory under kwin/plugins. Its plugin
ID is freefall_guard. Enable it through KWin's plugin manager after installing
the matching package. Rebuild it when KWin changes ABI. To roll back, end
the session, revoke the portal grant, unload the plugin and restore the
previous package. After updating the plugin and client together, log out
of Plasma and back in. Reloading a plugin can leave the old code mapped.

## Keep Stop visible without taking focus

In System Settings, open **Window Management → Window Rules**. Import
[freefall-controls.kwinrule](freefall-controls.kwinrule) from the package
(`/usr/share/freefall` with the example prefix) and apply the
changes. Restart the desktop app. The rule keeps the controls above other
windows and prevents them from taking keyboard focus. It matches only
the exact class `ai.freefall.app` and title `Freefall Controls`. Remove
the rule from Window Rules to undo it. Without the rule, an obscured Stop
control blocks input and a change of focus cancels approval.

Debian can deny access to `/proc/PID/exe` for KWin because it has
`CAP_SYS_NICE`. In that case the client verifies the system KWin wrapper,
its ownership of the Wayland socket and its direct child on the session
bus. A process name alone cannot establish identity.

## Sharing and interruption

For full-screen Guide and Background, choose one full monitor in the KDE picker.
If Plasma reuses a previous choice, see [Choosing a display](../DESKTOP.md#choosing-a-display).
For full-screen Drive with several monitors, choose the display in Freefall before
granting remote control. KDE grants desktop-wide control and provides
one node per output. Freefall reads node metadata to identify the choice
and connects video only for that display. Keep the focused target window
entirely on it. Drive blocks actions on windows that cross the boundary.

The client checks the
granted PipeWire node's serial and matches its KWin output name to one
enabled display. This works with identical logical resolutions even
when KDE omits the position. Size and any reported origin must agree.
Regions, workspaces and unidentified streams cannot supply this proof.
Reconnect after changing the layout, scale or attached displays. The plugin checks the layout generation
and reads presentation time from the shared monitor on every snapshot.

Frame coordinates use the encoded image size. The client maps pixel centers
through the capture region into global logical points, then subtracts the
output origin for portal input. Changing a crop, visible Private regions or
frame dimensions invalidates retained coordinates. Private Background defaults to
[accessible controls](../../README.md#background-controls) without screen
pixels. Private Guide and Drive require the window grant below.
No Private mode falls back to a monitor. Other compositors cannot
supply the required KWin checks.

### Frame freshness and password fields

When a frame cannot be distinguished from a queued image, Freefall
withholds it and requests a repaint from KWin. Cursor updates and stale
frames share one 180 ms wait for newer video. PipeWire must provide
a presentation timestamp. When a target Qt app reports local coordinates,
the active window must be the process’s only visible window. Its accessible
size must match KWin’s client area and the reported coordinate systems
must agree. The mask covers the rounding margin at fractional origins.

### Privacy checks

If sharing pauses, check accessibility and focus a supported field in the
intended app. Close sensitive windows or continue without screen sharing
if the app cannot report its focused control. The client verifies the active
accessibility tree by process and AT-SPI bus owner. It checks up to two
controls at a time within the 300 ms timeout. It reads state and role
information and skips names, field values and text. It masks password
fields independently of the setting for password manager windows.

If the field check fails after capture, the client discards that image.
For a previously verified nonsecure field it can start over once, provided
the focused field, window layout and masks still match. Sharing stays paused
if the client cannot verify the replacement.

When the Freefall launcher has focus, the client masks all of its windows
using KWin bounds, including the command box and Stop. This applies even
when Freefall is normally visible in captures. KWin must identify the focused
window as belonging to the client's parent process. Its class and desktop
file name must both be `ai.freefall.app`. These windows cannot receive
automated input. When a pause warning resizes the launcher, the client
discards the affected frame and checks up to two replacements. Only
a fresh frame with stable window bounds and masks can pass.

KWin supplies window bounds, class and process IDs, a
focus generation and activity counters over the local session bus. These
stay local. The authorized client receives the keyboard layout and its
key codes. The plugin never exports individual keystrokes.

### Private window sharing

Private window capture needs OpenGL compositing and a native Wayland
app. Check the executable and PID in the KWin prompt. Focus that app and
press **Ctrl+Shift+F12** within 30 seconds to approve. Escape declines.
The shortcut also reaches the focused application. Press Escape twice
within one second to revoke. Locking the desktop or disconnecting the
client ends the grant.

KWin renders each approved window separately for the requesting D-Bus
connection. Freefall checks the process start time and matches each window
to an accessible root by its unique size. Freefall masks password fields
before encoding. Sharing pauses if windows have identical sizes, another
Wayland connection owns a window of the same process, a window changes
during capture, or field geometry cannot be verified. Close ambiguous
windows or return to controls-only sharing.

### Stop and physical takeover

The Qt launcher must start the client directly. Its nonactivating Stop
surface must have the title “Freefall Controls”. It must remain visible
while planning or executing in Drive.
Interrupt input on Stop, shortcut loss, cancellation or EOF before waiting
for the session loop. Reset the interrupt only for an explicit restart.
The command-line runner still refuses Drive.

Drive uses a fresh `RemoteDesktop` grant and the shortcut reported by
`GlobalShortcuts`. Esc twice, the stop file and `SIGUSR1` remain available.

The plugin allows one expected virtual event at a time. It compares the
event type and coordinates, button, scroll or key code with the client's
request. Unknown or unexpected input interrupts Drive. KDE can multiplex
remote sessions on one device. An identical simultaneous event cannot
be attributed to a particular remote session. Any extra event interrupts.

### Private Guide and Drive

Use a single display. Both modes check the same KWin connection for
the approved window list, stacking order, active window ID, client
geometry and process lifetime. Keep the selected app focused. Some
apps report only window-relative control positions. Additional windows
can make the focused field ambiguous and pause sharing.

Guide uses the crop origin and scale for projection. Only the active
client area can host ink. Masked fields and windows above the client
reserve space. Opening the panel invalidates old coordinates.

Private Drive requests keyboard and pointer devices without a portal
screen source. It computes relative motion from KWin’s current cursor
position and checks the actual surface again before pressing. A change
of owner, window, field or geometry invalidates pending input. Text
insertion requires the same editable AT-SPI object. Portal delivery
and verification remain separate operations.

### Action approvals

Keep the permission prompt separate from individual decisions. The runner
displays only the matching pending request and cancels it on dismissal.
Drive checks focus while the prompt is open. Before sending approval, it
shares a fresh masked frame so the brain can check for a changed target.
Approval requires a physical click and the same focused target through
delivery, within the original 60-second limit.

If verification fails, Freefall releases held input and refuses the
operation. A failed release or ambiguous delivery ends the grant.
Checks and portal delivery are separate calls, so there is still a race
with a compositor change during delivery.

## Verification and sources

The picker follows the unique selection check from upstream
[#977](https://github.com/walidboulanouar/freefall/pull/977).
The topmost Private target check from
[#1417](https://github.com/walidboulanouar/freefall/pull/1417)
was already present in the shared runner. It does not identify the
owner of a portal stream.

Run the Rust session fixtures, private D-Bus tests and offscreen Qt tests
first. Use only an isolated Plasma Wayland VM for the following checks.

- **Consent** — cancel sharing, then start again and grant keyboard,
  pointer and monitor access. With Private Background, select a single
  visible editor. Check for a blank frame and accessible controls without
  a screen picker or input grant. With Private Guide, decline KWin
  approval, then approve a new session. Check marks before and after
  moving or covering the editor. With Private Drive, grant devices
  only. Switch fields before typing, cover the click destination and
  revoke sharing. Verify no stale action reaches either app.
- **Privacy** — use the default privacy settings and a mock manager with
  the app ID `org.keepassxc.KeePassXC`. Compare a synthetic editor with
  the captured JPEG. Check that the ordinary field stays visible
  and password fields, the manager window
  and the controls are masked. Check again after moving the window.
- **Approval** — keep the editor focused while the controls resize. Check
  the countdown, Cancel, Escape, a deliberate click on Now and a focus
  change before approval.
- **Takeover** — move the VM pointer during a held key and a held button.
  Check releases in the editor. Exercise Stop, double Escape and the
  shortcut reported by GlobalShortcuts. Cover just the right edge of the
  controls with another keep-above window. Drive must refuse input.

The design adapts upstream Freefall PRs
[#2850](https://github.com/walidboulanouar/freefall/pull/2850) for window-bound
decisions, [#1347](https://github.com/walidboulanouar/freefall/pull/1347)
for hit checks and release, [#2832](https://github.com/walidboulanouar/freefall/pull/2832)
for stale focus and [#2868](https://github.com/walidboulanouar/freefall/pull/2868)
for a single accessibility root. The asynchronous decision flow draws on
[#2405](https://github.com/walidboulanouar/freefall/pull/2405),
[#1706](https://github.com/walidboulanouar/freefall/pull/1706) and
[#1916](https://github.com/walidboulanouar/freefall/pull/1916).
The takeover and focus checks draw on [#2506](https://github.com/walidboulanouar/freefall/pull/2506)
and [karma-git's COSMIC work](https://github.com/karma-git/freefall/tree/feat/cosmic-wayland-drive).
KWin supplies the evidence that X11, wlroots and COSMIC integrations cannot
supply on Plasma. No raw device access or shell dialog is used.
[#3564](https://github.com/walidboulanouar/freefall/pull/3564) was a capture
reference only.

## Verify the current app and field

Use the matching plugin and client together. The snapshot now includes
both logical pointer coordinates. An older snapshot pauses sharing.
On each full-screen capture cycle and before a request, Freefall checks
the current window, executable, AT-SPI owner, field and shared output
against the frame. The planner can see the executable basename and
normalized roles. A pointer role requires a matching KWin surface and
an accessible control inside that window. A point query uses frame pixels.
Its role-only answer cannot make an unnamed click safe.

A missing owner, ambiguous focus, changed layout or secure focus clears
the report. Private Background never sends another app's identity or a
desktop pointer hit. The Insert interface supplies a local editable-field
identity for comparison after the user returns. Drive also checks the activation
generation, so returning to an app cannot restore a previous approval.
The client reports a focus change without sending the local identity.
This expires MCP observations even when two fields share a role and
their pixels look the same.

This adapts the state reporting in Rawson08’s
[#1295](https://github.com/walidboulanouar/freefall/pull/1295)
and the focus and role checks in Theskr142’s
[#2832](https://github.com/walidboulanouar/freefall/pull/2832)
and [#2818](https://github.com/walidboulanouar/freefall/pull/2818).
