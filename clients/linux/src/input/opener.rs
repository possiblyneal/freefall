//! GIO uses the installed XDG entries and MIME handlers. Keep target text
//! off argv, and the brain owner token out of every launched application.
use super::{Mode, TargetBinding};
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub fn open(
    name: &str,
    mode: Mode,
    activate: bool,
    target: Option<TargetBinding>,
    previous: &mut Option<String>,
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
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "open_failed")?;
    let request = format!("{}\0{}", name, previous.as_deref().unwrap_or_default());
    let end = Instant::now() + Duration::from_secs(5);
    if child.stdin.take().unwrap().write_all(request.as_bytes()).is_ok() {
        while Instant::now() < end {
            match child.try_wait() {
                Ok(Some(status)) => {
                    return match status.code() {
                        Some(10) => {
                            if mode != Mode::DryRun {
                                let mut id = String::new();
                                child
                                    .stdout
                                    .take()
                                    .unwrap()
                                    .take(512)
                                    .read_to_string(&mut id)
                                    .map_err(|_| "open_failed")?;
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
                        _ => Err("open_failed".into()),
                    };
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(10)),
                Err(_) => break,
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    Err("open_timeout".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guide_and_invalid_destinations_never_launch() {
        let mut previous = None;
        assert_eq!(
            open("home", Mode::Guide, false, None, &mut previous).unwrap_err(),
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
            open("file:///etc/passwd", Mode::Drive, false, None, &mut previous).unwrap_err(),
            "open_scheme_refused"
        );
        assert_eq!(
            open("https://example.org", Mode::DryRun, false, None, &mut previous).unwrap(),
            "url"
        );
        assert_eq!(
            open("/etc/passwd", Mode::DryRun, false, None, &mut previous).unwrap_err(),
            "open_not_found"
        );
    }
}
