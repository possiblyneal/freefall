//! Run the actual resident binary. --fake uses a generated square wave and
//! the core's fixture JPEG. Only the loopback test listener receives them.
#![cfg(target_os = "linux")]

use freefall_client_core::{
    media::{self, MediaKind},
    owner,
};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};
use tungstenite::{Message, WebSocket};

const LIMIT: Duration = Duration::from_secs(8);
const TOKEN: &str = "fixture-owner-token-00000000000000";

struct Desktop {
    child: Child,
    events: Receiver<Value>,
    listener: TcpListener,
}

impl Drop for Desktop {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Desktop {
    fn new() -> Self {
        Self::with_settings(json!({"type":"start","mode":"dry-run"}))
    }
    fn with_settings(settings: Value) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("ws://{}/v1/session", listener.local_addr().unwrap());
        let mut child = Command::new(env!("CARGO_BIN_EXE_freefall-linux"))
            .args(["desktop", "--brain", &url, "--fake"])
            .env_clear()
            .env("XDG_SESSION_TYPE", "wayland")
            .env(owner::TOKEN_ENV, TOKEN)
            .env(owner::BRAIN_ENV, url)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (tx, events) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines() {
                if tx.send(serde_json::from_str(&line.unwrap()).unwrap()).is_err() {
                    break;
                }
            }
        });
        let mut d = Self {
            child,
            events,
            listener,
        };
        d.send(settings);
        d
    }

    fn send(&mut self, event: Value) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{event}").unwrap();
    }

    fn event(&self, kind: &str) -> Value {
        self.event_within(kind, LIMIT)
    }

    fn event_within(&self, kind: &str, limit: Duration) -> Value {
        let start = Instant::now();
        loop {
            let v = self
                .events
                .recv_timeout(limit.saturating_sub(start.elapsed()))
                .unwrap_or_else(|e| panic!("waiting for {kind}: {e}"));
            if v["type"] == kind {
                return v;
            }
            assert_ne!(v["type"], "error", "{v}");
        }
    }

    fn connect(&self, local: bool, valid: bool) -> Brain {
        self.connect_provider(local, valid, "fake")
    }

    fn connect_provider(&self, local: bool, valid: bool, provider: &str) -> Brain {
        let start = Instant::now();
        let stream = loop {
            if let Ok((s, _)) = self.listener.accept() {
                break s;
            }
            assert!(start.elapsed() < LIMIT);
            std::thread::sleep(Duration::from_millis(5));
        };
        stream.set_nonblocking(false).unwrap();
        stream.set_read_timeout(Some(LIMIT)).unwrap();
        let mut b = Brain(tungstenite::accept(stream).unwrap());
        let data = b.expect("session.create");
        assert!(data["capabilities"].as_array().unwrap().iter().any(|s| s == "live"));
        let nonce = data["owner_nonce"].as_str().unwrap();
        assert_eq!(data["owner_proof"], owner::proof(TOKEN, owner::Role::App, nonce));
        b.say("say", json!({"text":"must be ignored"}));
        b.say(
            "session.created",
            json!({"session":"s","brain":"fixture","provider":provider,"decider":"fake","stt":"fake",
            "voice_local":local,"owner_proof":owner::proof(if valid{TOKEN}else{"wrong"},owner::Role::Brain,nonce)}),
        );
        b
    }

    fn ready(&mut self, local: bool) -> Brain {
        let brain = self.connect(local, true);
        let prompt = self.events.recv_timeout(LIMIT).unwrap();
        assert_eq!(prompt["type"], "consent");
        self.send(json!({"type":"consent","id":prompt["id"],"allow":true}));
        assert_eq!(self.event("ready")["verified"], true);
        brain
    }
}

struct Brain(WebSocket<TcpStream>);
impl Brain {
    fn say(&mut self, kind: &str, data: Value) {
        self.0
            .send(Message::text(
                json!({"type":kind,"session":"s","data":data}).to_string(),
            ))
            .unwrap();
    }

