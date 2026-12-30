# Freefall Settings on Plasma

Open **Settings** from the tray or command box. Changes apply immediately.
Changing a session setting stops the current task. **Retry** in General
reconnects. Automatic startup launches a local brain with an ownership
token. With automatic startup off, a separately managed loopback brain
selects the model and supplies its own credentials. Remote endpoints are
unavailable.

**Models** shows the provider, editable model, CLI accounts and key store.
For ChatGPT, use **Sign in to ChatGPT** with a trusted Codex CLI installed.
Freefall checks sign-in status after login. The CLI owns its credentials.
Use **Check again** after changing accounts outside Freefall.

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

Choose a language and download **whisper:small** or **whisper:turbo**
in Voice. The installer checks file hashes before selecting the model.
It requires the `local-stt` extra on Python 3.12 or 3.13.
The selected model overrides the local server switch. Removing it
keeps recognition local using a loopback Whisper server (default
`http://127.0.0.1:8178/v1`). Choose the brain default explicitly to
allow hosted transcription. A separately managed brain controls its
model and language and must confirm local audio when requested.
Live needs hosted microphone audio and stays unavailable with local
recognition. Request text still goes to the planner.

Long Whisper recordings use pause-based splitting adapted from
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
