//! One client session with the brain: send frames and element tables, run the
//! brain's commands through the mode gate, answer confirmations and queries.
//!
//! Defaults are the safe ones: dry-run mode (plan, post nothing), full-screen
//! capture unless the user picks Private mode, confirmations denied by a
//! client without UI, Esc twice stops everything.

mod background;
mod desktop;

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};

use crate::backend::{AxAction, Backends, FieldEdit, TypedCheck};
use crate::lines::{self, Line};
use crate::media::{self, MediaKind};
use crate::owner;
use crate::plan::{self, Mapping};
use crate::privacy::{self, AxNode, CaptureScope, FrameGuard, TargetBinding};
use crate::protocol::brain::AxFocus;
use crate::protocol::*;
use crate::safety::{self, ConfirmPolicy, Decision, InputArbiter, UserEvent};
use crate::transport::{Incoming, Transport, deadline_after};
use crate::typed::{confirmation_summary, without_typed_text};

#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// `client` in session.create, e.g. "freefall-windows/0.2".
    pub client_name: String,
    pub mode: Mode,
    pub scope: CaptureScope,
    pub drive_consent: bool,
    pub confirm: ConfirmPolicy,
    /// `platform` in session.create (macos, windows, linux): the brain plans
    /// ctrl shortcuts on Windows and Linux. From the client name by default.
    pub platform: Option<String>,
    /// The token the launcher started the brain with. Set: `start` sends
    /// the owner proof and fails unless the brain proves the same token, so
    /// nothing is captured for a program that only holds the port.
    pub owner_token: Option<String>,
    /// Black out password manager windows in every frame (on by default;
    /// `--show-password-managers` turns it off).
    pub hide_password_managers: bool,
}

impl ClientConfig {
    pub fn new(client_name: &str) -> Self {
        ClientConfig {
            client_name: client_name.to_string(),
            mode: Mode::DryRun,
            scope: CaptureScope::FullScreen { display: 1 },
            drive_consent: false,
            confirm: ConfirmPolicy::Deny,
            platform: platform_of(client_name).map(str::to_string),
            owner_token: None,
            hide_password_managers: true,
        }
    }
}

/// `start` with an owner token, when the brain did not prove it holds it.
pub const NOT_OURS: &str = "brain not verified: the program at the brain's address did not prove it is the brain \
     this launch started, so nothing was sent. Another program may hold the port; close Freefall and start it again";

/// The brain's close reason when it serves only the app that started it
/// (in the brain's server/__init__.py).
const OWNER_ONLY_REASON: &str = "serves only the app that started it";

/// Said instead of a bare close when another Freefall's brain holds the port.
pub const ANOTHER_FREEFALL: &str = "another Freefall is running, and its brain serves only the Freefall that started it, \
     so this run sent nothing. Close that Freefall first (on Windows, the \"Freefall brain\" window on the taskbar), \
     then start Freefall again";

fn closed(reason: Option<String>) -> String {
    match reason {
        Some(r) => format!("brain closed the session: {r}"),
        None => "brain closed the session".into(),
    }
}

/// A session refused because another Freefall started the brain gets the
/// plain words; any other error stays as it is.
fn another_freefall(error: String) -> String {
    if error.contains(OWNER_ONLY_REASON) {
        ANOTHER_FREEFALL.into()
    } else {
        error
    }
}

/// Drains the user's input since the last call (the OS monitor).
pub type UserMonitor = Box<dyn FnMut() -> Vec<UserEvent>>;

/// Names the planner and users give the apps the real set shares, by the
/// process name a session binds (`--private`): the planner writes
/// `open "Calculator"` for the `CalculatorApp` it sees. Only decides whether
/// an `open` names the app already shared; it never widens what is shared.
const APP_NAMES: [(&str, &[&str]); 7] = [
    ("calculatorapp", &["calculator", "calc", "calculatrice"]),
    (
        "systemsettings",
        &["settings", "windows settings", "paramètres", "parametres"],
    ),
    (
        "explorer",
        &[
            "file explorer",
            "windows explorer",
            "explorateur de fichiers",
            "explorateur",
        ],
    ),
    ("notepad", &["bloc-notes", "bloc notes"]),
    ("gnome-calculator", &["calculator"]),
    ("gnome-text-editor", &["text editor"]),
    ("nautilus", &["files"]),
];

/// Whether `open "name"` names the app bound as `target`.
fn names_app(name: &str, target: &str) -> bool {
    let norm = |s: &str| {
        // `--private C:\Windows\System32\notepad.exe` is the app `notepad`.
        let s = s.trim().rsplit(['\\', '/']).next().unwrap_or_default().to_lowercase();
        let s = s.strip_suffix(".exe").unwrap_or(&s).to_string();
        s.strip_prefix("the ").unwrap_or(&s).trim().to_string()
    };
    let (name, target) = (norm(name), norm(target));
    name == target
        || APP_NAMES
            .iter()
            .any(|(process, names)| *process == target && names.contains(&name.as_str()))
}

/// A key name as the planner reads it: Return or Space, under any alias.
fn submit_key(key: &str) -> Option<&'static str> {
    match key {
        "return" | "enter" | "ret" | "↩" => Some("return"),
        "space" | "spacebar" => Some("space"),
        _ => None,
    }
}

/// Lines whose keys go into the focused field: typing, Return with any
/// modifiers (Ctrl+Return can submit a form), Space with Shift at most
/// (Ctrl+Space and Win+Space are shortcuts), pressed or held.
fn into_focused_field(line: &Line) -> bool {
    match line {
        Line::Type { .. } => true,
        Line::Press { keys } => {
            keys.iter().any(|k| submit_key(k) == Some("return"))
                || (keys.iter().any(|k| submit_key(k) == Some("space"))
                    && keys.iter().all(|k| submit_key(k) == Some("space") || k == "shift"))
        }
        Line::Hold { key } => submit_key(key).is_some(),
        _ => false,
    }
}

/// Typed text that leaves the field (Tab, backtab, Escape or another control
/// character but a line break) and then types or presses more.
fn leaves_field_then_types(line: &Line) -> bool {
    let Line::Type { text } = line else {
        return false;
    };
    let breaks = ['\n', '\r'];
    match text
        .char_indices()
        .find(|(_, ch)| ch.is_control() && !breaks.contains(ch))
    {
        Some((i, ch)) => text[i + ch.len_utf8()..]
            .chars()
            .any(|c| breaks.contains(&c) || !c.is_control()),
        None => false,
    }
}

/// Frames a pointer line can still name. Frames go out up to 4 times a
/// second and a model can think for a minute, so a click planned on any of
/// these still maps (public #2741). Only a mapping is kept (about 40 bytes a
/// frame). In full-screen Drive mode the input backend checks that the window
/// and control under the point are still the ones of that frame before it
/// clicks (`Input::check_frame`); Private and Background mode stay on the
/// bound target.
pub const KEEP_FRAMES: usize = 256;
/// Frames keys and text into a password field may still name: the newest 16,
/// as before KEEP_FRAMES was raised. Credentials are only typed against a
/// frame the user just saw.
pub const SECRET_KEEP_FRAMES: usize = 16;
const KEEP_TABLES: usize = 8;
/// How long after a command a focus read is sent again: the brain counts a
/// `client.state` focus only once it arrives 1.2 s after a line that may
/// have moved focus (`FOCUS_REPORT_LAG_S` in server/dispatch.py), plus room
/// for the result to reach it.
pub const FOCUS_SETTLE: Duration = Duration::from_millis(1500);

const POINTER_REFUSAL_HINT: &str =
    "Background pointer input refused. Check that the requested point is inside the target window and unobstructed.";
const KEYBOARD_REFUSAL_HINT: &str = "Background keyboard/text input refused. Check that the target window is still open and the intended field is selected.";

struct InputRefusal {
    cmd_id: String,
    hint: &'static str,
}

/// A posted line's `observed` with its typed-text read-back (public #3454):
/// `verified: true` when a fresh read showed the text, `verified: false` and
/// `unverified: <reason>` when the text went out but nothing showed that it
/// arrived. Absent when the line typed nothing the backend reads back.
fn typed_observed(mut observed: Value, check: Option<TypedCheck>) -> Value {
    match check {
        Some(TypedCheck::Verified) => observed["verified"] = json!(true),
        Some(TypedCheck::Unverified(why)) => {
            observed["verified"] = json!(false);
            observed["unverified"] = json!(why);
        }
        None => {}
    }
    observed
}

/// Only attribute refusals when the plan identifies exactly one input family.
fn refusal_hint(events: &[plan::PlannedEvent]) -> Option<&'static str> {
    let (mut pointer, mut keys) = (false, false);
    for e in events {
        match e {
            plan::PlannedEvent::MouseMove { .. }
            | plan::PlannedEvent::MouseDown { .. }
            | plan::PlannedEvent::MouseUp { .. }
            | plan::PlannedEvent::Scroll { .. } => pointer = true,
            plan::PlannedEvent::KeyDown { .. }
            | plan::PlannedEvent::KeyUp { .. }
            | plan::PlannedEvent::Unicode { .. } => keys = true,
            plan::PlannedEvent::Sleep { .. } => {}
        }
    }
    match (pointer, keys) {
        (true, false) => Some(POINTER_REFUSAL_HINT),
        (false, true) => Some(KEYBOARD_REFUSAL_HINT),
        _ => None,
    }
}

fn near(e: &AxElement, [x, y, w, h]: [i64; 4]) -> bool {
    e.x.abs_diff(x) <= 1 && e.y.abs_diff(y) <= 1 && e.w.abs_diff(w) <= 1 && e.h.abs_diff(h) <= 1
}

/// Both positions must identify the same single row in both snapshots.
/// A field halfway between two previous fields could be either one.
fn unique_target<'a>(
    before: &privacy::ActionTable,
    now: &'a privacy::ActionTable,
    requested: &AxElement,
) -> Option<&'a AxElement> {
    let same = |e: &AxElement| {
        e.role == requested.role
            && e.title == requested.title
            && e.label == requested.label
            && e.placeholder == requested.placeholder
            && e.id == requested.id
    };
    let rect = |e: &AxElement| [e.x, e.y, e.w, e.h];
    let current = now.elements.iter().find(|e| same(e) && near(requested, rect(e)))?;
    let overlaps = |bounds| near(requested, bounds) || near(current, bounds);
    for (snapshot, selected) in [(before, requested), (now, current)] {
        if snapshot
            .elements
            .iter()
            .any(|e| e.n != selected.n && same(e) && overlaps(rect(e)))
        {
            return None;
        }
        // Unlisted rows have no saved names. Treat a matching role and
        // location as ambiguous without retaining any more private text.
        if snapshot
            .omitted
            .iter()
            .any(|(role, bounds)| *role == requested.role && overlaps(*bounds))
        {
            return None;
        }
    }
    if before.identities.get(requested.n? as usize - 1)? != now.identities.get(current.n? as usize - 1)? {
        return None;
    }
    Some(current)
}

enum BackgroundField {
    Bound(ElementRef),
    Selected(ElementRef),
    Range(ElementRef),
}