    fn expect(&mut self, kind: &str) -> Value {
        let start = Instant::now();
        loop {
            assert!(start.elapsed() < LIMIT);
            match self.0.read().unwrap() {
                Message::Text(s) => {
                    let event: Value = serde_json::from_str(&s).unwrap();
                    if event["type"] == "media.frame.meta" {
                        continue;
                    }
                    assert_eq!(event["type"], kind, "{event}");
                    return event["data"].clone();
                }
                Message::Binary(b) => {
                    let (k, _, seq, payload) = media::decode(&b).unwrap();
                    if k == MediaKind::ScreenFrame {
                        if kind == "screen" {
                            return json!(seq);
                        }
                        continue;
                    }
                    assert_eq!(k, MediaKind::AudioIn);
                    assert_eq!(payload.len(), 1920);
                    if kind == "audio" {
                        return json!(seq);
                    }
                    assert!(
                        matches!(kind, "input.audio.end" | "live.stop" | "computer.input.nack"),
                        "unexpected audio before {kind}"
                    );
                }
                _ => panic!("unexpected websocket message"),
            }
        }
    }
}

#[test]
fn successive_requests_and_talk_share_one_verified_session() {
    let mut d = Desktop::new();
    let mut b = d.ready(false);
    assert_eq!(b.expect("screen"), 1);
    for text in ["first", "second"] {
        d.send(json!({"type":"text","text":text}));
        assert_eq!(b.expect("input.text.append")["text"], text);
        b.say("task.updated", json!({"task_id":"one","state":"done","title":text}));
        assert_eq!(d.event("task.updated")["data"]["state"], "done");
    }
    d.send(json!({"type":"ptt","down":true}));
    assert_eq!(b.expect("audio"), 1);
    d.send(json!({"type":"ptt","down":false,"pointer":{"x":80,"y":90}}));
    assert_eq!(b.expect("input.audio.end")["pointer"]["x"], 80.);
    b.say("error", json!({"code":"audio","message":"No speech heard"}));
    assert_eq!(d.event("error")["message"], "No speech heard");
    d.send(json!({"type":"stop"}));
    assert_eq!(b.expect("computer.input.nack")["scope"], "escape");
    d.event("stopped");
}

#[test]
fn live_needs_new_consent_and_ack_and_stop_does_not_submit_audio() {
    let mut d = Desktop::new();
    let mut b = d.ready(false);
    d.send(json!({"type":"live","on":true}));
    let prompt = d.event("consent");
    assert_eq!(prompt["live"], true);
    d.send(json!({"type":"consent","id":prompt["id"],"allow":true}));
    assert_eq!(
        b.expect("live.start"),
        json!({"provider":"gemini-live:gemini-live-1","speak":false})
    );
    b.expect("screen");
    b.expect("screen");
    b.say("live.state", json!({"on":true,"audio_rate":24000}));
    b.expect("audio");
    b.say("live.activity", json!({"who":"user","active":true,"interrupted":true}));
    assert_eq!(d.event("live.activity")["data"]["interrupted"], true);
    b.say("live.transcript", json!({"role":"user","text":"fixture"}));
    assert_eq!(d.event("live.transcript")["data"]["text"], "fixture");
    b.expect("audio");
    d.send(json!({"type":"live","on":false}));
    b.expect("live.stop");
    // Live may already have ended at the provider. Any in-flight audio
    // queued by the brain for Talk must be cleared before the next press.
    assert_eq!(b.expect("computer.input.nack")["scope"], "escape");
    b.say("live.state", json!({"on":false}));
    d.send(json!({"type":"ptt","down":true}));
    b.expect("audio");
    d.send(json!({"type":"cancel"}));
    assert_eq!(b.expect("computer.input.nack")["scope"], "escape");
    d.event("cancelled");
    d.send(json!({"type":"ptt","down":false}));
    d.send(json!({"type":"text","text":"again"}));
    assert_eq!(b.expect("input.text.append")["text"], "again");
    drop(d.child.stdin.take());
    d.event("stopped");
}

#[test]
fn disconnect_discards_held_talk_and_does_not_replay() {
    let mut d = Desktop::new();
    let mut b = d.ready(false);
    d.send(json!({"type":"text","text":"sent"}));
    b.expect("input.text.append");
    d.send(json!({"type":"ptt","down":true}));
    b.expect("audio");
    drop(b);
    assert_eq!(d.event("error")["message"], "Connection changed. Recording discarded.");
    assert_eq!(d.event("reconnecting")["attempt"], 1);
    d.send(json!({"type":"ptt","down":false}));
    d.send(json!({"type":"text","text":"new"}));
    let mut b = d.connect(false, true);
    d.event("reconnected");
    assert_eq!(b.expect("input.text.append")["text"], "new");
    d.send(json!({"type":"stop"}));
    d.event("stopped");
}

