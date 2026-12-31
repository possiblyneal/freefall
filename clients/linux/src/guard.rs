//! Safety evidence from the compositor and AT-SPI. No window titles,
//! field values or keystrokes leave these probes.
use std::cell::{Cell, RefCell};
use std::time::Duration;

use freefall_client_core::privacy::{ProcessProbe, TargetBinding, is_password_manager};
use freefall_client_core::safety::{UserEvent, UserEventKind};
use freefall_client_core::session::input_interrupted;
use zbus::blocking::Connection;

use crate::portal::{SOURCE_MONITOR, Stream};
use crate::window::VisualGrant;
use crate::{atspi_dbus::DbusSource, input::Op, monitor, proc};

pub const UNKNOWN: &str = "Freefall can't check the focused field for a password. Click into the app to continue.";
const UNAVAILABLE: &str =
    "Screen paused. Cannot verify password masking. Check KWin and accessibility, or continue without screen sharing.";
pub const INTERRUPT: &str = "bad_command: interrupted by the user";
const OFF_TARGET: &str = "off_target_window";
type Rect = [f64; 4];

#[derive(Debug, PartialEq)]
struct Window {
    id: String,
    pid: u32,
    rect: Rect,
    vault: bool,
    own: bool,
    launcher: bool,
    indicator: bool,
    drawing: bool,
}

pub(crate) fn manager(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    is_password_manager(&name, "")
        || [
            "kwalletd",
            "ksecretd",
            "polkit-kde",
            "strongbox",
            "macpass",
            "keychainaccess",
            "org.keepassxc.",
            "com.bitwarden.",
            "com.1password.",
            "me.proton.pass",
            "ch.protonmail.pass",
            "com.dashlane.",
            "com.lastpass.",
            "org.kde.kwallet",
            "org.gnome.seahorse",
        ]
        .iter()
        .any(|p| name.starts_with(p))
        || name == "passwords"
}

#[derive(Debug, PartialEq)]
struct Desktop {
    client: Rect,
    scene: u64,
    presented: i64,
    buttons: u32,
    activity: u64,
    stop: u64,
    front: String,
    hit: String,
    cursor: (f64, f64),
    modifiers: u32,
    windows: Vec<Window>,
}

// Private text goes through the verified AT-SPI field. Permit navigation
// and editing keys, but never a desktop modifier or a raw typing fallback.
fn private_key(keysym: u32, editable: bool, modifiers: u32) -> bool {
    if modifiers & 0x04000000 != 0 {
        // Ctrl+Esc and similar combinations belong to the desktop.
        return editable && matches!(keysym, 0x61 | 0x63 | 0x76 | 0x78 | 0x79 | 0x7a);
    }
    match keysym {
        0xff09 | 0xff0d | 0xff1b | 0xff50..=0xff57 | 0xffe1..=0xffe4 => true,
        0xff08 | 0xffff | 0x20..=0x7e => editable,
        _ => false,
    }
}

impl Desktop {
    fn parse(data: &[String], parent: u32) -> Option<Self> {
        let [
            cx,
            cy,
            cw,
            ch,
            scene,
            presented,
            buttons,
            activity,
            stop,
            front,
            hit,
            modifiers,
            cursor_x,
            cursor_y,
            rows @ ..,
        ] = data
        else {
            return None;
        };
        let cursor = (cursor_x.parse::<f64>().ok()?, cursor_y.parse::<f64>().ok()?);
        if !cursor.0.is_finite() || !cursor.1.is_finite() {
            return None;
        }
        let (rows, remainder) = rows.as_chunks::<9>();
        if front.is_empty() || !remainder.is_empty() {
            return None;
        }
        let mut windows = Vec::new();
        for [id, pid, class, app, x, y, w, h, ind] in rows {
            let pid = pid.parse().ok()?;
            let rect = [
                x.parse::<i32>().ok()?,
                y.parse().ok()?,
                w.parse().ok()?,
                h.parse().ok()?,
            ]
            .map(f64::from);
            if rect[2] <= 0. || rect[3] <= 0. || id.is_empty() || pid == 0 {
                return None;
            }
            let names = proc::names(pid);
            if names.is_empty() {
                return None;
            }
            let own = pid == parent
                || pid == std::process::id()
                || [class, app].iter().any(|s| s.to_lowercase().contains("freefall"));
            windows.push(Window {
                id: id.clone(),
                pid,
                rect,
                own,
                launcher: pid == parent && class == "ai.freefall.app" && app == "ai.freefall.app",
                drawing: pid == parent && ind == "2",
                indicator: pid == parent && ind == "1",
                vault: manager(class) || manager(app) || names.iter().any(|s| manager(s)),
            });
        }
        let client = [
            cx.parse::<i32>().ok()?,
            cy.parse().ok()?,
            cw.parse().ok()?,
            ch.parse().ok()?,
        ]
        .map(f64::from);
        let [x, y, w, h] = windows.iter().find(|win| win.id == *front)?.rect;
        let [left, top, width, height] = client;
        if width <= 0. || height <= 0. || left < x || top < y || left + width > x + w || top + height > y + h {
            return None;
        }
        Some(Self {
            client,
            scene: scene.parse().ok()?,
            presented: presented.parse().ok()?,
            buttons: buttons.parse().ok()?,
            activity: activity.parse().ok()?,
            stop: stop.parse().ok()?,
            front: front.clone(),
            hit: hit.clone(),
            cursor,
            modifiers: modifiers.parse().ok()?,
            windows,
        })
    }

