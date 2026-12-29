use super::audio::{self, Health, Recording};
use super::{Session, Settings, emit, error};
use freefall_client_core::protocol::{Point, SessionCreated};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub fn provider(spec: Option<&str>) -> (&str, &'static str) {
    let spec = spec.unwrap_or_default();
    match spec.split(':').next().unwrap_or_default().to_ascii_lowercase().as_str() {
        "gemini-live" | "gemini" | "gemini-duplex" => (spec, "Google"),
        "openai-realtime" | "realtime" | "openai" => (spec, "OpenAI"),
        _ => ("gemini-live:gemini-live-1", "Google"),
    }
}

pub struct Voice {
    recording: Option<Recording>,
    seq: u32,
    live_ran: bool,
    pub pending: Option<(Instant, String)>,
    // live.state carries no attempt ID. Do not overlap two attempts.
    ending: Option<Instant>,
    restart: Option<Instant>,
    pub gate: audio::Gate,
    pub pressed: Instant,
}

pub fn live_off() {
    emit(json!({"type":"live.state","data":{"on":false}}));
}

fn microphone(on: bool, live: bool, level: f64) {
    emit(json!({"type":"microphone","on":on,"live":live,"level":level}));
}

impl Voice {
    pub fn new(gate: audio::Gate) -> Self {
        Self {
            recording: None,
            seq: 0,
            live_ran: false,
            pending: None,
            ending: None,
            restart: None,
            gate,
            pressed: Instant::now(),
        }
    }

    fn live(&self) -> bool {
        self.recording.as_ref().is_some_and(|r| r.live)
    }

    fn open(&mut self, settings: &Settings, fake: bool, live: bool) -> bool {
        if self.gate.released(live, self.pressed) {
            return false;
        }
        if !live {
            microphone(true, false, 0.);
        }
        match Recording::start(live, settings.microphone.as_deref(), fake, &self.gate, self.pressed) {
            Ok(r) => {
                self.recording = Some(r);
                if live {
                    microphone(true, true, 0.);
                }
                true
            }
            Err(e) => {
                microphone(false, false, 0.);
                error(e);
                false
            }
        }
    }

    pub fn talk(
        &mut self,
        c: &mut Session,
        settings: &Settings,
        fake: bool,
        down: bool,
        when: Instant,
        pointer: Option<Point>,
    ) -> Result<(), String> {
        if self.live() || (self.pending.is_some() && down) {
            return Ok(());
        }
        if down {
            if self.recording.is_none() && !self.gate.released(false, when) {
                self.pressed = when;
                c.resume_input();
                self.open(settings, fake, false);
            }
        } else {
            self.release(c, pointer)?;
        }
        Ok(())
    }

    fn release(&mut self, c: &mut Session, pointer: Option<Point>) -> Result<(), String> {
        if let Some(r) = self.recording.take() {
            let sent = r.finish(|pcm| self.send(c, pcm));
            microphone(false, false, 0.);
            if self.gate.cancelled(self.pressed) {
                return Ok(());
            }
            if !sent? {
                c.pause_work()?;
                error(audio::UNAVAILABLE);
                return Ok(());
            }
            c.end_audio(pointer)?;
            emit(json!({"type":"computer.label.updated","data":{"label":"Thinking"}}));
        }
        Ok(())
    }

    pub fn request_live(
        &mut self,
        settings: &Settings,
        created: &SessionCreated,
        accepted: &[String],
        id: String,
    ) -> bool {
        if self.live() || self.pending.is_some() {
            return false;
        }
        if settings.voice_local {
            error(
                "To use Live, turn off Voice stays on this computer in Settings > Voice. Live streams your voice to its model.",
            );
            return false;
        }
        if created.voice_local == Some(true) {
            error(
                "To use Live, start the brain with a cloud --stt, or set stt in ~/.config/freefall/config.toml. If you just changed Settings > Voice, try again in a moment.",
            );
            return false;
        }
        let (_, company) = provider(settings.live_provider.as_deref());
        if !accepted.iter().any(|s| s == company) {
            self.pending = Some((Instant::now(), id.clone()));
            emit(
                json!({"type":"consent","id":id,"live":true,"message":format!("Live streams your voice and screen to {company}.")}),
            );
            return false;
        }
        true
    }

    pub fn start_live(&mut self, c: &mut Session, settings: &Settings, fake: bool) -> Result<(), String> {
        self.pending = None;
        if self.ending.is_some() {
            self.restart = Some(self.pressed);
            return Ok(());
        }
        self.release(c, None)?;
        if self.open(settings, fake, true) {
            self.live_ran = false;
            c.resume_input();
            c.start_live(provider(settings.live_provider.as_deref()).0)?;
        } else {
            live_off();
        }
        Ok(())
    }