#[test]
fn local_voice_refuses_live_before_consent_and_bad_proof_sends_nothing() {
    let mut d = Desktop::new();
    let mut b = d.ready(true);
    d.send(json!({"type":"live","on":true}));
    assert!(
        d.events.recv_timeout(LIMIT).unwrap()["message"]
            .as_str()
            .unwrap()
            .contains("cloud --stt")
    );
    d.send(json!({"type":"stop"}));
    b.expect("computer.input.nack");
    d.event("stopped");
    let d = Desktop::new();
    let mut b = d.connect(false, false);
    assert!(d.event("error")["message"].as_str().unwrap().contains("not verified"));
    d.event("stopped");
    assert!(b.0.read().is_err());
}

#[test]
fn a_local_microphone_setting_refuses_remote_transcription() {
    let mut d = Desktop::with_settings(json!({"type":"start","mode":"dry-run","voice_local":true}));
    let mut b = d.ready(false);
    d.send(json!({"type":"ptt","down":true}));
    assert_eq!(d.events.recv_timeout(LIMIT).unwrap()["type"], "error");
    d.send(json!({"type":"stop"}));
    b.expect("computer.input.nack");
}

#[test]
fn a_provider_drop_discards_live_audio_before_the_next_press() {
    let mut d = Desktop::new();
    let mut b = d.ready(false);
    d.send(json!({"type":"live","on":true}));
    let prompt = d.event("consent");
    d.send(json!({"type":"consent","id":prompt["id"],"allow":true}));
    b.expect("live.start");
    b.say("live.state", json!({"on":true,"audio_rate":24000}));
    b.expect("audio");
    b.say("live.state", json!({"on":false,"error":"provider stopped"}));
    assert_eq!(d.event("error")["short"], "Live stopped");
    d.send(json!({"type":"text","text":"next"}));
    b.expect("computer.input.nack");
    assert_eq!(b.expect("input.text.append")["text"], "next");
}

#[test]
fn numbered_list_cancellation_and_next_result_are_distinct() {
    let mut d = Desktop::new();
    let mut b = d.ready(false);
    b.expect("screen");
    b.expect("screen"); // idle session still supplies the next request's frame
    for (id, text, result) in [(1, "1. first\n2. second", "stopped"), (2, "another request", "done")] {
        d.send(json!({"type":"text","text":text}));
        assert_eq!(b.expect("input.text.append")["text"], text);
        b.say("task.updated", json!({"task_id":id,"state":"active","title":text}));
        assert_eq!(d.event("task.updated")["data"]["task_id"], id);
        if result == "stopped" {
            d.send(json!({"type":"cancel"}));
            assert_eq!(b.expect("computer.input.nack")["scope"], "escape");
            d.event("cancelled");
        }
        let task = json!({"task_id":id,"state":result,"title":text});
        b.say("task.updated", task.clone());
        assert_eq!(d.event("task.updated")["data"], task);
    }
    drop(d.child.stdin.take());
    d.event("stopped");
    assert!(d.child.wait().unwrap().success());
}

#[test]
fn repeated_down_and_up_submit_only_once_per_hold() {
    let mut d = Desktop::new();
    let mut b = d.ready(false);
    for _ in 0..2 {
        for _ in 0..2 {
            d.send(json!({"type":"ptt","down":true}));
        }
        assert_eq!(d.event("microphone")["on"], true);
        b.expect("audio");
        for _ in 0..2 {
            d.send(json!({"type":"ptt","down":false}));
        }
        b.expect("input.audio.end");
        assert_eq!(d.event("computer.label.updated")["data"]["label"], "Thinking");
    }
    d.send(json!({"type":"stop"}));
    b.expect("computer.input.nack");
    d.event("stopped");
}

#[test]
fn consent_refusal_drops_queued_text_and_sends_no_frames() {
    let mut d = Desktop::new();
    let mut b = d.connect(false, true);
    let prompt = d.event("consent");
    d.send(json!({"type":"text","text":"queued"}));
    d.send(json!({"type":"consent","id":prompt["id"],"allow":false}));
    d.event("stopped");
    assert!(b.0.read().is_err());
}

