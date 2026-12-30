//! GIO uses the installed XDG entries and MIME handlers. Keep target text
//! off argv, and the brain owner token out of every launched application.
use super::{Mode, TargetBinding};
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

pub(crate) fn web_link(name: &str) -> bool {
    name.trim()
        .split_once(':')
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"))
}

pub fn open(
    name: &str,
    mode: Mode,
    activate: bool,
    target: Option<TargetBinding>,
    previous: &mut Option<String>,
    foreground: &dyn Fn() -> Option<TargetBinding>,
    check: &dyn Fn(Instant) -> Result<(), String>,
) -> Result<&'static str, String> {
    if mode == Mode::Guide || name.contains('\0') {
        return Err("bad_command".into());
    }
    let mut command = Command::new("/usr/bin/python3");
    command.args(["-I", "-c", include_str!("xdg.py"), mode.as_str()]);
    command
        .arg(std::process::id().to_string())
        .arg(if activate { "1" } else { "0" });
    if let Some(t) = target {
        command.args([t.pid.to_string(), t.start_time.to_string()]);
    }
    for (key, _) in std::env::vars_os() {
        let k = key.to_string_lossy().to_ascii_uppercase();
        if k.starts_with("FREEFALL_") || k.ends_with("_API_KEY") {
            command.env_remove(key);
        }
    }
    let (mut pipe, helper) = UnixStream::pair().map_err(|_| "open_failed")?;
    command.stdout(OwnedFd::from(helper));
    let mut child = command
        .stdin(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "open_failed")?;
    drop(command);
    let mut request = format!("{}\0{}", name, previous.as_deref().unwrap_or_default());
    let front = if target.is_none() && mode != Mode::DryRun && web_link(name) {
        foreground()
    } else {
        None
    };
    if let Some(process) = front {
        request.push_str(&format!("\0{}\0{}", process.pid, process.start_time));
    }
    // Close stdin before waiting. EOF terminates the private request.
    let written = child.stdin.take().unwrap().write_all(request.as_bytes());
    let result = written.map_err(|_| String::from("open_failed")).and_then(|_| {
        wait_for_open(
            &mut child,
            &mut pipe,
            &|using_front, deadline| {
                let current = !using_front || (front.is_some() && foreground() == front);
                check(deadline)?;
                Ok(current)
            },
            web_link(name),
            Duration::from_secs(5),
        )
    });
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    match result?.code() {
        Some(10) => {
            if mode != Mode::DryRun {
                let mut id = String::new();
                pipe.take(512).read_to_string(&mut id).map_err(|_| "open_failed")?;
                *previous = Some(id);
            }
            Ok("app")
        }
        Some(11) => {
            *previous = None;
            Ok("folder")
        }
        Some(12) => Ok("url"),
        Some(13) => Ok("draft"),
        Some(20) => Err("open_scheme_refused".into()),
        Some(21) => Err("open_invalid_url".into()),
        Some(22) => Err("off_target_app".into()),
        Some(23) => Err("open_not_found".into()),
        Some(24) => Err("private_link_unverified: no unique supported link handler for the shared process".into()),
        _ => Err("open_failed".into()),
    }
}

