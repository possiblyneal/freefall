//! Safety evidence from the compositor and AT-SPI. No window titles,
//! field values or keystrokes leave these probes.
use std::cell::{Cell, RefCell};
use std::time::Duration;

use freefall_client_core::privacy::{ProcessProbe, is_password_manager};
use freefall_client_core::safety::{UserEvent, UserEventKind};
use freefall_client_core::session::input_interrupted;
use zbus::blocking::Connection;

use crate::portal::{SOURCE_MONITOR, Stream};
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
    indicator: bool,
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

impl Desktop {
    fn parse(data: &[String], parent: u32) -> Option<Self> {
        let [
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
                indicator: pid == parent && ind == "1",
                vault: manager(class) || manager(app) || names.iter().any(|s| manager(s)),
            });
        }
        Some(Self {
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

    fn check_action(&self, baseline: [u64; 5], modifiers: u32) -> Result<(), &'static str> {
        if self.activity != baseline[0] || self.stop != baseline[1] || input_interrupted() {
            return Err(INTERRUPT);
        }
        let front = self.front()?;
        if front.own || front.vault || !self.windows.iter().any(|w| w.indicator) || self.modifiers != modifiers {
            return Err(OFF_TARGET);
        }
        Ok(())
    }

    fn check(&self, baseline: [u64; 5], op: &Op, modifiers: u32) -> Result<(), &'static str> {
        self.check_action(baseline, modifiers)?;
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
    pub app: Option<String>,
    pub role: &'static str,
    pub hit: Option<(&'static str, Rect)>,
    pub secure: bool,
    pub fields: Vec<Rect>,
    pub managers: Vec<Rect>,
    pub own: Vec<Rect>,
}

impl Evidence {
    fn matches(&self, frame: Option<&Self>) -> bool {
        frame.is_some_and(|f| {
            f.focus == self.focus
                && f.secure == self.secure
                && f.app == self.app
                && f.scene == self.scene
                && f.fields == self.fields
        })
    }
    pub fn masks(&self, hide_managers: bool, see: bool) -> Vec<Rect> {
        let mut masks = self.fields.clone();
        if hide_managers {
            masks.extend(&self.managers);
        }
        if !see {
            masks.extend(&self.own);
        }
        masks
    }
}

pub fn bind_display(stream: &mut Stream, outputs: &[i32]) -> Result<(), &'static str> {
    let [x, y, w, h] = outputs else {
        return Err("For password masking, share one display with a single enabled output.");
    };
    if stream.source_type != Some(SOURCE_MONITOR)
        || stream.size != Some([*w, *h])
        || *w <= 0
        || *h <= 0
        || stream.position.is_some_and(|p| p != [*x, *y])
    {
        return Err(UNAVAILABLE);
    }
    stream.position = Some([*x, *y]);
    Ok(())
}

pub struct Guard {
    owner: String,
    display: Vec<i32>,
    pointer: Cell<Option<(f64, f64)>>,
    conn: Connection,
    parent: u32,
    bus: RefCell<DbusSource>,
    last: Cell<[u64; 5]>,
    pub frame: RefCell<Option<Evidence>>,
}

impl Guard {
    #[cfg(test)]
    pub(crate) fn fixture(conn: Connection, owner: String) -> Self {
        Self {
            owner,
            display: Vec::new(),
            pointer: Cell::default(),
            bus: RefCell::new(DbusSource::fixture(conn.clone())),
            conn,
            parent: 0,
            last: Cell::default(),
            frame: RefCell::default(),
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
        let exe = std::fs::read_link(format!("/proc/{pid}/exe")).map_err(|_| UNAVAILABLE)?;
        if exe != std::path::Path::new("/usr/bin/kwin_wayland") {
            return Err(UNAVAILABLE.into());
        }
        let mut guard = Self {
            owner: owner.to_string(),
            display: Vec::new(),
            pointer: Cell::default(),
            conn,
            parent,
            bus: RefCell::new(DbusSource::without_enabling().map_err(|_| UNAVAILABLE)?),
            last: Cell::default(),
            frame: RefCell::default(),
        };
        guard.last.set(
            guard
                .counters()
                .map_err(|_| "Freefall needs the KWin safety plugin to verify capture and user takeover")?,
        );
        guard.display = guard.outputs()?;
        Ok(guard)
    }

    fn read(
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

    fn outputs(&self) -> Result<Vec<i32>, &'static str> {
        self.read("outputs", &())?
            .iter()
            .map(|n| n.parse().map_err(|_| UNAVAILABLE))
            .collect()
    }

    pub fn bind(&self, stream: &mut Stream) -> Result<(), &'static str> {
        bind_display(stream, &self.display)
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
        if self.outputs()? != self.display {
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
        Desktop::parse(&self.read("snapshot", &point)?, self.parent).ok_or(UNKNOWN)
    }

    fn inspect(&self, desk: &Desktop, point: Option<(f64, f64)>) -> Result<Evidence, &'static str> {
        let front = desk.front()?;
        let started = proc::ProcProbe.start_time(front.pid).ok_or(UNKNOWN)?;
        let siblings: Vec<_> = desk
            .windows
            .iter()
            .filter(|w| w.pid == front.pid && w.id != front.id)
            .map(|w| w.rect)
            .collect();
        let info = self
            .bus
            .borrow_mut()
            .inspect_window(front.pid, front.rect, &siblings, point)?;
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
        let editable = stable
            .filter(|_| info.editable && app.is_some())
            .map(|id| format!("{id}:{}:{started}:{}:{:?}", front.pid, info.identity, front.rect));
        if proc::ProcProbe.start_time(front.pid) != Some(started) {
            return Err(UNKNOWN);
        }
        Ok(Evidence {
            scene: desk.scene,
            presented: desk.presented,
            focus: format!(
                "{}:{}:{started}:{}:{:?}:{}",
                front.id, front.pid, info.identity, front.rect, desk.scene
            ),
            editable,
            app,
            role: info.role,
            hit: info.hit,
            secure: info.secure,
            fields: info.masks,
            managers: desk.windows.iter().filter(|w| w.vault).map(|w| w.rect).collect(),
            own: desk.windows.iter().filter(|w| w.own).map(|w| w.rect).collect(),
        })
    }

