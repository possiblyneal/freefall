//! Explicit, finite Private Background requests on one KWin grant.
use super::*;
use freefall_client_core::{
    Client, ClientConfig, disclosure, owner, privacy::CaptureScope, safety::Decision, transport::WsTransport,
};
use std::io::Write;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub(super) const USAGE: &str = "--window-session (first) --mode background --private pid:N --text TASK [--then TASK ...] [--brain URL] [--seconds N] (KDE Wayland)";

fn parse(args: &[String]) -> Result<(Args, Vec<String>), String> {
    let mut common = Vec::new();
    let mut requests = Vec::new();
    for pair in args.chunks(2) {
        let [flag, value] = pair else { return Err(USAGE.into()) };
        match flag.as_str() {
            "--then" if !requests.is_empty() && !value.trim().is_empty() => requests.push(value.clone()),
            "--text" | "--mode" | "--private" | "--brain" | "--seconds" => {
                if common.chunks(2).any(|old| old[0] == *flag) {
                    return Err(USAGE.into());
                }
                if flag == "--text" {
                    requests.push(value.clone());
                }
                common.extend_from_slice(pair);
            }
            _ => return Err(USAGE.into()),
        }
    }
    let a = runner::parse_args(&common)?;
    let pid = a
        .private
        .as_deref()
        .and_then(|s| s.strip_prefix("pid:"))
        .and_then(|n| n.parse::<u32>().ok());
    if a.mode != Mode::Background || !pid.is_some_and(|n| n > 0) || requests.is_empty() || a.seconds == 0 {
        return Err(USAGE.into());
    }
    freefall_client_core::transport::validate_desktop_url(&a.brain)?;
    Ok((a, requests))
}

// The Debian package supplies the dialog. No shell, saved terminal grants,
// request text in the prompt, or automatic approval when the UI is absent.
fn approve(client: &mut Client<WsTransport>, prompt: &str) -> Result<(), String> {
    let mut command = Command::new("/usr/lib/freefall/bin/python");
    command.args(["-IB", "-m", "freefall_desktop.window_consent"]);
    run_dialog(client, prompt, &mut command, Duration::from_secs(60))
}

fn run_dialog<T: freefall_client_core::transport::Transport>(
    client: &mut Client<T>,
    prompt: &str,
    command: &mut Command,
    timeout: Duration,
) -> Result<(), String> {
    // One write into a fresh Linux pipe fits even if the helper never
    // reads stdin. Never truncate the recipient list to fit.
    if prompt.len() > 4096 {
        return Err("Private window disclosure is too long".into());
    }
    let start = Instant::now();
    let mut dialog = command
        .env_remove(owner::TOKEN_ENV)
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|_| "Install the matching Freefall desktop package")?;
    let result = (|| {
        dialog
            .stdin
            .take()
            .unwrap()
            .write_all(prompt.as_bytes())
            .map_err(|e| e.to_string())?;
        while start.elapsed() < timeout && client.poll_user()? == Decision::Ignore {
            if let Some(exit) = dialog.try_wait().map_err(|e| e.to_string())? {
                if exit.success() && start.elapsed() < timeout {
                    return Ok(());
                }
                break;
            }
            client.wait_for_consent(Duration::from_millis(50).min(timeout.saturating_sub(start.elapsed())))?;
        }
        Err("Private window session declined or stopped".into())
    })();
    let _ = dialog.kill();
    let _ = dialog.wait();
    result
}

