# Freefall Settings on Plasma

Open **Settings** from the tray or command box. Changes apply immediately.
Changing a session setting stops the current task. **Retry** in General
reconnects. Automatic startup launches a local brain with an ownership
token. With automatic startup off, a separately managed loopback brain
selects the model and supplies its own credentials. Remote endpoints are
unavailable.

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
Local model downloads use the existing
speech-model installer with file verification. They require the
`local-stt` extra on Python 3.12 or 3.13. Voice output and speed
adjustment are unavailable. Plasma makes the final decision on global
shortcut assignments.

The process boundary adapts the isolated launcher and loopback checks in
[PR 1706](https://github.com/walidboulanouar/freefall/pull/1706) and the
credential and session reset cases in
[PR 2405](https://github.com/walidboulanouar/freefall/pull/2405).
The one-shot task flow in [PR 2603](https://github.com/walidboulanouar/freefall/pull/2603)
would lose the persistent session. Run `pytest tests/desktop/test_settings.py`
with the desktop extra. The suite uses simulated wallet responses and
temporary preferences. Verify actual wallet unlock prompts, browser login,
model downloads and shortcut assignment in a Plasma session.
