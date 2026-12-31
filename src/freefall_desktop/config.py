"""Desktop preferences and the Secret Service boundary."""

import ipaddress
import re
import json
import os
import subprocess
from http.client import HTTPConnection, HTTPException
from socket import SHUT_RDWR
from threading import Timer
from pathlib import Path

from PySide6.QtCore import QObject, QSettings, QThread, Signal
from time import monotonic

from freefall import accounts, first_model
from .memory import Memory

PROVIDERS = dict(
    openrouter="OpenRouter",
    openai="OpenAI",
    anthropic="Anthropic",
    gemini="Gemini",
    deepseek="DeepSeek",
    ollama="Local",
    chatgpt="ChatGPT plan",
    fake="Demo",
)
KEYS = {v: v.upper() + "_API_KEY" for v, _ in first_model.STATIC_DEFAULTS}
MODES = {
    "dry-run": "Shows what it would do. Nothing is clicked.",
    "background": "Opens apps, folders and links. Other actions need a verified Private app. Your pointer stays put.",
    "drive": "Uses your real mouse and keyboard. Move to take over.",
    "guide": "Explains, points and draws. You do the clicking; it never acts.",
}
DEFAULTS = dict(
    mode="background",
    drive_consent=False,
    chosen=False,
    remember=True,
    drive_step=False,
    private=False,
    private_pixels=False,
    app="",
    auto=True,
    brain="ws://127.0.0.1:8765/v1/session",
    confirm_risky=True,
    countdown_s=3,
    hide_password_managers=True,
    voice_local=False,
    speak=False,
    voice_engine="system",
    voice_name="",
    voice_rate=50,
    language="",
    speech_model="",
    microphone="",
    live_provider="gemini-live:gemini-live-1",
    talk_shortcut="CTRL+space",
    open_shortcut="SHIFT+LOGO+space",
    stop_shortcut="LOGO+Escape",
    provider="fake",
    before_plan="openrouter",
    share="",
    speed=1,
    see_freefall=False,
    see_drawings=False,
    companion=True,
)


def remote_url(url):
    match = re.fullmatch(r"wss://([a-zA-Z0-9.-]{1,253})(?::([0-9]{1,5}))?/v1/session", url)
    if not match or not 1 <= int(match[2] or 443) <= 65535:
        return False
    host = match[1]
    if re.fullmatch(r"[0-9.]+", host):
        try:
            ipaddress.IPv4Address(host)
        except ValueError:
            return False
    return all(1 <= len(part) <= 63 and not part.startswith("-") and not part.endswith("-") for part in host.split("."))


def clean_env():
    return {
        k: v
        for k, v in os.environ.items()
        if not k.upper().endswith("_API_KEY")
        and not k.startswith(("FREEFALL_OWNER_", "FREEFALL_APP_KEYS", "FREEFALL_EXIT_WITH_APP"))
    }


def secret(account, value=None, *, remove=False):
    """No plaintext fallback. Store a replacement in one operation."""
    if account not in KEYS.values():
        raise ValueError("Unknown account")
    save = value is not None
    if save and (remove or not value.strip() or "\0" in value):
        return None
    action = ["store", "--label=Freefall " + account] if save else ["clear" if remove else "lookup"]
    thread = QThread.currentThread()
    if thread.isInterruptionRequested():
        return None
    try:
        with subprocess.Popen(
            ["/usr/bin/secret-tool", *action, "application", "ai.freefall.app", "account", account],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            env=clean_env(),
        ) as proc:
            data = value.strip().encode() if save else b""
            deadline = monotonic() + 30
            while not thread.isInterruptionRequested() and monotonic() < deadline:
                try:
                    output, diagnostic = proc.communicate(input=data, timeout=0.15)
                except subprocess.TimeoutExpired:
                    data = None
                    continue
                if proc.returncode:
                    # No matching item exits silently. Never display a tool diagnostic.
                    if diagnostic or proc.returncode != 1:
                        raise OSError
                    return None
                return True if save or remove else output.decode().strip() or None
            proc.kill()
            raise OSError
    except (OSError, subprocess.SubprocessError, UnicodeError):
        if not save and not remove:
            raise OSError("Could not read Secret Service. Unlock your wallet and try again.") from None
        return None


