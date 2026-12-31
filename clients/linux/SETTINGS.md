# Freefall Settings on Plasma

Open **Settings** from the tray or command box. Changes apply immediately.
Changing a session setting stops the current task. **Retry** in General
reconnects. Automatic startup launches a local brain with an ownership
token. To use another brain, turn off **Start the brain automatically**
and enter its address under **Brain**. The separate brain selects its own
model and supplies its credentials. The desktop sends neither the local
ownership token nor your saved provider keys.

When the brain reports no hosted services, the connection is active.
With automatic startup, **Models** shows the desktop's preferred planner.
For a separately started brain, check that brain's configuration instead.
A proxy or SSH tunnel at a local server address may forward requests
and shared frames to another computer.

Use `wss://brain.example.org:9443/v1/session` with a trusted TLS server.
Use a DNS name or IPv4 address. The port defaults to 443. The certificate
must match the host and chain to a trusted root. Plain `ws://` works only
on loopback. To return to automatic startup, restore
`ws://127.0.0.1:8765/v1/session` before enabling it.

Check the address and reported recipients at every remote connection,
including reconnects. Cancel to stop before sharing. The server receives
shared frames, requests and any transmitted voice. It controls downstream
services and MCP access. Only connect to a brain you trust. Selecting a
local speech model or **Voice stays on this computer** disables remote
microphone input and Live.

**Models** shows the provider, editable model, CLI accounts and key store.
For ChatGPT, use **Sign in to ChatGPT** with a trusted Codex CLI installed.
If the browser stays closed, **Open sign-in page** offers the OpenAI
HTTPS link from the running login. **Cancel** works through the status
check. Verified sign-in selects the plan unless you changed models while
waiting. Each CLI owns its credentials. Claude and Antigravity accounts
still require separate Anthropic and Gemini API keys.