    fn front(&self) -> Result<&Window, &'static str> {
        self.windows.iter().find(|w| w.id == self.front).ok_or(UNKNOWN)
    }

    fn on_output(&self, output: [i32; 4]) -> Result<(), &'static str> {
        let [x, y, w, h] = self.front()?.rect;
        let [left, top, width, height] = output.map(f64::from);
        if x >= left && y >= top && x + w <= left + width && y + h <= top + height {
            Ok(())
        } else {
            Err(OFF_TARGET)
        }
    }

    fn foreground_process(&self, output: [i32; 4]) -> Option<freefall_client_core::privacy::TargetBinding> {
        self.on_output(output).ok()?;
        let front = self.front().ok()?;
        if front.own || front.vault || front.indicator {
            return None;
        }
        let pid = front.pid;
        let start_time = proc::ProcProbe.start_time(pid)?;
        Some(freefall_client_core::privacy::TargetBinding { pid, start_time })
    }

    // The drawing layer itself belongs to our desktop parent. A new
    // obstruction, even without a focus change, invalidates the old mark.
    fn guide_context(&self, parent: u32, fields: &[Rect]) -> String {
        let above: Vec<_> = self
            .windows
            .iter()
            .rev()
            .take_while(|w| w.id != self.front)
            .filter(|w| w.pid != parent || w.indicator)
            .map(|w| (&w.id, w.rect))
            .collect();
        format!(":{}:{above:?}:{fields:?}", self.activity)
    }

    fn check_private(&self, output: [i32; 4], grant: &VisualGrant, op: Option<&Op>) -> Result<(), &'static str> {
        if self.foreground_process(output) != Some(grant.owner)
            || !grant.windows.iter().any(|(id, rect)| {
                self.front
                    .strip_prefix(id)
                    .is_some_and(|suffix| id.ends_with('}') && suffix.parse::<u64>().is_ok())
                    && rect.map(f64::from) == self.client
            })
        {
            return Err(OFF_TARGET);
        }
        let (x, y) = match op {
            Some(Op::Motion { x, y }) => (*x, *y),
            Some(Op::Button { .. } | Op::Scroll { .. }) => self.cursor,
            _ => return Ok(()),
        };
        let [left, top, w, h] = self.client;
        if self.hit != self.front || !(x >= left && x < left + w && y >= top && y < top + h) {
            return Err(OFF_TARGET);
        }
        Ok(())
    }

    fn check_action(&self, output: [i32; 4], baseline: [u64; 5], modifiers: u32) -> Result<(), &'static str> {
        if self.activity != baseline[0] || self.stop != baseline[1] || input_interrupted() {
            return Err(INTERRUPT);
        }
        let front = self.front()?;
        if front.own || front.vault || !self.windows.iter().any(|w| w.indicator) || self.modifiers != modifiers {
            return Err(OFF_TARGET);
        }
        self.on_output(output)
    }

    fn check(&self, output: [i32; 4], baseline: [u64; 5], op: &Op, modifiers: u32) -> Result<(), &'static str> {
        self.check_action(output, baseline, modifiers)?;
        let front = self.front()?;
        // Adapted from upstream #1347. A pointer must still hit the
        // intended window, even if a new surface appeared after motion.
        if matches!(op, Op::Motion { .. } | Op::Button { .. } | Op::Scroll { .. }) && self.hit != front.id {
            return Err(OFF_TARGET);
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Evidence {
    pub scene: u64,
    pub presented: i64,
    pub focus: String,
    pub editable: Option<String>,
    pub(crate) field: Option<crate::atspi::ObjRef>,
    pub app: Option<String>,
    pub role: &'static str,
    pub hit: Option<(&'static str, Rect)>,
    pub launcher: bool,
    pub secure: bool,
    pub fields: Vec<Rect>,
    pub managers: Vec<Rect>,
    pub own: Vec<Rect>,
    pub drawings: Vec<Rect>,
}

#[derive(Clone, Copy, Default)]
pub struct Visibility {
    pub controls: bool,
    pub drawings: bool,
}

impl Evidence {
    // The approval overlay itself changes the scene. Pin the activation,
    // client and field here. Capture and hit testing also pin the scene.
    pub(crate) fn same_target(&self, frame: Option<&Self>) -> bool {
        frame.is_some_and(|f| {
            f.focus == self.focus && f.secure == self.secure && f.app == self.app && f.fields == self.fields
        })
    }
    pub(crate) fn matches_frame(&self, frame: Option<&Self>) -> bool {
        self.same_target(frame) && frame.is_some_and(|f| f.scene == self.scene)
    }

    pub fn masks(&self, hide_managers: bool, see: Visibility) -> Vec<Rect> {
        let mut masks = self.fields.clone();
        if hide_managers {
            masks.extend(&self.managers);
        }
        if !see.drawings {
            masks.extend(&self.drawings);
        }
        if !see.controls {
            masks.extend(&self.own);
        }
        masks
    }
}

fn select_output(stream: &mut Stream, outputs: &[i32], names: &[String], output: &str) -> Result<u32, &'static str> {
    let (rows, tail) = outputs.as_chunks::<4>();
    if stream.source_type != Some(SOURCE_MONITOR) || output.is_empty() || names.len() != rows.len() || !tail.is_empty()
    {
        return Err(UNAVAILABLE);
    }
    let mut selected = names.iter().enumerate().filter(|(_, name)| *name == output);
    let (index, _) = selected
        .next()
        .ok_or("Choose one full monitor in the KDE picker and reconnect.")?;
    let [x, y, w, h] = rows[index];
    if selected.next().is_some()
        || w <= 0
        || h <= 0
        || stream.size != Some([w, h])
        || stream.position.is_some_and(|p| p != [x, y])
    {
        return Err(UNAVAILABLE);
    }
    stream.position = Some([x, y]);
    Ok(index as u32)
}

pub struct Guard {
    owner: String,
    generation: u64,
    display: Vec<i32>,
    selected: Cell<Option<u32>>,
    pointer: Cell<Option<(f64, f64)>>,
    conn: Connection,
    parent: u32,
    bus: RefCell<DbusSource>,
    last: Cell<[u64; 5]>,
    pub frame: RefCell<Option<Evidence>>,
    pub(crate) private: Option<TargetBinding>,
    guide: bool,
    pub(crate) grant: RefCell<Option<VisualGrant>>,
    pub(crate) private_client: Cell<Option<Rect>>,
    pub(crate) motion_origin: Cell<Option<(f64, f64)>>,
}

// Debian's kwin_wayland has CAP_SYS_NICE. The kernel denies even
// same-user readlink on its executable. Require the system wrapper
// on the session bus, its direct child and the kernel capability.
fn wayland_peer() -> Option<(u32, u32)> {
    let display = std::env::var_os("WAYLAND_DISPLAY")?;
    let socket = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join(display);
    peer_credentials(&rustix::net::SocketAddrUnix::new(socket).ok()?)
}

fn peer_credentials(address: &rustix::net::SocketAddrUnix) -> Option<(u32, u32)> {
    use rustix::net::{self, AddressFamily, SocketFlags, SocketType};
    // A full listener queue must not block consent or shutdown.
    let flags = SocketFlags::CLOEXEC | SocketFlags::NONBLOCK;
    let stream = net::socket_with(AddressFamily::UNIX, SocketType::STREAM, flags, None).ok()?;
    net::connect(&stream, address).ok()?;
    let peer = net::sockopt::socket_peercred(stream).ok()?;
    Some((peer.pid.as_raw_pid() as u32, peer.uid.as_raw()))
}

fn debian_kwin(status: &str, wrapper: u32, executable: &std::path::Path, uid: u32, peer: Option<(u32, u32)>) -> bool {
    let field = |name: &str| status.lines().find_map(|line| line.strip_prefix(name).map(str::trim));
    wrapper != 0
        && peer == Some((wrapper, uid))
        && executable == std::path::Path::new("/usr/bin/kwin_wayland_wrapper")
        && field("PPid:").and_then(|s| s.parse().ok()) == Some(wrapper)
        && field("Name:") == Some("kwin_wayland")
        && field("CapEff:").and_then(|s| u64::from_str_radix(s, 16).ok()) == Some(1 << 23)
}

impl Guard {
    #[cfg(test)]
    pub(crate) fn fixture(conn: Connection, owner: String) -> Self {
        Self {
            owner,
            generation: 0,
            display: Vec::new(),
            selected: Cell::default(),
            pointer: Cell::default(),
            bus: RefCell::new(DbusSource::fixture(conn.clone())),
            conn,
            parent: 0,
            last: Cell::default(),
            frame: RefCell::default(),
            private: None,
            guide: false,
            grant: RefCell::default(),
            private_client: Cell::default(),
            motion_origin: Cell::default(),
        }
    }

    pub fn connect() -> Result<Self, String> {
        let conn = crate::bus::connect(
            zbus::connection::Builder::session().map_err(|_| UNAVAILABLE)?,
            Duration::from_millis(150),
        )
        .map_err(|_| UNAVAILABLE)?;
        let stat = std::fs::read_to_string("/proc/self/stat").map_err(|_| UNAVAILABLE)?;
        let parent = stat
            .rsplit_once(')')
            .and_then(|(_, s)| s.split_whitespace().nth(1)?.parse().ok())
            .ok_or(UNAVAILABLE)?;
        let dbus = zbus::blocking::fdo::DBusProxy::new(&conn).map_err(|_| UNAVAILABLE)?;
        let owner = dbus
            .get_name_owner("org.kde.KWin".try_into().map_err(|_| UNAVAILABLE)?)
            .map_err(|_| UNAVAILABLE)?;
        let pid = dbus
            .get_connection_unix_process_id(owner.clone().into())
            .map_err(|_| UNAVAILABLE)?;
        match std::fs::read_link(format!("/proc/{pid}/exe")) {
            Ok(exe) if exe == std::path::Path::new("/usr/bin/kwin_wayland") => {}
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
                let wrapper = dbus
                    .get_name_owner("org.kde.KWinWrapper".try_into().map_err(|_| UNAVAILABLE)?)
                    .map_err(|_| UNAVAILABLE)?;
                let parent = dbus
                    .get_connection_unix_process_id(wrapper.into())
                    .map_err(|_| UNAVAILABLE)?;
                let executable = std::fs::read_link(format!("/proc/{parent}/exe")).map_err(|_| UNAVAILABLE)?;
                let status = std::fs::read_to_string(format!("/proc/{pid}/status")).map_err(|_| UNAVAILABLE)?;
                let uid = dbus
                    .get_connection_unix_user(owner.clone().into())
                    .map_err(|_| UNAVAILABLE)?;
                if !debian_kwin(&status, parent, &executable, uid, wayland_peer()) {
                    return Err(UNAVAILABLE.into());
                }
            }
            _ => return Err(UNAVAILABLE.into()),
        }
        let mut guard = Self {
            owner: owner.to_string(),
            generation: 0,
            display: Vec::new(),
            selected: Cell::default(),
            pointer: Cell::default(),
            conn,
            parent,
            bus: RefCell::new(DbusSource::without_enabling().map_err(|_| UNAVAILABLE)?),
            last: Cell::default(),
            frame: RefCell::default(),
            private: None,
            guide: false,
            grant: RefCell::default(),
            private_client: Cell::default(),
            motion_origin: Cell::default(),
        };
        guard.last.set(
            guard
                .counters()
                .map_err(|_| "Freefall needs the KWin safety plugin to verify capture and user takeover")?,
        );
        (guard.generation, guard.display) = guard.outputs()?;
        Ok(guard)
    }

    pub(crate) fn window_pixels(&self, epoch: u64, id: &str) -> Result<Vec<u8>, &'static str> {
        self.conn
            .call_method(
                Some(self.owner.as_str()),
                "/FreefallGuard",
                Some("ai.freefall.Guard"),
                "windowPixels",
                &(epoch, id),
            )
            .map_err(|_| UNAVAILABLE)?
            .body()
            .deserialize()
            .map_err(|_| UNAVAILABLE)
    }

    pub(crate) fn read(
        &self,
        method: &str,
        body: &(impl serde::Serialize + zbus::zvariant::DynamicType),
    ) -> Result<Vec<String>, &'static str> {
        self.conn
            .call_method(
                Some(self.owner.as_str()),
                "/FreefallGuard",
                Some("ai.freefall.Guard"),
                method,
                body,
            )
            .map_err(|_| UNAVAILABLE)?
            .body()
            .deserialize()
            .map_err(|_| UNAVAILABLE)
    }

    pub fn layout(&self) -> Result<Vec<String>, &'static str> {
        let layout = self.read("layout", &())?;
        if layout.is_empty() {
            return Err("Drive cannot verify the active keyboard layout or lock state");
        }
        Ok(layout)
    }

    fn outputs(&self) -> Result<(u64, Vec<i32>), &'static str> {
        let data = self.read("outputLayout", &())?;
        let (generation, rows) = data.split_first().ok_or(UNAVAILABLE)?;
        let layout = rows
            .iter()
            .map(|n| n.parse().map_err(|_| UNAVAILABLE))
            .collect::<Result<_, _>>()?;
        Ok((generation.parse().map_err(|_| UNAVAILABLE)?, layout))
    }

    pub fn bind_private(&mut self, owner: TargetBinding, guide: bool) -> Result<(), &'static str> {
        if self.display.len() != 4 {
            return Err("Private Guide and Drive need one display.");
        }
        self.selected.set(Some(0));
        self.private = Some(owner);
        self.guide = guide;
        Ok(())
    }

    pub fn bind(&self, stream: &mut Stream, output: &str) -> Result<(), &'static str> {
        let names = self.read("outputNames", &(self.generation,))?;
        self.selected
            .set(Some(select_output(stream, &self.display, &names, output)?));
        Ok(())
    }

    pub fn activity(&self) -> u64 {
        self.last.get()[0]
    }

    pub fn expect(&self, kind: u32, a: f64, b: f64) -> Result<(), String> {
        if input_interrupted() || self.read("expect", &(kind, a, b, self.activity()))? != ["1"] || input_interrupted() {
            return Err(INTERRUPT.into());
        }
        Ok(())
    }

    pub fn delivered(&self) -> Result<(), String> {
        let deadline = std::time::Instant::now() + Duration::from_millis(150);
        while !input_interrupted() && std::time::Instant::now() < deadline {
            if self.read("delivered", &())? == ["1"] {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(3));
        }
        Err("bad_command: cannot verify portal input delivery".into())
    }

    pub fn counters(&self) -> Result<[u64; 5], &'static str> {
        let data = self.read("counters", &(self.parent,))?;
        let mut values = [0; 5];
        if data.len() != values.len() {
            return Err(UNAVAILABLE);
        }
        for (v, s) in values.iter_mut().zip(data) {
            *v = s.parse().map_err(|_| UNAVAILABLE)?;
        }
        Ok(values)
    }

    pub fn poll(&self, t: f64) -> Vec<UserEvent> {
        let Ok(now) = self.counters() else {
            return monitor::stop_events(t).to_vec();
        };
        let last = self.last.replace(now);
        if now[1] != last[1] {
            return monitor::stop_events(t).to_vec();
        }
        if now[3] != last[3] {
            return vec![UserEvent {
                kind: UserEventKind::KeyDown { escape: true },
                t,
                tag: 0,
            }];
        }
        if now[0] != last[0] {
            return vec![UserEvent {
                kind: UserEventKind::MouseDown,
                t,
                tag: 0,
            }];
        }
        vec![]
    }

    fn desktop(&self, op: Option<&Op>) -> Result<Desktop, &'static str> {
        let (generation, rows) = self.outputs()?;
        if generation != self.generation || rows != self.display {
            return Err(UNAVAILABLE);
        }
        let point = match op {
            Some(Op::Motion { x, y }) => (*x, *y, 1u32),
            Some(Op::Button { .. } | Op::Scroll { .. }) => {
                let (x, y) = self.pointer.get().ok_or(OFF_TARGET)?;
                (x, y, 2)
            }
            _ => (0., 0., 0),
        };
        let args = (
            point.0,
            point.1,
            point.2,
            self.selected.get().ok_or(UNAVAILABLE)?,
            generation,
        );
        Desktop::parse(&self.read("snapshotV3", &args)?, self.parent).ok_or(UNKNOWN)
    }

    fn inspect(&self, desk: &Desktop, point: Option<(f64, f64)>) -> Result<Evidence, &'static str> {
        let front = desk.front()?;
        let started = proc::ProcProbe.start_time(front.pid).ok_or(UNKNOWN)?;
        let managers = desk.windows.iter().filter(|w| w.vault).map(|w| w.rect).collect();
        // The command box and Stop can both report local (0, 0) origins.
        // Treat the entire launcher as sensitive. Use KWin bounds for every
        // sibling, even if the user normally allows Freefall in captures.
        if front.launcher {
            return Ok(Evidence {
                scene: desk.scene,
                presented: desk.presented,
                focus: format!("{}:{}:{started}:launcher", front.id, front.pid),
                field: None,
                editable: None,
                app: None,
                role: "window",
                hit: None,
                launcher: true,
                secure: true,
                fields: desk
                    .windows
                    .iter()
                    .filter(|w| w.pid == front.pid)
                    .map(|w| w.rect)
                    .collect(),
                managers,
                drawings: Vec::new(),
                own: desk
                    .windows
                    .iter()
                    .filter(|w| w.own && w.pid != front.pid)
                    .map(|w| w.rect)
                    .collect(),
            });
        }
        let siblings: Vec<_> = desk
            .windows
            .iter()
            .filter(|w| w.pid == front.pid && w.id != front.id)
            .map(|w| w.rect)
            .collect();
        let info = self
            .bus
            .borrow_mut()
            .inspect_window(front.pid, front.rect, desk.client, &siblings, point)?;
        let app = std::fs::read_link(format!("/proc/{}/exe", front.pid))
            .ok()
            .and_then(|p| p.file_name()?.to_str().map(str::to_owned))
            .filter(|n| {
                !n.is_empty()
                    && n.len() <= 255
                    && !n.chars().any(char::is_control)
                    && !n.ends_with(" (deleted)")
                    && !manager(n)
            });
        let app = app.filter(|_| !front.own && !front.vault && !info.secure);
        // KWin appends the activation generation to the braced internal UUID.
        // Insert revalidates after a manual return. Drive also pins the generation.
        let stable = front.id.split_once('}').map(|(id, _)| id);
        let editable = stable.filter(|_| info.editable && app.is_some()).map(|id| {
            format!(
                "{id}:{}:{started}:{}:{:?}:{:?}",
                front.pid, info.identity, front.rect, desk.client
            )
        });
        if proc::ProcProbe.start_time(front.pid) != Some(started) {
            return Err(UNKNOWN);
        }
        Ok(Evidence {
            scene: desk.scene,
            presented: desk.presented,
            focus: format!(
                "{}:{}:{started}:{}:{:?}:{:?}",
                front.id, front.pid, info.identity, front.rect, desk.client
            ),
            field: editable.as_ref().map(|_| info.field),
            editable,
            app,
            role: info.role,
            hit: info.hit,
            launcher: false,
            secure: info.secure,
            fields: info.masks,
            managers,
            drawings: desk.windows.iter().filter(|w| w.drawing).map(|w| w.rect).collect(),
            own: desk
                .windows
                .iter()
                .filter(|w| w.own && !w.drawing)
                .map(|w| w.rect)
                .collect(),
        })
    }

    // AT-SPI may take several bus round trips. Recheck the activation
    // generation and window bounds after the walk, immediately before use.
    fn checked_probe(&self, op: Option<&Op>) -> Result<(Evidence, Desktop), &'static str> {
        let before = self.desktop(None)?;
        if self.private.is_some() {
            before.check_private(
                self.selected_rect()?,
                self.grant.borrow().as_ref().ok_or(OFF_TARGET)?,
                None,
            )?;
        }
        let mut evidence = self.inspect(&before, None)?;
        let after = self.desktop(op)?;
        if before.scene != after.scene
            || before.front != after.front
            || before.client != after.client
            || before.windows != after.windows
        {
            return Err(UNKNOWN);
        }
        if let Some(owner) = self.private {
            let grant = self.grant.borrow();
            let pinned = grant.as_ref().ok_or(OFF_TARGET)?;
            let fresh = VisualGrant::read(self, owner).ok_or(OFF_TARGET)?;
            if fresh.windows != pinned.windows || evidence.app.is_none() || evidence.secure {
                return Err(OFF_TARGET);
            }
            after.check_private(self.selected_rect()?, pinned, op)?;
            // Include every window in the crop. A sibling move can shift
            // frame coordinates even with an unchanged active client.
            evidence.focus.push_str(&format!(":{:?}", pinned.windows));
            if self.guide {
                evidence
                    .focus
                    .push_str(&after.guide_context(self.parent, &evidence.fields));
            }
            self.private_client.set(Some(after.client));
        }
        evidence.presented = after.presented;
        Ok((evidence, after))
    }

    pub fn repaint(&self) -> Result<(), &'static str> {
        if self.read("repaint", &())? != ["1"] {
            return Err(UNAVAILABLE);
        }
        Ok(())
    }

    pub fn probe(&self) -> Result<Evidence, &'static str> {
        self.checked_probe(None).map(|(evidence, _)| evidence)
    }

    fn verified(&self, op: Option<&Op>) -> Result<(String, Desktop), &'static str> {
        let (fresh, desktop) = self.checked_probe(op)?;
        if !fresh.same_target(self.frame.borrow().as_ref())
            || (self.private.is_some() && self.frame.borrow().as_ref().is_none_or(|f| f.field != fresh.field))
        {
            return Err(OFF_TARGET);
        }
        Ok((fresh.focus, desktop))
    }

    pub fn context(
        &self,
        identity: &str,
        query: Option<(f64, f64)>,
        region: Rect,
    ) -> Option<freefall_client_core::backend::DesktopContext> {
        use freefall_client_core::{backend::DesktopContext, protocol::Point};
        let [left, top, width, height] = region;
        let inside = |(x, y)| x >= left && y >= top && x < left + width && y < top + height;
        let op = query.map(|(x, y)| Op::Motion { x, y });
        let before = self.desktop(op.as_ref()).ok()?;
        let front = before.front().ok()?;
        let [x, y, w, h] = front.rect;
        if front.own || front.vault || x < left || y < top || x + w > left + width || y + h > top + height {
            return None;
        }
        let point = query.unwrap_or(before.cursor);
        let point = (inside(point) && before.front == before.hit).then_some(point);
        let fresh = self.inspect(&before, point).ok()?;
        let after = self.desktop(op.as_ref()).ok()?;
        if before.scene != after.scene
            || before.front != after.front
            || before.client != after.client
            || before.windows != after.windows
            || !fresh.matches_frame(self.frame.borrow().as_ref())
            || fresh.focus != identity
            || fresh.secure
        {
            return None;
        }
        let point = point.filter(|_| after.front == after.hit && (query.is_some() || before.cursor == after.cursor));
        Some(DesktopContext {
            app: fresh.app?,
            role: fresh.role.into(),
            pointer: point.map(|(x, y)| Point { x, y }),
            hit: point.and(fresh.hit).map(|(role, rect)| (role.into(), rect)),
        })
    }

    fn selected_rect(&self) -> Result<[i32; 4], &'static str> {
        let index = self.selected.get().ok_or(UNAVAILABLE)? as usize;
        self.display.as_chunks::<4>().0.get(index).copied().ok_or(UNAVAILABLE)
    }

    pub fn foreground_process(&self) -> Option<freefall_client_core::privacy::TargetBinding> {
        self.desktop(None).ok()?.foreground_process(self.selected_rect().ok()?)
    }

    pub fn visual_context(&self) -> Option<(String, Vec<Rect>)> {
        let (fresh, desk) = self.checked_probe(None).ok()?;
        desk.on_output(self.selected_rect().ok()?).ok()?;
        if fresh.secure {
            return None;
        }
        let mut masks = fresh.masks(
            true,
            Visibility {
                controls: false,
                drawings: true,
            },
        );
        if self.private.is_some() {
            // snapshotV3 lists surfaces from back to front.
            masks.extend(
                desk.windows
                    .iter()
                    .rev()
                    .take_while(|w| w.id != desk.front)
                    .filter(|w| !w.drawing)
                    .map(|w| w.rect),
            );
        }
        Some((fresh.focus, masks))
    }

    pub fn verify(&self) -> Result<String, &'static str> {
        self.verified(None).map(|(focus, _)| focus)
    }

    pub fn verify_drive(&self) -> Result<(), &'static str> {
        let (_, desk) = self.verified(None)?;
        if desk.buttons != 0 {
            return Err(INTERRUPT);
        }
        desk.check_action(self.selected_rect()?, self.last.get(), 0)
    }

    pub fn type_text(&self, text: &str, active: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
        let field = self
            .frame
            .borrow()
            .as_ref()
            .and_then(|f| f.field.clone())
            .ok_or("bad_command: focus an editable field for Unicode typing")?;
        // Release the borrow before the final guard walk on the same bus.
        let bus = self.bus.borrow().clone();
        bus.type_text(&field, text, || {
            active()?;
            self.verify_drive().map_err(String::from)
        })
    }

    pub fn before(&self, op: &Op, held: &freefall_client_core::plan::Held) -> Result<(), &'static str> {
        let (_, desk) = self.verified(Some(op))?;
        if self.private.is_some()
            && let Op::Key { keysym, press: true } = op
            && !private_key(
                *keysym,
                self.frame.borrow().as_ref().is_some_and(|e| e.field.is_some()),
                desk.modifiers,
            )
        {
            return Err(OFF_TARGET);
        }
        let modifiers = held
            .keys()
            .iter()
            .filter_map(|name| crate::keysyms::keysym(name).ok())
            .fold(0, |bits, key| {
                bits | match key {
                    0xffe1 | 0xffe2 => 0x02000000,
                    0xffe3 | 0xffe4 => 0x04000000,
                    0xffe9 | 0xffea => 0x08000000,
                    0xffeb | 0xffec => 0x10000000,
                    _ => 0,
                }
            });
        desk.check(self.selected_rect()?, self.last.get(), op, modifiers)?;
        if let Op::Motion { x, y } = op {
            self.motion_origin.set(Some(desk.cursor));
            self.pointer.set(Some((*x, *y)));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Layout(std::sync::Arc<std::sync::atomic::AtomicU64>);

    #[zbus::interface(name = "ai.freefall.Guard")]
    impl Layout {
        #[zbus(name = "outputNames")]
        fn names(&self, generation: u64) -> Vec<String> {
            assert_eq!(generation, 7);
            vec!["DP-1".into(), "DP-2".into()]
        }
        #[zbus(name = "outputLayout")]
        fn outputs(&self) -> Vec<String> {
            let generation = self.0.load(std::sync::atomic::Ordering::Relaxed);
            [generation as i32, 0, 0, 1920, 1080, -1280, -100, 1280, 720]
                .map(|v| v.to_string())
                .to_vec()
        }
        #[zbus(name = "snapshotV3")]
        fn snapshot(&self, _x: f64, _y: f64, _kind: u32, selected: u32, generation: u64) -> Vec<String> {
            assert_eq!((selected, generation), (1, 7));
            [
                "-1200",
                "0",
                "100",
                "100",
                "2",
                "42",
                "0",
                "0",
                "0",
                "front",
                "front",
                "0",
                "-1188.25",
                "3.75",
                "front",
                &std::process::id().to_string(),
                "editor",
                "editor",
                "-1200",
                "0",
                "100",
                "100",
                "0",
            ]
            .map(String::from)
            .to_vec()
        }
    }

    #[test]
    fn wayland_peer_refuses_a_full_listener_without_waiting() {
        use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketType};
        let pid = std::process::id();
        let address = SocketAddrUnix::new_abstract_name(format!("freefall-test-{pid}").as_bytes()).unwrap();
        let listener = net::socket(AddressFamily::UNIX, SocketType::STREAM, None).unwrap();
        net::bind(&listener, &address).unwrap();
        net::listen(&listener, 0).unwrap();
        assert_eq!(peer_credentials(&address).unwrap().0, pid);
        // Linux admits one queued connection with a backlog of zero.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(peer_credentials(&address));
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), None);
    }

    #[test]
    fn protected_kwin_must_belong_to_the_displays_wrapper() {
        let status = "Name:\tkwin_wayland\nPPid:\t848\nCapEff:\t0000000000800000\n";
        let trusted = std::path::Path::new("/usr/bin/kwin_wayland_wrapper");
        let peer = Some((848, 1000));
        assert!(debian_kwin(status, 848, trusted, 1000, peer));
        assert!(!debian_kwin(status, 848, trusted, 1000, None));
        assert!(!debian_kwin(status, 848, trusted, 1001, peer));
        assert!(!debian_kwin(status, 848, trusted, 1000, Some((849, 1000))));
        assert!(!debian_kwin(status, 849, trusted, 1000, Some((849, 1000))));
        assert!(!debian_kwin(
            status,
            848,
            std::path::Path::new("/opt/untrusted/kwin_wayland_wrapper"),
            1000,
            peer
        ));
        assert!(!debian_kwin(
            &status.replace("800000", "000000"),
            848,
            trusted,
            1000,
            peer
        ));
        assert!(!debian_kwin(
            &status.replace("kwin_wayland", "other"),
            848,
            trusted,
            1000,
            peer
        ));
    }

    #[test]
    fn twins_need_the_granted_output_name_even_if_a_region_has_the_same_size() {
        let mut s = Stream {
            source_type: Some(SOURCE_MONITOR),
            size: Some([1200, 900]),
            ..Default::default()
        };
        let displays = [0, 0, 1200, 900, -1200, -25, 1200, 900];
        let names = ["DP-1".to_string(), "DP-2".to_string()];
        assert!(select_output(&mut s, &displays, &names, "0,0 1200x900").is_err());
        assert!(select_output(&mut s, &displays, &names, "").is_err());
        assert_eq!(select_output(&mut s, &displays, &names, "DP-2"), Ok(1));
        assert_eq!(s.position, Some([-1200, -25]));
        assert!(select_output(&mut s, &displays, &names, "DP-1").is_err());
        assert!(select_output(&mut s, &displays, &["DP-2".into(), "DP-2".into()], "DP-2").is_err());
        s.source_type = Some(crate::portal::SOURCE_WINDOW);
        assert!(select_output(&mut s, &displays, &names, "DP-2").is_err());
    }
    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn selected_output_clock_expires_even_if_hotplug_restores_the_same_geometry() {
        use std::sync::{
            Arc,
            atomic::{AtomicU64, Ordering},
        };
        let bus = crate::test_bus::TestBus::start();
        let generation = Arc::new(AtomicU64::new(7));
        let builder = bus
            .connection()
            .serve_at("/FreefallGuard", Layout(generation.clone()))
            .unwrap();
        let service = crate::bus::connect(builder, Duration::from_secs(10)).unwrap();
        let mut guard = Guard::fixture(bus.connect(), service.unique_name().unwrap().to_string());
        (guard.generation, guard.display) = guard.outputs().unwrap();
        let mut stream = Stream {
            size: Some([1280, 720]),
            source_type: Some(SOURCE_MONITOR),
            ..Default::default()
        };
        guard.bind(&mut stream, "DP-2").unwrap();
        assert_eq!(guard.desktop(None).unwrap().presented, 42);
        let map = freefall_client_core::plan::Mapping {
            region: stream.bounds(None).unwrap(),
            frame: [1920, 1080],
        };
        let (x, y) = map.to_global(301, 151).unwrap();
        assert_eq!((x, y), (-1079., 1.));
        let [left, top] = stream.origin(false);
        assert_eq!((x - left, y - top), (201., 101.));
        generation.store(8, Ordering::Relaxed);
        assert!(guard.desktop(Some(&Op::Motion { x, y })).is_err());
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn launcher_windows_are_fully_masked_even_without_accessible_coordinates() {
        let bus = crate::test_bus::TestBus::start();
        let guard = Guard::fixture(bus.connect(), String::new());
        let parent = std::process::id();
        let pid = parent.to_string();
        let id = "ai.freefall.app";
        let raw = [
            "0", "0", "40", "40", "7", "12", "0", "3", "0", "panel", "panel", "0", "12", "3", "panel", &pid, id, id,
            "0", "0", "40", "40", "0", "controls", &pid, id, id, "50", "20", "30", "15", "1",
        ]
        .map(str::to_owned);
        let desk = Desktop::parse(&raw, parent).unwrap();
        let evidence = guard.inspect(&desk, None).unwrap();
        assert!(evidence.launcher && evidence.secure);
        assert!(evidence.editable.is_none() && evidence.app.is_none() && evidence.field.is_none());
        assert_eq!(
            evidence.masks(
                false,
                Visibility {
                    controls: true,
                    drawings: true
                }
            ),
            [[0., 0., 40., 40.], [50., 20., 30., 15.]]
        );
        assert_eq!(desk.check_action([0, 0, 100, 100], [3, 0, 0, 0, 0], 0), Err(OFF_TARGET));
        // Neither the app ID alone nor a terminal that started the CLI qualifies.
        let unrelated = Desktop::parse(&raw, 0).unwrap();
        assert!(guard.inspect(&unrelated, None).is_err());
        let terminal = Desktop::parse(&raw.map(|v| if v == id { "terminal".into() } else { v }), parent).unwrap();
        assert!(guard.inspect(&terminal, None).is_err());
    }

    #[test]
    fn private_keys_require_the_field_and_exclude_desktop_modifiers() {
        assert!(!private_key(crate::keysyms::keysym("esc").unwrap(), true, 0x04000000));
        assert!(private_key(crate::keysyms::keysym("a").unwrap(), true, 0x04000000));
        for key in ["a", "space", "del"] {
            let sym = crate::keysyms::keysym(key).unwrap();
            assert!(!private_key(sym, false, 0));
            assert!(private_key(sym, true, 0));
        }
        for key in ["cmd", "super", "option", "alt", "rightwin", "mute", "f12"] {
            assert!(!private_key(crate::keysyms::keysym(key).unwrap(), true, 0));
        }
        assert!(private_key(crate::keysyms::keysym("tab").unwrap(), false, 0));
    }

    #[test]
    fn only_parent_osd_surfaces_are_drawing_layers() {
        let pid = std::process::id();
        let id = pid.to_string();
        let mut raw = [
            "10", "15", "40", "30", "7", "12", "0", "3", "0", "{a}5", "{a}5", "0", "12", "19", "{a}5", &id, "freefall",
            "freefall", "8", "0", "44", "46", "2",
        ]
        .map(str::to_owned);
        assert!(Desktop::parse(&raw, pid).unwrap().windows[0].drawing);
        assert!(!Desktop::parse(&raw, 0).unwrap().windows[0].drawing);
        for role in ["0", "1"] {
            *raw.last_mut().unwrap() = role.into();
            assert!(!Desktop::parse(&raw, pid).unwrap().windows[0].drawing);
        }
    }

    #[test]
    fn private_needs_live_owner_window_client_and_topmost_hit() {
        let pid = std::process::id().to_string();
        let raw = [
            "10", "15", "40", "30", "7", "12", "0", "3", "0", "{a}5", "{a}5", "0", "12", "19", "{a}5", &pid, "editor",
            "editor", "8", "0", "44", "46", "0",
        ]
        .map(str::to_owned);
        let mut desk = Desktop::parse(&raw, 0).unwrap();
        desk.windows[0].own = false;
        let output = [0, 0, 100, 100];
        let owner = desk.foreground_process(output).unwrap();
        let mut grant = VisualGrant::fixture(owner, "{a}", [10, 15, 40, 30]);
        let motion = Op::Motion { x: 20., y: 20. };
        let click = Op::Button {
            button: freefall_client_core::lines::Button::Left,
            press: true,
        };
        assert!(desk.check_private(output, &grant, Some(&motion)).is_ok());
        assert!(desk.check_private(output, &grant, Some(&click)).is_ok());
        assert!(
            desk.check_private(output, &grant, Some(&Op::Motion { x: 20., y: 14. }))
                .is_err()
        );
        grant.owner.start_time += 1;
        assert!(desk.check_private(output, &grant, None).is_err());
        grant.owner = owner;
        grant.windows[0].0 = "{b}".into();
        assert!(desk.check_private(output, &grant, None).is_err());
        grant.windows[0].0 = "{a}".into();
        desk.client[0] += 1.;
        assert!(desk.check_private(output, &grant, None).is_err());
        desk.client[0] -= 1.;
        let visible = desk.guide_context(0, &[]);
        assert_ne!(visible, desk.guide_context(0, &[[20., 20., 10., 10.]]));
        desk.activity += 1;
        assert_ne!(visible, desk.guide_context(0, &[]));
        desk.activity -= 1;
        desk.hit = "overlay".into();
        desk.windows.push(Window {
            id: "overlay".into(),
            pid: 9,
            rect: [10., 15., 20., 20.],
            own: false,
            indicator: false,
            drawing: false,
            launcher: false,
            vault: false,
        });
        assert_ne!(visible, desk.guide_context(0, &[]));
        assert_eq!(visible, desk.guide_context(9, &[]));
        assert!(desk.check_private(output, &grant, Some(&motion)).is_err());
        assert!(desk.check_private(output, &grant, Some(&click)).is_err());
    }

    #[test]
    fn takeover_overlay_and_hit_are_required_even_with_the_right_focus() {
        let pid = std::process::id().to_string();
        let mut raw = [
            "0", "0", "40", "40", "7", "12", "0", "3", "0", "front", "front", "0", "12.25", "3.75", "front", &pid,
            "editor", "editor", "0", "0", "40", "40", "0",
        ]
        .map(str::to_owned)
        .to_vec();
        let mut desk = Desktop::parse(&raw, 0).unwrap();
        assert_eq!(desk.cursor, (12.25, 3.75));
        raw[12] = "NaN".into();
        assert!(Desktop::parse(&raw, 0).is_none());
        raw[12] = "12.25".into();
        let op = Op::Motion { x: 20., y: 20. };
        let output = [0, 0, 40, 40];
        assert!(desk.foreground_process(output).is_none());
        desk.windows[0].own = false;
        let browser = desk.foreground_process(output).unwrap();
        assert_eq!(browser.pid, std::process::id());
        assert_eq!(Some(browser.start_time), proc::ProcProbe.start_time(browser.pid));
        assert!(desk.foreground_process([40, 0, 40, 40]).is_none());
        assert!(desk.check(output, [3, 0, 0, 0, 0], &op, 0).is_err());
        assert!(desk.check_action(output, [3, 0, 0, 0, 0], 0).is_err());
        desk.windows[0].indicator = true;
        for outside in [[-1200, -25, 1200, 900], [-1200, -25, 1220, 900]] {
            assert_eq!(desk.check_action(outside, [3, 0, 0, 0, 0], 0), Err(OFF_TARGET));
            assert_eq!(desk.check(outside, [3, 0, 0, 0, 0], &op, 0), Err(OFF_TARGET));
        }
        assert!(desk.check_action(output, [3, 0, 0, 0, 0], 0).is_ok());
        assert!(desk.check_action(output, [2, 0, 0, 0, 0], 0).is_err());
        assert!(desk.check(output, [3, 0, 0, 0, 0], &op, 0).is_ok());
        assert_eq!(desk.check(output, [2, 0, 0, 0, 0], &op, 0), Err(INTERRUPT));
        desk.hit = "overlay".into();
        assert!(desk.check(output, [3, 0, 0, 0, 0], &op, 0).is_err());
        raw[2] = "41".into();
        assert!(Desktop::parse(&raw, 0).is_none());
        raw[2] = "40".into();
        raw.pop();
        assert!(Desktop::parse(&raw, 0).is_none());
        assert!(manager("org.keepassxc.KeePassXC"));
        assert!(manager("Bitwarden"));
    }
}
