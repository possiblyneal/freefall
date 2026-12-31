use super::voice::{self, Voice};
use super::*;
use freefall_client_core::backend::Backends;
use freefall_client_core::disclosure;
use freefall_client_core::protocol::{BrainEvent, SessionCreated, ev};
use freefall_client_core::safety::Decision;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::mpsc::Receiver;
use std::time::Duration;

const POLL: Duration = Duration::from_millis(10);
const DELAYS: [u64; 5] = [500, 1000, 2000, 4000, 8000];

pub(super) struct Runtime {
    settings: Settings,
    rx: Receiver<(Instant, Command)>,
    stopping: Arc<AtomicUsize>,
    fake: bool,
    accepted: Option<Vec<String>>,
    voice: Voice,
    ready: Option<Instant>,
    pending: Vec<String>,
    halted: bool,
    since: Option<Instant>,
    // Opening the panel to read an answer must not replace the field
    // remembered when the request was made.
    panel_open: bool,
    panel_field: Option<String>,
    answer_task: Option<Value>,
    answer_field: Option<String>,
    offered_answer: Option<String>,
    insert: Option<String>,
    confirmation: Option<String>,
    hold: Option<String>,
    visual: Option<u32>,
    guide_frames: std::collections::BTreeSet<u32>,
}

impl Runtime {
    pub fn new(
        settings: Settings,
        rx: Receiver<(Instant, Command)>,
        stopping: Arc<AtomicUsize>,
        fake: bool,
        gate: audio::Gate,
    ) -> Self {
        Self {
            settings,
            rx,
            stopping,
            fake,
            accepted: None,
            voice: Voice::new(gate),
            ready: None,
            pending: Vec::new(),
            halted: false,
            since: None,
            panel_open: false,
            panel_field: None,
            answer_task: None,
            answer_field: None,
            offered_answer: None,
            insert: None,
            confirmation: None,
            hold: None,
            visual: None,
            guide_frames: Default::default(),
        }
    }

    pub fn run(
        mut self,
        url: &str,
        cfg: ClientConfig,
        mut backends: Backends,
        monitor: monitor::ChannelMonitor,
    ) -> Result<(), String> {
        let monitor = Rc::new(RefCell::new(monitor));
        let mut attempt = 0;
        loop {
            let result = match WsTransport::connect_desktop(url, Duration::from_secs(5), Duration::from_secs(2)) {
                Ok(socket) => {
                    let mut client = Client::new(cfg.clone(), socket, backends);
                    client.set_automation_speed(self.settings.speed.unwrap_or(1));
                    client.guide_layer(self.settings.guide_layer.then_some(self.settings.see_drawings));
                    let input = monitor.clone();
                    client.set_user_monitor(Box::new(move || input.borrow_mut().drain()));
                    client.enable_interactive_confirmations();
                    let result = self.connected(&mut client, url, attempt > 0);
                    self.voice.discard(result.is_err());
                    self.close_confirmation();
                    self.voice.gate.check()?;
                    if self.settings.private_pixels
                        || (self.settings.private.is_some() && matches!(client.cfg.mode, Mode::Guide | Mode::Drive))
                        || client.capture_revoked()
                        || client.capture_hold().is_some()
                        || client.stopped()
                        || self.stopping.load(Ordering::Acquire) > 0
                    {
                        return result;
                    }
                    backends = client.into_backends();
                    result
                }
                Err(e) => Err(e),
            };
            let Err(reason) = result else { return Ok(()) };
            self.clear_insert();
            self.panel_open = false;
            if self.ready.is_some() {
                self.pending.clear();
                self.since = Some(Instant::now());
            }
            if self.ready.take().is_some() {
                attempt = 0;
            } else if attempt == 0 {
                return Err(reason);
            }
            let Some(&ms) = DELAYS.get(attempt) else {
                return Err(format!(
                    "Freefall could not reach the brain after 5 tries ({reason}). Check Settings > Brain, or ask again to try once more."
                ));
            };
            attempt += 1;
            emit(
                json!({"type":"reconnecting","short":"Lost the brain. Reconnecting","attempt":attempt,
                "message":format!("Freefall lost its connection to the brain ({reason}). It is reconnecting by itself (try {attempt} of 5). Nothing runs until it is back.")}),
            );
            let until = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < until {
                if !monitor.borrow_mut().drain().is_empty() {
                    return Ok(());
                }
                if let Ok((when, cmd)) = self
                    .rx
                    .recv_timeout(POLL.min(until.saturating_duration_since(Instant::now())))
                    && (self.since.is_none_or(|since| when >= since) || self.stopping.load(Ordering::Acquire) > 0)
                    && !self.offline(cmd)
                {
                    return Ok(());
                }
            }
        }
    }

