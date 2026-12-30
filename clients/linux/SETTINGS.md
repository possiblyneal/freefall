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

The planner checks the current app on each turn. Applying notes on KDE
requires a Linux client that reports the verified active executable
during whole-screen sharing. Until that support lands, you can manage
notes here but the planner omits them. A missing or stale report, a
capture hold or Private mode also suppresses notes. The executable name
grants no input permission.

The single-suffix regression adapts
[PR 1987](https://github.com/walidboulanouar/freefall/pull/1987).
The Windows path fallback from
[PR 459](https://github.com/walidboulanouar/freefall/pull/459)
stays Windows-only. The separate journal in
[PR 476](https://github.com/walidboulanouar/freefall/pull/476)
would duplicate the CLI store. Its bounds and corrupt-file cases informed
the Memory tests.