def pulled():
    conn = HTTPConnection("127.0.0.1", 11434, timeout=1)

    # The socket timeout alone restarts with each byte from a slow server.
    def interrupt(sock):
        try:
            sock.shutdown(SHUT_RDWR)
        except OSError:
            pass

    deadline = None
    try:
        conn.connect()
        deadline = Timer(1, interrupt, args=(conn.sock,))
        deadline.start()
        conn.request("GET", "/api/tags")
        return [
            m["name"] for m in json.loads(conn.getresponse().read(1048576))["models"] if isinstance(m.get("name"), str)
        ]
    except (OSError, HTTPException, ValueError, TypeError, KeyError, AttributeError):
        return []
    finally:
        if deadline:
            deadline.cancel()
        conn.close()


def discover():
    try:
        saved = {v for v, k in KEYS.items() if secret(k)}
    except OSError:
        saved = set()
    if QThread.currentThread().isInterruptionRequested():
        return None
    states = accounts.detect(env=clean_env())
    spec = first_model.pick(saved.__contains__, lambda: states["codex"] == accounts.SIGNED_IN, pulled)
    return saved, states, spec


def microphones():
    try:
        out = subprocess.check_output(
            ["/usr/bin/pactl", "--format=json", "list", "sources"], timeout=2, stderr=subprocess.DEVNULL
        )
        return {s["name"]: s["description"] for s in json.loads(out) if not s["name"].endswith(".monitor")}
    except (OSError, subprocess.SubprocessError, ValueError, KeyError, TypeError):
        return {}


def applications():
    names = set()
    for proc in Path("/proc").glob("[0-9]*"):
        try:
            if proc.stat().st_uid == os.getuid():
                names.add((proc / "exe").readlink().name)
        except OSError:
            continue
    return sorted(names, key=str.casefold)