    fn offline(&mut self, cmd: Command) -> bool {
        match cmd {
            Command::Cancel | Command::Stop | Command::Key(Shortcut::Lost | Shortcut::Stop) => {
                return false;
            }
            Command::Text { text } => self.pending.push(text),
            Command::Prepare | Command::Key(Shortcut::Open) => emit(json!({"type":"open"})),
            Command::Key(Shortcut::Talk(true)) | Command::Ptt { down: true, .. } | Command::Live { on: true } => {
                error("Connecting. Talk again when ready.")
            }
            _ => {}
        }
        true
    }

    fn connected(&mut self, c: &mut Session, url: &str, retry: bool) -> Result<(), String> {
        let stopping = || self.stopping.load(Ordering::Acquire) > 0;
        let created = match c.start_desktop(self.settings.confirm_risky.unwrap_or(true), stopping) {
            Err(_) if stopping() => return Ok(()),
            value => value?,
        };
        let remote = url.starts_with("wss://");
        let base_url: fn(&str) -> Option<String> = if remote { |_| None } else { disclosure::env_base_url };
        let recipients = disclosure::recipients_for(&created, &base_url, url);
        let summary = disclosure::line_for(&created, &base_url, url);
        let verified = c.cfg.owner_token.is_some();
        let message = if remote {
            format!(
                "Remote brain: {url}\nThis server receives shared data and controls its own providers and MCP access. Reported recipients: {summary}"
            )
        } else if verified {
            summary
        } else {
            format!("Brain not verified. {summary}")
        };
        if remote
            || !self
                .accepted
                .as_ref()
                .is_some_and(|old| recipients.iter().all(|r| old.contains(r)))
        {
            let prompt = owner::random_hex()?;
            let asked = Instant::now();
            emit(json!({"type":"consent","id":prompt,"message":message,"recipients":recipients}));
            loop {
                if c.poll_user()? == Decision::KillAll {
                    return Ok(());
                }
                if let Ok((when, cmd)) = self.rx.try_recv() {
                    match cmd {
                        Command::Consent { id, allow } if id == prompt && when >= asked => {
                            if !allow {
                                return Ok(());
                            }
                            self.accepted = Some(recipients);
                            break;
                        }
                        other => {
                            if !self.offline(other) {
                                return Ok(());
                            }
                        }
                    }
                }
                c.wait_for_consent(POLL)?;
            }
        }
        if c.poll_user()? == Decision::KillAll || self.stopping.load(Ordering::Acquire) > 0 {
            return Ok(());
        }
        let mut waiting = Instant::now();
        while !c.capture_once()? {
            if c.capture_revoked() {
                return Err("No screen frame was shared".into());
            }
            // An idle Wayland stream can have no damage since the previous
            // socket. Wait for a fresh verified frame before accepting work.
            let held = match first_frame(c.capture_hold(), waiting.elapsed()) {
                Ok(held) => held,
                Err(reason) => {
                    self.cancel(c)?;
                    return Err(reason.into());
                }
            };
            if c.capture_hold().is_some() {
                self.report_hold(c)?;
            }
            if held {
                waiting = Instant::now();
                self.pending.clear();
            }
            for _ in 0..25 {
                if c.poll_user()? == Decision::KillAll || self.stopping.load(Ordering::Acquire) > 0 {
                    return Ok(());
                }
                while let Ok((when, cmd)) = self.rx.try_recv() {
                    if self.since.is_some_and(|since| when < since) || (held && matches!(cmd, Command::Text { .. })) {
                        continue;
                    }
                    if !self.offline(cmd) {
                        return Ok(());
                    }
                }
                c.wait_for_consent(POLL)?;
            }
            if held {
                self.since = Some(Instant::now());
            }
        }
        let ready = Instant::now();
        self.ready = Some(ready);
        emit(
            json!({"type":"ready","message":message,"session":created.session,"verified":verified,
            "voice_local":created.voice_local,"missing_key_env":created.missing_key_env}),
        );
        if retry {
            emit(
                json!({"type":"reconnected","short":"Back online","message":"Freefall is connected to the brain again. A task that was running when the connection dropped was stopped; ask again to run it."}),
            );
        }
        for text in self.pending.drain(..) {
            if self.stopping.load(Ordering::Acquire) > 0 {
                return Ok(());
            }
            c.send_text(&text)?;
        }
        self.report_hold(c)?;
        let mut frame = Instant::now();
        loop {
            self.voice.gate.check()?;
            if c.poll_user()? == Decision::KillAll || (c.stopped() && !self.halted) {
                self.cancel(c)?;
                self.since = Some(Instant::now());
                // Escape is a single stop. A revoked grant or lost safety
                // monitor continues reporting KillAll. Never resume it.
                if c.poll_user()? == Decision::KillAll {
                    return Err("Screen sharing stopped".into());
                }
                // A stopped worker cannot refresh a held capture. End it
                // just as for the on-screen Stop during a hold.
                if self.hold.is_some() {
                    return Ok(());
                }
            }
            if c.take_guide_escape() {
                self.guide_frames.clear();
                emit(json!({"type":"guide_escape"}));
            }
            for _ in 0..32 {
                let Ok((when, cmd)) = self.rx.try_recv() else { break };
                // GlobalShortcuts queues the panel event before waking
                // the stop monitor. If that monitor already cancelled
                // this action, balance the queued stop without echoing it.
                if matches!(cmd, Command::Key(Shortcut::Stop))
                    && self.halted
                    && c.stopped()
                    && self.since.is_some_and(|since| when < since)
                {
                    self.stopping.fetch_sub(1, Ordering::AcqRel);
                    continue;
                }
                if self.since.is_some_and(|since| when < since)
                    && !matches!(
                        cmd,
                        Command::Cancel
                            | Command::Stop
                            | Command::PanelHidden
                            | Command::Key(Shortcut::Lost | Shortcut::Stop)
                    )
                {
                    continue;
                }
                if when < ready
                    && !matches!(
                        cmd,
                        Command::Text { .. }
                            | Command::Stop
                            | Command::Cancel
                            | Command::Key(Shortcut::Lost | Shortcut::Open | Shortcut::Stop)
                    )
                {
                    if !self.offline(cmd) {
                        return Ok(());
                    }
                    continue;
                }
                let deciding = matches!(cmd, Command::Confirm { .. }) && self.confirmation.is_some();
                if matches!(
                    cmd,
                    Command::Prepare | Command::PanelVisible | Command::PanelHidden | Command::Key(Shortcut::Open)
                ) {
                    frame = Instant::now();
                }
                if !self.command(c, &created, remote, cmd, when)? {
                    return Ok(());
                }
                if deciding {
                    frame = Instant::now();
                }
                self.voice.gate.check()?;
            }
            if self.stopping.load(Ordering::Acquire) > 0 {
                continue;
            }
            self.voice.tick(c, &self.settings, self.fake)?;
            self.voice.gate.check()?;
            self.halted = c.stopped();
            // The panel and Controls are sibling Qt windows. While the
            // panel has focus there is no unambiguous Wayland target.
            // poll_user above still handles revocation and Stop.
            if !self.panel_open && frame.elapsed() >= c.desktop_capture_interval() && !c.stopped() {
                frame = Instant::now();
                c.capture_once()?;
                if !self.guide_frames.is_empty() {
                    let sources = c.guide_sources();
                    self.guide_frames.retain(|seq| {
                        if sources.contains(seq) {
                            return true;
                        }
                        emit(json!({"type":"guide_expire","frame":seq}));
                        false
                    });
                }
                if self.visual.is_some_and(|seq| !c.visual_current(seq)) {
                    self.visual = None;
                    emit(json!({"type":"visual_clear"}));
                }
                self.report_hold(c)?;
                if c.capture_revoked() {
                    return Err("Screen sharing stopped".into());
                }
            }
            if self.stopping.load(Ordering::Acquire) > 0 {
                continue;
            }
            let mut raw = Value::Null;
            let event = c.pump_observing(POLL, |s| raw = serde_json::from_str(s).unwrap_or_default())?;
            if let Some(event) = event {
                let asking = matches!(event, BrainEvent::ConfirmRequest(_));
                self.brain(c, event, raw)?;
                // The overlay resizes asynchronously. Schedule the next
                // focus check one normal capture tick after showing or
                // hiding it. Stop polling and pre-input checks stay live.
                if asking && self.confirmation.is_some() {
                    frame = Instant::now();
                }
            }
            if let Some(id) = &self.insert
                && let Some(result) = c.results.iter().find(|r| r.cmd_id == *id)
            {
                emit(json!({"type":"inserted","ok":result.ok,"dry_run":c.cfg.mode==Mode::DryRun}));
                self.insert = None;
            }
            if self.confirmation.as_deref() != c.pending_confirmation_id() {
                self.close_confirmation();
            }
            for result in &c.results {
                emit(json!({"type":"step_result","cmd_id":result.cmd_id,"ok":result.ok}));
            }
            c.clear_history();
        }
    }