#[test]
fn live_disconnect_requires_new_disclosure_and_never_reopens_streams() {
    let mut d = Desktop::new();
    let mut b = d.ready(false);
    d.send(json!({"type":"live","on":true}));
    let prompt = d.event("consent");
    d.send(json!({"type":"consent","id":prompt["id"],"allow":true}));
    b.expect("live.start");
    b.say("live.state", json!({"on":true}));
    b.expect("audio");
    drop(b);
    while d.event("microphone")["on"] != false {}
    d.event("reconnecting");
    d.send(json!({"type":"text","text":"pending"}));
    let mut b = d.connect_provider(false, true, "openai");
    let prompt = d.event("consent");
    assert!(prompt["message"].as_str().unwrap().contains("OpenAI"));
    d.send(json!({"type":"consent","id":prompt["id"],"allow":false}));
    d.event("stopped");
    assert!(b.0.read().is_err());
}

#[test]
fn missing_or_denied_microphone_never_dispatches() {
    for mic in ["fixture:missing", "fixture:denied"] {
        let mut d = Desktop::with_settings(json!({"type":"start","mode":"dry-run","microphone":mic}));
        let mut b = d.ready(false);
        d.send(json!({"type":"ptt","down":true}));
        assert_eq!(d.event("error")["message"], "Microphone unavailable");
        d.send(json!({"type":"ptt","down":false}));
        d.send(json!({"type":"live","on":true}));
        let prompt = d.event("consent");
        d.send(json!({"type":"consent","id":prompt["id"],"allow":true}));
        assert_eq!(d.event("error")["message"], "Microphone unavailable");
        d.send(json!({"type":"stop"}));
        b.expect("computer.input.nack");
        d.event("stopped");
    }
}

#[test]
fn stop_during_handshake_exits_promptly() {
    let mut d = Desktop::new();
    let start = Instant::now();
    let stream = loop {
        if let Ok((s, _)) = d.listener.accept() {
            break s;
        }
        assert!(start.elapsed() < LIMIT);
        std::thread::sleep(Duration::from_millis(5));
    };
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(LIMIT)).unwrap();
    let mut b = Brain(tungstenite::accept(stream).unwrap());
    b.expect("session.create");
    d.send(json!({"type":"stop"}));
    assert_eq!(
        d.events.recv_timeout(Duration::from_secs(2)).unwrap()["type"],
        "stopped"
    );
}

#[test]
fn a_stalled_microphone_discards_partial_speech_while_talk_is_held() {
    let mut d = Desktop::with_settings(json!({"type":"start","mode":"dry-run","microphone":"fixture:stalled"}));
    let mut b = d.ready(false);
    d.send(json!({"type":"ptt","down":true}));
    b.expect("audio");
    d.event("microphone_warning");
    let error = d.event_within("error", Duration::from_secs(14));
    assert_eq!(error["message"], "Microphone stopped: no sound");
    b.expect("computer.input.nack");
    d.send(json!({"type":"ptt","down":false}));
    d.send(json!({"type":"text","text":"next"}));
    assert_eq!(b.expect("input.text.append")["text"], "next");
}

#[test]
fn microphone_loss_during_talk_and_live_releases_without_a_task() {
    let mut d = Desktop::with_settings(json!({"type":"start","mode":"dry-run","microphone":"fixture:lost"}));
    let mut b = d.ready(false);
    d.send(json!({"type":"ptt","down":true}));
    b.expect("audio");
    assert_eq!(d.event("error")["message"], "Microphone unavailable");
    b.expect("computer.input.nack");
    d.send(json!({"type":"ptt","down":false}));
    d.send(json!({"type":"live","on":true}));
    let prompt = d.event("consent");
    d.send(json!({"type":"consent","id":prompt["id"],"allow":true}));
    b.expect("live.start");
    b.say("live.state", json!({"on":true}));
    b.expect("live.stop");
    assert_eq!(d.event("error")["message"], "Microphone unavailable");
    d.send(json!({"type":"stop"}));
    d.event("stopped");
}

#[test]
fn late_or_wrong_live_ack_never_reopens_a_microphone() {
    let mut d = Desktop::new();
    let mut b = d.ready(false);
    d.send(json!({"type":"live","on":true}));
    let prompt = d.event("consent");
    d.send(json!({"type":"consent","id":prompt["id"],"allow":true}));
    b.expect("live.start");
    b.say("live.state", json!({"on":true,"audio_rate":16000}));
    b.expect("live.stop");
    d.event("error");
    b.say("live.state", json!({"on":true,"audio_rate":24000}));
    b.say("say", json!({"text":"still connected"}));
    assert_eq!(d.events.recv_timeout(LIMIT).unwrap()["type"], "say");
    d.send(json!({"type":"text","text":"fresh"}));
    b.expect("input.text.append");
    d.send(json!({"type":"stop"}));
    d.event("stopped");
}

