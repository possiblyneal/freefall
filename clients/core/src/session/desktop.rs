//! Operations for a resident desktop client. Only the connection owns command
//! queues, input state, frame mappings and recordings. Never reuse them on retry.
use super::*;

impl<T: Transport> Client<T> {
    /// The desktop preference is 0 for Careful, 1 for Normal, 2 for Fast.
    pub fn set_automation_speed(&mut self, speed: u8) {
        self.pace = match speed {
            0 => Pace::Careful(None),
            2 => Pace::Fast(None),
            _ => Pace::Normal,
        };
    }

    pub fn desktop_capture_interval(&self) -> Duration {
        if self.refresh_before_capture || self.pending.is_some() || self.approved.is_some() {
            return Duration::from_millis(250);
        }
        self.pace.interval()
    }

    /// None when the desktop cannot create a drawing layer. Otherwise
    /// the flag says whether the screen capture includes its pixels.
    pub fn guide_layer(&mut self, visible: Option<bool>) {
        if self.cfg.mode == Mode::Guide {
            self.guide_layer = visible;
        }
    }

    /// Validate all displayed sources with one compositor probe, even
    /// when several turns contributed marks. Never keep an evicted frame.
    pub fn guide_sources(&self) -> Vec<u32> {
        let Some((latest, _)) = self.frames.back() else {
            return vec![];
        };
        let Some((seq, focus)) = self.frame_focus.back() else {
            return vec![];
        };
        if latest != seq || self.visual_frame(*seq).is_none() {
            return vec![];
        }
        self.frame_focus
            .iter()
            .filter_map(|(s, f)| (f == focus && self.frames.iter().any(|(n, _)| n == s)).then_some(*s))
            .collect()
    }

    pub fn take_guide_escape(&mut self) -> bool {
        std::mem::take(&mut self.guide_escape)
    }

    pub fn drawing_event(&mut self, kind: &str, ids: &[String]) -> Result<(), String> {
        if self.guide_layer.is_some() && matches!(kind, "cleared" | "dismissed") {
            self.send("draw.event", &json!({"kind":kind,"ids":ids,"by":"user"}))?;
        }
        Ok(())
    }

    pub fn start_desktop(
        &mut self,
        confirmations: bool,
        cancelled: impl Fn() -> bool,
    ) -> Result<SessionCreated, String> {
        self.handshake(Duration::from_secs(10), Some(confirmations), cancelled)
    }

    /// Answer WebSocket pings while waiting for disclosure. Never queue an
    /// unsolicited command for execution after the user accepts.
    pub fn wait_for_consent(&mut self, timeout: Duration) -> Result<(), String> {
        match self.t.recv(timeout)? {
            Some(Incoming::Closed) => Err(closed(self.t.close_reason())),
            _ => Ok(()),
        }
    }

    /// Keep the portal grants and the exact Private process binding across a
    /// socket drop. Leave inert backends for Drop's unconditional release.
    pub fn into_backends(mut self) -> Backends {
        self.release_input();
        self.b.capture.request_fresh_frame();
        std::mem::replace(&mut self.b, crate::fakes::backends(None).0)
    }

    pub fn capture_revoked(&self) -> bool {
        self.capture_failed || self.guard.tripped().is_some()
    }

    /// Abort a task and flush the brain's recording buffer while continuing
    /// to check for recovery of a temporarily held capture.
    pub fn pause_work(&mut self) -> Result<(), String> {
        self.interrupt(NackScope::Escape)
    }

    pub fn user_stop(&mut self) -> Result<(), String> {
        self.stopped = true;
        self.interrupt(NackScope::Escape)
    }

    pub fn resume_input(&mut self) {
        self.stopped = false;
        self.arbiter.kill.reset();
    }

    /// Replayed titles can come from a planner. Never send as a user request.
    pub fn replay(&mut self, text: &str) -> Result<(), String> {
        if self.cfg.mode != Mode::DryRun {
            return Err("Replay requires Dry-run".into());
        }
        self.report_desktop()?;
        self.send(ev::INPUT_TEXT_APPEND, &json!({"text":text,"replay":true}))
    }

    pub fn set_memory(&mut self, text: &str) -> Result<(), String> {
        self.send(ev::MEMORY_SET, &json!({"text":text}))
    }

    pub fn send_audio(&mut self, seq: u32, pcm: &[u8]) -> Result<(), String> {
        if self.session.is_none() || self.stopped || pcm.is_empty() || pcm.len() % 2 != 0 {
            return Err("invalid recording or inactive session".into());
        }
        self.t
            .send_binary(media::encode(MediaKind::AudioIn, self.now(), seq, pcm))
    }

    pub fn end_audio(&mut self, pointer: Option<Point>) -> Result<(), String> {
        // Refresh context, but never replace the point sampled on release
        // with a later position after the recording queue has drained.
        self.report_desktop()?;
        self.send(
            ev::INPUT_AUDIO_END,
            &pointer.map_or_else(|| json!({}), |p| json!({"pointer":p})),
        )
    }

