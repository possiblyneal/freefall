# Linux desktop session

The panel starts one `freefall-linux desktop --brain ws://127.0.0.1:PORT/v1/session` child. Keep its stdin and stdout private. They carry user text and results. Closing stdin ends the session. The regular one-shot CLI keeps its own arguments, handshake and confirmation policy.

## Debian KDE Plasma on Wayland

Build the Linux client with the Cargo feature `pipewire` (Debian packages `libpipewire-0.3-dev`, `pkg-config`, `clang` and `libclang-dev`). Run with PipeWire, WirePlumber, a session D-Bus, `xdg-desktop-portal` and `xdg-desktop-portal-kde`. Install `ai.freefall.app.desktop` for portal registration. The desktop also needs its control and screen privacy prerequisites.

The portal owns the Talk, Open and Stop bindings. The preferred triggers apply to new bindings. Display the returned descriptions, including changes made in System Settings > Shortcuts. A missing binding produces a warning. Drive requires explicit consent and a working Stop binding. A lost shortcut session ends the worker.

Use the current system input or a selected PipeWire source name. Plasma can show the Freefall recording stream. Each hold or Live conversation gets a new stream. A selected source that disappears during capture must never redirect an ongoing recording to another device. Check the input and permissions in System Settings if there is no audio. A stalled stream warns after two seconds and stops after twelve. A silent stream still supplies samples.

## Panel protocol

Use one JSON object per line. Send `start` once with `mode` and a nullable `private` app name. Optional settings include `drive_consent`, `confirm_risky`, `hide_password_managers`, `see_freefall`, `microphone`, `voice_local`, `live_provider` and the three preferred triggers `talk_shortcut`, `open_shortcut`, `stop_shortcut`. Set `voice_local` for a selected local speech model too. When launching the brain, pass matching `FREEFALL_OWNER_TOKEN` and `FREEFALL_OWNER_BRAIN` in the worker environment.

| Panel sends | Worker behavior |
| --- | --- |
| `consent` with `id` and `allow` | Echo the active disclosure’s ID. Each prompt has its own ID so a delayed answer cannot authorize another recipient. The first screen frame waits for acceptance. A new Live recipient requires acceptance before recording. |
| `text` or `insert` with `text` | Submit a request or insert an answer through the brain's normal safety gate. |
| `ptt` with `down` | Hold to talk. Release once to transcribe. Optionally include a verified `pointer` with `x` and `y` on release. Wayland global shortcuts supply no pointer. |
| `live` with `on` | Start or stop continuous voice. Audio waits for the brain's Live acknowledgement. The brain interprets speech, interruption and spoken stop. Replies use text. |
| `confirm` with `id` and `allow` | Answer only the current confirmation. |
| `cancel` | Discard recording, stop work, release input and wait for a new user request. |
| `stop` or EOF | Shut down the worker and release the session. |

Wait for `ready` before enabling voice controls. It includes the disclosure message and verification state. Show `shortcuts`, `shortcut_error`, `microphone` (on, live, level), `microphone_warning`, `capture_hold`, `confirm`, `confirm_closed`, `inserted`, `cancelled`, `error` and `stopped` as local events. `open` requests the panel. Brain labels, tasks, replies and Live events keep their protocol envelopes. Confirmation messages hide typed values. For task progress, `computer.commands` includes only recognized action verbs in `data.cmds[].line`.

On `reconnecting`, dismiss prompts and clear recording indicators. After an established connection drops, the worker retries after 0.5, 1, 2, 4 and 8 seconds. It keeps the original capture grant and process binding. It checks recipients again before sharing and emits `reconnected` on success. A stopped session or failed capture cannot restart by reconnecting. Only new text submitted during reconnection can run afterward. Recordings, approvals, commands and requests from the failed session are discarded.

## Offline verification

From the repository root with the project's Python environment active, run

```sh
cargo test --locked --manifest-path clients/Cargo.toml -p freefall-linux --features pipewire
python clients/linux/fixtures/desktop.py clients/target/debug/freefall-linux
```

The Rust loopback tests and Python brain fixture invoke `desktop --fake` with generated PCM, fixture frames and fake input. This switch replaces devices only. Always pair it with a local fixture brain. The Python fixture substitutes the planner and Live provider and uses fake transcription. Neither test requires a microphone or a logged-in desktop. Check compositor dialogs, physical device hotplug and global shortcut conflicts separately on Plasma.

## Upstream references

Adapted the PipeWire input and saved shortcut lookup from [#1916](https://github.com/walidboulanouar/freefall/pull/1916), format validation and Live audio gating from [#1958](https://github.com/walidboulanouar/freefall/pull/1958), and the resident session and shutdown pattern from [#2850](https://github.com/walidboulanouar/freefall/pull/2850). The bridge and synthetic tests also draw on [#2405](https://github.com/walidboulanouar/freefall/pull/2405) and [#1706](https://github.com/walidboulanouar/freefall/pull/1706). This client keeps the fork's safety checks and excludes the upstream permission toggle, raw task logging, spoken output and brain-side control lookup changes.