#[test]
fn a_confirmation_is_redacted_bound_to_its_id_and_cancelled_on_stop() {
    let mut d = Desktop::new();
    let mut b = d.ready(false);
    b.say(
        "confirm.request",
        json!({"confirm_id":"ask","cmd_id":"one","summary":"type \"secret\"","countdown_s":30.0}),
    );
    let request = d.events.recv_timeout(LIMIT).unwrap();
    assert_eq!(request["type"], "confirm");
    assert!(!request.to_string().contains("secret"));
    assert_eq!(request["message"], "type [typed 6 chars]");
    d.send(json!({"type":"confirm","id":"other","allow":true}));
    d.send(json!({"type":"cancel"}));
    assert_eq!(b.expect("confirm.reply"), json!({"confirm_id":"ask","approved":false}));
    b.expect("computer.input.nack");
    assert_eq!(d.event("confirm_closed")["id"], "ask");
    d.event("cancelled");
    d.send(json!({"type":"confirm","id":"ask","allow":true}));
    d.send(json!({"type":"text","text":"next"}));
    b.expect("input.text.append");
    d.send(json!({"type":"stop"}));
    d.event("stopped");
}

#[test]
fn declined_live_disclosure_resets_switch_without_sending_audio() {
    let mut d = Desktop::new();
    let mut b = d.ready(false);
    d.send(json!({"type":"live","on":true}));
    let prompt = d.event("consent");
    d.send(json!({"type":"consent","id":prompt["id"],"allow":false}));
    assert_eq!(d.event("live.state")["data"]["on"], false);
    d.send(json!({"type":"text","text":"ok"}));
    b.expect("input.text.append");
    d.send(json!({"type":"stop"}));
    d.event("stopped");
}

#[test]
fn only_an_executed_drive_click_reaches_the_companion() {
    let mut d = Desktop::with_settings(json!({"type":"start","mode":"drive","drive_consent":true}));
    let mut b = d.ready(false);
    for (id, confirmed) in [("click", false), ("unapproved", true)] {
        let seq = b.expect("screen");
        b.say(
            "computer.commands",
            json!({"cmds":[{"cmd_id":id,"line":"click 15 15","frame_seq":seq,"confirmed":confirmed,"mode":"drive"}]}),
        );
        let receipt = b.expect("computer.command.results");
        assert_eq!(receipt["results"][0]["ok"], !confirmed, "{receipt}");
        let mut markers = Vec::new();
        let start = Instant::now();
        loop {
            let event = d.events.recv_timeout(LIMIT.saturating_sub(start.elapsed())).unwrap();
            if event["type"] == "computer.commands" {
                break;
            }
            if event["type"] == "companion" {
                markers.push(event["point"].clone());
            }
        }
        assert_eq!(markers.len(), if confirmed { 0 } else { 1 }, "{markers:?}");
    }
}

#[test]
fn insert_is_one_safe_line_and_reports_the_command_result() {
    let mut d = Desktop::new();
    let mut b = d.ready(false);
    d.send(json!({"type":"insert","text":"a\n\u{2066}b"}));
    assert_eq!(b.expect("answer.insert")["text"], "a b");
    b.say(
        "computer.commands",
        json!({"cmds":[{"cmd_id":"type1","line":"type \"a b\"","seq":1}]}),
    );
    // Progress names the action without exposing its arguments to the UI.
    assert_eq!(
        d.event("computer.commands")["data"],
        json!({"cmds":[{"line":"type","cmd_id":"type1"}]})
    );
    let result = b.expect("computer.command.results");
    assert_eq!(result["results"][0]["cmd_id"], "type1");
    assert_eq!(d.event("inserted"), json!({"type":"inserted","ok":true,"dry_run":true}));
    d.send(json!({"type":"stop"}));
    d.event("stopped");
}

#[test]
fn quick_live_restart_waits_for_the_old_provider_to_finish() {
    let mut d = Desktop::new();
    let mut b = d.ready(false);
    d.send(json!({"type":"live","on":true}));
    let prompt = d.event("consent");
    d.send(json!({"type":"consent","id":prompt["id"],"allow":true}));
    b.expect("live.start");
    b.say("live.state", json!({"on":true}));
    b.expect("audio");
    d.send(json!({"type":"live","on":false}));
    d.send(json!({"type":"live","on":true}));
    b.expect("live.stop");
    b.expect("computer.input.nack");
    // Screen sharing stays active, but a new Live start must wait.
    b.expect("screen");
    b.say("live.state", json!({"on":false}));
    b.expect("live.start");
    b.say("live.state", json!({"on":true}));
    b.expect("audio");
    d.send(json!({"type":"stop"}));
    d.event("stopped");
}