class Preferences(QObject):
    selection_changed = Signal()
    accounts_changed = Signal()

    def __init__(self, store=None):
        super().__init__()
        self.store = store or QSettings("Freefall", "Freefall")
        self.custom_store = store is not None
        self.directory = Path(store.fileName()).parent if store is not None else Path.home() / ".freefall"
        self.memory = Memory(self.directory)
        self.saved = set()
        self.accounts = {}
        self.devices = {}

    def __getitem__(self, key):
        default = DEFAULTS[key]
        if key == "speed":
            return {"0": 0, "1": 1, "2": 2}.get(str(self.store.value(key, default)), default)
        if isinstance(default, bool):
            raw = self.store.value(key, default)
            return {"true": True, "false": False}.get(str(raw).lower(), default)
        value = self.store.value(key, default, type=type(default))
        if (key == "provider" and value not in PROVIDERS) or (key == "mode" and value not in MODES):
            return default
        return value

    def set(self, key, value):
        if key not in DEFAULTS:
            raise KeyError(key)
        if key == "mode":
            if value not in MODES or (value == "drive" and not self["drive_consent"]):
                return
            self.store.setValue("chosen", True)
        if key == "drive_consent":
            if not value and self["mode"] == "drive":
                self.store.setValue("mode", "background")
            if value and not self["chosen"]:
                self.store.setValue("mode", "drive")
        self.store.setValue(key, value)

    @property
    def model(self):
        vendor = self["provider"]
        default = first_model.default_model(vendor) or {
            "ollama": first_model.LOCAL_DEFAULT,
            "fake": "demo",
            "chatgpt": "default",
        }.get(vendor, "")
        return self.store.value("models/" + vendor, "", type=str).strip() or default

    def select(self, vendor, model=None):
        if vendor not in PROVIDERS:
            raise ValueError("Unknown provider")
        if vendor == "chatgpt" and self["provider"] != "chatgpt":
            self.set("before_plan", self["provider"])
        self.set("provider", vendor)
        if model is not None:
            self.store.setValue("models/" + vendor, model.strip())
        self.selection_changed.emit()

    @property
    def mode(self):
        mode = self["mode"]
        if not self.remote and self["provider"] == "fake" and mode != "guide":
            return "dry-run"
        if mode == "drive" and not self["drive_consent"]:
            return "background"
        return mode

    @property
    def remote(self):
        return not self["auto"] and remote_url(self["brain"])

    @property
    def voice_local(self):
        return bool(self["speech_model"]) or self["voice_local"]

    def start(self):
        from freefall.audio.local_speech import MODELS

        if self["speech_model"] and self["speech_model"] not in MODELS:
            raise ValueError("Unknown speech model. Choose a model in Settings > Voice.")
        private = self["app"].strip() if self["private"] else None
        if private == "":
            raise ValueError("Pick an app to share in Private mode.")
        fields = {
            k: self[k]
            for k in (
                "drive_consent",
                "confirm_risky",
                "hide_password_managers",
                "live_provider",
                "talk_shortcut",
                "open_shortcut",
                "stop_shortcut",
                "see_freefall",
                "speed",
            )
        }
        return dict(
            type="start",
            mode=self.mode,
            see_drawings=self.mode == "guide" and not private and self["see_drawings"],
            private=private,
            private_pixels=bool(
                private and (self.mode in ("guide", "drive") or (self["private_pixels"] and self.mode == "background"))
            ),
            microphone=self["microphone"] if self["microphone"] in self.devices else None,
            voice_local=self.voice_local,
            speak=False,
            countdown_s=max(1, min(10, self["countdown_s"])),
            **fields,
        )

    def consent_summary(self):
        scope = "Only " + self["app"] + "’s windows" if self["private"] else "Every window on the display you share"
        scope += " and app controls"
        if self["private"] and self.mode == "background":
            scope = f"Only {self['app']}’s accessible controls (one window, no screen pixels)"
            if self["private_pixels"]:
                scope = f"After KWin approval, pixels and controls of {self['app']}’s windows and dialogs"
        elif self["private"] and self.mode in ("guide", "drive"):
            scope = f"After KWin approval, pixels of {self['app']}’s windows and dialogs"
        summary = f"{scope}, including covered text, can be sent to the brain."
        if self["private"] and self.mode in ("guide", "drive"):
            summary += " Focus the app and press Ctrl+Shift+F12 to approve this session. Press Esc twice to stop."
        if not (self.remote and self.voice_local):
            summary += " Your voice is shared while you talk or use Live."
        summary += "\n\n"
        summary += (
            "Selected model: " + PROVIDERS[self["provider"]] + " (" + self.model + ")"
            if self["auto"]
            else ("Remote brain " + self["brain"] if self.remote else "A brain you started")
            + " manages the model and keys."
        )
        summary += "\nMCP clients with access to the brain can see shared frames and request actions."
        summary += "\nFreefall will confirm the recipients before sharing."
        if self["remember"]:
            summary += "\nMemory is on. Recent requests, results and stated preferences may reach the selected model. Change this in Settings > Memory."
        if not self["hide_password_managers"]:
            summary += "\nPassword manager windows are visible."
        if self.mode == "guide":
            if self["private"] or not self["see_drawings"]:
                summary += "\nGuide drawings and Freefall windows stay hidden."
            else:
                summary += "\nGuide drawings can appear on the shared screen."
        if self["see_freefall"] and not self["private"] and (self.mode != "guide" or self["see_drawings"]):
            summary += "\nFreefall windows are visible."
        if self.voice_local:
            summary += (
                "\nMicrophone and Live are off for a remote brain."
                if self.remote
                else "\nVoice stays on this computer. Live is off."
            )
        return summary

    def key_vendors(self):
        vendors = {self["provider"]}
        if not self.voice_local:
            vendors.add("openai")
        if not self.voice_local and self["live_provider"].startswith("gemini"):
            vendors.add("gemini")
        return vendors & KEYS.keys()

    def keys(self):
        return {KEYS[v]: value for v in self.key_vendors() if (value := secret(KEYS[v]))}