    fn close_confirmation(&mut self) {
        if let Some(id) = self.confirmation.take() {
            emit(json!({"type":"confirm_closed","id":id}));
        }
    }

    fn report_hold(&mut self, c: &mut Session) -> Result<(), String> {
        if c.capture_hold() == Some(crate::portal_dbus::SHARING_REVOKED) {
            self.cancel(c)?;
            return Err(crate::portal_dbus::SHARING_REVOKED.into());
        }
        if self.hold.as_deref() != c.capture_hold() {
            if self.hold.is_none() && self.ready.is_some() {
                self.voice.interrupted();
                voice::live_off();
                self.clear_insert();
                c.pause_work()?;
                self.close_confirmation();
            }
            self.hold = c.capture_hold().map(str::to_owned);
            self.since = Some(Instant::now());
            emit(json!({"type":"capture_hold","message":self.hold}));
        }
        Ok(())
    }

    fn begin_answer(&mut self, c: &mut Session) -> Result<(), String> {
        if c.cfg.mode == Mode::Background && c.stopped() {
            c.resume_input();
            c.capture_once()?;
            self.report_hold(c)?;
        }
        self.answer_task = None;
        self.offered_answer = None;
        self.answer_field = if c.cfg.mode == Mode::Background {
            c.editable_field()
        } else {
            self.panel_field.take()
        };
        Ok(())
    }