#[test]
fn stale_live_consent_cannot_approve_new_screen_recipients() {
    let mut d = Desktop::new();
    let b = d.ready(false);
    d.send(json!({"type":"live","on":true}));
    let old = d.event("consent");
    drop(b);
    d.event("reconnecting");
    let mut b = d.connect_provider(false, true, "openai");
    let new = d.event("consent");
    assert_ne!(old["id"], new["id"]);
    d.send(json!({"type":"consent","id":old["id"],"allow":true}));
    d.send(json!({"type":"consent","id":new["id"],"allow":false}));
    d.event("stopped");
    assert!(b.0.read().is_err());
}

#[test]
fn another_cancel_invalidates_live_consent_even_when_already_stopped() {
    let mut d = Desktop::new();
    let mut b = d.ready(false);
    d.send(json!({"type":"cancel"}));
    b.expect("computer.input.nack");
    d.event("cancelled");
    d.send(json!({"type":"live","on":true}));
    let prompt = d.event("consent");
    d.send(json!({"type":"cancel"}));
    d.send(json!({"type":"consent","id":prompt["id"],"allow":true}));
    d.send(json!({"type":"text","text":"fresh"}));
    b.expect("input.text.append");
    d.event("cancelled");
    d.send(json!({"type":"stop"}));
    d.event("stopped");
}

#[test]
fn history_replay_requires_dry_run_and_keeps_model_origin() {
    let mut d = Desktop::new();
    let mut b = d.ready(false);
    d.send(json!({"type":"replay","text":"Open Calendar"}));
    assert_eq!(
        b.expect("input.text.append"),
        json!({"text":"Open Calendar","replay":true})
    );

    let mut live = Desktop::with_settings(json!({"type":"start","mode":"background"}));
    let _brain = live.ready(false);
    live.send(json!({"type":"replay","text":"Open Calendar"}));
    assert!(live.event("error")["message"].as_str().unwrap().contains("Dry-run"));
}

#[test]
fn memory_sync_and_clear_precede_the_next_request() {
    let mut d = Desktop::new();
    let mut b = d.ready(false);
    for text in ["I prefer Kate", ""] {
        d.send(json!({"type":"memory","text":text}));
        d.send(json!({"type":"text","text":"plan"}));
        assert_eq!(b.expect("memory.set")["text"], text);
        b.expect("input.text.append");
    }
}

#[test]
fn drive_inserts_once_after_the_panel_returns_to_the_fixture_field() {
    let mut d = Desktop::with_settings(json!({"type":"start","mode":"drive","drive_consent":true}));
    let mut b = d.ready(false);
    b.expect("screen");
    d.send(json!({"type":"prepare"}));
    d.event("open");
    assert!(b.expect("client.state")["frames_held"].is_string());
    d.send(json!({"type":"panel_hidden"}));
    d.send(json!({"type":"text","text":"Compose"}));
    b.expect("input.text.append");
    for state in ["active", "done"] {
        b.say(
            "task.updated",
            json!({"task_id":1,"origin":"user","state":state,"title":"Compose"}),
        );
        d.event("task.updated");
    }
    assert!(b.expect("client.state").get("frames_held").is_none());
    b.expect("screen");
    d.send(json!({"type":"prepare"}));
    d.event("open");
    assert!(b.expect("client.state")["frames_held"].is_string());
    d.send(json!({"type":"insert","text":"answer"}));
    assert_eq!(d.event("inserted")["ok"], false);
    d.send(json!({"type":"panel_hidden"}));
    d.send(json!({"type":"insert","text":"answer"}));
    assert!(b.expect("client.state").get("frames_held").is_none());
    let seq = b.expect("screen");
    assert_eq!(b.expect("answer.insert")["text"], "answer");
    b.say(
        "computer.commands",
        json!({"cmds":[{
            "cmd_id":"insert_1","mode":"drive","line":"type \"answer\"","frame_seq":seq
        }]}),
    );
    let result = b.expect("computer.command.results");
    assert_eq!(result["results"][0]["ok"], true, "{result}");
    assert_eq!(d.event("inserted")["ok"], true);
    d.send(json!({"type":"insert","text":"answer"}));
    assert_eq!(d.event("inserted")["ok"], false);
}
