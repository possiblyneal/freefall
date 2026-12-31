# Linux desktop session

The panel starts one `freefall-linux desktop --brain ws://127.0.0.1:PORT/v1/session` child. Keep its stdin and stdout private. They carry user text and results. Closing stdin ends the session. The regular one-shot CLI keeps its own arguments, handshake and confirmation policy.

## Debian KDE Plasma on Wayland

Build the Linux client with the Cargo feature `pipewire` (Debian packages `libpipewire-0.3-dev`, `pkg-config`, `clang` and `libclang-dev`). Run with PipeWire, WirePlumber, a session D-Bus, `xdg-desktop-portal` and `xdg-desktop-portal-kde`. Install `ai.freefall.app.desktop` for portal registration. The desktop also needs its control and screen privacy prerequisites.

The portal owns the Talk, Open and Stop bindings. The preferred triggers apply to new bindings. Display the returned descriptions, including changes made in System Settings > Shortcuts. A missing binding produces a warning. Drive requires explicit consent and a working Stop binding. A lost shortcut session ends the worker.

Use the current system input or a selected PipeWire source name. Plasma can show the Freefall recording stream. Each hold or Live conversation gets a new stream. A selected source that disappears during capture must never redirect an ongoing recording to another device. Check the input and permissions in System Settings if there is no audio. A stalled stream warns after two seconds and stops after twelve. Freefall discards unfinished push-to-talk audio when the stream stalls or disconnects. A silent stream still supplies samples.

## Panel protocol

Use one JSON object per line. Its `type` identifies the command or event. When launching the brain, pass matching `FREEFALL_OWNER_TOKEN` and `FREEFALL_OWNER_BRAIN` in the worker environment.

Send `start` once. A minimal dry run uses this message.

```json
{"type":"start","mode":"dry-run","private":null}
```

| Start field | Meaning |
| --- | --- |
| `mode` | Required. Use `dry-run`, `guide`, `background` or `drive`. |
| `private_pixels` | Optional boolean for Private Background, off by default. Private Guide and Drive always require fresh KWin approval for windows and dialogs. A lost connection ends window sharing. |
| `private` | App name or null for the selected screen. Private capture fails closed when Wayland cannot verify the owner. |
| `drive_consent` | Set only after the user explicitly allows Drive. Defaults to false. |
| `confirm_risky` | Ask for risky actions by default. |
| `hide_password_managers` | Mask password managers by default. |
| `see_freefall` | Include Freefall in shared frames. Defaults to false. |
| `microphone` | PipeWire source name or null for the system input. |
| `voice_local` | Require local speech and disable Live. Set this for a selected local speech model too. |
| `live_provider` | Live model specification. Defaults to `gemini-live:gemini-live-1`. |
| `talk_shortcut` | Preferred portal trigger for Talk. |
| `open_shortcut` | Preferred portal trigger for Open. |
| `stop_shortcut` | Preferred portal trigger for Stop. |

### Panel commands

| Panel sends | Worker behavior |
| --- | --- |
| `consent` with `id` and `allow` | Echo the active disclosure’s ID. Each prompt has its own ID so a delayed answer cannot authorize another recipient. The first screen frame waits for acceptance. A new Live recipient requires acceptance before recording. |
| `prepare` | In Drive, check the original field before showing the panel. Wait for `open`. |
| `panel_visible` | Tell a newly connected Drive worker that the panel is already visible. No original field is available. |
| `panel_hidden` | Resume Drive capture. The brain waits for a fresh frame before acting. |
| `text` or `insert` with `text` | Submit a request or insert an answer through the brain's normal safety gate. |
| `ptt` with `down` | Hold to talk. Release once to transcribe. Optionally include a verified `pointer` with `x` and `y` on release. Wayland global shortcuts supply no pointer. |
| `live` with `on` | Start or stop continuous voice. Audio waits for the brain's Live acknowledgement. The brain interprets speech, interruption and spoken stop. Replies use text. |
| `confirm` with `id` and `allow` | Answer only the current confirmation. |
| `cancel` | Discard recording, stop work and release input. During setup, initial consent, reconnect or a capture hold, the worker can exit. Handle both `cancelled` and `stopped`. |
| `stop` or EOF | Shut down the worker and release the session. |

### Worker events

| Event | Panel response |
| --- | --- |
| `consent` | Display the disclosure and bind the reply to its `id`. |
| `ready` | Show the disclosure and verification state. Enable the available voice controls. |
| `open` | Present the panel. |
| `shortcuts` | Display the actual bindings returned by the portal. |
| `shortcut_error` | Show the missing binding or portal error. |
| `microphone` | Update the recording indicator and meter from `on`, `live` and `level`. |
| `microphone_warning` | Show the recording warning. |
| `capture_hold` | Pause work while the message is present. Null clears the hold. |
| `confirm` | Show the redacted summary and countdown for this ID. |
| `confirm_closed` | Dismiss the matching prompt. |
| `inserted` | Show the result of the insertion, including dry runs. |
| `cancelled` | Reset task and recording controls. The worker can accept new requests unless it reports `stopped`. |
| `error` | Display the message. |
| `stopped` | Discard the worker. A new session needs a fresh `start`. |

Brain labels, tasks, replies and Live events keep their protocol envelopes. For task progress, `computer.commands` includes only recognized action verbs in `data.cmds[].line`.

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