    fn clear_insert(&mut self) {
        self.panel_field = None;
        self.answer_task = None;
        self.answer_field = None;
        self.offered_answer = None;
        self.insert = None;
    }

    fn cancel(&mut self, c: &mut Session) -> Result<(), String> {
        self.halted = true;
        self.visual = None;
        self.guide_frames.clear();
        self.clear_insert();
        self.voice.interrupted();
        if !c.stopped() {
            c.user_stop()?;
        }
        c.cancel_confirmation()?;
        self.close_confirmation();
        c.release_input();
        emit(json!({"type":"cancelled"}));
        Ok(())
    }

    fn command(
        &mut self,
        c: &mut Session,
        created: &SessionCreated,
        remote: bool,
        cmd: Command,
        when: Instant,
    ) -> Result<bool, String> {
        let cmd = match cmd {
            Command::Key(Shortcut::Talk(down)) => {
                if down && !self.panel_open {
                    self.panel_field = (c.cfg.mode == Mode::Drive).then(|| c.editable_field()).flatten();
                }
                Command::Ptt { down, pointer: None }
            }
            other => other,
        };
        match cmd {
            Command::Stop | Command::Key(Shortcut::Lost) => {
                self.cancel(c)?;
                return Ok(false);
            }
            Command::Cancel | Command::Key(Shortcut::Stop) => {
                if self.hold.is_some() {
                    self.cancel(c)?;
                    return Ok(false);
                }
                // A Live prompt or deferred restart can exist even when
                // there is no active task to interrupt.
                self.cancel(c)?;
                self.stopping.fetch_sub(1, Ordering::AcqRel);
            }
            Command::Key(Shortcut::Changed) => self.voice.binding_changed(c)?,
            Command::Drawing { event, ids } => c.drawing_event(&event, &ids)?,
            Command::Memory { text } => c.set_memory(&text)?,
            Command::Prepare | Command::Key(Shortcut::Open) => {
                if !self.panel_open {
                    self.panel_field = (c.cfg.mode == Mode::Drive).then(|| c.editable_field()).flatten();
                    self.panel_open = c.panel_needs_focus_handoff() && self.hold.is_none();
                    c.panel_transition()?;
                }
                if !self.guide_frames.is_empty() {
                    self.guide_frames.clear();
                    emit(json!({"type":"guide_expire"}));
                }
                if self.visual.take().is_some() {
                    emit(json!({"type":"visual_clear"}));
                }
                emit(json!({"type":"open"}));
            }
            Command::PanelVisible => {
                // Already visible at connection time. No pre-panel field.
                self.panel_field = None;
                self.panel_open = c.panel_needs_focus_handoff() && self.hold.is_none();
                c.panel_transition()?;
            }
            Command::PanelHidden => {
                self.panel_open = false;
                c.panel_transition()?;
            }
            _ if self.stopping.load(Ordering::Acquire) > 0 || self.hold.is_some() => {}
            Command::Confirm { id, allow } if c.pending_confirmation_id() == Some(id.as_str()) => {
                c.answer_confirmation(&id, allow)?;
                if c.pending_confirmation_id().is_none() {
                    self.close_confirmation();
                }
            }
            Command::Text { text } if !text.trim().is_empty() => {
                Session::reset_input_interrupt();
                self.begin_answer(c)?;
                if self.hold.is_some() {
                    return Ok(true);
                }
                c.resume_input();
                c.send_text(&text)?;
            }
            Command::Replay { text } if !text.trim().is_empty() => {
                if c.cfg.mode != Mode::DryRun {
                    error("Replay requires Dry-run");
                } else {
                    Session::reset_input_interrupt();
                    c.resume_input();
                    c.replay(&text)?;
                }
            }
            Command::Insert { text } if c.cfg.mode != Mode::Guide => {
                let text = insert_text(&text);
                if self.insert.is_some() {
                    return Ok(true);
                }
                if c.cfg.mode == Mode::Drive {
                    if self.panel_open || self.answer_task.is_none() {
                        emit(json!({"type":"inserted","ok":false}));
                        return Ok(true);
                    }
                    c.capture_once()?;
                    self.report_hold(c)?;
                }
                if c.cfg.mode == Mode::Background
                    && (self.offered_answer.take().as_ref() != Some(&text)
                        || self.hold.is_some()
                        || self.stopping.load(Ordering::Acquire) > 0
                        || self.halted)
                {
                    emit(json!({"type":"inserted","ok":false}));
                    return Ok(true);
                }
                if !text.is_empty() && c.insert_answer(&text, self.answer_field.take())? {
                    self.insert = Some(String::new());
                } else {
                    emit(json!({"type":"inserted", "ok":false}));
                }
            }
            Command::Ptt { down, pointer } => {
                if down {
                    if self.settings.voice_local && (remote || created.voice_local != Some(true)) {
                        error("The brain does not keep voice local. Check Settings > Voice.");
                        return Ok(true);
                    }
                    Session::reset_input_interrupt();
                    self.begin_answer(c)?;
                    if self.hold.is_some() {
                        return Ok(true);
                    }
                }
                self.voice.talk(c, &self.settings, self.fake, down, when, pointer)?;
            }
            Command::Live { on: false } => self.voice.end_live(c)?,
            Command::Live { on: true } => {
                self.answer_field = None;
                if self.voice.request_live(
                    &self.settings,
                    created,
                    self.accepted.as_ref().unwrap(),
                    owner::random_hex()?,
                ) {
                    Session::reset_input_interrupt();
                    self.voice.pressed = when;
                    self.voice.start_live(c, &self.settings, self.fake)?;
                }
            }
            Command::Consent { id, allow }
                if self
                    .voice
                    .pending
                    .as_ref()
                    .is_some_and(|(asked, prompt)| when >= *asked && id == *prompt) =>
            {
                self.voice.pending = None;
                if allow {
                    let (_, company) = voice::provider(self.settings.live_provider.as_deref());
                    self.accepted.as_mut().unwrap().push(company.into());
                    Session::reset_input_interrupt();
                    self.voice.pressed = when;
                    self.voice.start_live(c, &self.settings, self.fake)?;
                } else {
                    voice::live_off();
                }
            }
            _ => {}
        }
        Ok(true)
    }