pub(super) fn run(args: &[String]) -> Result<(), String> {
    let (a, requests) = parse(args)?;
    if display::detect(&|key| std::env::var(key).ok()) != display::DisplayServer::Wayland {
        return Err("Window sessions require KDE Wayland".into());
    }
    let name = a.private.unwrap();
    let mut cfg = ClientConfig::new(CLIENT_NAME);
    cfg.mode = Mode::Background;
    cfg.owner_token = owner::from_env(&a.brain);
    if std::env::var_os(owner::TOKEN_ENV).is_some() && cfg.owner_token.is_none() {
        return Err("Brain address or owner token mismatch".into());
    }
    let real = linux::build(cfg.mode, Some(&name), None, None, true)?;
    let target = real.target.ok_or("No verified window")?;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: target,
        name: name.clone(),
    };
    let monitor = require_monitor(cfg.mode, real.monitor).map_err(|why| with_cause(why, real.monitor_error))?;
    let socket = WsTransport::connect_desktop(&a.brain, Duration::from_secs(5), Duration::from_secs(2))?;
    let mut c = Client::new(cfg, socket, real.backends);
    c.set_user_monitor(user_monitor(monitor));
    let created = c.start_desktop(true, || false)?;
    let base: fn(&str) -> Option<String> = if a.brain.starts_with("wss://") {
        |_| None
    } else {
        disclosure::env_base_url
    };
    let recipients = disclosure::recipients_for(&created, &base, &a.brain);
    let stops = real.stops.sentence();
    println!("{stops}");
    let prompt = format!(
        "Share the approved windows of {name}, accessible controls and task text with {}?\n\nAllow Background actions for {} request(s) for up to {} seconds. Actions needing separate confirmation will be refused.\n\nReported recipients: {}\n\n{stops}",
        a.brain,
        requests.len(),
        a.seconds,
        if recipients.is_empty() {
            "local only".to_string()
        } else {
            recipients.join(", ")
        }
    );
    approve(&mut c, &prompt)?;
    runner::private_requests(&mut c, &requests, Duration::from_secs(a.seconds), |line| {
        println!("{line}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_dialog_answer_after_a_slow_stop_check_is_too_late() {
        let (socket, _peer) = freefall_client_core::transport::mem_pair();
        let (backends, _) = freefall_client_core::fakes::backends(None);
        let mut client = Client::new(ClientConfig::new(CLIENT_NAME), socket, backends);
        client.set_user_monitor(Box::new(|| {
            std::thread::sleep(Duration::from_millis(150));
            Vec::new()
        }));
        let mut yes = Command::new("/usr/bin/true");
        assert!(run_dialog(&mut client, "", &mut yes, Duration::from_millis(100)).is_err());
    }

    #[test]
    fn stalled_or_oversized_dialog_never_grants_access() {
        let (socket, _peer) = freefall_client_core::transport::mem_pair();
        let (backends, _) = freefall_client_core::fakes::backends(None);
        let mut client = Client::new(ClientConfig::new(CLIENT_NAME), socket, backends);
        let limit = Duration::from_millis(25);
        let start = Instant::now();
        let mut stalled = Command::new("/usr/bin/sleep");
        stalled.arg("5");
        assert!(run_dialog(&mut client, &"a".repeat(4096), &mut stalled, limit).is_err());
        assert!(start.elapsed() < Duration::from_secs(3));
        let mut absent = Command::new("/missing");
        assert_eq!(
            run_dialog(&mut client, &"x".repeat(4097), &mut absent, limit).unwrap_err(),
            "Private window disclosure is too long"
        );
    }

    #[test]
    fn only_explicit_private_background_sequences() {
        let parse_line = |s: &str| parse(&s.split_whitespace().map(String::from).collect::<Vec<_>>());
        let valid = "--mode background --private pid:12 --text first --then next";
        assert_eq!(parse_line(valid).unwrap().1, ["first", "next"]);
        for bad in [
            "--yes",
            "--fake",
            "--show-password-managers",
            "--private pid:15",
            "--then",
            "--mode drive",
            "--seconds 0",
        ] {
            assert!(parse_line(&format!("{valid} {bad}")).is_err(), "{bad}");
        }
        for bad in [
            "--mode drive --private pid:1 --text x",
            "--mode background --private editor --text x",
            "--mode background --private pid:12 --then next",
        ] {
            assert!(parse_line(bad).is_err());
        }
    }
}