    // AT-SPI may take several bus round trips. Recheck the activation
    // generation and window bounds after the walk, immediately before use.
    fn checked_probe(&self, op: Option<&Op>) -> Result<(Evidence, Desktop), &'static str> {
        let before = self.desktop(None)?;
        let mut evidence = self.inspect(&before, None)?;
        let after = self.desktop(op)?;
        if before.scene != after.scene || before.front != after.front || before.windows != after.windows {
            return Err(UNKNOWN);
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
        if !fresh.matches(self.frame.borrow().as_ref()) {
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
            || before.windows != after.windows
            || !fresh.matches(self.frame.borrow().as_ref())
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

    pub fn verify(&self) -> Result<String, &'static str> {
        self.verified(None).map(|(focus, _)| focus)
    }

    pub fn verify_drive(&self) -> Result<(), &'static str> {
        let (_, desk) = self.verified(None)?;
        if desk.buttons != 0 {
            return Err(INTERRUPT);
        }
        desk.check_action(self.last.get(), 0)
    }

    pub fn before(&self, op: &Op, held: &freefall_client_core::plan::Held) -> Result<(), &'static str> {
        let (_, desk) = self.verified(Some(op))?;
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
        desk.check(self.last.get(), op, modifiers)?;
        if let Op::Motion { x, y } = op {
            self.pointer.set(Some((*x, *y)));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_position_needs_one_matching_output_and_never_widens_private() {
        let mut s = Stream {
            source_type: Some(SOURCE_MONITOR),
            size: Some([1280, 720]),
            ..Default::default()
        };
        let one = [-1280, 0, 1280, 720];
        assert!(bind_display(&mut s, &[]).is_err());
        assert!(bind_display(&mut s, &[one, one].concat()).is_err());
        assert!(bind_display(&mut s, &[0, 0, 1920, 1080]).is_err());
        bind_display(&mut s, &one).unwrap();
        assert_eq!(s.position, Some([-1280, 0]));
        assert!(bind_display(&mut s, &[0, 0, 1280, 720]).is_err());
        s.source_type = Some(crate::portal::SOURCE_WINDOW);
        assert!(bind_display(&mut s, &one).is_err());
    }
    #[test]
    fn takeover_overlay_and_hit_are_required_even_with_the_right_focus() {
        let pid = std::process::id().to_string();
        let mut raw = [
            "7", "12", "0", "3", "0", "front", "front", "0", "12.25", "3.75", "front", &pid, "editor", "editor", "0",
            "0", "40", "40", "0",
        ]
        .map(str::to_owned)
        .to_vec();
        let mut desk = Desktop::parse(&raw, 0).unwrap();
        assert_eq!(desk.cursor, (12.25, 3.75));
        raw[8] = "NaN".into();
        assert!(Desktop::parse(&raw, 0).is_none());
        raw[8] = "12.25".into();
        let op = Op::Motion { x: 20., y: 20. };
        desk.windows[0].own = false;
        assert!(desk.check([3, 0, 0, 0, 0], &op, 0).is_err());
        assert!(desk.check_action([3, 0, 0, 0, 0], 0).is_err());
        desk.windows[0].indicator = true;
        assert!(desk.check_action([3, 0, 0, 0, 0], 0).is_ok());
        assert!(desk.check_action([2, 0, 0, 0, 0], 0).is_err());
        assert!(desk.check([3, 0, 0, 0, 0], &op, 0).is_ok());
        assert_eq!(desk.check([2, 0, 0, 0, 0], &op, 0), Err(INTERRUPT));
        desk.hit = "overlay".into();
        assert!(desk.check([3, 0, 0, 0, 0], &op, 0).is_err());
        raw.pop();
        assert!(Desktop::parse(&raw, 0).is_none());
        assert!(manager("org.keepassxc.KeePassXC"));
        assert!(manager("Bitwarden"));
    }
}
