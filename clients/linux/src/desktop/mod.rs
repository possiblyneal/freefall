//! Private, newline-delimited desktop IPC. The parent owns the UI and the
//! brain process. This child alone owns the microphone, portal and socket.
mod audio;
mod guide;
#[cfg(feature = "pipewire")]
mod microphone;
mod runtime;
mod voice;

use crate::{CLIENT_NAME, display, monitor};
use freefall_client_core::privacy::CaptureScope;
use freefall_client_core::protocol::{Mode, Point};
use freefall_client_core::transport::{WsTransport, validate_desktop_url};
use freefall_client_core::{Client, ClientConfig, fakes, owner};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
    mpsc::{self, Sender},
};
use std::time::Instant;

type Session = Client<WsTransport>;

#[derive(Deserialize, Default)]
struct Settings {
    mode: Mode,
    private: Option<String>,
    #[serde(default)]
    private_pixels: bool,
    speed: Option<u8>,
    drive_output: Option<String>,
    microphone: Option<String>,
    live_provider: Option<String>,
    talk_shortcut: Option<String>,
    open_shortcut: Option<String>,
    stop_shortcut: Option<String>,
    #[serde(default)]
    drive_consent: bool,
    #[serde(default)]
    voice_local: bool,
    #[serde(default)]
    see_freefall: bool,
    #[serde(default)]
    guide_layer: bool,
    #[serde(default)]
    see_drawings: bool,
    hide_password_managers: Option<bool>,
    confirm_risky: Option<bool>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Command {
    Start(Settings),
    Drawing {
        event: String,
        ids: Vec<String>,
    },
    Consent {
        id: String,
        allow: bool,
    },
    Confirm {
        id: String,
        allow: bool,
    },
    Text {
        text: String,
    },
    Memory {
        text: String,
    },
    Replay {
        text: String,
    },
    Prepare,
    PanelVisible,
    PanelHidden,
    Insert {
        text: String,
    },
    Ptt {
        down: bool,
        pointer: Option<Point>,
    },
    Live {
        on: bool,
    },
    Cancel,
    Stop,
    #[serde(skip)]
    Key(Shortcut),
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Shortcut {
    Talk(bool),
    Open,
    Stop,
    Changed,
    Lost,
}

pub(crate) struct Shortcuts {
    pub talk: String,
    pub open: String,
    pub stop: String,
    pub require_stop: bool,
    pub events: Events,
}

impl Shortcuts {
    pub fn report(keys: &[(String, String)]) {
        let key = |id: &str| keys.iter().find(|(k, _)| k == id).map_or("", |(_, v)| v.as_str());
        let (talk, open, stop) = (
            key("freefall-talk"),
            key("freefall-open"),
            key(monitor::STOP_SHORTCUT_ID),
        );
        emit(json!({"type":"shortcuts","talk":talk,"open":open,"stop":stop}));
        let missing = [("Talk", talk), ("Open", open), ("Stop", stop)]
            .into_iter()
            .filter_map(|(name, key)| key.trim().is_empty().then_some(name))
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            shortcut_error(&format!(
                "Unbound shortcuts: {}. Check Freefall in System Settings > Shortcuts.",
                missing.join(", ")
            ));
        }
    }
}

#[derive(Clone)]
pub(crate) struct Events {
    tx: Sender<(Instant, Command)>,
    gate: audio::Gate,
    stopping: Arc<AtomicUsize>,
}

impl Events {
    pub fn shortcut(&self, key: Shortcut) -> bool {
        self.send(Command::Key(key))
    }

    fn send(&self, cmd: Command) -> bool {
        if matches!(
            cmd,
            Command::Stop | Command::Cancel | Command::Key(Shortcut::Lost | Shortcut::Stop)
        ) {
            self.stopping.fetch_add(1, Ordering::AcqRel);
            Session::interrupt_input();
            self.gate.cancel();
        }
        if matches!(
            cmd,
            Command::Ptt { down: false, .. } | Command::Key(Shortcut::Talk(false) | Shortcut::Changed)
        ) {
            self.gate.release(false);
        }
        if matches!(cmd, Command::Live { on: false }) {
            self.gate.release(true);
        }
        self.tx.send((Instant::now(), cmd)).is_ok()
    }
}

fn emit(event: Value) {
    let _ = writeln!(io::stdout().lock(), "{event}");
}
fn error(message: &str) {
    emit(json!({"type":"error","message":message}));
}
fn shortcut_error(message: &str) {
    emit(json!({"type":"shortcut_error","message":message}));
}

fn read_commands(events: Events) {
    let mut input = io::stdin().lock();
    loop {
        let mut line = String::new();
        match input.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            _ => match serde_json::from_str::<Command>(&line) {
                Ok(Command::Stop) => break,
                Ok(c) => {
                    if !events.send(c) {
                        return;
                    }
                }
                Err(_) => error("Invalid desktop request"),
            },
        }
    }
    events.send(Command::Stop);
}

