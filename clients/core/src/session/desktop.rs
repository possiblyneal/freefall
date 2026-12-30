//! Operations for a resident desktop client. Only the connection owns command
//! queues, input state, frame mappings and recordings. Never reuse them on retry.
use super::*;

impl<T: Transport> Client<T> {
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

    /// A panel transition changes KWin's scene. Drop the old mappings
    /// and start the next capture with a new verified baseline. The normal
    /// privacy and sharing checks apply to that entire capture.
    pub fn panel_transition(&mut self) -> Result<(), String> {
        if self.cfg.mode == Mode::Drive {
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
    pub fn editable_field(&mut self) -> Option<String> {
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
        match self.cfg.mode {
            Mode::DryRun => (),
            Mode::Drive => {
                let Some(original) = original else { return Ok(false) };
                if self.editable_field().as_ref() != Some(&original) {
                    return Ok(false);
                }
                self.pending_insert = Some((original, text.into()));
            }
            _ => return Ok(false),
        }
        self.send(ev::ANSWER_INSERT, &json!({"text":text}))?;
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
