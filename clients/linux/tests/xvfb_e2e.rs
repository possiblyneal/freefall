//! The real Linux backends against Xvfb, at-spi2-core, two GTK windows
//! (one the target, one stacked over it) and an optional Qt entry. Run by
//! `clients/linux/scripts/e2e.sh`, which starts all of that on a Linux
//! machine (CI: ubuntu-latest). Skipped unless FREEFALL_LINUX_E2E=1, and
//! compiled only on Linux.
//!
//! Everything happens on the virtual X server: nothing on a real screen is
//! captured, and XTest only types into Xvfb.

#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use freefall_client_core::backend::{Accessibility, AxAction, Capture, Input};
use freefall_client_core::plan::PlannedEvent;
use freefall_client_core::privacy::{CaptureScope, ProcessProbe, TargetBinding, element_table, plan_capture};
use freefall_client_core::protocol::Mode;
use freefall_client_core::runner::{self, Args, FAKE_TARGET, RunHooks};
use freefall_client_core::safety::{EVENT_TAG, UserEventKind};
use freefall_linux::atspi_dbus::DbusSource;
use freefall_linux::ax::AtspiAx;
use freefall_linux::monitor::ChannelMonitor;
use freefall_linux::proc::ProcProbe;
use freefall_linux::x11::{X11, X11Capture, XTestInput, start_monitor};
use serde_json::Value;