pub fn main(args: &[String]) -> i32 {
    let result = run(args);
    if let Err(e) = &result {
        error(e);
    }
    emit(json!({"type":"stopped","message":result.as_ref().err().map_or("Stopped", String::as_str)}));
    i32::from(result.is_err())
}

fn run(args: &[String]) -> Result<(), String> {
    let fake = args.iter().any(|a| a == "--fake");
    let args: Vec<_> = args.iter().map(String::as_str).filter(|a| *a != "--fake").collect();
    let ["--brain", url] = args.as_slice() else {
        return Err("desktop --brain URL [--fake]".into());
    };
    validate_desktop_url(url)?;
    let (tx, rx) = mpsc::channel();
    let stopping = Arc::new(AtomicUsize::new(0));
    let gate = audio::Gate::default();
    let events = Events {
        gate: gate.clone(),
        tx,
        stopping: stopping.clone(),
    };
    let stdin = events.clone();
    std::thread::spawn(move || read_commands(stdin));
    let mut settings = match rx.recv().map_err(|e| e.to_string())?.1 {
        Command::Start(s) => s,
        Command::Stop => return Ok(()),
        _ => return Err("Expected start".into()),
    };
    let mut cfg = ClientConfig::new(CLIENT_NAME);
    if !url.starts_with("wss://") {
        cfg.owner_token = owner::from_env(url);
    }
    if std::env::var_os(owner::TOKEN_ENV).is_some() && cfg.owner_token.is_none() {
        return Err("Brain address or owner token mismatch".into());
    }
    cfg.mode = settings.mode;
    cfg.drive_consent = settings.drive_consent;
    cfg.hide_password_managers = settings.hide_password_managers.unwrap_or(true);
    if cfg.mode == Mode::Drive && !cfg.drive_consent {
        return Err("Drive needs your permission".into());
    }
    let private = settings.private.as_deref().filter(|s| !s.is_empty());
    let (backends, monitor, target) = if fake {
        let target = private.map(|_| freefall_client_core::runner::FAKE_TARGET);
        let (backends, fixture) = fakes::backends(target);
        if cfg.mode == Mode::Drive {
            *fixture.focus.borrow_mut() = Some("fixture editor".into());
            *fixture.editable.borrow_mut() = Some("fixture-field".into());
        }
        (backends, monitor::ChannelMonitor::idle(), target)
    } else {
        if display::detect(&|key| std::env::var(key).ok()) != display::DisplayServer::Wayland {
            return Err("The desktop session needs Wayland".into());
        }
        let shortcuts = Shortcuts {
            require_stop: cfg.mode == Mode::Drive,
            talk: settings.talk_shortcut.clone().unwrap_or_else(|| "CTRL+space".into()),
            open: settings
                .open_shortcut
                .clone()
                .unwrap_or_else(|| "SHIFT+LOGO+space".into()),
            stop: settings
                .stop_shortcut
                .clone()
                .unwrap_or_else(|| monitor::STOP_SHORTCUT_TRIGGER.into()),
            events,
        };
        let mut real = crate::linux::build(
            cfg.mode,
            private,
            Some(shortcuts),
            settings.drive_output.as_deref(),
            settings.private_pixels,
        )?;
        let drawings =
            cfg.mode == Mode::Guide && settings.private.is_none() && settings.guide_layer && settings.see_drawings;
        let controls = settings.see_freefall && (cfg.mode != Mode::Guide || drawings);
        settings.see_drawings = real.backends.capture.set_visibility(controls, drawings);
        if real.stops.shortcut.is_none() {
            shortcut_error(&real.stops.missing.join(". "));
            if cfg.mode == Mode::Drive {
                return Err("Drive needs a working stop shortcut".into());
            }
        }
        let monitor =
            crate::require_monitor(cfg.mode, real.monitor).map_err(|e| crate::with_cause(e, real.monitor_error))?;
        (real.backends, monitor, real.target)
    };
    if let Some(name) = private {
        cfg.scope = CaptureScope::Private {
            display: 1,
            binding: target.ok_or("No shared app")?,
            name: name.to_string(),
        };
    }
    runtime::Runtime::new(settings, rx, stopping, fake, gate).run(url, cfg, backends, monitor)
}