    fn brain(&mut self, c: &mut Session, event: BrainEvent, mut raw: Value) -> Result<(), String> {
        // Only an unambiguous user request owns the field. A queued
        // request or a different turn cannot borrow an earlier answer.
        if let BrainEvent::TaskUpdated(task) = &event {
            if task.state == "active" && task.origin.as_deref() == Some("user") && self.answer_task.is_none() {
                self.answer_task = Some(task.task_id.clone());
            } else if task.state == "queued"
                || (task.state == "active" && self.answer_task.as_ref() != Some(&task.task_id))
                || (self.answer_task.as_ref() == Some(&task.task_id)
                    && matches!(task.state.as_str(), "stopped" | "failed"))
            {
                self.answer_field = None;
            }
        }
        if c.cfg.mode == Mode::Background {
            if let BrainEvent::Say(say) = &event {
                let text = insert_text(&say.text);
                let verified = !text.is_empty()
                    && self.answer_task.is_some()
                    && self.answer_field.is_some()
                    && self.hold.is_none()
                    && !self.halted
                    && self.stopping.load(Ordering::Acquire) == 0
                    && self.answer_field == c.editable_field();
                self.offered_answer = verified.then_some(text);
                raw["data"]["can_insert"] = json!(verified);
            } else if raw["type"] == ev::SAY_PARTIAL {
                self.offered_answer = None;
            }
        }
        match event {
            BrainEvent::Commands(batch) => {
                if self.insert.as_deref() == Some("")
                    && let Some(cmd) = batch.cmds.iter().find(|v| {
                        v.line.starts_with("type ") && (c.cfg.mode == Mode::DryRun || v.cmd_id.starts_with("insert_"))
                    })
                {
                    self.insert = Some(cmd.cmd_id.clone());
                }
                let active =
                    !self.halted && !c.stopped() && self.stopping.load(Ordering::Acquire) == 0 && self.hold.is_none();
                if active && c.cfg.mode == Mode::Guide {
                    for cmd in &batch.cmds {
                        if cmd.mode.is_none_or(|mode| mode == Mode::Guide)
                            && let Some(mark) = freefall_client_core::lines::guide(&cmd.line)
                        {
                            let seq = cmd.frame_seq.or(cmd.seq).or(batch.frame_seq);
                            if c.results.iter().any(|r| r.cmd_id == cmd.cmd_id && !r.ok) {
                                continue;
                            }
                            let mut instruction = guide::instruction(
                                mark,
                                seq.and_then(|s| c.visual_frame(s)),
                                c.private_visual_bounds(),
                            );
                            if let Some(frame) = seq.filter(|_| instruction.get("region").is_some()) {
                                self.guide_frames.insert(frame);
                                instruction["frame"] = json!(frame);
                            } else if instruction["type"] == "visual_clear" {
                                self.guide_frames.clear();
                            }
                            emit(instruction);
                        }
                    }
                }
                if active && c.cfg.mode == Mode::Drive {
                    for cmd in &batch.cmds {
                        if let Some((seq, x, y)) = drive_target(cmd, &c.results)
                            && let Some((map, avoid)) = c.visual_frame(seq)
                            && let Ok(point) = map.to_global(x, y)
                        {
                            self.visual = Some(seq);
                            emit(json!({"type":"companion","region":map.region,"avoid":avoid,"point":point}));
                            break;
                        }
                    }
                }
                // The panel's progress list needs verbs only. Never hand it
                // typed values, shortcuts, app names or arbitrary input.
                let steps: Vec<_> = batch
                    .cmds
                    .iter()
                    .filter_map(|cmd| {
                        use freefall_client_core::lines::{Line, parse};
                        let verb = match parse(&cmd.line).ok()? {
                            Line::Click { .. } => "click",
                            Line::Double { .. } => "double",
                            Line::Move { .. } => "move",
                            Line::Drag { .. } => "drag",
                            Line::Scroll { .. } => "scroll",
                            Line::Type { .. } | Line::TypeElement { .. } => "type",
                            Line::Press { .. } | Line::PressElement { .. } => "press",
                            Line::Hold { .. } => "hold",
                            Line::Release { .. } => "release",
                            Line::Open { .. } => "open",
                            Line::FocusElement { .. } => "focus",
                            Line::Wait { .. } => "wait",
                            Line::NoInput { .. } => return None,
                        };
                        Some(json!({"line":verb,"cmd_id":cmd.cmd_id}))
                    })
                    .collect();
                if !steps.is_empty() {
                    emit(json!({"type":ev::COMMANDS,"data":{"cmds":steps}}));
                }
            }
            BrainEvent::ConfirmRequest(r) => {
                if self.hold.is_some() {
                    c.cancel_confirmation()?;
                    return Ok(());
                }
                if c.stopped()
                    || c.pending_confirmation_id() != Some(r.confirm_id.as_str())
                    || self.stopping.load(Ordering::Acquire) > 0
                {
                    return Ok(());
                }
                self.close_confirmation();
                self.confirmation = Some(r.confirm_id.clone());
                emit(json!({"type":"confirm","id":r.confirm_id,"message":r.summary,"countdown_s":r.countdown_s}))
            }
            BrainEvent::SessionCreated(_) | BrainEvent::AxQuery(_) => {}
            _ => {
                let Some(kind) = raw["type"].as_str() else {
                    return Ok(());
                };
                if !freefall_client_core::protocol::BRAIN_TO_CLIENT.contains(&kind) {
                    return Ok(());
                }
                if kind == ev::LIVE_STATE {
                    if !self.voice.state(c, &raw["data"])? {
                        return Ok(());
                    }
                    self.halted = c.stopped();
                }
                if kind == ev::ERROR {
                    self.clear_insert();
                    raw["message"] = raw["data"]["message"].clone();
                }
                emit(raw);
            }
        }
        Ok(())
    }
}