    pub fn binding_changed(&mut self, c: &mut Session) -> Result<(), String> {
        if self.recording.is_some() && !self.live() {
            self.discard(false);
            c.pause_work()?;
        }
        Ok(())
    }

    pub fn end_live(&mut self, c: &mut Session) -> Result<(), String> {
        self.pending = None;
        self.restart = None;
        if self.live() {
            self.interrupted();
            live_off();
            c.stop_live()?;
            // The provider may already have closed before our stop arrived.
            // In that case the brain is buffering in-flight PCM for Talk.
            if self.live_ran {
                c.pause_work()?;
            }
        }
        Ok(())
    }

    pub fn interrupted(&mut self) {
        if self.live() {
            self.ending = Some(Instant::now());
        }
        self.discard(false);
    }

    pub fn discard(&mut self, disconnected: bool) {
        self.restart = None;
        if disconnected {
            self.ending = None;
        }
        self.pending = None;
        let talk = self.recording.is_some() && !self.live();
        if self.recording.take().is_some() {
            microphone(false, false, 0.);
            if disconnected && talk {
                error("Connection changed. Recording discarded.");
            }
        }
    }

    pub fn state(&mut self, c: &mut Session, data: &Value) -> Result<bool, String> {
        if !self.live() {
            if data["on"] == false {
                self.ending = None;
                return Ok(self.restart.is_none());
            }
            if self.ending.is_none() {
                c.stop_live()?;
                self.ending = Some(Instant::now());
            }
            return Ok(false);
        }
        if data["on"] == true && !data["audio_rate"].is_null() && data["audio_rate"] != 24000 {
            self.end_live(c)?;
            error("Live needs 24 kHz audio");
            return Ok(false);
        }
        if data["on"] == true {
            self.live_ran = true;
        } else {
            self.discard(false);
            // The server may already be buffering in-flight Live PCM as
            // the next Talk. Flush that buffer on a provider-side stop.
            if self.live_ran {
                c.pause_work()?;
            }
            if let Some(reason) = data["error"].as_str().filter(|s| !s.is_empty()) {
                let short = if reason.starts_with("Live needs") {
                    "Live needs an API key"
                } else if self.live_ran {
                    "Live stopped"
                } else {
                    "Live did not start"
                };
                emit(json!({"type":"error","message":reason,"short":short}));
            }
        }
        Ok(true)
    }

    fn send(&mut self, c: &mut Session, pcm: &[u8]) -> Result<(), String> {
        if self.gate.cancelled(self.pressed) {
            return Ok(());
        }
        self.seq = self.seq.wrapping_add(1);
        c.send_audio(self.seq, pcm)
    }

    pub fn tick(&mut self, c: &mut Session, settings: &Settings, fake: bool) -> Result<(), String> {
        if let Some(since) = self.ending {
            if since.elapsed() >= Duration::from_secs(10) {
                return Err("Live did not stop".into());
            }
        } else if let Some(pressed) = self.restart.take() {
            self.pressed = pressed;
            self.start_live(c, settings, fake)?;
        }
        if self.live() && !self.live_ran && self.pressed.elapsed() >= Duration::from_secs(10) {
            self.end_live(c)?;
            error("Live did not start");
        }
        let Some(mut recording) = self.recording.take() else {
            return Ok(());
        };
        let live = recording.live;
        let health = recording.read(|pcm| {
            if !live || (self.live_ran && !self.gate.released(true, self.pressed)) {
                self.send(c, pcm)?;
            }
            microphone(true, live, audio::level(pcm));
            Ok(())
        });
        self.recording = Some(recording);
        let health = health?;
        if self.gate.released(live, self.pressed) {
            return Ok(());
        }
        match health {
            Health::Healthy => {}
            Health::Warn => emit(json!({"type":"microphone_warning","message":"No microphone audio"})),
            Health::Stop => {
                if live {
                    self.end_live(c)?;
                    error("Microphone stopped: Live is off");
                } else {
                    self.pending = None;
                    self.release(c, None)?;
                    error("Microphone stopped: no sound");
                }
            }
            Health::Failed => {
                // The brain buffers push-to-talk until release. An escape
                // NACK discards partial audio without transcribing it.
                if live {
                    self.end_live(c)?;
                } else {
                    self.discard(false);
                    c.pause_work()?;
                }
                error("Microphone unavailable");
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_app_providers() {
        assert_eq!(provider(Some("qwen-omni:test")), provider(None));
        assert_eq!(provider(Some("fake")), ("gemini-live:gemini-live-1", "Google"));
        assert_eq!(provider(Some("realtime:model")), ("realtime:model", "OpenAI"));
    }
}