Use **Check again** after changing accounts outside Freefall. This keeps
your model selection and restarts an active, automatically managed
ChatGPT brain so Codex picks up the new account. This covers the cached
login case from [PR 2780](https://github.com/walidboulanouar/freefall/pull/2780).
The status probe follows [PR 1916](https://github.com/walidboulanouar/freefall/pull/1916)
with trusted executable discovery and a deadline.

**Save**, **Replace** and **Remove** use Debian's `libsecret-tools` with
the session Secret Service, including KWallet when it provides that
service. Unlock the wallet if a key is unavailable. Freefall has no
plaintext fallback. Settings stores preferences in Qt's user configuration
directory. API keys go to the owned brain through its environment. The
Rust client gets the owner token and session preferences. A change in
model or sharing scope requires another disclosure. The session also
checks recipients announced by the brain.

**Voice** lists PipeWire sources through `pactl`. Freefall uses the system
default if the selected microphone is missing at startup. Unplugging it
during a recording does not switch that recording to another microphone.
Use **Refresh microphones** after connecting a device. A change of
active input restarts the session.

## Offline recognition

Choose a model such as **parakeet:v3**, **whisper:small** or
**whisper:turbo** in Voice. The installer checks space for missing files
before downloading and checks file hashes before selecting the model.
It requires the `local-stt` extra on Python 3.12 or 3.13.
The selected model overrides the local server switch. Removing it
keeps recognition local using a loopback Whisper server (default
`http://127.0.0.1:8178/v1`). Choose the brain default explicitly to
allow hosted transcription. A separately managed brain controls its
model and language and must confirm local audio when requested.
Live needs hosted microphone audio and stays unavailable with local
recognition. Request text still goes to the planner.

If push to talk needs a fallback, the brain prefers installed models that
support the selected language. Parakeet v3 detects the language itself.
Long Whisper recordings use the pause-based splitting algorithm from
[Theskr142’s PR 2762](https://github.com/walidboulanouar/freefall/pull/2762).
The existing loopback client supports a compatible whisper.cpp server
without the extra CLI fallback in [PR 186](https://github.com/walidboulanouar/freefall/pull/186).

## Spoken replies

Enable **Speak replies** in Voice to hear final answers. Speech starts
off. Pick a voice and rate, then **Play a test reply** without recording.
Talk, Stop, Esc in the panel or settings, another request and session
loss interrupt playback. Live stays text-only. Written replies remain
available if audio fails.

- **On this computer** uses Debian’s `espeak-ng`. Text travels through
  standard input to a private process.
- **OpenAI** asks before enabling cloud speech. It sends reply text
  (the first 4,000 characters of each final reply) or the fixed preview to OpenAI,
  even with local recognition. It uses the OpenAI key from Secret
  Service and streams audio through `pacat` from `pulseaudio-utils`.
  Freefall uses local speech if the key is missing, OpenAI returns no
  audio or `pacat` cannot start. It never replays interrupted audio.

The panel adapts the opt-in and stdin approach in
[PR 1770](https://github.com/walidboulanouar/freefall/pull/1770),
the private queue and stub player tests in
[PR 501](https://github.com/walidboulanouar/freefall/pull/501) and
the interruption cases in [PR 944](https://github.com/walidboulanouar/freefall/pull/944).
It stops only its own player.

## Verification

Plasma makes the final decision on global shortcut assignments.

The process boundary adapts the isolated launcher and loopback checks in
[PR 1706](https://github.com/walidboulanouar/freefall/pull/1706) and the
credential and session reset cases in
[PR 2405](https://github.com/walidboulanouar/freefall/pull/2405).
The one-shot task flow in [PR 2603](https://github.com/walidboulanouar/freefall/pull/2603)
would lose the persistent session. Run `pytest tests/desktop tests/test_whisper_windows.py tests/test_voice_local.py`
with the desktop extra. The suite uses simulated wallet responses and
temporary preferences. Verify actual wallet unlock prompts, browser login,
model downloads and shortcut assignment in a Plasma session.

## Memory

**Memory** starts on, as on Mac. The sharing disclosure names this setting
before the first session. Freefall keeps up to 12 active user requests
and 12 stated preferences, newest first, at most 200 characters each.
The planner can receive up to 1,500 characters after disclosure. Model
tasks, History replay and requests that appear to contain credentials or
typing instructions are excluded from this file. Filtering cannot identify
every secret. While Memory is active the brain can also send recent requests
and results from the current session to the planner for follow-ups.
These can include details omitted from the file.

Turning Memory off retains the file but stops recording and sharing.
**Clear memory** removes `~/.freefall/memory.json`. Both reset the session.
History is independent. If Freefall cannot read the file, it pauses
recording and preserves it. Back it up before repairing or moving it.

The live list and retryable clear warning adapt
[PR 1615](https://github.com/walidboulanouar/freefall/pull/1615).
Preserving unreadable or newer files follows
[PR 2087](https://github.com/walidboulanouar/freefall/pull/2087).

## App Notes

Choose a running executable or enter its exact name. **Add** saves one
line. Select a row to edit or remove it. **Remove all** asks before
deleting every note, including notes added by the CLI. **Refresh**
reloads changes made with `freefall notes`.

Settings uses the local configuration’s `app-notes.json` and the CLI’s
locked, atomic writer. A separately started brain can use a different
store. Edits and **Remove all** affect only the local file.

The planner checks the current app on each turn. During whole-screen
sharing on KDE, Freefall matches the verified active executable to your
notes. In Private mode, the Linux client checks the shared process,
its start time and its executable path. It sends only the executable
filename for matching. The selected model can receive matching notes
even while you work in another app. The typed selector never selects
notes. Replay checks the process again before sending the task.
A missing or stale report, a sharing hold, a disconnect or a restarted
app suppresses notes. The executable name grants no input permission.

The single-suffix regression adapts
[PR 1987](https://github.com/walidboulanouar/freefall/pull/1987).
The Windows path fallback from
[PR 459](https://github.com/walidboulanouar/freefall/pull/459)
stays Windows-only. The separate journal in
[PR 476](https://github.com/walidboulanouar/freefall/pull/476)
would duplicate the CLI store. Its bounds and corrupt-file cases informed
the Memory tests.
