"""Search the retained tasks. Only fixed command descriptions go to Copy log."""

from datetime import date, datetime
from time import time

from PySide6.QtCore import Qt
from PySide6.QtWidgets import QApplication, QWidget, QVBoxLayout, QLineEdit, QListWidget, QPlainTextEdit, QSplitter

from .settings import button, row, label

ACTIONS = {"wait", "focus", "click", "double", "move", "drag", "scroll", "type", "press", "hold", "release", "open"}
CLOCKS = dict(obs="See", net="Send", inf="Think", disp="Act", app="App", fb="Check")


def log_lines(task):
    for step in task["actions"]:
        clock = step["clock"]
        timing = f"{sum(clock.values()) / 1000:.2f} s" if clock else "No timing"
        outcome = {True: "Succeeded", False: "Failed", None: "No result"}[step["ok"]]
        verb = step["verb"]
        if verb not in ACTIONS:
            continue
        yield f"{verb.capitalize()}   {outcome}   {timing}"


class History(QWidget):
    def __init__(self, replay):
        super().__init__()
        self.setWindowTitle("Freefall History")
        self.resize(780, 520)
        layout = QVBoxLayout(self)
        self.search = QLineEdit(placeholderText="Search tasks", clearButtonEnabled=True)
        self.search.setAccessibleName("Search tasks")
        layout.addWidget(self.search)
        self.rows = QListWidget()
        self.rows.setAccessibleName("Tasks")
        self.detail = QPlainTextEdit(readOnly=True)
        self.detail.setAccessibleName("Task details")
        self.split = QSplitter()
        self.split.addWidget(self.rows)
        self.split.addWidget(self.detail)
        self.split.setChildrenCollapsible(False)
        self.split.setStretchFactor(1, 1)
        layout.addWidget(self.split, 1)
        self.replay = button("Replay in Dry-run", lambda: replay(self.selected))
        self.copy = button("Copy log", self.copy_log, "edit-copy")
        self.notice = label()
        layout.addWidget(row(self.replay, self.copy, None))
        layout.addWidget(self.notice)
        self.tasks = []
        self.selected = None
        self.search.textChanged.connect(self.filter)
        self.rows.currentRowChanged.connect(self.select)
        self.filter()

    def resizeEvent(self, event):
        self.split.setOrientation(Qt.Vertical if self.width() < 600 else Qt.Horizontal)
        super().resizeEvent(event)

    def filter(self):
        query = self.search.text().strip().casefold()
        self.visible_tasks = [t for t in self.tasks if query in t["title"].casefold()]
        self.rows.blockSignals(True)
        self.rows.clear()
        preferred = None
        today = date.today()
        for i, t in enumerate(self.visible_tasks):
            if (self.isVisible() and t is self.selected) or (preferred is None and t["state"] != "active"):
                preferred = i
            start = datetime.fromtimestamp(t["start"])
            day = {0: "Today", 1: "Yesterday"}.get((today - start.date()).days, start.strftime("%x"))
            self.rows.addItem(f"{t['title']}\n{day} {start:%H:%M} · {t['state'].capitalize()}")
        self.rows.setCurrentRow(preferred or 0)
        self.rows.blockSignals(False)
        self.select(self.rows.currentRow())

    def select(self, index):
        self.selected = t = self.visible_tasks[index] if index >= 0 else None
        self.copy.setEnabled(bool(t and t["actions"]))
        self.replay.setEnabled(
            bool(
                t
                and t["state"] in ("done", "stopped")
                and "[typed " not in t["title"]
                and "[redacted]" not in t["title"]
            )
        )
        if not t:
            self.detail.setPlainText("No tasks match your search" if self.search.text().strip() else "No tasks yet")
            return
        elapsed = max(0, t.get("end", time()) - t["start"])
        lines = [t["title"], f"{t['state'].capitalize()} · {t['mode']} · {elapsed:.2f} s", *t["notes"]]
        for n, (action, summary) in enumerate(zip(t["actions"], log_lines(t)), 1):
            lines.append(f"\n{n}. {summary}")
            lines.append(
                " · ".join(
                    f"{name} {action['clock'][key]:.0f} ms" for key, name in CLOCKS.items() if key in action["clock"]
                )
            )
        self.detail.setPlainText("\n".join(lines))

    def copy_log(self):
        QApplication.clipboard().setText("\n".join(log_lines(self.selected)))
        self.notice.setText("Copied step outcomes and timing. Request, notes and arguments omitted.")


def saved_task(task):
    # Command arguments stay in Rust. When a type step may be echoed in
    # another field, omit notes from disk. Keep unrelated requests replayable.
    record = {k: task[k] for k in ("title", "start", "state", "mode", "notes")}
    record["end"] = task.get("end", time())
    record["actions"] = [{k: a[k] for k in ("verb", "ok", "clock")} for a in task["actions"]]
    if any(a["verb"] == "type" for a in task["actions"]):
        record["notes"] = []
    return record


def restored(records):
    tasks = {}
    for i, t in enumerate(records[-200:]):
        if t["state"] in ("queued", "active"):
            t["state"] = "stopped"
        if not all(isinstance(v, str) for v in [t["title"], t["mode"], t["state"], *t["notes"]]):
            raise ValueError
        datetime.fromtimestamp(t["start"])
        if not 0 <= t["end"] < 1e12:
            raise ValueError
        for a in t["actions"]:
            if (
                a["verb"] not in ACTIONS
                or a["ok"] not in (True, False, None)
                or not all(k in CLOCKS and 0 <= v < 1e10 for k, v in a["clock"].items())
            ):
                raise ValueError
        tasks[-1, i] = dict(t, steps=[])
    return tasks