// One desktop session per client process. The stdin reader can stop a
// synchronous post even when the main session loop cannot pump yet.
static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// Synchronous OS backends already recheck input_interrupted immediately
// before a write. Include this command's deadline in those checks, even
// after a slow accessibility or launcher lookup.
thread_local! {
    static ACTION_DEADLINE: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

struct ActionScope(Option<Instant>);

impl Drop for ActionScope {
    fn drop(&mut self) {
        ACTION_DEADLINE.set(self.0);
    }
}

pub fn interrupt_input() {
    INTERRUPTED.store(true, std::sync::atomic::Ordering::Release);
}

pub fn input_interrupted() -> bool {
    INTERRUPTED.load(std::sync::atomic::Ordering::Acquire)
        || ACTION_DEADLINE.get().is_some_and(|end| Instant::now() >= end)
}

const CONFIRM_TIMEOUT: Duration = Duration::from_secs(60);

struct Approval {
    command: String,
    focus: String,
    start: Instant,
}

struct Question {
    id: String,
    start: Instant,
    command: Option<String>,
    focus: Option<String>,
    press: Option<u64>,
    clicked: bool,
}

pub struct Client<T: Transport> {
    interactive: bool,
    guide_layer: Option<bool>,
    guide_escape: bool,
    window_deadline: Option<Instant>,
    takeover_pending: bool,
    requires_decision: std::collections::HashSet<String>,
    dispatched: std::collections::HashSet<String>,
    pending: Option<Question>,
    approved: Option<Approval>,
    refresh_before_capture: bool,
    frame_focus: VecDeque<(u32, String)>,
    pending_insert: Option<(String, String)>,
    insert_approval: Option<(String, Instant)>,
    asked: std::collections::HashSet<String>,
    pub cfg: ClientConfig,
    t: T,
    b: Backends,
    started: Instant,
    ids: u64,
    pub session: Option<String>,
    seq: u32,
    frames: VecDeque<(u32, Mapping)>,
    /// Only ax.query needs the mask, and it always uses the newest frame.
    last_keep: Option<Vec<[f64; 4]>>,
    guard: FrameGuard,
    private_program: Option<std::path::PathBuf>,
    tables: VecDeque<(String, privacy::ActionTable)>,
    table_since: u32,
    /// The gate-only rows and frame size also have to match for `unchanged`.
    last_table_context: Option<(Vec<AxElement>, [u32; 2])>,
    table_serial: u32,
    // Consumed by the next line, including a rejected line. Never posted as keys.
    field: Option<BackgroundField>,
    arbiter: InputArbiter,
    /// Successful Background actions not yet answered with a fresh frame (public #549).
    background_actions: u8,
    /// Commands not finished yet, the running one first.
    queue: VecDeque<WireCommand>,
    /// When the `wait` at the front of the queue is over.
    wake: Option<Instant>,
    // GTK coalesces activations of the same button during its animation.
    button_presses: Vec<(AxElement, Instant)>,
    /// Results not sent yet.
    finished: Vec<CommandResult>,
    opened_app: Option<String>,
    open_task: Option<String>,
    stopped: bool,
    capture_failed: bool,
    /// The OS user-input monitor (low-level hooks on Windows), polled between
    /// brain messages and before every command, so takeover and Esc twice
    /// fire while a batch runs.
    monitor: Option<UserMonitor>,
    /// The last pixel click this client posted, with the frame it was in:
    /// a password field under it has focus for the `type` after it.
    clicked: Option<((i64, i64), Mapping)>,
    /// The last element line acted on a password field (`focus #N`,
    /// `press #N`, a confirmed `type #N`).
    secure_focus: bool,
    /// Local-only notes (never sent to the brain or a model).
    pub log: Vec<String>,
    pub said: Vec<String>,
    pub labels: Vec<String>,
    pub results: Vec<CommandResult>,
    /// One sanitized description per Linux dry-run result, in dispatch order.
    pub(crate) previews: Vec<(bool, String)>,
    /// Local Windows diagnostics, kept separate from the session log and wire results.
    refusals: Vec<InputRefusal>,
    /// The id of the last command this client ran (`ax_focus.after_cmd`).
    last_ran: Option<String>,
    /// When it ran, and whether the focus read since was sent once that long
    /// ago that the brain counts it (`FOCUS_SETTLE`).
    last_ran_at: Option<Instant>,
    focus_settled: bool,
    /// The `ax_focus` of the last `client.state` sent (None: none, as before
    /// the first report).
    reported_focus: Option<AxFocus>,
    // Keep the window and AT-SPI identity local, even when two fields
    // have indistinguishable pixels and the same public role.
    reported_desktop: Option<String>,
    /// What [`Client::keep_alive`] read and did not act on, oldest first;
    /// `pump` hands it over before reading the socket again.
    unread: VecDeque<Result<Incoming, String>>,
    /// The hold reported in `client.state` while the Private-mode target has
    /// no window on screen: the reason and since when (public #3401).
    frames_held: Option<(String, f64)>,
    /// The brain accepts region-delta frames (`session.created.screen_delta`)
    /// and this backend can send them.
    screen_delta: bool,
}

const PANEL_VISIBLE: &str = "Waiting for the command panel to close";

/// `frames_held` while the Private-mode target has no window on screen. X11
/// and Windows list a minimized window and one on another desktop alike.
pub const WINDOW_AWAY: &str = "the window is minimized or on another desktop";

/// Messages `keep_alive` holds at most; past that it stops reading (TCP holds
/// the brain back) until `pump` catches up.
const KEEP_UNREAD: usize = 256;

impl<T: Transport> Client<T> {
    pub fn new(cfg: ClientConfig, t: T, b: Backends) -> Self {
        let guard = FrameGuard::new(&cfg.scope);
        let private_program = cfg
            .scope
            .binding()
            .filter(|_| cfg.platform.as_deref() == Some("linux"))
            .and_then(|target| b.probe.executable(target.pid));
        Client {
            interactive: false,
            guide_layer: None,
            guide_escape: false,
            window_deadline: None,
            takeover_pending: false,
            requires_decision: Default::default(),
            dispatched: Default::default(),
            pending: None,
            approved: None,
            refresh_before_capture: false,
            frame_focus: VecDeque::new(),
            pending_insert: None,
            insert_approval: None,
            asked: Default::default(),
            cfg,
            t,
            b,
            started: Instant::now(),
            ids: 0,
            session: None,
            seq: 0,
            frames: VecDeque::new(),
            last_keep: None,
            guard,
            private_program,
            tables: VecDeque::new(),
            table_since: 0,
            last_table_context: None,
            table_serial: 0,
            field: None,
            arbiter: InputArbiter::new(),
            background_actions: 0,
            queue: VecDeque::new(),
            wake: None,
            button_presses: Vec::new(),
            finished: Vec::new(),
            opened_app: None,
            open_task: None,
            stopped: false,
            capture_failed: false,
            monitor: None,
            clicked: None,
            secure_focus: false,
            log: Vec::new(),
            said: Vec::new(),
            labels: Vec::new(),
            results: Vec::new(),
            previews: Vec::new(),
            refusals: Vec::new(),
            last_ran: None,
            last_ran_at: None,
            focus_settled: true,
            reported_focus: None,
            reported_desktop: None,
            unread: VecDeque::new(),
            frames_held: None,
            screen_delta: false,
        }
    }

    /// Read the brain socket for up to `timeout` without acting on anything:
    /// reading is what answers the brain's keepalive pings (the WebSocket
    /// library sends the pong on its next read). What arrives is held for
    /// `pump`, so a wait outside the session loop (the consent question) keeps
    /// the session open and acts on nothing before the user said yes. Stops
    /// reading once the brain closed or the socket failed.
    pub fn keep_alive(&mut self, timeout: Duration) {
        if self.unread.len() >= KEEP_UNREAD || matches!(self.unread.back(), Some(Ok(Incoming::Closed)) | Some(Err(_))) {
            return;
        }
        match self.t.recv(timeout) {
            Ok(None) => {}
            Ok(Some(m)) => self.unread.push_back(Ok(m)),
            Err(e) => self.unread.push_back(Err(e)),
        }
    }

    pub fn now(&self) -> f64 {
        self.started.elapsed().as_secs_f64()
    }

    pub fn stopped(&self) -> bool {
        self.stopped
    }

    fn record_action(&mut self) {
        if self.cfg.mode == Mode::Background {
            self.background_actions = self.background_actions.saturating_add(1);
        }
    }

    /// Successful Background actions since the last call, including those
    /// before a refusal (public #549: each gets a fresh frame).
    pub(crate) fn take_background_actions(&mut self) -> u8 {
        std::mem::take(&mut self.background_actions)
    }

    fn send(&mut self, kind: &str, data: &impl Serialize) -> Result<(), String> {
        self.ids += 1;
        let text = encode(kind, self.session.as_deref(), self.now(), self.ids, data);
        self.check_window_deadline()?;
        self.t.send_text(text)
    }

    fn binding(&self) -> Option<TargetBinding> {
        self.cfg.scope.binding()
    }

    /// Send `session.create` and wait for `session.created`.
    pub fn start(&mut self, timeout: Duration) -> Result<SessionCreated, String> {
        self.handshake(timeout, None, || false)
    }

    fn handshake(
        &mut self,
        timeout: Duration,
        desktop_confirmations: Option<bool>,
        cancelled: impl Fn() -> bool,
    ) -> Result<SessionCreated, String> {
        let mut modes = vec![Mode::DryRun];
        if self.cfg.mode != Mode::DryRun {
            modes.push(self.cfg.mode);
        }
        let target_app = match &self.cfg.scope {
            CaptureScope::Private { name, .. } => Some(name.clone()),
            CaptureScope::FullScreen { .. } => None,
        };
        let mut capabilities = vec![CAPABILITIES[0].to_string()];
        if target_app.is_some() {
            capabilities.push(CAPABILITIES[1].to_string()); // element tables need a bound target
        }
        if target_app.is_none() && self.b.capture.supports_context() {
            capabilities.push("ax.hit".into());
        }
        if self.b.capture.supports_delta() {
            capabilities.push(SCREEN_DELTA.to_string());
        }
        // The brain uses the first display until the frame metadata arrives.
        let mut displays = self.b.capture.displays();
        if self.cfg.platform.as_deref() == Some("windows")
            && let CaptureScope::Private { display, .. } = self.cfg.scope
            && let Some(index) = displays.iter().position(|d| d.id == display)
        {
            displays[..=index].rotate_right(1);
        }
        if desktop_confirmations.is_some() {
            if let Some(visible) = self.guide_layer {
                capabilities.push("draw.guide".into());
                if visible && target_app.is_none() {
                    capabilities.push("draw.visible".into());
                }
            }
            capabilities.extend(["live".into(), "say.stream".into()]);
        }
        let mut create = SessionCreate {
            client: self.cfg.client_name.clone(),
            displays,
            modes,
            mode: self.cfg.mode,
            input_backend: if self.cfg.mode.posts_nothing() {
                "dry-run".into()
            } else {
                self.b.input.name().into()
            },
            target_app,
            capabilities,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            platform: self.cfg.platform.clone(),
            owner_nonce: None,
            owner_proof: None,
        };
        let mut expected = None;
        if let Some(token) = &self.cfg.owner_token {
            let nonce = owner::random_hex()?;
            create.owner_proof = Some(owner::proof(token, owner::Role::App, &nonce));
            expected = Some(owner::proof(token, owner::Role::Brain, &nonce));
            create.owner_nonce = Some(nonce);
        }
        if let Some(confirm) = desktop_confirmations {
            let mut data = json!(create);
            data["capture"] = json!(if create.target_app.is_some() { "app" } else { "screen" });
            if !confirm {
                data["confirmations"] = json!(false);
            }
            self.send(ev::SESSION_CREATE, &data)?;
        } else {
            self.send(ev::SESSION_CREATE, &create)?;
        }
        // No arithmetic that can panic (public #3210): a huge timeout does
        // not overflow the deadline, and the time left is zero, not a panic,
        // when the deadline passes between the check and the subtraction.
        let deadline = deadline_after(timeout);
        let left = || deadline.saturating_duration_since(Instant::now());
        if expected.is_none() && desktop_confirmations.is_none() {
            while Instant::now() < deadline {
                let event = self.pump(left()).map_err(another_freefall)?;
                if let Some(BrainEvent::SessionCreated(c)) = event {
                    return Ok(c);
                }
            }
            return Err("no session.created from the brain".into());
        };
        // Until the brain proves the token, nothing it sends is acted on:
        // only session.created is read and every other event is dropped (no
        // command runs, no element table or confirmation reply goes out), as
        // in the Mac app. A brain started with a token closes a session that
        // does not prove it; one that does not answer is no more ours.
        while Instant::now() < deadline {
            if cancelled() {
                return Err("Session stopped".into());
            }
            let poll = if desktop_confirmations.is_some() {
                left().min(Duration::from_millis(50))
            } else {
                left()
            };
            let text = match self.t.recv(poll) {
                Ok(None) | Ok(Some(Incoming::Binary(_))) => continue,
                Ok(Some(Incoming::Text(t))) => t,
                Ok(Some(Incoming::Closed)) => {
                    let why = closed(self.t.close_reason());
                    return Err(another_freefall(format!("{NOT_OURS} ({why})")));
                }
                Err(e) => return Err(format!("{NOT_OURS} ({e})")),
            };
            let Ok(BrainEvent::SessionCreated(c)) = BrainEvent::parse(&text) else {
                continue;
            };
            if let Some(expected) = &expected
                && !c.owner_proof.as_deref().is_some_and(|p| owner::matches(p, expected))
            {
                return Err(NOT_OURS.into());
            }
            self.handle(&BrainEvent::SessionCreated(c.clone()))?;
            return Ok(c);
        }
        Err(format!("{NOT_OURS} (no session.created from the brain)"))
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), String> {
        if self.cfg.mode == Mode::Background
            && self.tables.back().is_some_and(|(_, table)| table.elements.is_empty())
            && let Some(hint) = self.b.ax.empty_table_hint()
        {
            return Err(hint.into());
        }
        self.report_desktop()?;
        self.send(ev::INPUT_TEXT_APPEND, &json!({ "text": text }))
    }

    pub fn private_visual_bounds(&self) -> Option<[f64; 4]> {
        self.binding()?;
        self.b.capture.private_visual_bounds()
    }

    /// Local desktop IPC only. A Private crop is not proof of a window's
    /// global position. Never project it onto the underlying monitor.
    pub fn visual_frame(&self, seq: u32) -> Option<(Mapping, Vec<[f64; 4]>)> {
        if self.stopped
            || self.pending.is_some()
            || (self.binding().is_some() && (self.cfg.mode != Mode::Guide || self.private_visual_bounds().is_none()))
            || self.frames_held.is_some()
            || self.b.capture.privacy_hold().is_some()
        {
            return None;
        }
        let (_, map) = self.frames.iter().find(|(s, _)| *s == seq)?;
        let (_, original) = self.frame_focus.iter().find(|(s, _)| *s == seq)?;
        let (focus, reserved) = self.b.capture.visual_context()?;
        (original == &focus).then_some((*map, reserved))
    }

    /// Discard displayed marks when a new capture loses their source.
    pub fn visual_current(&self, seq: u32) -> bool {
        if self.binding().is_some() {
            return self.visual_frame(seq).is_some();
        }
        self.frames
            .back()
            .zip(self.frame_focus.back())
            .is_some_and(|((latest, _), (s, focus))| {
                latest == s && self.frame_focus.iter().any(|(n, f)| *n == seq && f == focus)
            })
    }

    fn discard_frame_context(&mut self) {
        self.frames.clear();
        self.frame_focus.clear();
        self.tables.clear();
        self.reported_focus = None;
        self.last_table_context = None;
        self.last_keep = None;
    }

    fn invalidate_input_target(&mut self) {
        self.release_input();
        self.discard_frame_context();
        self.b.capture.request_fresh_frame();
        self.approved = None;
    }

    fn lost_confirmation_focus(&mut self) -> Result<(), String> {
        self.invalidate_input_target();
        self.cancel_confirmation()
    }

    pub(crate) fn start_private_sequence(&mut self, budget: Duration) -> Result<(), String> {
        if self.window_deadline.is_some() {
            return Err("Private window approval already used".into());
        }
        self.window_deadline = Some(deadline_after(budget));
        Ok(())
    }

    // A slow capture or command batch can overrun the outer polling loop.
    fn check_window_deadline(&self) -> Result<(), String> {
        if self.window_deadline.is_some_and(|end| Instant::now() >= end) {
            return Err("Private window session expired".into());
        }
        Ok(())
    }

    pub(crate) fn capture_private_request(&mut self) -> Result<(), String> {
        self.check_window_deadline()?;
        if !self.queue.is_empty() || !self.finished.is_empty() || self.pending.is_some() {
            return Err("Private window session still has pending commands".into());
        }
        if self.poll_user()? != Decision::Ignore || self.stopped || self.capture_revoked() {
            return Err("Private window session stopped".into());
        }
        self.discard_frame_context();
        self.b.capture.request_fresh_frame();
        if !self.capture_once()? || self.poll_user()? != Decision::Ignore || self.stopped {
            return Err("Private window session needs a fresh verified frame".into());
        }
        Ok(())
    }

    /// Capture and send one frame if the scope allows it, then the target's
    /// element table (Private mode). Returns whether a frame was sent.
    pub fn capture_once(&mut self) -> Result<bool, String> {
        if self.stopped || self.guard.tripped().is_some() {
            return Ok(false);
        }
        // The Wayland prompt changes the overlay geometry. Check the
        // field throughout, but defer new images until the decision.
        if self
            .approved
            .as_ref()
            .is_some_and(|a| a.start.elapsed() >= CONFIRM_TIMEOUT)
        {
            self.approved = None;
        }
        if let Some(focus) = self
            .pending
            .as_ref()
            .and_then(|q| q.focus.as_ref())
            .or_else(|| self.approved.as_ref().map(|a| &a.focus))
        {
            if self.b.capture.focus_identity().ok().flatten().as_ref() != Some(focus) {
                self.lost_confirmation_focus()?;
                return Ok(false);
            }
            if self.pending.as_ref().is_some_and(|q| !q.clicked) {
                return Ok(false);
            }
        }
        let sent = self.publish_frame()?;
        if self.pending.as_ref().is_some_and(|q| q.clicked) {
            self.finish_drive_decision(sent)?;
        }
        Ok(sent)
    }

    fn hold_for_privacy(&mut self) -> Result<bool, String> {
        if let Some(reason) = self.b.capture.privacy_hold() {
            self.release_input();
            self.discard_frame_context();
            self.cancel_confirmation()?;
            if self.frames_held.as_ref().map(|(why, _)| why.as_str()) != Some(reason) {
                self.frames_held = Some((reason.into(), self.now()));
                self.send_state(self.b.input.held(), Point { x: 0.0, y: 0.0 }, None)?;
            }
            return Ok(true);
        }
        Ok(false)
    }

    fn publish_frame(&mut self) -> Result<bool, String> {
        // The command panel and approval overlay can resize. Start a
        // fresh verification interval before publishing any more pixels.
        if std::mem::take(&mut self.refresh_before_capture) {
            self.b.capture.request_fresh_frame();
        }
        // Live layout first (#748): bounds, windows and input must agree
        // with the OS right now, not with startup coordinates.
        self.b.capture.refresh();
        if self.b.capture.unchanged() {
            self.report_desktop()?;
            return Ok(false);
        }
        let display = self.cfg.scope.display();
        let bounds = self.b.capture.display_bounds(display).ok_or("unknown display")?;
        let windows = self.b.capture.windows();
        let mut plan = match privacy::plan_capture(&self.cfg.scope, bounds, &windows) {
            Ok(p) => p,
            Err(why) => {
                self.discard_frame_context();
                self.log.push(format!("no frame: {why:?}"));
                // Tell the brain at once: its last picture is old now. Its
                // settle waits 1.5 s after an action and the next turn
                // starts right after, so a later report came too late for
                // a window minimized just after a press (public #3401).
                if self.frames_held.is_none() {
                    self.frames_held = Some((WINDOW_AWAY.into(), self.now()));
                    let held = self.b.input.held();
                    self.send_state(held, Point { x: 0.0, y: 0.0 }, None)?;
                }
                return Ok(false);
            }
        };
        if self.cfg.hide_password_managers {
            // Read before the grab; the backend reads again after it (CapturePlan::hidden_after_grab).
            plan.hide = privacy::hidden_rects(
                &self.b.capture.password_manager_windows_for(plan.target_pid),
                plan.region,
            );
            plan.hide_password_managers = true;
        }
        // Buffered pixels may predate the last action, even across multiple grabs.
        let grab_started = Instant::now();
        let grab = if self.screen_delta {
            // No delta may refer to a frame from before a hold or a change of scope.
            if self.frames.back().is_none_or(|(_, m)| m.region != plan.region)
                || self.last_keep != plan.keep
                || self.pending.is_some()
            {
                self.b.capture.reset_delta();
            }
            self.b.capture.grab_changed(display, &plan)
        } else {
            self.b.capture.grab(display, &plan).map(Some)
        };
        if self.hold_for_privacy()? {
            return Ok(false);
        }
        let Some(frame) = grab.inspect_err(|_| self.capture_failed = true)? else {
            self.report_desktop()?;
            return Ok(false);
        };
        let captured = frame
            .captured
            .unwrap_or(grab_started)
            .saturating_duration_since(self.started)
            .as_secs_f64();
        let focus = self.b.capture.frame_focus_identity();
        if !self.guard.allow(frame.owner, self.b.probe.as_ref()) {
            if self.private_program.is_some() {
                self.send_state(self.b.input.held(), Point { x: 0., y: 0. }, None)?;
            }
            self.log
                .push(format!("capture stopped: {}", self.guard.tripped().unwrap_or("guard")));
            return Ok(false);
        }
        if self.frames_held.take().is_some() && !self.has_desktop_context() {
            // The clear goes out before the frame: the brain counts only
            // frames that arrive after it as fresh.
            let held = self.b.input.held();
            self.send_state(held, Point { x: 0.0, y: 0.0 }, None)?;
        }
        let mapping = Mapping {
            region: plan.region,
            frame: [frame.width, frame.height],
        };
        if self.frames.back().is_some_and(|(_, old)| old != &mapping) || self.last_keep != plan.keep {
            self.discard_frame_context();
        }
        self.seq += 1;
        let seq = self.seq;
        // Linux checks window ownership but cannot compare a control with
        // its original frame. Retain the shorter full-screen Drive limit.
        let keep = if self.cfg.platform.as_deref() == Some("linux") && self.checks_frame_layout() {
            128
        } else {
            KEEP_FRAMES
        };
        if let Some(focus) = focus {
            self.frame_focus.push_back((seq, focus));
            if self.frame_focus.len() > keep {
                self.frame_focus.pop_front();
            }
        }
        self.report_desktop()?;
        let size = [frame.width, frame.height];
        let ts = self.now();
        let bytes = match frame.delta {
            Some(rect) => media::encode_delta(ts, seq, rect, &frame.jpeg),
            None => media::encode(MediaKind::ScreenFrame, ts, seq, &frame.jpeg),
        };
        self.check_window_deadline()?;
        self.t.send_binary(bytes)?;
        let private = plan.keep.is_some();
        let meta = FrameMeta {
            seq,
            width: frame.width,
            height: frame.height,
            display,
            scale: frame.width as f64 / plan.region[2],
            changed_rect: frame.changed_rect,
            region: private.then_some(plan.region),
            windows: plan.windows,
            captured: Some(captured),
        };
        self.send(ev::FRAME_META, &meta)?;
        self.frames.push_back((seq, mapping));
        self.last_keep = plan.keep;
        while self.frames.len() > keep {
            self.frames.pop_front();
        }
        if self.checks_frame_layout() {
            let oldest = self.frames.front().map_or(seq, |(s, _)| *s);
            self.b.input.frame_sent(seq, oldest);
        }
        if let Some(target) = self.binding() {
            self.send_table(target, seq, plan.region, size, frame.captured.is_some())?;
        }
        Ok(self.frames_held.is_none())
    }

    fn send_table(
        &mut self,
        target: TargetBinding,
        seq: u32,
        region: [f64; 4],
        size: [u32; 2],
        buffered: bool,
    ) -> Result<(), String> {
        let tree = self.b.ax.tree(target, region, size)?;
        // A compositor grant can expire during the accessibility walk.
        if self.hold_for_privacy()? {
            return Ok(());
        }
        // A quiet Wayland stream can reuse pixels that predate this read.
        let read_t = (buffered && self.cfg.mode == Mode::Background).then(|| self.now());
        self.report_focus(&tree, target)?;
        let snapshot = privacy::action_table(self.b.ax.as_ref(), &tree, target, size);
        let offscreen = privacy::gate_table(&tree, target, size, &snapshot.elements);
        if let Some((table, previous)) = self.tables.back()
            && *previous == snapshot
            && self
                .last_table_context
                .as_ref()
                .is_some_and(|(gate, frame)| *gate == offscreen && *frame == size)
        {
            let table = table.clone();
            return self.send(
                ev::AX_ELEMENTS,
                &AxElements {
                    table,
                    frame_seq: seq,
                    frame: size,
                    app: None,
                    covered: None,
                    elements: None,
                    truncated: None,
                    unchanged: Some(true),
                    offscreen: None,
                    read_t: None,
                    menu_bar: None,
                },
            );
        }
        self.table_since = seq;
        self.table_serial += 1;
        let table = format!("t{}", self.table_serial);
        let elements = snapshot.elements.clone();
        let truncated = !snapshot.omitted.is_empty();
        self.tables.push_back((table.clone(), snapshot));
        while self.tables.len() > KEEP_TABLES {
            self.tables.pop_front();
        }
        self.last_table_context = Some((offscreen.clone(), size));
        self.send(
            ev::AX_ELEMENTS,
            &AxElements {
                table,
                frame_seq: seq,
                frame: size,
                app: None,
                covered: None,
                elements: Some(elements),
                truncated: truncated.then_some(true),
                unchanged: None,
                offscreen: (!offscreen.is_empty()).then_some(offscreen),
                read_t,
                menu_bar: None,
            },
        )
    }

    /// Receive and handle at most one message, and carry on after a `wait`
    /// that is over. Returns early when a `wait` ends before `timeout`.
    pub fn pump(&mut self, timeout: Duration) -> Result<Option<BrainEvent>, String> {
        self.pump_observing(timeout, |_| {})
    }

    /// Observe UI payloads after validation and local handling. Sensitive
    /// commands and confirmations are available only in the typed result.
    pub fn pump_observing(
        &mut self,
        timeout: Duration,
        observe: impl FnOnce(&str),
    ) -> Result<Option<BrainEvent>, String> {
        self.pump_once(timeout, observe).inspect_err(|_| {
            self.approved = None;
            self.pending = None;
            self.queue.clear();
            self.wake = None;
            self.release_input();
        })
    }

    fn pump_once(&mut self, timeout: Duration, observe: impl FnOnce(&str)) -> Result<Option<BrainEvent>, String> {
        if self
            .pending
            .as_ref()
            .is_some_and(|q| q.start.elapsed() >= CONFIRM_TIMEOUT)
        {
            self.cancel_confirmation()?;
        }
        let left = |t: Instant| t.saturating_duration_since(Instant::now());
        let timeout = self.wake.map_or(timeout, |t| timeout.min(left(t)));
        let incoming = match self.unread.pop_front() {
            Some(unread) => Some(unread?),
            None => self.t.recv(timeout)?,
        };
        let text = match incoming {
            // Only when nothing has arrived: a stop already sent comes first.
            None => return self.run_queue().map(|_| None),
            Some(Incoming::Binary(_)) => return Ok(None), // agent voice: not in this skeleton
            Some(Incoming::Closed) => return Err(closed(self.t.close_reason())),
            Some(Incoming::Text(t)) => t,
        };
        let mut event = BrainEvent::parse(&text)?;
        self.handle(&event)?;
        if self.interactive
            && let BrainEvent::ConfirmRequest(request) = &mut event
        {
            if self.pending.is_none() {
                return Ok(None);
            }
            request.summary = confirmation_summary(&request.summary);
        }
        if !matches!(
            event,
            BrainEvent::Commands(_)
                | BrainEvent::ConfirmRequest(_)
                | BrainEvent::AxQuery(_)
                | BrainEvent::SessionCreated(_)
        ) {
            observe(&text);
        }
        Ok(Some(event))
    }

    pub fn interrupt_input() {
        interrupt_input();
    }

    pub fn reset_input_interrupt() {
        INTERRUPTED.store(false, std::sync::atomic::Ordering::Release);
    }

    pub fn pending_confirmation_id(&self) -> Option<&str> {
        self.pending.as_ref().map(|q| q.id.as_str())
    }

    /// A capture fault must interrupt work. A local panel transition
    /// only asks the brain to wait for the next verified frame.
    pub fn capture_hold(&self) -> Option<&str> {
        self.frames_held
            .as_ref()
            .map(|(reason, _)| reason.as_str())
            .filter(|why| *why != PANEL_VISIBLE)
    }

    pub fn enable_interactive_confirmations(&mut self) {
        self.interactive = true;
    }

    pub fn cancel_confirmation(&mut self) -> Result<(), String> {
        self.approved = None;
        if let Some(Question { id: confirm_id, .. }) = self.pending.take() {
            self.pending_insert = None;
            self.send(
                ev::CONFIRM_REPLY,
                &ConfirmReply {
                    confirm_id,
                    approved: false,
                },
            )?;
        }
        Ok(())
    }

    pub fn answer_confirmation(&mut self, id: &str, allow: bool) -> Result<(), String> {
        self.poll_user()?;
        let Some(q) = self.pending.as_mut() else { return Ok(()) };
        if q.id != id {
            return Ok(());
        }
        let age = q.start.elapsed();
        if allow && age < Duration::from_secs(1) {
            return Ok(());
        }
        let mut approved =
            allow && !self.takeover_pending && !self.stopped && !input_interrupted() && age < CONFIRM_TIMEOUT;
        // Bind an approval to both the window and the command. Never
        // reactivate a window on the user's behalf (upstream #2850).
        if let Some(focus) = &q.focus {
            if self.b.capture.focus_identity().ok().flatten().as_ref() != Some(focus) {
                return self.lost_confirmation_focus();
            }
            approved = approved
                && q.press.zip(self.b.capture.user_press()).is_some_and(|(a, b)| b > a)
                && q.start.elapsed() < CONFIRM_TIMEOUT
                && !input_interrupted();
        }
        if !approved {
            self.pending_insert = None;
        }
        if self.cfg.mode == Mode::Background && self.pending_insert.is_some() {
            self.insert_approval = q
                .command
                .clone()
                .filter(|id| approved && id.starts_with("insert_"))
                .map(|id| (id, q.start));
        }
        if approved && self.cfg.mode == Mode::Drive {
            // Let the overlay resize. The next capture tick publishes
            // the pixels the brain needs for its stale-target check.
            q.clicked = true;
            return Ok(());
        }
        self.pending = None;
        self.send(
            ev::CONFIRM_REPLY,
            &ConfirmReply {
                confirm_id: id.to_owned(),
                approved,
            },
        )
    }

    fn finish_drive_decision(&mut self, sent: bool) -> Result<(), String> {
        self.poll_user()?;
        let Some(q) = &self.pending else { return Ok(()) };
        // The prompt itself resizes the overlay. Compare the editable
        // field only after capturing the new scene. The normal Drive
        // checks still pin focus throughout the decision.
        if sent && q.command.as_deref().is_some_and(|id| id.starts_with("insert_")) {
            let original = self.pending_insert.as_ref().map(|(field, _)| field);
            if original.is_none()
                || self.b.capture.focused_password() != Some(false)
                || self.b.capture.editable_focus_identity().ok().flatten().as_ref() != original
            {
                return self.lost_confirmation_focus();
            }
        }
        if sent
            && let (Some(command), Some(focus)) = (&q.command, &q.focus)
            && self.b.capture.frame_focus_identity() == q.focus
            && self.b.capture.focus_identity().ok().flatten() == q.focus
            && q.start.elapsed() < CONFIRM_TIMEOUT
            && !input_interrupted()
        {
            self.approved = Some(Approval {
                command: command.clone(),
                focus: focus.clone(),
                start: q.start,
            });
            let confirm_id = q.id.clone();
            self.pending = None;
            return self.send(
                ev::CONFIRM_REPLY,
                &ConfirmReply {
                    confirm_id,
                    approved: true,
                },
            );
        }
        self.lost_confirmation_focus()
    }

    fn handle(&mut self, event: &BrainEvent) -> Result<(), String> {
        match event {
            BrainEvent::SessionCreated(c) => {
                self.session = Some(c.session.clone());
                self.screen_delta = c.screen_delta.unwrap_or(false) && self.b.capture.supports_delta();
            }
            BrainEvent::Label(l) => {
                if matches!(l.label.as_str(), "Paused" | "Listening") {
                    // The task ended. As on macOS, what is left never runs and
                    // nothing stays held; the brain forgets its holds here too.
                    self.takeover_pending = false;
                    self.approved = None;
                    self.pending_insert = None;
                    self.queue.clear();
                    self.wake = None;
                    self.release_input();
                }
                if self.pending.is_some() && !matches!(l.label.as_str(), "Waiting" | "Waiting for you") {
                    self.cancel_confirmation()?;
                }
                self.labels.push(l.label.clone());
            }
            BrainEvent::Say(s) => self.said.push(s.text.clone()),
            BrainEvent::Error(e) => {
                self.pending_insert = None;
                self.release_input();
                self.queue.clear();
                self.wake = None;
                self.cancel_confirmation()?;
                self.log
                    .push(without_typed_text(&format!("brain error {}: {}", e.code, e.message)));
            }
            BrainEvent::Commands(c) => {
                self.queue.extend(c.cmds.iter().cloned().map(|mut cmd| {
                    if self.cfg.mode == Mode::Guide && cmd.seq.is_none() && cmd.frame_seq.is_none() {
                        cmd.frame_seq = c.frame_seq;
                    }
                    cmd
                }));
                self.run_queue()?;
            }
            BrainEvent::ConfirmRequest(r) => {
                if self.interactive {
                    let held = !self.b.input.held().is_empty();
                    if held {
                        self.release_input();
                    }
                    self.cancel_confirmation()?;
                    if let Some(cmd) = &r.cmd_id {
                        self.requires_decision.insert(cmd.clone());
                    }
                    if !held
                        && !self.takeover_pending
                        && !self.stopped
                        && !input_interrupted()
                        && !r.confirm_id.is_empty()
                        && self.asked.insert(r.confirm_id.clone())
                        && let Ok(focus) = self.b.capture.focus_identity()
                        && (self.cfg.mode != Mode::Drive || (self.cfg.drive_consent && focus.is_some()))
                        && (focus.is_none()
                            || r.cmd_id
                                .as_ref()
                                .is_some_and(|id| !id.is_empty() && !self.dispatched.contains(id)))
                    {
                        self.refresh_before_capture |= focus.is_some();
                        self.pending = Some(Question {
                            id: r.confirm_id.clone(),
                            start: Instant::now(),
                            command: r.cmd_id.clone(),
                            focus,
                            press: self.b.capture.user_press(),
                            clicked: false,
                        });
                        return Ok(());
                    }
                }
                let approved = !self.interactive && self.cfg.confirm == ConfirmPolicy::Approve && !self.stopped;
                // The summary is the line asked about: a typed value prints as its length.
                self.log
                    .push(format!("confirm {:?}: {}", approved, confirmation_summary(&r.summary)));
                self.send(
                    ev::CONFIRM_REPLY,
                    &ConfirmReply {
                        confirm_id: r.confirm_id.clone(),
                        approved,
                    },
                )?;
            }
            BrainEvent::AxQuery(q) => {
                let mut result = AxResult {
                    query_id: q.query_id.clone(),
                    app: None,
                    elements: vec![],
                    frame: None,
                    windows: None,
                    hit: None,
                    table: None,
                };
                if self.b.capture.privacy_hold().is_some() {
                    self.discard_frame_context();
                    return self.send(ev::AX_RESULT, &result);
                }
                if let Some([x, y]) = q.point {
                    if q.app.is_none()
                        && self.has_desktop_context()
                        && self.frames_held.is_none()
                        && let Some(&(seq, m)) = self.frames.back()
                        && Some(seq) == q.frame_seq
                        && let Ok(point) = m.to_global(x, y)
                        && let Some(ctx) = self.desktop_context(Some(point))
                        && let Some((role, rect)) = ctx.hit
                    {
                        let [left, top, w, h] = m.mask_rect(rect);
                        if (left as i64..i64::from(left + w)).contains(&x)
                            && (top as i64..i64::from(top + h)).contains(&y)
                        {
                            result.frame = Some(m.frame);
                            result.app = Some(ctx.app);
                            result.hit = Some(AxElement {
                                role,
                                x: left.into(),
                                y: top.into(),
                                w: w.into(),
                                h: h.into(),
                                ..Default::default()
                            });
                        }
                    }
                    return self.send(ev::AX_RESULT, &result);
                }
                // Only the bound target's elements; without one, nothing (no other app is read).
                let (elements, frame, windows) = match (self.binding(), self.frames.back()) {
                    (Some(target), Some((_, m))) => {
                        let tree = self.b.ax.tree(target, m.region, m.frame)?;
                        if self.b.capture.privacy_hold().is_some() {
                            self.discard_frame_context();
                            return self.send(ev::AX_RESULT, &result);
                        }
                        let windows = self
                            .last_keep
                            .as_ref()
                            .map(|rects| rects.iter().map(|&r| m.mask_rect(r)).collect());
                        (privacy::element_table(&tree, target, m.frame).0, Some(m.frame), windows)
                    }
                    _ => (Vec::new(), None, None),
                };
                let app = match &self.cfg.scope {
                    CaptureScope::Private { name, .. } => Some(name.clone()),
                    CaptureScope::FullScreen { .. } => None,
                };
                self.send(
                    ev::AX_RESULT,
                    &AxResult {
                        hit: None,
                        query_id: q.query_id.clone(),
                        app,
                        elements,
                        frame,
                        windows,
                        table: None,
                    },
                )?;
            }
            BrainEvent::TaskUpdated(task) => {
                let id = task
                    .task_id
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| task.task_id.to_string());
                if task.state == "active" && self.open_task.as_ref() != Some(&id) {
                    self.open_task = Some(id);
                    self.field = None;
                    self.opened_app = None;
                } else if matches!(task.state.as_str(), "done" | "failed" | "stopped")
                    && self.open_task.as_ref() == Some(&id)
                {
                    self.open_task = None;
                    self.field = None;
                    self.opened_app = None;
                }
            }
            BrainEvent::Other(_) => {}
        }
        Ok(())
    }

    /// Run queued commands up to a `wait` that is not over, and send their
    /// results. It never sleeps: frames, queries and stop go on meanwhile.
    fn run_queue(&mut self) -> Result<(), String> {
        while let Some(c) = self.queue.front().cloned() {
            // The user moves first: a takeover or Esc twice since the last
            // command NACKs the rest, which then never run.
            if self.poll_user()? != Decision::Ignore {
                break;
            }
            let parsed = lines::parse(&c.line);
            if let Ok(Line::Wait { ms }) = parsed
                && !self.stopped
            {
                let now = Instant::now();
                if now < *self.wake.get_or_insert(now + Duration::from_millis(ms)) {
                    break;
                }
                self.wake = None;
            }
            if let Some(reference) = &c.element
                && let Ok(Line::PressElement { n }) = lines::parse(&c.line)
                && n == reference.n
                && let Some((_, table)) = self.tables.iter().find(|(id, _)| *id == reference.table)
                && let Some(button) = table.elements.iter().find(|e| e.n == Some(n))
            {
                let now = Instant::now();
                self.button_presses.retain(|(_, until)| *until > now);
                // A refreshed table can renumber the same button.
                self.wake = self.button_presses.iter().find_map(|(prev, until)| {
                    (prev.role == button.role
                        && prev.title == button.title
                        && prev.label == button.label
                        && prev.id == button.id
                        && near(prev, [button.x, button.y, button.w, button.h]))
                    .then_some(*until)
                });
                if self.wake.is_some() {
                    break;
                }
            }
            self.check_window_deadline()?;
            let result = self.execute(&c);
            if !result.ok && self.interactive && self.cfg.mode == Mode::Drive {
                // secure_field posts nothing and asks the brain to retry
                // the same frame with a new, approved command. A command
                // from before Stop has no mapping left to invalidate.
                let unmapped = c
                    .frame_seq
                    .or(c.seq)
                    .is_some_and(|n| !self.frame_focus.iter().any(|(s, _)| *s == n));
                if unmapped || result.error.as_deref() == Some(privacy::SECURE_FIELD) {
                    self.release_input();
                    self.approved = None;
                } else {
                    // Dispatch or a per-event guard may see lost focus first.
                    self.invalidate_input_target();
                }
            }
            if self.previews_enabled() {
                self.previews.push((result.ok, lines::preview(parsed)));
            }
            let abort = !result.ok && (self.linux_background() || result.observed.is_some());
            self.finished.push(result);
            self.queue.pop_front();
            // A failed selection must never turn the rest of a batch into an append.
            if abort {
                while let Some(skipped) = self.queue.pop_front() {
                    self.finished.push(CommandResult {
                        cmd_id: skipped.cmd_id,
                        ok: false,
                        at: self.now(),
                        error: Some("bad_command: earlier action failed".into()),
                        observed: None,
                    });
                }
            }
        }
        self.send_results()
    }

    fn previews_enabled(&self) -> bool {
        self.cfg.mode == Mode::DryRun && self.cfg.platform.as_deref() == Some("linux")
    }

    fn send_results(&mut self) -> Result<(), String> {
        if self.finished.is_empty() {
            return Ok(());
        }
        let results = std::mem::take(&mut self.finished);
        self.results.extend(results.iter().cloned());
        self.send(ev::COMMAND_RESULTS, &CommandResults { results })
    }

    fn execute(&mut self, c: &WireCommand) -> CommandResult {
        let outcome = {
            let _scope = ActionScope(ACTION_DEADLINE.replace(self.window_deadline));
            self.run(c)
        };
        if c.cmd_id.starts_with("insert_") {
            self.pending_insert = None;
        }
        self.last_ran = Some(c.cmd_id.clone());
        self.last_ran_at = Some(Instant::now());
        self.focus_settled = false;
        let at = self.now();
        match outcome {
            Ok(observed) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: true,
                at,
                error: None,
                observed: Some(observed),
            },
            Err(error) if error.starts_with("action_unverified:") => {
                self.record_action();
                self.dispatched.insert(c.cmd_id.clone());
                let why = match error.split_once(": ").map(|(_, why)| why) {
                    Some("delivery") => "delivery",
                    _ => "readback",
                };
                CommandResult {
                    cmd_id: c.cmd_id.clone(),
                    ok: false,
                    at,
                    error: Some(error),
                    observed: Some(json!({"verified":false,"unverified":why,"confirm":"unconfirmed"})),
                }
            }
            Err(error) => CommandResult {
                cmd_id: c.cmd_id.clone(),
                ok: false,
                at,
                error: Some(error),
                observed: None,
            },
        }
    }

    fn run(&mut self, c: &WireCommand) -> Result<Value, String> {
        let field = self.field.take();
        if self.stopped {
            return Err("bad_command: stopped by the user".into());
        }
        let line = lines::parse(&c.line).map_err(|e| format!("bad_command: {e}"))?;
        if !line.posts_input() {
            if self.guide_layer.is_some()
                && let Some(mark) = lines::guide(&c.line)
            {
                if !matches!(mark.shape, lines::Shape::Clear | lines::Shape::Erase)
                    && c.frame_seq.or(c.seq).and_then(|s| self.visual_frame(s)).is_none()
                {
                    return Err("no_frame_mapping".into());
                }
                return Ok(json!({"via":"overlay"}));
            }
            return Ok(json!({ "via": "noop" }));
        }
        if self.linux_background() && self.dispatched.contains(&c.cmd_id) {
            return Err("bad_command: action already attempted".into());
        }
        let target = self.binding();
        // An OS launcher needs no input target. All other Background actions still do.
        let launch = matches!(line, Line::Open { .. }) && self.b.input.opener().is_some();
        safety::check_mode(
            self.cfg.mode,
            c.mode,
            self.cfg.drive_consent,
            target.is_some() || launch,
        )?;
        if !matches!(&line, Line::Release { key } if key == "all")
            && (self.pending.is_some()
                || self.b.capture.privacy_hold().is_some()
                || (self.interactive && (self.takeover_pending || input_interrupted())))
        {
            return Err("bad_command: input paused".into());
        }
        if self.cfg.mode == Mode::Drive && !matches!(&line, Line::Release { key } if key == "all") {
            let approval = self.approved.take();
            let focus = self.b.capture.focus_identity()?;
            if self.interactive && (focus.is_none() || c.cmd_id.is_empty() || !self.dispatched.insert(c.cmd_id.clone()))
            {
                return Err("stale_target".into());
            }
            if let Some(focus) = focus {
                let seq = c.frame_seq.or(c.seq).ok_or("no_frame_mapping")?;
                if !self.frame_focus.iter().any(|(s, f)| *s == seq && *f == focus) {
                    return Err("stale_target".into());
                }
                if (approval.is_some() || self.requires_decision.contains(&c.cmd_id) || c.confirmed == Some(true))
                    && !approval.is_some_and(|a| {
                        a.command == c.cmd_id && a.focus == focus && a.start.elapsed() < CONFIRM_TIMEOUT
                    })
                {
                    return Err("off_target_window".into());
                }
            }
        }
        // An insertion is a one-shot capability. A later command cannot
        // reuse it, even under a new id or after an approval.
        if (self.cfg.mode == Mode::Drive || self.linux_background())
            && (self.pending_insert.is_some() || c.cmd_id.starts_with("insert_"))
            && !matches!(&line, Line::Release { key } if key == "all")
        {
            let Some((original, answer)) = self.pending_insert.take() else {
                return Err("stale_target".into());
            };
            if !c.cmd_id.starts_with("insert_")
                || (self.cfg.mode == Mode::Drive
                    && (!matches!(&line, Line::Type {text} if *text == answer)
                        || self.editable_field().as_ref() != Some(&original)))
            {
                return Err("stale_target".into());
            }
            if self.linux_background() {
                let approval = self.insert_approval.take();
                if (approval.is_some() || self.requires_decision.contains(&c.cmd_id) || c.confirmed == Some(true))
                    && !approval.is_some_and(|(id, t)| id == c.cmd_id && t.elapsed() < CONFIRM_TIMEOUT)
                {
                    return Err("stale_target".into());
                }
                let (token, target, row) = self.background_destination().ok_or("stale_target")?;
                let reference = c.element.as_ref().ok_or("stale_target")?;
                if token != original
                    || row.n != Some(reference.n)
                    || self.tables.back().is_none_or(|(id, _)| id != &reference.table)
                    || !matches!(&line,Line::TypeElement{n,text} if *n==reference.n && *text==answer)
                    || !self.dispatched.insert(c.cmd_id.clone())
                {
                    return Err("stale_target".into());
                }
                self.check_window_deadline()?;
                self.b.ax.edit_field(target, &row, FieldEdit::Answer(&answer))?;
                self.record_action();
                return Ok(json!({"via":"ax-insert","verified":true}));
            }
        }
        if self.linux_background() && matches!(&line,Line::Press{keys} if keys==&["ctrl","a"] || keys==&["control","a"])
        {
            let Some(BackgroundField::Bound(r)) = field else {
                return Err("selection_unverified".into());
            };
            let (target, current) = self.resolve_element(&r, true)?;
            self.b.ax.edit_field(target, &current, FieldEdit::SelectAll)?;
            self.field = Some(BackgroundField::Selected(r));
            self.record_action();
            return Ok(json!({"via":"ax-bind-all"}));
        }
        if self.linux_background()
            && let Some(BackgroundField::Range(r)) = &field
            && let Line::Press { keys } = &line
            && keys.len() == 1
            && matches!(keys[0].as_str(), "home" | "end")
        {
            let (target, row) = self.resolve_element(r, true)?;
            return self.adjust_range(
                target,
                &row,
                crate::backend::RangeEdit::Position(if keys[0] == "home" { 0. } else { 1. }),
            );
        }
        if line.is_element() {
            return self.run_element(c, &line, field);
        }
        if matches!(&line, Line::Release { key } if key == "all") {
            if self.cfg.mode == Mode::DryRun {
                return Ok(json!({ "via": "dry-run", "planned": ["release all"] }));
            }
            // The brain's own `release all` ends a drag where the pointer is.
            let released = self.release(false);
            return Ok(json!({ "via": "hid-events", "released": released }));
        }
        if let Line::Open { target } = &line {
            let observed = self.open(target, c.activate.unwrap_or(false))?;
            if self.linux_background() && observed.get("open").and_then(Value::as_str) == Some("url") {
                self.dispatched.insert(c.cmd_id.clone());
            }
            return Ok(observed);
        }
        let mapping = if plan::needs_mapping(&line) {
            let seq = c.frame_seq.or(c.seq).ok_or("no_frame_mapping")?;
            let mapping = self
                .frames
                .iter()
                .find(|(s, _)| *s == seq)
                .map(|(_, m)| *m)
                .ok_or("no_frame_mapping")?;
            Some(mapping)
        } else {
            None
        };
        if self.linux_background() && matches!(line, Line::Click { .. } | Line::Scroll { .. } | Line::Drag { .. }) {
            return self.background_point(c, &line, mapping.ok_or("no_frame_mapping")?);
        }
        let events = match mapping {
            Some(mapping) => plan::plan(&line, &mapping)?,
            None => plan::plan_unmapped(&line)?,
        };
        if self.cfg.mode == Mode::DryRun {
            let planned: Vec<String> = events.iter().map(ToString::to_string).collect();
            return Ok(json!({ "via": "dry-run", "planned": planned }));
        }
        if mapping.is_some()
            && self.checks_frame_layout()
            && let Some(seq) = c.frame_seq.or(c.seq)
        {
            // Full-screen Drive: the click goes to whatever is under the
            // point now, on a frame up to KEEP_FRAMES old.
            self.b.input.check_frame(seq, &events)?;
        }
        // Fail closed: typing into a password field needs the user's yes on
        // this very line, whatever the brain could name. Nothing is typed;
        // the brain asks and sends the line again with `confirmed`.
        // Return submits the field and Space presses what has focus, so they
        // need the yes too; text that leaves the field with Tab and goes on
        // lands in a field this read never saw, so it needs one whatever the
        // focus (found in review).
        // On a frame outside the secure input window (or none named), those
        // lines stay refused even with the yes, as before keys and text ran
        // without their frame: credentials are only typed against the frame
        // the user saw. Keys and text into any other field still run.
        // Only the newest SECRET_KEEP_FRAMES count here, however many frames
        // pointer lines may name.
        let frame_retained = c.frame_seq.or(c.seq).is_some_and(|seq| {
            self.frames
                .iter()
                .rev()
                .take(SECRET_KEEP_FRAMES)
                .any(|(s, _)| *s == seq)
        });
        if mapping.is_none()
            && !frame_retained
            && (leaves_field_then_types(&line) || (into_focused_field(&line) && self.types_into_secure()))
        {
            return Err("no_frame_mapping".into());
        }
        if c.confirmed != Some(true)
            && (leaves_field_then_types(&line) || (into_focused_field(&line) && self.types_into_secure()))
        {
            return Err(privacy::SECURE_FIELD.into());
        }
        let via = self.post(&c.cmd_id, &events, target)?;
        if !matches!(
            line,
            Line::Move { .. } | Line::Release { .. } | Line::Scroll { dx: 0, dy: 0, .. }
        ) {
            self.record_action();
        }
        match line {
            Line::Click { x, y, .. } | Line::Double { x, y } => {
                self.clicked = Some(((x, y), mapping.expect("click requires a frame mapping")));
                self.secure_focus = false;
            }
            _ => {}
        }
        Ok(typed_observed(json!({ "via": via }), self.b.input.take_typed_check()))
    }

    /// Full-screen Drive mode: pointer input lands on whatever window is
    /// under the point, not on a bound target.
    fn checks_frame_layout(&self) -> bool {
        self.cfg.mode == Mode::Drive && self.binding().is_none()
    }

    fn post(
        &mut self,
        cmd_id: &str,
        events: &[plan::PlannedEvent],
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        self.b.input.post(events, self.cfg.mode, target).inspect_err(|e| {
            // Part of the events may have gone out: let go of anything
            // the agent still holds before reporting the failure.
            let released = self.release_input();
            if !released.is_empty() {
                self.log.push(format!("released after a failed post: {released:?}"));
            }
            if self.cfg.platform.as_deref() == Some("windows")
                && self.cfg.mode == Mode::Background
                && e == "off_target_window"
                && let Some(hint) = refusal_hint(events)
            {
                self.refusals.push(InputRefusal {
                    cmd_id: cmd_id.to_string(),
                    hint,
                });
            }
        })
    }

    /// Whether keys would land in a password field of the bound target: the
    /// last element line focused one, it has keyboard focus, or the last
    /// click landed in one. Reads roles, frames and focus only (no value).
    /// Fails closed: a read that fails (a timeout, a dead bus) or no frame
    /// to read it for counts as a password field. Without a target nothing
    /// is read (no other app's tree): Background needs a target, and this
    /// client refuses Drive, so it counts as one too.
    fn types_into_secure(&mut self) -> bool {
        if let Some(secure) = self.b.capture.focused_password() {
            return secure;
        }
        if self.secure_focus {
            return true;
        }
        let Some(target) = self.binding() else {
            return true;
        };
        let (clicked, m) = match self.clicked {
            Some((p, m)) => (Some(p), m),
            None => match self.frames.back() {
                Some((_, m)) => (None, *m),
                None => return true,
            },
        };
        match self.b.ax.tree(target, m.region, m.frame) {
            Ok(tree) => privacy::types_into_secure(&tree, target, clicked),
            Err(e) => {
                self.log
                    .push(format!("focus read failed, counted as a password field: {e}"));
                true
            }
        }
    }

    /// Let go of every key and button the agent holds (drive mode), as a stop
    /// does: a held mouse button goes back to where it went down first.
    /// Returns the names released; a failure is logged, never fatal.
    pub fn release_input(&mut self) -> Vec<String> {
        self.release(true)
    }

    fn release(&mut self, back: bool) -> Vec<String> {
        self.field = None;
        if self.cfg.mode.posts_nothing() {
            return Vec::new();
        }
        let res = if back {
            self.b.input.let_go()
        } else {
            self.b.input.release_all()
        };
        match res {
            Ok(names) => names,
            Err(e) => {
                self.log.push(format!("release failed: {e}"));
                Vec::new()
            }
        }
    }

    /// The OS user-input monitor, polled between brain messages and before
    /// every command.
    pub fn set_user_monitor(&mut self, monitor: UserMonitor) {
        self.monitor = Some(monitor);
    }

    /// Feed everything the user did since the last poll to the session.
    /// Returns the strongest decision (KillAll over Interrupt over Ignore).
    pub fn poll_user(&mut self) -> Result<Decision, String> {
        let mut events = self.b.capture.user_events(self.now());
        if let Some(m) = self.monitor.as_mut() {
            events.extend(m());
        }
        let mut strongest = Decision::Ignore;
        for e in events {
            match self.on_user_event(e)? {
                Decision::KillAll => strongest = Decision::KillAll,
                Decision::Interrupt if strongest == Decision::Ignore => strongest = Decision::Interrupt,
                _ => {}
            }
        }
        Ok(strongest)
    }

    fn open(&mut self, name: &str, activate: bool) -> Result<Value, String> {
        let binding = self.binding();
        if let Some(open) = self.b.input.opener_for(binding, name) {
            if let Some(target) = binding {
                if self.b.probe.start_time(target.pid) != Some(target.start_time) {
                    return Err("target_exited".into());
                }
                if !self
                    .b
                    .capture
                    .windows()
                    .iter()
                    .any(|w| w.owner == target && w.on_screen)
                {
                    return Err("target_not_shown".into());
                }
            }
            let kind = open(
                name,
                self.cfg.mode,
                activate,
                binding,
                &mut self.opened_app,
                &|| self.b.capture.foreground_process(),
                &|deadline| {
                    self.b.input.check_open(self.cfg.mode, deadline)?;
                    if binding.is_some() && self.b.capture.privacy_hold().is_some() {
                        return Err("bad_command: input paused".into());
                    }
                    Ok(())
                },
            )?;
            let via = if self.cfg.mode == Mode::DryRun {
                "dry-run"
            } else {
                "workspace"
            };
            return Ok(json!({"via":via,"open":kind}));
        }
        // Without a launcher a bound, visible app is already open.
        if let CaptureScope::Private {
            name: target, binding, ..
        } = &self.cfg.scope
        {
            if !names_app(name, target) {
                return Err("off_target_app".into());
            }
            if self.cfg.mode == Mode::DryRun {
                return Ok(json!({ "via": "dry-run", "planned": ["open"] }));
            }
            if self.b.probe.start_time(binding.pid) != Some(binding.start_time) {
                return Err("target_exited: target exited or its pid was reused".into());
            }
            // A live process is not enough: a Store app can stay suspended
            // with no window after it was closed (second opinion).
            let shown = self
                .b
                .capture
                .windows()
                .iter()
                .any(|w| w.owner == *binding && w.on_screen);
            if !shown {
                return Err("target_not_shown: the shared app has no window on screen".into());
            }
            return Ok(json!({ "via": "already-open" }));
        }
        if self.cfg.mode == Mode::DryRun {
            return Ok(json!({ "via": "dry-run", "planned": ["open"] }));
        }
        Err("bad_command: this client cannot open apps or folders yet".into())
    }

    fn linux_background(&self) -> bool {
        self.cfg.mode == Mode::Background && self.cfg.platform.as_deref() == Some("linux")
    }

    fn resolve_element(&mut self, r: &ElementRef, editing: bool) -> Result<(TargetBinding, AxElement), String> {
        let target = self.binding().ok_or("no_target_app")?;
        let n = r.n;
        let (_, table) = self.tables.iter().find(|(t, _)| *t == r.table).ok_or("stale_target")?;
        let el = table.elements.iter().find(|e| e.n == Some(n)).ok_or("stale_target")?;
        // Re-read: the element must still be there with the same role, name and frame.
        let m = self.frames.back().map(|(_, m)| *m).ok_or("no_frame_mapping")?;
        let tree = self.b.ax.tree(target, m.region, m.frame)?;
        if self.b.capture.privacy_hold().is_some() {
            self.discard_frame_context();
            return Err("bad_command: input paused".into());
        }
        let now = privacy::action_table(self.b.ax.as_ref(), &tree, target, m.frame);
        let current = unique_target(table, &now, el).ok_or("stale_target")?;
        if editing && (el.value != current.value || el.dialog != current.dialog) {
            return Err("stale_target".into());
        }
        self.check_window_deadline()?;
        Ok((target, current.clone()))
    }

    fn run_element(&mut self, c: &WireCommand, line: &Line, field: Option<BackgroundField>) -> Result<Value, String> {
        let r = c.element.as_ref().ok_or("bad_command: element line without a table")?;
        let n = match line {
            Line::PressElement { n } | Line::TypeElement { n, .. } | Line::FocusElement { n } => *n,
            _ => unreachable!(),
        };
        if n != r.n {
            return Err("bad_command: element id differs from the table reference".into());
        }
        let (target, row) = self.resolve_element(r, self.linux_background())?;
        let current = &row;
        let action = match line {
            Line::PressElement { .. } => AxAction::Press,
            Line::FocusElement { .. } => AxAction::Focus,
            Line::TypeElement { text, .. } => AxAction::Insert(text.clone()),
            _ => unreachable!(),
        };
        if current.enabled == Some(false) && action != AxAction::Focus {
            return Err("element_disabled".into());
        }
        // Background mode must not steal foreground focus (#747): a Focus
        // action (or Press on a text field, which focuses) is refused
        // recoverably so the planner can use coordinates or ask for Drive.
        // Dry-run above already planned it without posting anything.
        // A password row: every element line on it would focus it (`type #N`
        // focuses it before the keys), so in Background it is refused here,
        // before the `secure_field` check, whether or not the line carries the
        // yes: the user is never asked for a line that cannot run.
        let secure_row = current.role == privacy::SECURE_ROLE;
        if self.cfg.mode == Mode::Background && secure_row {
            return Err(privacy::SECURE_BACKGROUND_FOCUS.into());
        }
        if self.linux_background() {
            if let (Some(BackgroundField::Selected(selected)), AxAction::Insert(text)) = (field, &action) {
                if selected != *r {
                    return Err("stale_target".into());
                }
                self.b.ax.edit_field(target, current, FieldEdit::Replace(text))?;
                self.record_action();
                return Ok(
                    json!({"via":"ax-value","verified":true,"element":{"role":current.role,"title":current.title,"label":current.label}}),
                );
            }
            if current.role == "slider" && action == AxAction::Focus && current.enabled != Some(false) {
                self.field = Some(BackgroundField::Range(r.clone()));
                return Ok(json!({"via":"ax-bind"}));
            }
            if current.role == "field" && action == AxAction::Focus {
                self.b.ax.edit_field(target, current, FieldEdit::Bind)?;
                self.field = Some(BackgroundField::Bound(r.clone()));
                return Ok(json!({"via":"ax-bind"}));
            }
        }
        if self.cfg.mode == Mode::Background
            && (matches!(action, AxAction::Focus)
                || (matches!(action, AxAction::Press)
                    && matches!(current.role.as_str(), "field" | "combobox" | "document")))
        {
            return Err(
                "background_focus: focusing would steal the foreground in Background mode; use coordinates or Drive mode"
                    .into(),
            );
        }
        let read_back = json!({ "role": current.role, "title": current.title, "label": current.label });
        if self.cfg.mode == Mode::DryRun {
            let verb = match action {
                AxAction::Press => "press",
                AxAction::Focus => "focus",
                AxAction::Insert(_) => "insert",
            };
            return Ok(json!({ "via": "dry-run", "planned": [format!("ax {verb} #{n}")], "element": read_back }));
        }
        let secure = current.role == privacy::SECURE_ROLE;
        if secure && let AxAction::Insert(text) = &action {
            // Never typed into without the user's yes on this line. With it:
            // AX focus, then the keys (a password field's value is never read
            // or set through accessibility).
            if c.confirmed != Some(true) {
                return Err(privacy::SECURE_FIELD.into());
            }
            self.b.ax.act(target, current, &AxAction::Focus)?;
            self.clicked = None;
            self.secure_focus = true;
            let m = self.frames.back().ok_or("no_frame_mapping")?.1;
            let events = plan::plan(&Line::Type { text: text.clone() }, &m)?;
            let via = self.post(&c.cmd_id, &events, Some(target))?;
            self.record_action();
            return Ok(json!({ "via": via, "element": read_back }));
        }
        self.check_window_deadline()?;
        let via = self.b.ax.act(target, current, &action)?;
        if self.cfg.platform.as_deref() == Some("linux") && action == AxAction::Press && current.role == "button" {
            self.button_presses
                .push((current.clone(), Instant::now() + Duration::from_millis(300)));
        }
        // Only an action that actually focuses an element moves keyboard focus.
        // ValuePattern.SetValue (`ax-value`), AT-SPI EditableText (`ax-insert`)
        // and Invoke/Toggle/DoAction (`ax-press`) can act without moving focus
        // out of a previously clicked or focused password field.
        if secure {
            self.clicked = None;
            self.secure_focus = true;
        } else if via == "ax-focus" {
            self.clicked = None;
            self.secure_focus = false;
        }
        self.record_action();
        let check = (self.linux_background() && via == "ax-insert").then_some(TypedCheck::Verified);
        Ok(typed_observed(json!({ "via": via, "element": read_back }), check))
    }

    /// Feed one user input event from the OS monitor. Esc twice stops the
    /// session for good; other user input NACKs what is in flight.
    ///
    /// Takeover follows the macOS client: it applies while commands are in
    /// flight or the agent holds a key or button, and not in background or
    /// guide mode (the user keeps working elsewhere there). Esc twice applies
    /// in every mode. Both let go of whatever the agent holds.
    pub fn on_user_event(&mut self, e: UserEvent) -> Result<Decision, String> {
        if self.cfg.mode == Mode::Guide
            && e.tag != safety::EVENT_TAG
            && matches!(e.kind, safety::UserEventKind::KeyDown { escape: true })
        {
            self.guide_escape = true;
        }
        let interrupts = !matches!(self.cfg.mode, Mode::Background | Mode::Guide);
        let awaiting = self.pending.as_ref().is_some_and(|q| !q.clicked);
        if awaiting && e.tag != safety::EVENT_TAG && matches!(e.kind, safety::UserEventKind::KeyDown { escape: true }) {
            self.cancel_confirmation()?;
        }
        let busy = interrupts
            && !self.takeover_pending
            && !self.stopped
            && !awaiting
            && (self.pending.is_some()
                || self.approved.is_some()
                || !self.queue.is_empty()
                || !self.b.input.held().is_empty()
                || (self.interactive
                    && self
                        .labels
                        .last()
                        .is_some_and(|l| matches!(l.as_str(), "Thinking" | "Working"))));
        let d = self.arbiter.observe(e, busy);
        let scope = match d {
            Decision::Ignore => return Ok(d),
            Decision::Interrupt => {
                self.takeover_pending = self.interactive;
                NackScope::UserInput
            }
            Decision::KillAll => {
                self.stopped = true;
                NackScope::Escape
            }
        };
        self.interrupt(scope)?;
        Ok(d)
    }

    fn interrupt(&mut self, scope: NackScope) -> Result<(), String> {
        self.pending_insert = None;
        if self.interactive && matches!(scope, NackScope::Escape) {
            // A command already on the wire may arrive after the user
            // resumes. Only frames from after this stop may authorize it.
            self.discard_frame_context();
        }
        let released = self.release_input();
        self.cancel_confirmation()?;
        self.wake = None;
        if self.previews_enabled() {
            self.previews.extend(
                self.queue
                    .iter()
                    .map(|c| (false, lines::preview(lines::parse(&c.line)))),
            );
        }
        let cmd_ids: Vec<String> = self.queue.drain(..).map(|c| c.cmd_id).collect();
        let at = self.now();
        self.finished.extend(cmd_ids.iter().map(|id| CommandResult {
            cmd_id: id.clone(),
            ok: false,
            at,
            error: Some("bad_command: interrupted by the user".into()),
            observed: None,
        }));
        let nack = InputNack {
            scope,
            cmd_ids,
            released,
        };
        self.send(ev::INPUT_NACK, &nack)?;
        self.send_results()
    }

    fn has_desktop_context(&self) -> bool {
        self.binding().is_none() && self.b.capture.supports_context()
    }
    fn desktop_context(&mut self, point: Option<(f64, f64)>) -> Option<crate::backend::DesktopContext> {
        let (seq, identity) = self.frame_focus.back()?;
        if self.seq != *seq || self.frames_held.is_some() {
            return None;
        }
        self.b.capture.desktop_context(identity, point)
    }
    fn private_executable(&self) -> Option<String> {
        let original = self.private_program.as_ref()?;
        let target = self.binding()?;
        if self.stopped
            || self.seq == 0
            || self.capture_revoked()
            || self.frames_held.is_some()
            || self.b.capture.privacy_hold().is_some()
            || self.b.probe.start_time(target.pid) != Some(target.start_time)
            || self.b.probe.executable(target.pid).as_ref() != Some(original)
            || self.b.probe.start_time(target.pid) != Some(target.start_time)
        {
            return None;
        }
        let name = original.file_name()?.to_str()?;
        (name.len() <= 255 && !name.chars().any(char::is_control)).then(|| name.to_owned())
    }

    fn report_desktop(&mut self) -> Result<(), String> {
        if self.private_program.is_some() {
            return self.send_state(self.b.input.held(), Point { x: 0., y: 0. }, None);
        }
        if !self.has_desktop_context() {
            return Ok(());
        }
        let context = self.desktop_context(None);
        let pointer = context.as_ref().and_then(|c| c.pointer);
        let held = self.b.input.held();
        self.send_context(held, pointer.unwrap_or(Point { x: 0., y: 0. }), None, context)
    }

    /// `client.state` with the pointer and held keys. `frontmost` is the
    /// frontmost app instance; only the target's name is ever sent.
    pub fn send_state(
        &mut self,
        held: Vec<String>,
        pointer: Point,
        frontmost: Option<TargetBinding>,
    ) -> Result<(), String> {
        self.send_context(held, pointer, frontmost, None)
    }
    fn send_context(
        &mut self,
        held: Vec<String>,
        pointer: Point,
        frontmost: Option<TargetBinding>,
        context: Option<crate::backend::DesktopContext>,
    ) -> Result<(), String> {
        let app = context.as_ref().map(|c| c.app.clone());
        let identity = context
            .as_ref()
            .and_then(|_| self.frame_focus.back().map(|(_, id)| id.clone()));
        let state = ClientState {
            focus_changed: (identity != self.reported_desktop).then_some(true),
            frontmost_bundle: app.clone(),
            private_executable: self.private_executable(),
            // A role with no name cannot prove what Return or Delete would do.
            focus_role: context.as_ref().map(|c| c.role.clone()),
            pointer_role: context
                .as_ref()
                .and_then(|c| c.hit.as_ref())
                .map(|(role, _)| role.clone()),
            held,
            frontmost_app: app.or_else(|| privacy::frontmost_for_wire(frontmost, &self.cfg.scope)),
            pointer,
            drive_consent: (self.cfg.mode == Mode::Drive).then_some(self.cfg.drive_consent),
            // Private identity heartbeats also update the server's focus
            // timestamp. Only a settled AX reread may restore focus after a command.
            ax_focus: if self.frames_held.is_some() || (self.private_program.is_some() && !self.focus_settled) {
                None
            } else {
                self.reported_focus.clone()
            },
            frames_held: self.frames_held.as_ref().map(|(why, _)| why.clone()),
            frames_held_since: self.frames_held.as_ref().map(|(_, since)| *since),
        };
        self.send(ev::CLIENT_STATE, &state)?;
        self.reported_desktop = identity;
        Ok(())
    }

    /// Tell the brain what has keyboard focus in the bound target, read from
    /// the tree of the frame just captured: `client.state` `ax_focus` with the
    /// element's role and name, never its value, and `after_cmd`, the last
    /// command run before the read (the brain ignores a report older than a
    /// line that may have moved focus). Sent when it changed, and once more
    /// on the first frame `FOCUS_SETTLE` after the last command: the brain
    /// does not count a report that arrives sooner after a line that may have
    /// moved focus, and would never get a later one. Without it the
    /// gate cannot tell what Space or Return would press, so every typed
    /// space asked and a headless client refused it (public #3003, #1966).
    /// A report without `ax_focus` (nothing of the target has focus) clears
    /// the brain's last one. The pointer is not tracked here: it is sent as
    /// (0, 0), which the brain does not read (a request's pointer comes with
    /// the request).
    fn report_focus(&mut self, tree: &[AxNode], target: TargetBinding) -> Result<(), String> {
        let focus = privacy::focused_element(tree, target).map(|(role, title)| AxFocus {
            role,
            title,
            context: None,
            after_cmd: self.last_ran.clone(),
            bundle: None,
        });
        let settled = self.last_ran_at.is_none_or(|t| t.elapsed() >= FOCUS_SETTLE);
        let resend = !self.focus_settled && settled && focus.is_some();
        if self.reported_focus == focus && !resend {
            return Ok(());
        }
        self.reported_focus = focus;
        self.focus_settled = settled;
        let held = self.b.input.held();
        self.send_state(held, Point { x: 0.0, y: 0.0 }, None)
    }

    /// The CLI prints these once at exit, after releasing input.
    pub fn refusal_hints(&self) -> impl Iterator<Item = String> + '_ {
        self.refusals.iter().map(|r| format!("{}: {}", r.cmd_id, r.hint))
    }
}

