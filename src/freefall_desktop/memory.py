"""Small, user-controlled planner context, separate from replay history."""

from datetime import datetime, timezone
import re
import string

from PySide6.QtCore import QObject, Signal, QLockFile

from freefall.redact import redact
from . import storage


def sensitive_request(text):
    # A typing verb needs a payload. "Sort files by type" has none.
    return re.search(r"password|passcode|api[ _-]?key|secret|token|\b(type|write|typing|paste)\b\s*\S", text, re.I)


def clean(text):
    text = " ".join(text.split())
    if redact(text) != text or sensitive_request(text):
        return ""
    words = []
    for word in text.split():
        core = word.strip(string.punctuation)
        if len(core) >= 20 and any(c.isdigit() for c in core) and any(c.isalpha() for c in core):
            continue
        words.append(word)
    return " ".join(words)[:200].rstrip()


def preference(task):
    lower = task.casefold()
    for prefix in ("remember that ", "remember: ", "remember "):
        if lower.startswith(prefix):
            return clean(task[len(prefix) :])
    if lower.startswith(
        ("i prefer ", "i always ", "i never ", "i like ", "i use ", "call me ", "always ", "never ", "my name is ")
    ):
        return task
    return ""


class Memory(QObject):
    changed = Signal()

    def __init__(self, directory):
        super().__init__()
        self.path = directory / "memory.json"
        self.tasks, self.preferences = {}, {}
        self.warning = ""
        self.unreadable = False
        try:
            self.snapshot = storage.read(self.path, None)
            data = self.snapshot if self.snapshot is not None else dict(version=1, tasks=[], preferences=[])
            if self.snapshot is None and self.path.exists():
                raise ValueError
            if type(data["version"]) is not int or data["version"] != 1:
                raise ValueError
            for key, entries in (("tasks", self.tasks), ("preferences", self.preferences)):
                if not isinstance(data[key], list) or len(data[key]) > 12:
                    raise ValueError
                for entry in data[key]:
                    text = entry["text"]
                    datetime.fromisoformat(entry["at"])
                    if not isinstance(text, str) or not text or clean(text) != text:
                        raise ValueError
                    entries[text] = entry["at"]
        except (OSError, KeyError, TypeError, ValueError, RecursionError):
            self.tasks.clear()
            self.preferences.clear()
            self.unreadable = True
            self.warning = "Memory paused. Back up and repair or move memory.json, then reopen Freefall."

    @property
    def context(self):
        parts = []
        if self.preferences:
            parts.append("Stated preferences: " + " | ".join(self.preferences))
        if self.tasks:
            parts.append("Recent tasks (newest first): " + " | ".join(self.tasks))
        return "\n".join(parts)[:1500]

    def replace(self, data):
        lock = QLockFile(str(self.path) + ".lock")
        if not lock.tryLock(0):
            raise OSError("Memory is busy")
        try:
            if storage.read(self.path, None) != self.snapshot or (self.snapshot is None and self.path.exists()):
                self.tasks.clear()
                self.preferences.clear()
                self.unreadable = True
                self.warning = "Memory changed outside Freefall. Reopen Freefall to reload it."
                return False
            if data is None:
                self.path.unlink(missing_ok=True)
            else:
                storage.write(self.path, data)
            self.snapshot = data
            return True
        finally:
            lock.unlock()

    def record(self, text):
        task = clean(text)
        if self.warning or not task:
            return
        now = datetime.now(timezone.utc).isoformat(timespec="seconds").replace("+00:00", "Z")

        def recent(entries, value):
            if not value:
                return entries
            rest = [(k, v) for k, v in entries.items() if k.casefold() != value.casefold()]
            return dict([(value, now), *rest[:11]])

        tasks = recent(self.tasks, task)
        preferences = recent(self.preferences, preference(task))

        def rows(entries):
            return [dict(text=k, at=v) for k, v in entries.items()]

        try:
            if self.replace(dict(version=1, tasks=rows(tasks), preferences=rows(preferences))):
                self.tasks, self.preferences = tasks, preferences
        except (OSError, ValueError, RecursionError):
            self.warning = "Recording paused. Could not save memory. Check folder permissions and reopen Freefall."
        self.changed.emit()

    def clear(self):
        if self.unreadable:
            return
        self.tasks.clear()
        self.preferences.clear()
        try:
            if self.replace(None):
                self.warning = ""
        except (OSError, ValueError, RecursionError):
            self.warning = "Could not clear the saved file. Retry before closing Freefall."
        self.changed.emit()