// Do not carry permission across a slow desktop lookup. The helper asks
// once on its private result socket, immediately before contacting the app.
fn wait_for_open(
    child: &mut Child,
    pipe: &mut UnixStream,
    check: &dyn Fn(bool, Instant) -> Result<bool, String>,
    web: bool,
    timeout: Duration,
) -> Result<ExitStatus, String> {
    let end = Instant::now() + timeout;
    pipe.set_nonblocking(true).map_err(|_| "open_failed")?;
    let mut sent = false;
    // After granting a web dispatch we cannot tell whether a failed helper
    // delivered the URI. The session records uncertain command IDs.
    let failure = |sent: bool, reason: &str| {
        if sent && web {
            String::from("action_unverified: delivery")
        } else {
            reason.to_string()
        }
    };
    while Instant::now() < end {
        if freefall_client_core::session::input_interrupted() {
            return Err(failure(sent, "bad_command: input paused"));
        }
        if let Some(status) = child.try_wait().map_err(|_| failure(sent, "open_failed"))? {
            if sent && web && status.code() != Some(12) {
                return Err(failure(sent, "open_failed"));
            }
            return Ok(status);
        }
        if !sent {
            let mut byte = [0];
            match pipe.read(&mut byte) {
                Ok(1) if matches!(byte[0], b'?' | b'!') => {
                    // A changed foreground permits only the ordinary desktop default.
                    let current = check(byte[0] == b'!', end)?;
                    if Instant::now() >= end {
                        break;
                    }
                    if freefall_client_core::session::input_interrupted() {
                        return Err("bad_command: input paused".into());
                    }
                    pipe.write_all(if current { b"+" } else { b"0" })
                        .map_err(|_| "open_failed")?;
                    sent = true;
                }
                Ok(0) => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                _ => return Err("open_failed".into()),
            }
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(failure(sent, "open_timeout"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "sets the process-wide Stop flag, run serially"]
    fn stop_during_foreground_probe_revokes_both_launch_choices() {
        for current in [true, false] {
            let (mut pipe, mut peer) = UnixStream::pair().unwrap();
            peer.write_all(b"!").unwrap();
            let mut child = Command::new("/usr/bin/sleep").arg("3").spawn().unwrap();
            let result = wait_for_open(
                &mut child,
                &mut pipe,
                &|front, _| {
                    assert!(front);
                    freefall_client_core::session::interrupt_input();
                    Ok(current)
                },
                true,
                Duration::from_millis(500),
            );
            freefall_client_core::Client::<freefall_client_core::transport::WsTransport>::reset_input_interrupt();
            let _ = child.kill();
            child.wait().unwrap();
            drop(pipe);
            assert_eq!(result.unwrap_err(), "bad_command: input paused");
            assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        }
    }

    #[test]
    fn lost_reply_after_permission_is_uncertain() {
        let (mut pipe, mut peer) = UnixStream::pair().unwrap();
        peer.write_all(b"?").unwrap();
        let mut child = Command::new("/usr/bin/sleep").arg("3").spawn().unwrap();
        let result = wait_for_open(&mut child, &mut pipe, &|_, _| Ok(true), true, Duration::from_millis(80));
        let _ = child.kill();
        child.wait().unwrap();
        drop(pipe);
        let mut answer = Vec::new();
        peer.read_to_end(&mut answer).unwrap();
        assert_eq!(answer, b"+");
        assert_eq!(result.unwrap_err(), "action_unverified: delivery");
    }

    #[test]
    fn stalled_or_cancelled_lookup_gets_no_permission() {
        for request in [false, true] {
            let (mut pipe, mut peer) = UnixStream::pair().unwrap();
            if request {
                peer.write_all(b"?").unwrap();
            }
            let mut child = Command::new("/usr/bin/sleep").arg("3").spawn().unwrap();
            let err = wait_for_open(
                &mut child,
                &mut pipe,
                &|_, _| Err("stopped".into()),
                true,
                Duration::from_millis(60),
            )
            .unwrap_err();
            let _ = child.kill();
            child.wait().unwrap();
            drop(pipe);
            assert_eq!(err, if request { "stopped" } else { "open_timeout" });
            assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        }
    }

    #[test]
    fn guide_and_invalid_destinations_never_launch() {
        let mut previous = None;
        assert_eq!(
            open("home", Mode::Guide, false, None, &mut previous, &|| None, &|_| Ok(())).unwrap_err(),
            "bad_command"
        );
        if !Command::new("/usr/bin/python3")
            .args(["-I", "-c", "from gi.repository import Gio"])
            .status()
            .is_ok_and(|s| s.success())
        {
            return;
        }
        assert_eq!(
            open(
                "file:///etc/passwd",
                Mode::Drive,
                false,
                None,
                &mut previous,
                &|| None,
                &|_| Ok(())
            )
            .unwrap_err(),
            "open_scheme_refused"
        );
        assert_eq!(
            open(
                "https://example.org",
                Mode::DryRun,
                false,
                None,
                &mut previous,
                &|| None,
                &|_| Ok(())
            )
            .unwrap(),
            "url"
        );
        assert_eq!(
            open(
                "/etc/passwd",
                Mode::DryRun,
                false,
                None,
                &mut previous,
                &|| None,
                &|_| Ok(())
            )
            .unwrap_err(),
            "open_not_found"
        );
    }
}