/// Exit, an error or a panic: never leave a key or button down.
impl<T: Transport> Drop for Client<T> {
    fn drop(&mut self) {
        let _ = self.release_input();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_typed_lines_read_back_is_named_in_observed() {
        let base = || json!({ "via": "pid-events" });
        assert_eq!(typed_observed(base(), None), base());
        assert_eq!(
            typed_observed(base(), Some(TypedCheck::Verified)),
            json!({ "via": "pid-events", "verified": true })
        );
        assert_eq!(
            typed_observed(base(), Some(TypedCheck::Unverified("read_failed"))),
            json!({ "via": "pid-events", "verified": false, "unverified": "read_failed" })
        );
    }

    #[test]
    fn an_open_names_the_shared_app_by_its_process_or_its_everyday_name() {
        // On a Windows test machine: --private CalculatorApp, and the planner wrote open "Calculator".
        assert!(names_app("Calculator", "CalculatorApp"));
        assert!(names_app("calculatrice", "CalculatorApp"));
        assert!(names_app("the Settings", "SystemSettings"));
        assert!(names_app("File Explorer", "explorer"));
        assert!(names_app("Bloc-notes", "notepad"));
        assert!(names_app("notepad.exe", "Notepad"));
        assert!(names_app(" NOTEPAD ", "notepad.exe"));
        assert!(
            names_app("Notepad", r"C:\Windows\System32\notepad.exe"),
            "--private as a path"
        );
        // Never another app, and never the other way round.
        assert!(!names_app("Calculator", "notepad"));
        assert!(!names_app("CalculatorApp", "calculator"));
        assert!(!names_app("Settings", "explorer"));
        assert!(!names_app("", "notepad"));
    }

    #[test]
    fn a_refusal_hint_needs_one_unambiguous_input_family() {
        use crate::lines::parse;
        use crate::plan::plan;
        let m = Mapping {
            region: [0.0, 0.0, 10.0, 10.0],
            frame: [10, 10],
        };
        let planned = |l: &str| plan(&parse(l).unwrap(), &m).unwrap();
        assert_eq!(refusal_hint(&planned("click 1 1")), Some(POINTER_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned(r#"type "x""#)), Some(KEYBOARD_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned("press a")), Some(KEYBOARD_REFUSAL_HINT));
        assert_eq!(refusal_hint(&planned("wait 10")), None, "sleeps only");
        assert_eq!(refusal_hint(&[]), None, "nothing to post");
        let mixed = [planned("click 1 1"), planned("press a")].concat();
        assert_eq!(refusal_hint(&mixed), None, "both families: no guess");
    }

    // Public #3210: Client::start never panics on its deadline arithmetic.
    fn client(token: Option<&str>) -> (Client<crate::transport::MemTransport>, crate::transport::MemTransport) {
        let (transport, brain) = crate::transport::mem_pair();
        let (backends, _) = crate::fakes::backends(None);
        let mut cfg = ClientConfig::new("freefall-test/0.1");
        cfg.owner_token = token.map(str::to_string);
        (Client::new(cfg, transport, backends), brain)
    }

    #[test]
    fn expired_private_session_blocks_queued_actions_frames_and_text() {
        let (mut c, mut brain) = client(None);
        created(&mut brain);
        c.start(Duration::from_secs(1)).unwrap();
        c.queue
            .push_back(serde_json::from_value(json!({"cmd_id":"c1","line":"wait 0"})).unwrap());
        assert!(c.capture_private_request().is_err());
        c.start_private_sequence(Duration::ZERO).unwrap();
        assert!(c.start_private_sequence(Duration::from_secs(1)).is_err());
        assert_eq!(c.run_queue().unwrap_err(), "Private window session expired");
        assert_eq!(c.queue.len(), 1);
        assert_eq!(c.capture_once().unwrap_err(), "Private window session expired");
        assert!(c.send_text("next").is_err());
    }

    fn created(brain: &mut crate::transport::MemTransport) {
        let body = json!({"session": "s_1", "brain": "test"});
        brain
            .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &body))
            .unwrap();
    }

    #[test]
    fn start_with_the_longest_timeout_does_not_overflow() {
        let (mut c, mut brain) = client(None);
        created(&mut brain);
        let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.start(Duration::MAX)));
        assert!(got.is_ok(), "start panicked on Duration::MAX");
        assert_eq!(got.unwrap().unwrap().session, "s_1");
    }

    #[test]
    fn start_with_a_passed_deadline_returns_an_error() {
        for token in [None, Some("t0ken")] {
            let (mut c, _brain) = client(token);
            let got = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| c.start(Duration::ZERO)));
            let err = got.expect("start panicked").expect_err("no session.created arrived");
            assert!(err.contains("no session.created"), "{err}");
        }
    }

    #[test]
    fn start_with_a_silent_brain_returns_an_error_after_its_timeout() {
        let (mut c, _brain) = client(None);
        let t0 = Instant::now();
        let err = c.start(Duration::from_millis(30)).expect_err("nothing was sent");
        assert!(err.contains("no session.created"), "{err}");
        assert!(t0.elapsed() < Duration::from_secs(5));
    }
}