    pub fn start_live(&mut self, provider: &str) -> Result<(), String> {
        self.send(ev::LIVE_START, &json!({"provider":provider,"speak":false}))
    }

    pub fn stop_live(&mut self) -> Result<(), String> {
        self.send(ev::LIVE_STOP, &json!({}))
    }

    pub fn panel_needs_focus_handoff(&self) -> bool {
        self.cfg.mode == Mode::Drive || (self.cfg.mode == Mode::Guide && self.binding().is_some())
    }

    /// A panel transition changes KWin's scene. Drop the old mappings
    /// and start the next capture with a new verified baseline. The normal
    /// privacy and sharing checks apply to that entire capture.
    pub fn panel_transition(&mut self) -> Result<(), String> {
        if self.panel_needs_focus_handoff() {
            self.discard_frame_context();
            self.refresh_before_capture = true;
            // The brain also has a cached frame. Mark it stale before
            // any request, including instant commands and Talk release.
            if self.frames_held.is_none() {
                self.frames_held = Some((PANEL_VISIBLE.into(), self.now()));
                self.send_state(self.b.input.held(), Point { x: 0., y: 0. }, None)?;
            }
        }
        Ok(())
    }

    /// Capture verifies that its frame still describes this editable field.
    /// The field identity stays local across the panel's activation.
    pub(super) fn background_destination(&mut self) -> Option<(String, TargetBinding, AxElement)> {
        if !self.linux_background()
            || self.capture_revoked()
            || self.frames_held.is_some()
            || self.stopped
            || self.b.capture.privacy_hold().is_some()
            || input_interrupted()
        {
            return None;
        }
        let target = self.binding()?;
        let m = self.frames.back()?.1;
        let tree = self.b.ax.tree(target, m.region, m.frame).ok()?;
        if privacy::types_into_secure(&tree, target, None) {
            return None;
        }
        let now = privacy::action_table(self.b.ax.as_ref(), &tree, target, m.frame);
        let (_, table) = self.tables.back()?;
        let mut fields = now
            .elements
            .iter()
            .filter(|e| e.role == "field" && e.enabled != Some(false));
        let field = fields.next()?;
        if fields.next().is_some()
            || now.omitted.iter().any(|(role, _)| role == "field")
            || unique_target(&now, table, field) != Some(field)
        {
            return None;
        }
        self.b.ax.edit_field(target, field, FieldEdit::Destination).ok()?;
        let identity = self.b.ax.identity(field)?;
        // Kept only in this worker. Pin contents as well as process and object.
        let token = serde_json::to_string(&(target.pid, target.start_time, identity, field)).ok()?;
        if self.b.capture.privacy_hold().is_some() || input_interrupted() {
            return None;
        }
        Some((token, target, field.clone()))
    }

    pub fn editable_field(&mut self) -> Option<String> {
        if self.linux_background() {
            return self.background_destination().map(|v| v.0);
        }
        if self.cfg.mode != Mode::Drive
            || self.capture_revoked()
            || self.frame_focus.is_empty()
            || self.stopped
            || self.b.capture.privacy_hold().is_some()
            || self.b.capture.focused_password() != Some(false)
        {
            return None;
        }
        self.b
            .capture
            .editable_focus_identity()
            .ok()
            .flatten()
            .filter(|s| !s.is_empty())
    }

    pub fn insert_answer(&mut self, text: &str, original: Option<String>) -> Result<bool, String> {
        if self.pending_insert.is_some() || self.stopped || self.capture_revoked() || self.frames_held.is_some() {
            return Ok(false);
        }
        let mut request = json!({"text":text});
        match self.cfg.mode {
            Mode::DryRun => (),
            Mode::Drive | Mode::Background => {
                let Some(original) = original else { return Ok(false) };
                if self.linux_background() {
                    let Some((token, _, row)) = self.background_destination() else {
                        return Ok(false);
                    };
                    if token != original {
                        return Ok(false);
                    }
                    request["element"] = json!({"table":self.tables.back().unwrap().0,"n":row.n});
                } else if self.editable_field().as_ref() != Some(&original) {
                    return Ok(false);
                }
                self.insert_approval = None;
                self.pending_insert = Some((original, text.into()));
            }
            _ => return Ok(false),
        }
        self.send(ev::ANSWER_INSERT, &request)?;
        Ok(true)
    }

    /// CLI history is consumed at exit. A resident client delivers events
    /// immediately and must not accumulate a transcript or typed values.
    pub fn clear_history(&mut self) {
        self.log.clear();
        self.results.clear();
        self.previews.clear();
        self.refusals.clear();
        // The takeover arbiter still needs the last planning status.
        self.labels.drain(..self.labels.len().saturating_sub(1));
        self.said.clear();
    }
}