fn drive_target(
    cmd: &freefall_client_core::protocol::WireCommand,
    results: &[freefall_client_core::protocol::CommandResult],
) -> Option<(u32, i64, i64)> {
    let mut matching = results.iter().filter(|r| r.cmd_id == cmd.cmd_id);
    if cmd.mode.is_some_and(|m| m != Mode::Drive) || !matching.next()?.ok || matching.next().is_some() {
        return None;
    }
    let (x, y) = freefall_client_core::lines::parse(&cmd.line).ok()?.point()?;
    Some((cmd.frame_seq.or(cmd.seq)?, x, y))
}

// A privacy hold waits for recovery. A compositor that cannot deliver
// its first buffer must not strand a new session or its queued requests.
fn first_frame(hold: Option<&str>, elapsed: Duration) -> Result<bool, &'static str> {
    match hold {
        None | Some(crate::portal_dbus::WAITING_FOR_FRAME) if elapsed >= crate::portal::FIRST_FRAME_TIMEOUT => {
            Err("No screen frame was shared")
        }
        None | Some(crate::portal_dbus::WAITING_FOR_FRAME) => Ok(false),
        Some(_) => Ok(true),
    }
}

// AnswerText.forInsert strips Unicode Cc and Cf, normalizes whitespace,
// then limits the number of Unicode scalars, just as the command parser does.
fn insert_text(text: &str) -> String {
    static HIDDEN: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"[\p{Cc}\p{Cf}]").unwrap());
    text.split_whitespace()
        .map(|word| HIDDEN.replace_all(word, ""))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(freefall_client_core::lines::MAX_TYPE_CHARS)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_successful_drive_result_can_mark_the_target() {
        let mut result = freefall_client_core::protocol::CommandResult {
            cmd_id: "click".into(),
            ok: false,
            at: 0.,
            error: Some("off_target_window".into()),
            observed: None,
        };
        let click = serde_json::from_value(json!({"cmd_id":"click","line":"click 15 15","frame_seq":7})).unwrap();
        assert_eq!(drive_target(&click, std::slice::from_ref(&result)), None);
        result.ok = true;
        result.error = None;
        assert_eq!(drive_target(&click, &[]), None);
        assert_eq!(drive_target(&click, std::slice::from_ref(&result)), Some((7, 15, 15)));
        assert_eq!(drive_target(&click, &[result.clone(), result]), None);
    }

    #[test]
    fn first_frame_timeout_keeps_privacy_holds_resumable() {
        let limit = crate::portal::FIRST_FRAME_TIMEOUT;
        assert!(first_frame(None, limit).is_err());
        assert!(first_frame(Some(crate::portal_dbus::WAITING_FOR_FRAME), limit).is_err());
        assert_eq!(first_frame(None, Duration::ZERO), Ok(false));
        assert_eq!(first_frame(Some("Private field"), limit), Ok(true));
    }

    #[test]
    fn answer_insert_strips_bidi_and_control_characters_and_limits_scalars() {
        assert_eq!(insert_text(" a\n\u{200b} b\u{ad}\u{1}\u{202c} "), "a b");
        let limit = freefall_client_core::lines::MAX_TYPE_CHARS;
        assert_eq!(insert_text(&format!("{} b", "a".repeat(limit - 1))).len(), limit - 1);
        assert_eq!(insert_text(&"é".repeat(limit + 1)).chars().count(), limit);
    }
}