fn background_replace(target: TargetBinding, status_file: &str) {
    use freefall_client_core::{
        Client, ClientConfig, fakes,
        transport::{Incoming, Transport, mem_pair},
    };
    use serde_json::json;
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ChangeWindowAttributesAux, ConnectionExt as _, EventMask, InputFocus};
    // Give the unrelated fixture keyboard focus. Watch for transient loss
    // too, since grabbing focus and returning it would disrupt typing.
    let x = X11::connect().unwrap();
    let (conn, _) = x11rb::connect(None).unwrap();
    let other = binding("FREEFALL_OTHER_STATUS");
    let foreground = x
        .list()
        .into_iter()
        .find(|w| w.pid == Some(other.pid) && w.viewable)
        .unwrap()
        .id;
    conn.set_input_focus(InputFocus::PARENT, foreground, x11rb::CURRENT_TIME)
        .unwrap()
        .check()
        .unwrap();
    conn.change_window_attributes(
        foreground,
        &ChangeWindowAttributesAux::new().event_mask(EventMask::FOCUS_CHANGE),
    )
    .unwrap()
    .check()
    .unwrap();
    let stack = || {
        x.list()
            .into_iter()
            .filter(|w| w.viewable)
            .map(|w| w.id)
            .collect::<Vec<_>>()
    };
    // A toolkit selection can take PRIMARY even without a FocusOut.
    let primary = || {
        conn.get_selection_owner(x11rb::protocol::xproto::AtomEnum::PRIMARY.into())
            .unwrap()
            .reply()
            .unwrap()
            .owner
    };
    wait_for("foreground selection", || primary() != x11rb::NONE);
    let keys = || conn.query_keymap().unwrap().reply().unwrap().keys;
    let clipboard = conn.intern_atom(false, b"CLIPBOARD").unwrap().reply().unwrap().atom;
    let owner = || conn.get_selection_owner(clipboard).unwrap().reply().unwrap().owner;
    let before = (stack(), x.pointer().unwrap(), primary(), keys(), owner());
    let (mut b, h) = fakes::backends(Some(target));
    h.windows.borrow_mut()[0].rect = [0., 0., 1280., 800.];
    // Change process lifetime or request Stop during the fresh accessibility walk.
    struct Probe(std::rc::Rc<std::cell::Cell<usize>>);
    impl ProcessProbe for Probe {
        fn start_time(&self, pid: u32) -> Option<u64> {
            match self.0.get() {
                5 => freefall_client_core::session::interrupt_input(),
                6 => return None,
                _ => {}
            }
            ProcProbe.start_time(pid)
        }
    }
    let stage = std::rc::Rc::new(std::cell::Cell::new(0));
    b.ax = Box::new(AtspiAx::new(
        DbusSource::connect().unwrap(),
        Box::new(Probe(stage.clone())),
    ));
    let mut cfg = ClientConfig::new(freefall_linux::CLIENT_NAME);
    cfg.mode = Mode::Background;
    cfg.scope = CaptureScope::Private {
        display: 1,
        binding: target,
        name: "Fixture".into(),
    };
    let (client, mut brain) = mem_pair();
    let mut c = Client::new(cfg, client, b);
    c.capture_once().unwrap();
    let mut controls = Vec::new();
    while let Some(message) = brain.recv(Duration::ZERO).unwrap() {
        if let Incoming::Text(line) = message {
            let event: Value = serde_json::from_str(&line).unwrap();
            if let Some(rows) = event["data"]["elements"].as_array() {
                controls = rows.clone();
            }
        }
    }
    let initial = c.editable_field().expect("only one editable destination");
    let control = |title: &str| controls.iter().find(|e| e["title"] == title).unwrap();
    let n = control("Name")["n"].as_u64().unwrap();
    let button = control("Press me");
    let bar = controls
        .iter()
        .find(|e| e["role"] == "slider")
        .unwrap_or_else(|| panic!("{controls:?}"));
    let bx = bar["x"].as_i64().unwrap() + 1;
    let y = bar["y"].as_i64().unwrap() + 1;
    let end = bx + bar["w"].as_i64().unwrap() - 2;
    let pressed = status(status_file)["pressed"].as_u64().unwrap();
    let commands = [
        format!("click {} {}", button["x"], button["y"]),
        format!("scroll {bx} {y} 10 0"),
        format!("drag {bx} {y} {end} {y}"),
        format!("focus #{}", bar["n"]),
        "press home".into(),
        format!("drag {bx} {y} {end} {y}"),
        format!("click {} {}", button["x"], button["y"]),
        format!("scroll {} {} 0 10", button["x"], button["y"]),
    ];
    for (i, line) in commands.iter().enumerate() {
        stage.set(i);
        let mut command = json!({"cmd_id":format!("range{i}"),"line":line,"mode":"background","frame_seq":1});
        if i == 3 {
            command["element"] = json!({"table":"t1","n":bar["n"]});
        }
        brain
            .send_text(
                json!({"type":"computer.commands","id":"e","session":"s_1","ts":1.0,"data":{"cmds":[command]}})
                    .to_string(),
            )
            .unwrap();
        c.pump(Duration::from_millis(200)).unwrap();
        if i == 5 {
            assert!(freefall_client_core::session::input_interrupted());
            Client::<freefall_client_core::transport::MemTransport>::reset_input_interrupt();
        }
        assert_eq!(c.results.last().unwrap().ok, i < 5, "{line}: {:?}", c.results);
        match i {
            0 => wait_for("click", || status(status_file)["pressed"] == pressed + 1),
            1 => wait_for("scroll", || status(status_file)["range"].as_f64() == Some(10.)),
            2 => wait_for("drag", || {
                status(status_file)["range"].as_f64().is_some_and(|v| v > 95.)
            }),
            4 => wait_for("home", || status(status_file)["range"].as_f64() == Some(0.)),
            _ => {}
        }
    }
    assert_eq!(status(status_file)["range"].as_f64(), Some(0.));
    assert_eq!(status(status_file)["pressed"], pressed + 1);
    c.results.clear();
    let element = json!({"table":"t1","n":n});
    let cmds = json!([
        {"cmd_id":"a","line":format!("focus #{n}"),"element":element,"mode":"background","frame_seq":1},
        {"cmd_id":"b","line":"press ctrl+a","mode":"background","frame_seq":1},
        {"cmd_id":"c","line":format!(r#"type #{n} "新月🙂""#),"element":element,"mode":"background","frame_seq":1}
    ]);
    brain
        .send_text(
            json!({"type":"computer.commands","id":"e","session":"s_1","ts":1.0,"data":{"cmds":cmds}}).to_string(),
        )
        .unwrap();
    c.pump(Duration::from_millis(200)).unwrap();
    assert_eq!(c.results.len(), 3, "{:?}", c.results);
    assert!(c.results.iter().all(|r| r.ok), "{:?}", c.results);
    assert!(h.posted.borrow().is_empty());
    wait_for("replacement", || status(status_file)["name"] == "新月🙂");
    assert!(!c.insert_answer("Reply", Some(initial)).unwrap(), "field changed");
    c.capture_once().unwrap();
    let original = c.editable_field().expect("fresh destination");
    assert!(c.insert_answer("Reply", Some(original.clone())).unwrap());
    assert!(!c.insert_answer("Reply", Some(original)).unwrap());
    let reference = loop {
        if let Incoming::Text(line) = brain.recv(Duration::ZERO).unwrap().expect("answer request") {
            let e: Value = serde_json::from_str(&line).unwrap();
            if e["type"] == "answer.insert" {
                break e["data"]["element"].clone();
            }
        }
    };
    assert_eq!(reference["n"], n);
    c.enable_interactive_confirmations();
    brain
        .send_text(
            json!({"type":"confirm.request","id":"ask","session":"s_1","ts":1.0,
        "data":{"confirm_id":"decision","cmd_id":"insert_1","summary":"Type","countdown_s":60}})
            .to_string(),
        )
        .unwrap();
    c.pump(Duration::from_millis(200)).unwrap();
    assert_eq!(c.pending_confirmation_id(), Some("decision"));
    std::thread::sleep(Duration::from_secs(1));
    c.answer_confirmation("decision", true).unwrap();
    for id in ["insert_1", "insert_2"] {
        let command = json!({"cmd_id":id,"line":format!(r#"type #{n} "Reply""#),"element":reference,"mode":"background","confirmed":true});
        brain
            .send_text(
                json!({"type":"computer.commands","id":"event","session":"s_1","ts":1.0,"data":{"cmds":[command]}})
                    .to_string(),
            )
            .unwrap();
        c.pump(Duration::from_millis(200)).unwrap();
        assert_eq!(c.results.last().unwrap().ok, id == "insert_1", "{:?}", c.results);
    }
    let value = status(status_file)["name"].as_str().unwrap().to_owned();
    assert_eq!(value.matches("Reply").count(), 1);
    assert_eq!(value.replace("Reply", ""), "新月🙂");
    assert!(h.posted.borrow().is_empty());
    // Leave the same starting contents for the independent Drive fixture.
    let mut restore = AtspiAx::new(DbusSource::connect().unwrap(), Box::new(ProcProbe));
    let size = [1280, 800];
    let tree = restore.tree(target, [0., 0., 1280., 800.], size).unwrap();
    let (rows, _) = element_table(&tree, target, size);
    let field = rows.iter().find(|e| e.title.as_deref() == Some("Name")).unwrap();
    restore
        .edit_field(
            target,
            field,
            freefall_client_core::backend::FieldEdit::Replace("新月🙂"),
        )
        .unwrap();
    wait_for("restored text", || status(status_file)["name"] == "新月🙂");
    c.user_stop().unwrap();
    assert!(c.editable_field().is_none());
    assert_eq!(conn.get_input_focus().unwrap().reply().unwrap().focus, foreground);
    while let Some(event) = conn.poll_for_event().unwrap() {
        assert!(!matches!(event, x11rb::protocol::Event::FocusOut(_)), "lost focus");
    }
    assert_eq!((stack(), x.pointer().unwrap(), primary(), keys(), owner()), before);
}

fn enabled() -> bool {
    if std::env::var("FREEFALL_LINUX_E2E").as_deref() == Ok("1") {
        return true;
    }
    eprintln!("skipped: run clients/linux/scripts/e2e.sh (sets FREEFALL_LINUX_E2E=1)");
    false
}

fn status(var: &str) -> Value {
    let path = std::env::var(var).unwrap_or_else(|_| panic!("{var} not set"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn wait_for(what: &str, mut ok: impl FnMut() -> bool) {
    wait_for_value(what, || ok().then_some(()));
}

fn wait_for_value<T>(what: &str, mut read: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Some(value) = read() {
            return value;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for {what}");
}

fn binding(var: &str) -> TargetBinding {
    let pid = status(var)["pid"].as_u64().unwrap() as u32;
    TargetBinding {
        pid,
        start_time: ProcProbe.start_time(pid).expect("fixture is running"),
    }
}

fn is_red(p: &[u8]) -> bool {
    p[0] > 150 && p[1] < 100 && p[2] < 100
}

#[test]
#[ignore = "run FREEFALL_CHROME_E2E=1 clients/linux/scripts/e2e.sh"]
fn chromium_focus() {
    use freefall_client_core::privacy::focused_element;

    if !enabled() || std::env::var_os("FREEFALL_CHROME_PID").is_none() {
        return;
    }
    let pid = std::env::var("FREEFALL_CHROME_PID").unwrap().parse().unwrap();
    let target = TargetBinding {
        pid,
        start_time: ProcProbe.start_time(pid).expect("Chrome is running"),
    };
    let mut ax = AtspiAx::new(DbusSource::connect().unwrap(), Box::new(ProcProbe));
    let field = Some(("field".to_string(), "Search".to_string()));
    // Chromium keeps FOCUSED on the HTML input even while GTK has the keyboard.
    for (title, expected) in [
        ("FocusFixture", &field),
        ("freefall-other", &None),
        ("FocusFixture", &field),
    ] {
        wait_for(title, || {
            let out = Command::new("xdotool")
                .args(["search", "--onlyvisible", "--name", title, "windowfocus"])
                .args(["getwindowfocus", "getwindowname"])
                .output()
                .expect("xdotool installed");
            out.status.success() && String::from_utf8_lossy(&out.stdout).contains(title)
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let tree = ax.tree(target, [0.0, 0.0, 1280.0, 800.0], [1280, 800]).unwrap();
            let focus = focused_element(&tree, target);
            let (table, _) = element_table(&tree, target, [1280, 800]);
            let listed = table
                .iter()
                .any(|e| e.role == "field" && e.title.as_deref() == Some("Search"));
            if (listed && &focus == expected) || Instant::now() >= deadline {
                eprintln!("X focus on {title}: {focus:?}");
                assert!(listed, "the input must remain in the tree");
                assert_eq!(&focus, expected);
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
#[ignore = "run FREEFALL_QT_E2E=1 make e2e-linux with PyQt6 installed"]
fn qt_insert_text() {
    if !enabled() {
        return;
    }
    let target = binding("FREEFALL_QT_STATUS");
    let mut ax = AtspiAx::new(DbusSource::connect().unwrap(), Box::new(ProcProbe));
    // Showing the window and registering it on the accessibility bus are asynchronous.
    let entry = wait_for_value("Qt entry on AT-SPI", || {
        let size = [1280, 800];
        let tree = ax.tree(target, [0.0, 0.0, 1280.0, 800.0], size).unwrap();
        let (table, _) = element_table(&tree, target, size);
        table.into_iter().find(|e| e.title.as_deref() == Some("Name"))
    });

    // A byte count is too long for café; a scalar count drops the ! after the emoji.
    // One more insert checks the caret after the surrogate pair.
    let mut expected = String::new();
    for text in ["café", " 🙂!", " 李明"] {
        if !expected.is_empty() {
            assert_eq!(
                ax.act(target, &entry, &AxAction::Insert(text.into())),
                Err("stale_target".into())
            );
        }
        let tree = ax.tree(target, [0.0, 0.0, 1280.0, 800.0], [1280, 800]).unwrap();
        let (current, _) = element_table(&tree, target, [1280, 800]);
        let field = current.iter().find(|e| e.title.as_deref() == Some("Name")).unwrap();
        assert_eq!(ax.act(target, field, &AxAction::Insert(text.into())), Ok("ax-insert"));
        let actual = wait_for_value("Qt text change", || {
            let status = status("FREEFALL_QT_STATUS");
            let name = status["name"].as_str().unwrap();
            (name != expected).then(|| name.to_owned())
        });
        expected.push_str(text);
        assert_eq!(actual, expected, "QLineEdit after inserting {text:?}");
    }
    background_replace(target, "FREEFALL_QT_STATUS");
}

#[test]
fn xvfb_end_to_end() {
    if !enabled() {
        return;
    }
    // The whole run must stay on Xvfb: a Wayland session left in the
    // environment would send the client to the real screen's portal.
    let server = freefall_linux::display::detect(&|k| std::env::var(k).ok());
    assert_eq!(
        server,
        freefall_linux::display::DisplayServer::X11,
        "e2e.sh must clear WAYLAND_DISPLAY and XDG_SESSION_TYPE"
    );
    let target = binding("FREEFALL_FIXTURE_STATUS");
    let other = binding("FREEFALL_OTHER_STATUS");

    // 1. Window list: both fixtures, owned by pid plus start time.
    let x = X11::connect().unwrap();
    let pointer_before = x.pointer().unwrap();
    let mut full = X11Capture::new(X11::connect().unwrap(), None).unwrap();
    let windows = full.windows();
    assert!(
        windows.iter().any(|w| w.owner == target && w.on_screen),
        "target window listed: {windows:?}"
    );
    assert!(
        windows.iter().any(|w| w.owner == other && w.on_screen),
        "other window listed"
    );
    let displays = full.displays();
    assert_eq!(displays.len(), 1);
    let bounds = full.display_bounds(1).unwrap();
    assert_eq!(bounds, [0.0, 0.0, 1280.0, 800.0]);

    // 2. Full screen (the default): the whole display, other apps included.
    let plan = plan_capture(&CaptureScope::FullScreen { display: 1 }, bounds, &windows).unwrap();
    let (canvas, owner) = full.grab_canvas(1, &plan).unwrap();
    assert_eq!((canvas.width, canvas.height, owner), (1280, 800, None));
    assert!(
        canvas.rgb.chunks(3).any(is_red),
        "the other app shows in a full-screen frame"
    );
    let frame = full.grab(1, &plan).unwrap();
    assert_eq!(&frame.jpeg[..2], &[0xff, 0xd8]);

    // 3. Private mode: only the target's own pixels, even where the other
    //    window covers it; black everywhere else.
    let scope = CaptureScope::Private {
        display: 1,
        binding: target,
        name: "freefall-fixture".into(),
    };
    let mut private = X11Capture::new(X11::connect().unwrap(), Some(target)).unwrap();
    // The target's window counts only once Damage reports the app redrew it
    // after the redirect; until then there is no Private frame at all.
    let mut seen_unpainted = false;
    wait_for("the target's first paint", || {
        let on = private.windows().iter().any(|w| w.owner == target && w.on_screen);
        seen_unpainted |= !on;
        on
    });
    eprintln!("private: target unpainted on the first listing: {seen_unpainted}");
    let plan = plan_capture(&scope, bounds, &private.windows()).unwrap();
    assert_eq!(plan.windows, Some(1));
    let (canvas, owner) = private.grab_canvas(1, &plan).unwrap();
    assert_eq!(owner, Some(target));
    assert!(
        !canvas.rgb.chunks(3).any(is_red),
        "no pixel of the other app in a Private frame"
    );
    assert_eq!(&canvas.rgb[..3], &[0, 0, 0], "the padding around the window is black");
    assert!(
        canvas.rgb.chunks(3).filter(|p| p[2] > 150 && p[0] < 100).count() > 1000,
        "the target's blue shows"
    );

    // 4. Accessibility: the target only; the password field is listed by
    // role and frame only, never its name or text.
    let mut ax = AtspiAx::new(DbusSource::connect().unwrap(), Box::new(ProcProbe));
    let size = [canvas.width, canvas.height];
    let tree = ax.tree(target, plan.region, size).unwrap();
    let (table, _) = element_table(&tree, target, size);
    let titles: Vec<String> = table.iter().filter_map(|e| e.title.clone()).collect();
    assert!(
        titles.contains(&"Press me".into()) && titles.contains(&"Name".into()),
        "{titles:?}"
    );
    assert!(
        !titles.contains(&"Password".into()),
        "password field listed: {titles:?}"
    );
    let pw: Vec<_> = table.iter().filter(|e| e.role == "password").collect();
    assert_eq!(pw.len(), 1, "the password field is listed by role: {table:?}");
    assert!(pw[0].title.is_none() && pw[0].value.is_none());
    let dump = serde_json::to_string(&table).unwrap();
    assert!(!dump.contains("hunter2"), "the password text leaked");

    // 5. Background mode acts through AT-SPI without the pointer.
    let el = |t: &str| table.iter().find(|e| e.title.as_deref() == Some(t)).unwrap().clone();
    assert_eq!(ax.act(target, &el("Press me"), &AxAction::Press), Ok("ax-press"));
    wait_for("the press", || status("FREEFALL_FIXTURE_STATUS")["pressed"] == 1);
    assert_eq!(ax.act(target, &el("Name"), &AxAction::Focus), Ok("ax-focus"));
    // GTK can acknowledge InsertText after inserting only a UTF-8 prefix.
    // Read back the entire field, including a further insert after the emoji.
    let mut name = String::new();
    for text in ["Ada", " 李明🙂", " é!"] {
        if !name.is_empty() {
            assert_eq!(
                ax.act(target, &el("Name"), &AxAction::Insert(text.into())),
                Err("stale_target".into())
            );
        }
        let tree = ax.tree(target, plan.region, size).unwrap();
        let (current, _) = element_table(&tree, target, size);
        let field = current.iter().find(|e| e.title.as_deref() == Some("Name")).unwrap();
        assert_eq!(ax.act(target, field, &AxAction::Insert(text.into())), Ok("ax-insert"));
        name.push_str(text);
        wait_for(&format!("Name to contain exactly {name:?}"), || {
            status("FREEFALL_FIXTURE_STATUS")["name"] == name.as_str()
        });
    }
    background_replace(target, "FREEFALL_FIXTURE_STATUS");
    assert_eq!(status("FREEFALL_OTHER_STATUS")["name"], "Working in another app");
    assert_eq!(
        status("FREEFALL_OTHER_STATUS")["pressed"],
        0,
        "the other app was not touched"
    );
    assert_eq!(x.pointer().unwrap(), pointer_before, "the pointer did not move");

    // 6. Esc twice monitor: XInput2 raw events arrive, and XTest (agent)
    //    input is tagged so it never counts as the user's.
    let (mut monitor, tx) = ChannelMonitor::new();
    start_monitor(tx).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let mut xtest = XTestInput::new(X11::connect().unwrap()).unwrap();
    let esc = [
        PlannedEvent::KeyDown { key: "escape".into() },
        PlannedEvent::KeyUp { key: "escape".into() },
    ];
    xtest.post(&esc, Mode::Drive, None).unwrap();
    let mut seen = Vec::new();
    wait_for("the raw Escape", || {
        seen.extend(monitor.drain());
        seen.iter().any(|u| u.kind == UserEventKind::KeyDown { escape: true })
    });
    assert!(
        seen.iter().all(|u| u.tag == EVENT_TAG),
        "XTest input is tagged as the agent's: {seen:?}"
    );

    // 7. The whole client against the real brain (fake model), Private mode.
    if let Ok(python) = std::env::var("FREEFALL_PYTHON") {
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..");
        let fixture = PathBuf::from(std::env::var_os("FREEFALL_FIXTURE_STATUS").unwrap());
        let data = fixture.parent().unwrap().join("brain");
        std::fs::create_dir_all(&data).unwrap();
        let mut brain = Command::new(python)
            .arg(root.join("clients/scripts/fake_brain.py"))
            .arg("--data-dir")
            .arg(&data)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(brain.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let port = line.trim().strip_prefix("PORT ").unwrap().to_string();
        let real = freefall_linux::real_backends(Mode::DryRun, Some("freefall-fixture")).unwrap_or_else(|err| {
            let x11 = X11::connect().unwrap().candidates(&ProcProbe);
            let atspi = DbusSource::connect().map(|mut d| d.app_names()).unwrap_or_default();
            panic!("{err}\nX11 candidates: {x11:?}\nAT-SPI apps: {atspi:?}")
        });
        assert_eq!(real.target, Some(target), "--private resolved to the fixture");
        let args = Args {
            brain: format!("ws://127.0.0.1:{port}/v1/session"),
            text: Some("show me a dry run".into()),
            mode: Mode::DryRun,
            private: Some("freefall-fixture".into()),
            fake: false,
            seconds: 20,
            yes: false,
            show_password_managers: false,
        };
        assert!(real.monitor.is_some(), "the XInput2 monitor started");
        let monitor = freefall_linux::require_monitor(Mode::DryRun, real.monitor).unwrap();
        let hooks = RunHooks {
            target: real.target.unwrap_or(FAKE_TARGET),
            user_events: freefall_linux::user_monitor(monitor),
            // Xvfb: a virtual screen, nothing of this computer.
            consent: None,
            owner_token: None,
            window_changed: real.window_changed,
        };
        let out = runner::run_with(freefall_linux::CLIENT_NAME, &args, real.backends, hooks).unwrap();
        drop(brain.stdin.take());
        let _ = brain.wait();
        assert!(out[0].starts_with("session "), "{out:?}");
        assert!(!out.iter().any(|l| l.contains("timed out")), "{out:?}");
    }
}
