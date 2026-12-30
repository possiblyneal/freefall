//! The AT-SPI bus over zbus (Linux only): the registry's applications, the
//! pid behind each connection, and per-object Accessible, Component, Text,
//! Action and EditableText calls. The walk rules live in `atspi`.
//!
//! Never run on real Linux by its author: cross-checked from macOS; the Xvfb
//! end-to-end test exercises it against at-spi2-core and a GTK app.

use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use zbus::zvariant::{DynamicType, OwnedObjectPath, OwnedValue, Type, Value};
use zbus::{blocking::Connection, connection::Builder};

use crate::atspi::{NodeInfo, ObjRef, Source, press_action_index};

const REGISTRY: &str = "org.a11y.atspi.Registry";
const ROOT: &str = "/org/a11y/atspi/accessible/root";
const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const APPLICATION: &str = "org.a11y.atspi.Application";
const COMPONENT: &str = "org.a11y.atspi.Component";
const TEXT: &str = "org.a11y.atspi.Text";
const EDITABLE: &str = "org.a11y.atspi.EditableText";
const ACTION: &str = "org.a11y.atspi.Action";
/// ATSPI_COORD_TYPE_SCREEN.
const COORD_SCREEN: u32 = 0;
const COORD_WINDOW: u32 = 1;
/// A busy application must not stall the client.
const CALL_TIMEOUT: Duration = Duration::from_millis(1500);

fn e<E: std::fmt::Display>(err: E) -> String {
    format!("at-spi: {err}")
}

/// The length AT-SPI's EditableText.InsertText counts for `text`. The spec
/// says UTF-8 bytes and GTK follows that. Qt's bridge passes the length to
/// QString instead, so it counts UTF-16 code units and a byte length can
/// read past the end of the string (inserting NULs or crashing the app).
fn insert_length(text: &str, toolkit_name: impl FnOnce() -> Result<String, String>) -> Result<i32, String> {
    // Only ASCII has the same UTF-8 and UTF-16 length. Otherwise a failed
    // lookup must stop the insert before we risk sending Qt a byte count.
    let count = if text.is_ascii() {
        text.len()
    } else {
        const UNKNOWN: &str = "bad_command: unknown toolkit for non-ASCII text";
        let name = toolkit_name().map_err(|err| format!("{UNKNOWN} ({err})"))?;
        let name = name.trim();
        if name.is_empty() || name.eq_ignore_ascii_case("unknown") {
            return Err(UNKNOWN.into());
        }
        if name.eq_ignore_ascii_case("qt") {
            text.encode_utf16().count()
        } else {
            text.len()
        }
    };
    i32::try_from(count).map_err(|_| "bad_command: text too long".into())
}

pub struct DbusSource {
    conn: Connection,
    coordinates: u32,
}

impl DbusSource {
    #[cfg(test)]
    pub(crate) fn fixture(conn: Connection) -> Self {
        Self {
            conn,
            coordinates: COORD_SCREEN,
        }
    }

    /// Connect to the accessibility bus (its address comes from the session
    /// bus), turning toolkit accessibility on for apps that wait for it.
    /// Called only for Private mode (an element table of the bound target);
    /// full-screen sessions use the separate read-only connection.
    pub fn connect() -> Result<DbusSource, String> {
        Self::connect_on(Builder::session().map_err(e)?)
    }

    fn connect_on(bus: Builder<'_>) -> Result<DbusSource, String> {
        Self::open(bus, true, CALL_TIMEOUT)
    }

    pub(crate) fn read_only() -> Result<Self, String> {
        Self::open(Builder::session().map_err(e)?, false, Duration::from_millis(100))
    }

    fn open(bus: Builder<'_>, enable: bool, timeout: Duration) -> Result<Self, String> {
        // Bound calls to the accessibility launcher as well as to apps.
        let session = crate::bus::connect(bus, timeout).map_err(e)?;
        // org.a11y.Status.IsEnabled = true: GTK4 and Qt only expose their
        // trees once an assistive technology is announced. Best effort.
        if enable {
            let _ = session.call_method(
                Some("org.a11y.Bus"),
                "/org/a11y/bus",
                Some("org.freedesktop.DBus.Properties"),
                "Set",
                &("org.a11y.Status", "IsEnabled", Value::from(true)),
            );
        }
        let address: String = session
            .call_method(
                Some("org.a11y.Bus"),
                "/org/a11y/bus",
                Some("org.a11y.Bus"),
                "GetAddress",
                &(),
            )
            .map_err(e)?
            .body()
            .deserialize()
            .map_err(e)?;
        let conn = crate::bus::connect(Builder::address(address.as_str()).map_err(e)?, timeout).map_err(e)?;
        let coordinates = match crate::display::detect(&|key| std::env::var(key).ok()) {
            crate::display::DisplayServer::Wayland => COORD_WINDOW,
            _ => COORD_SCREEN,
        };
        Ok(DbusSource { conn, coordinates })
    }

    fn call<B, R>(&self, dest: &str, path: &str, iface: &str, method: &str, body: &B) -> Result<R, String>
    where
        B: Serialize + DynamicType,
        R: DeserializeOwned + Type,
    {
        self.conn
            .call_method(Some(dest), path, Some(iface), method, body)
            .map_err(e)?
            .body()
            .deserialize::<R>()
            .map_err(e)
    }

    fn prop<T>(&self, dest: &str, path: &str, iface: &str, name: &str) -> Result<T, String>
    where
        T: TryFrom<OwnedValue>,
        T::Error: std::fmt::Display,
    {
        let v: OwnedValue = self.call(dest, path, "org.freedesktop.DBus.Properties", "Get", &(iface, name))?;
        T::try_from(v).map_err(e)
    }

    /// Application names for `--private`, with each application's pid.
    pub fn app_names(&mut self) -> Vec<(u32, String)> {
        let mut out = Vec::new();
        for app in self.apps().unwrap_or_default() {
            if let (Some(pid), Some(name)) = (
                self.pid(&app.bus),
                self.prop::<String>(&app.bus, &app.path, ACCESSIBLE, "Name").ok(),
            ) {
                out.push((pid, name));
            }
        }
        out
    }
}

impl Source for DbusSource {
    fn window_relative(&self) -> bool {
        self.coordinates == COORD_WINDOW
    }

    fn apps(&mut self) -> Result<Vec<ObjRef>, String> {
        let kids: Vec<(String, OwnedObjectPath)> = self.call(REGISTRY, ROOT, ACCESSIBLE, "GetChildren", &())?;
        Ok(kids
            .into_iter()
            .map(|(bus, path)| ObjRef {
                bus,
                path: path.as_str().to_string(),
            })
            .collect())
    }

    fn pid(&mut self, bus: &str) -> Option<u32> {
        self.call(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
            "GetConnectionUnixProcessID",
            &(bus,),
        )
        .ok()
    }

    fn info(&mut self, o: &ObjRef) -> Result<NodeInfo, String> {
        let (b, p) = (o.bus.as_str(), o.path.as_str());
        let interfaces: Vec<String> = self.call(b, p, ACCESSIBLE, "GetInterfaces", &())?;
        let extents = if interfaces.iter().any(|i| i == COMPONENT) {
            self.call::<_, (i32, i32, i32, i32)>(b, p, COMPONENT, "GetExtents", &(self.coordinates,))
                .ok()
                .map(|(x, y, w, h)| [x, y, w, h])
        } else {
            None
        };
        Ok(NodeInfo {
            role: self.call(b, p, ACCESSIBLE, "GetRole", &())?,
            role_name: self.call(b, p, ACCESSIBLE, "GetRoleName", &())?,
            name: self.prop(b, p, ACCESSIBLE, "Name").unwrap_or_default(),
            description: self.prop(b, p, ACCESSIBLE, "Description").unwrap_or_default(),
            states: self.call(b, p, ACCESSIBLE, "GetState", &())?,
            interfaces,
            extents,
        })
    }

    fn children(&mut self, o: &ObjRef) -> Result<Vec<ObjRef>, String> {
        let kids: Vec<(String, OwnedObjectPath)> = self.call(&o.bus, &o.path, ACCESSIBLE, "GetChildren", &())?;
        Ok(kids
            .into_iter()
            .map(|(bus, path)| ObjRef {
                bus,
                path: path.as_str().to_string(),
            })
            .collect())
    }

    fn text(&mut self, o: &ObjRef, max: i32) -> Option<String> {
        self.call(&o.bus, &o.path, TEXT, "GetText", &(0i32, max)).ok()
    }

    fn do_action(&mut self, o: &ObjRef, preferred: &[&str]) -> Result<(), String> {
        // The count and one name at a time, never GetActions: Ubuntu 22.04's
        // at-spi2-atk aborts the application on it (press_action_index).
        let count: i32 = self
            .prop(&o.bus, &o.path, ACTION, "NActions")
            .map_err(|err| format!("cannot read press actions for this element: {err}"))?;
        if count <= 0 {
            return Err("bad_command: the element has no action".into());
        }
        // GetName(i) is the untranslated name `preferred` holds (#1142);
        // GetLocalizedName(i), in the desktop's language, only when it fails.
        let untranslated = |i: i32| -> Option<String> { self.call(&o.bus, &o.path, ACTION, "GetName", &(i,)).ok() };
        let localized =
            |i: i32| -> Option<String> { self.call(&o.bus, &o.path, ACTION, "GetLocalizedName", &(i,)).ok() };
        // Only a known press-like action: the first action of an unknown
        // element could do anything (delete, expand, open a menu).
        let index = press_action_index(count as usize, untranslated, localized, preferred)
            .ok_or("bad_command: the element has no press action (click, press, activate, toggle, jump, open or doDefault on a control)")?;
        let ok: bool = self.call(&o.bus, &o.path, ACTION, "DoAction", &(index,))?;
        if ok {
            Ok(())
        } else {
            Err("bad_command: the action was refused".into())
        }
    }

    fn grab_focus(&mut self, o: &ObjRef) -> Result<(), String> {
        let ok: bool = self.call(&o.bus, &o.path, COMPONENT, "GrabFocus", &())?;
        if ok {
            Ok(())
        } else {
            Err("bad_command: focus was refused".into())
        }
    }

    fn insert_text(&mut self, o: &ObjRef, text: &str) -> Result<(), String> {
        let caret: i32 = self.prop(&o.bus, &o.path, TEXT, "CaretOffset").unwrap_or(-1);
        let count = || self.prop::<i32>(&o.bus, &o.path, TEXT, "CharacterCount");
        let before = count().map_err(|_| crate::ax::INSERT_UNAVAILABLE)?;
        let position = if caret >= 0 { caret } else { before };
        if before < 0 || position > before {
            return Err(crate::ax::INSERT_UNAVAILABLE.into());
        }
        let length = insert_length(text, || self.prop(&o.bus, ROOT, APPLICATION, "ToolkitName"))?;
        // A lost reply can follow a successful edit. Never suggest retrying it.
        let result = self
            .conn
            .call_method(
                Some(o.bus.as_str()),
                o.path.as_str(),
                Some(EDITABLE),
                "InsertText",
                &(position, text, length),
            )
            .and_then(|reply| reply.body().deserialize::<bool>());
        const UNCONFIRMED: &str = "at-spi: could not confirm insertion. Check the field before trying again.";
        match result {
            // Firefox can acknowledge InsertText without changing the field.
            // Check growth as well as the slice so existing text cannot pass.
            Ok(true) => {
                let confirmed = || -> Result<bool, String> {
                    let after = count()?;
                    if after <= before || (after - before) as usize > text.len() {
                        return Ok(false);
                    }
                    // Never read back a field that has become a password.
                    let role: u32 = self.call(&o.bus, &o.path, ACCESSIBLE, "GetRole", &())?;
                    let name: String = self.call(&o.bus, &o.path, ACCESSIBLE, "GetRoleName", &())?;
                    if role == crate::atspi::ROLE_PASSWORD_TEXT || crate::atspi::role(&name).1 {
                        return Ok(false);
                    }
                    let end = position + (after - before);
                    let inserted: String = self.call(&o.bus, &o.path, TEXT, "GetText", &(position, end))?;
                    Ok(inserted == text)
                };
                if confirmed() == Ok(true) {
                    Ok(())
                } else {
                    Err(UNCONFIRMED.into())
                }
            }
            Ok(false) => Err(crate::ax::INSERT_UNAVAILABLE.into()),
            Err(zbus::Error::MethodError(name, _, _))
                if matches!(
                    name.as_str(),
                    "org.freedesktop.DBus.Error.UnknownMethod"
                        | "org.freedesktop.DBus.Error.UnknownInterface"
                        | "org.freedesktop.DBus.Error.NotSupported"
                ) =>
            {
                Err(crate::ax::INSERT_UNAVAILABLE.into())
            }
            Err(_) => Err(UNCONFIRMED.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Default)]
    struct Field(std::sync::Arc<std::sync::Mutex<String>>);

    struct Text(Field);

    #[zbus::interface(name = "org.a11y.atspi.Text")]
    impl Text {
        #[zbus(property)]
        fn character_count(&self) -> i32 {
            self.0.0.lock().unwrap().len() as i32
        }

        fn get_text(&self, start: i32, end: i32) -> String {
            self.0.0.lock().unwrap()[start as usize..end as usize].to_owned()
        }
    }

    struct Accessible;

    #[zbus::interface(name = "org.a11y.atspi.Accessible")]
    impl Accessible {
        fn get_role(&self) -> u32 {
            60
        }
        fn get_role_name(&self) -> &str {
            "text"
        }
    }

    #[zbus::interface(name = "org.a11y.atspi.EditableText")]
    impl Field {
        async fn insert_text(&self, _position: i32, text: &str, _length: i32) -> zbus::fdo::Result<bool> {
            match text {
                "supported" => {
                    self.0.lock().unwrap().push_str(text);
                    Ok(true)
                }
                "silent" => {
                    self.0.lock().unwrap().push_str(text);
                    std::future::pending().await
                }
                "noop" => Ok(true),
                "refused" => Ok(false),
                "unsupported" => Err(zbus::fdo::Error::UnknownMethod("InsertText".into())),
                _ => Err(zbus::fdo::Error::Failed("unknown outcome".into())),
            }
        }
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn a_silent_insert_is_unconfirmed_and_never_repeated() {
        let bus = crate::test_bus::TestBus::start();
        let app = bus.connect();
        let widget = Field::default();
        app.object_server().at("/field", widget.clone()).unwrap();
        app.object_server().at("/field", Text(widget.clone())).unwrap();
        let field = ObjRef {
            bus: app.unique_name().unwrap().to_string(),
            path: "/field".into(),
        };
        let conn = crate::bus::connect(bus.connection(), CALL_TIMEOUT).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(DbusSource::fixture(conn).insert_text(&field, "silent"));
        });
        let result = rx.recv_timeout(Duration::from_secs(6)).expect("InsertText stalled");
        assert!(result.unwrap_err().contains("could not confirm"));
        assert_eq!(*widget.0.lock().unwrap(), "silent");
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn only_definite_insert_refusals_allow_recovery() {
        let bus = crate::test_bus::TestBus::start();
        let app = bus.connect();
        let widget = Field::default();
        app.object_server().at("/field", widget.clone()).unwrap();
        app.object_server().at("/field", Text(widget)).unwrap();
        app.object_server().at("/field", Accessible).unwrap();
        let field = ObjRef {
            bus: app.unique_name().unwrap().to_string(),
            path: "/field".into(),
        };
        let mut src = DbusSource::fixture(bus.connect());
        assert_eq!(src.insert_text(&field, "supported"), Ok(()));
        assert!(
            src.insert_text(&field, "noop")
                .unwrap_err()
                .contains("could not confirm")
        );
        for text in ["refused", "unsupported"] {
            let error = src.insert_text(&field, text).unwrap_err();
            assert!(error.starts_with("atspi_insert_unavailable:"), "{error}");
        }
        assert!(
            !src.insert_text(&field, "uncertain")
                .unwrap_err()
                .starts_with("atspi_insert_unavailable:")
        );
    }

    #[test]
    fn insert_length_uses_bytes_except_for_qt_utf16_units() {
        let length = |name: &str, text| insert_length(text, || Ok(name.to_owned()));
        // GTK and toolkits following the AT-SPI spec count UTF-8 bytes.
        assert_eq!(length("gtk", "Ada"), Ok(3));
        assert_eq!(length("gtk", "café"), Ok(5));
        assert_eq!(length("gtk", " 李明🙂"), Ok(11));
        // Qt's bridge counts UTF-16 code units (QString length).
        assert_eq!(length("Qt", "Ada"), Ok(3));
        assert_eq!(length("Qt", "café"), Ok(4));
        assert_eq!(length("Qt", " 李明🙂"), Ok(5));
        assert_eq!(length(" qt ", "🙂"), Ok(2));
    }

    #[test]
    fn unknown_toolkit_only_allows_unambiguous_lengths() {
        assert_eq!(insert_length("Ada", || panic!("ASCII queried ToolkitName")), Ok(3));
        for text in ["café", " 李明🙂"] {
            let failed = || Err("at-spi: no ToolkitName".to_owned());
            assert_eq!(
                insert_length(text, failed),
                Err("bad_command: unknown toolkit for non-ASCII text (at-spi: no ToolkitName)".into())
            );
            for name in ["", " ", "unknown", "Unknown"] {
                assert!(insert_length(text, || Ok(name.to_owned())).is_err());
            }
        }
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn an_unresponsive_launcher_cannot_block_discovery() {
        let bus = crate::test_bus::TestBus::start();
        // Hold the name without serving requests. Neither the best-effort
        // IsEnabled change nor GetAddress will receive a reply.
        let launcher = bus.connect();
        launcher.request_name("org.a11y.Bus").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let client = bus.connection();
        std::thread::spawn(move || {
            let result = DbusSource::connect_on(client).map(|_| ());
            let _ = tx.send(result);
        });
        let err = rx
            .recv_timeout(CALL_TIMEOUT * 3)
            .expect("discovery stalled")
            .unwrap_err();
        assert!(err.contains("timed out"), "{err}");
    }
}

impl DbusSource {
    /// Like SecureFieldMask, inspect roles and geometry without requesting
    /// names, descriptions, values or text. Bind the walk to one active
    /// top-level object (upstream #2868) and one bus owner.
    pub(crate) fn password_fields(
        &mut self,
        pid: u32,
        window: [f64; 4],
        client: [f64; 4],
        siblings: &[[f64; 4]],
    ) -> Result<(String, bool, Vec<[f64; 4]>), &'static str> {
        use crate::atspi::{ROLE_PASSWORD_TEXT, has_state, state};
        use crate::guard::UNKNOWN;
        let deadline = std::time::Instant::now() + Duration::from_millis(300);
        let check = || {
            if std::time::Instant::now() >= deadline || freefall_client_core::session::input_interrupted() {
                return Err(UNKNOWN);
            }
            Ok(())
        };
        check()?;
        let mut budget = 1500;
        let mut active = None;
        let mut others = Vec::new();
        let states = |s: &Self, o: &ObjRef| -> Result<Vec<u32>, &'static str> {
            check()?;
            let v: Vec<u32> = s
                .call(&o.bus, &o.path, ACCESSIBLE, "GetState", &())
                .map_err(|_| UNKNOWN)?;
            if v.is_empty() {
                return Err(UNKNOWN);
            }
            Ok(v)
        };
        for app in self.apps().map_err(|_| UNKNOWN)? {
            check()?;
            if self.pid(&app.bus) != Some(pid) {
                continue;
            }
            check()?;
            for top in self.children(&app).map_err(|_| UNKNOWN)? {
                if top.bus != app.bus || budget == 0 {
                    return Err(UNKNOWN);
                }
                budget -= 1;
                let flags = states(self, &top)?;
                if has_state(&flags, 1) {
                    if active.replace(top).is_some() {
                        return Err(UNKNOWN);
                    }
                } else if has_state(&flags, state::SHOWING) {
                    others.push(top);
                }
            }
        }
        let root = active.ok_or(UNKNOWN)?;
        check()?;
        // On Qt Wayland SCREEN can be window-relative. Require an
        // unambiguous sole window, matching KWin client size (without
        // decorations) and agreement with WINDOW on both root and fields.
        let extents = |source: &Self, o: &ObjRef, coord| -> Result<[f64; 4], &'static str> {
            check()?;
            let (x, y, w, h): (i32, i32, i32, i32) = source
                .call(&o.bus, &o.path, COMPONENT, "GetExtents", &(coord,))
                .map_err(|_| UNKNOWN)?;
            Ok([x, y, w, h].map(f64::from))
        };
        let rect = extents(self, &root, COORD_SCREEN)?;
        let local = rect != window;
        if local
            && (!siblings.is_empty()
                || !others.is_empty()
                || rect != [0., 0., client[2], client[3]]
                || extents(self, &root, COORD_WINDOW)? != rect)
        {
            return Err(UNKNOWN);
        }
        let mut stack = vec![(root.clone(), if local { client } else { rect }, true)];
        let mut remaining = siblings.to_vec();
        for other in others {
            check()?;
            if other.bus != root.bus {
                return Err(UNKNOWN);
            }
            let bounds = extents(self, &other, COORD_SCREEN)?;
            let i = remaining.iter().position(|r| *r == bounds).ok_or(UNKNOWN)?;
            remaining.swap_remove(i);
            stack.push((other, bounds, false));
        }
        let role_of = |source: &Self, o: &ObjRef| -> Result<(u32, String), &'static str> {
            check()?;
            let role: u32 = source
                .call(&o.bus, &o.path, ACCESSIBLE, "GetRole", &())
                .map_err(|_| UNKNOWN)?;
            check()?;
            let name: String = source
                .call(&o.bus, &o.path, ACCESSIBLE, "GetRoleName", &())
                .map_err(|_| UNKNOWN)?;
            if role == 0 || matches!(name.as_str(), "" | "unknown" | "invalid") {
                return Err(UNKNOWN);
            }
            Ok((role, name))
        };
        let mut focus = None;
        // An unrepresented sibling is opaque to AT-SPI. Cover its whole frame.
        let mut masks = remaining;
        while let Some((o, bounds, primary)) = stack.pop() {
            if o.bus != root.bus || budget == 0 {
                return Err(UNKNOWN);
            }
            budget -= 1;
            let flags = states(self, &o)?;
            let focused = has_state(&flags, state::FOCUSED);
            if o != root && !has_state(&flags, state::SHOWING) {
                if focused {
                    return Err(UNKNOWN);
                }
                continue;
            }
            let (role, name) = role_of(self, &o)?;
            let secure = role == ROLE_PASSWORD_TEXT || name == "password text";
            if focused
                && (!primary
                    || o == root
                    || matches!(name.as_str(), "document web" | "document frame" | "web area")
                    || focus.replace((o.clone(), role, name, secure)).is_some())
            {
                return Err(UNKNOWN);
            }
            if secure {
                const BOUNDS: &str = "Screen paused: a password field is focused";
                check()?;
                let rect = extents(self, &o, COORD_SCREEN).map_err(|_| BOUNDS)?;
                let [mut x, mut y, w, h] = rect;
                let [left, top, width, height] = bounds;
                if local {
                    if extents(self, &o, COORD_WINDOW).map_err(|_| BOUNDS)? != rect {
                        return Err(BOUNDS);
                    }
                    x += left;
                    y += top;
                }
                if w <= 0. || h <= 0. || x < left || y < top || x + w > left + width || y + h > top + height {
                    return Err(BOUNDS);
                }
                // Client origins can be fractional on KWin. Round the
                // client size independently and cover both possible edges.
                masks.push(if local {
                    [x - 1., y - 1., w + 2., h + 2.]
                } else {
                    [x, y, w, h]
                });
                continue;
            }
            check()?;
            let children = self.children(&o).map_err(|_| UNKNOWN)?;
            if children.len() + stack.len() > budget {
                return Err(UNKNOWN);
            }
            stack.extend(children.into_iter().map(|child| (child, bounds, primary)));
        }
        let (field, role, name, secure) = focus.ok_or(UNKNOWN)?;
        // Focus can move between controls without a KWin activation.
        if !has_state(&states(self, &root)?, 1) || role_of(self, &field)? != (role, name) {
            return Err(UNKNOWN);
        }
        let flags = states(self, &field)?;
        if !has_state(&flags, state::SHOWING) || !has_state(&flags, state::FOCUSED) {
            return Err(UNKNOWN);
        }
        check()?;
        if self.pid(&root.bus) != Some(pid) {
            return Err(UNKNOWN);
        }
        check()?;
        Ok((format!("{}:{}:{}", field.bus, root.path, field.path), secure, masks))
    }
}

#[cfg(test)]
mod privacy_tests {
    use super::*;

    // A password node without any text, name or value interfaces. The
    // geometry probe must work without asking the application for content.
    struct Node {
        owner: String,
        child: Option<&'static str>,
        state: u32,
        role: u32,
    }
    #[zbus::interface(name = "org.a11y.atspi.Accessible")]
    impl Node {
        fn get_children(&self) -> Vec<(String, OwnedObjectPath)> {
            if self.child == Some("/both") {
                return ["/top", "/other"]
                    .into_iter()
                    .map(|path| (self.owner.clone(), OwnedObjectPath::try_from(path).unwrap()))
                    .collect();
            }
            if self.child == Some("/slow") {
                return vec![(self.owner.clone(), OwnedObjectPath::try_from("/slow").unwrap()); 18];
            }
            self.child
                .iter()
                .map(|p| (self.owner.clone(), OwnedObjectPath::try_from(*p).unwrap()))
                .collect()
        }
        fn get_state(&mut self) -> Vec<u32> {
            if self.state == 98 {
                self.state = 0;
                return vec![
                    (1 << crate::atspi::state::FOCUSED) | (1 << crate::atspi::state::SHOWING),
                    0,
                ];
            }
            if self.state == 99 {
                std::thread::sleep(Duration::from_millis(45));
                return vec![0, 0];
            }
            vec![self.state, 0]
        }
        fn get_role(&self) -> u32 {
            self.role
        }
        fn get_role_name(&self) -> &str {
            if self.role == 40 { "password text" } else { "frame" }
        }
    }
    struct BoxAt(i32, i32, i32, i32);
    #[zbus::interface(name = "org.a11y.atspi.Component")]
    impl BoxAt {
        fn get_extents(&self, coord: u32) -> (i32, i32, i32, i32) {
            assert!(matches!(coord, COORD_SCREEN | COORD_WINDOW));
            (self.0, self.1, self.2, self.3)
        }
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn qt_wayland_uses_the_single_decorated_windows_client_origin() {
        use crate::atspi::state;
        let bus = crate::test_bus::TestBus::start();
        let service = bus.connect();
        service.request_name(REGISTRY).unwrap();
        let node = |child, state, role| Node {
            owner: service.unique_name().unwrap().to_string(),
            child,
            state,
            role,
        };
        let server = service.object_server();
        server.at(ROOT, node(Some("/app"), 0, 1)).unwrap();
        server.at("/app", node(Some("/top"), 0, 1)).unwrap();
        server.at("/top", node(Some("/field"), 2, 20)).unwrap();
        server.at("/top", BoxAt(0, 0, 490, 260)).unwrap();
        server
            .at("/field", node(None, (1 << state::SHOWING) | (1 << state::FOCUSED), 40))
            .unwrap();
        server.at("/field", BoxAt(11, 227, 468, 22)).unwrap();
        let mut source = DbusSource {
            conn: bus.connect(),
            coordinates: COORD_WINDOW,
        };
        let pid = std::process::id();
        let frame = [765., 110., 492., 289.];
        let client = [766., 138., 490., 260.];
        let (_, secure, masks) = source.password_fields(pid, frame, client, &[]).unwrap();
        assert!(secure);
        assert_eq!(masks, [[776., 364., 470., 24.]]);
        assert!(source.password_fields(pid, frame, frame, &[]).is_err());
        assert!(source.password_fields(pid, frame, client, &[frame]).is_err());
        server.remove::<Node, _>("/field").unwrap();
        server.at("/field", node(None, 98, 40)).unwrap();
        assert!(
            source.password_fields(pid, frame, client, &[]).is_err(),
            "focus moved during traversal"
        );
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn masks_only_with_a_live_owner_and_verified_screen_coordinates() {
        use crate::atspi::state;
        let bus = crate::test_bus::TestBus::start();
        let service = bus.connect();
        service.request_name(REGISTRY).unwrap();
        let node = |child, state, role| Node {
            owner: service.unique_name().unwrap().to_string(),
            child,
            state,
            role,
        };
        let server = service.object_server();
        server.at(ROOT, node(Some("/app"), 0, 1)).unwrap();
        server.at("/app", node(Some("/top"), 0, 1)).unwrap();
        server.at("/top", node(Some("/field"), 2, 23)).unwrap();
        server.at("/top", BoxAt(10, 20, 80, 60)).unwrap();
        server
            .at("/field", node(None, (1 << state::FOCUSED) | (1 << state::SHOWING), 40))
            .unwrap();
        let mut source = DbusSource {
            conn: bus.connect(),
            coordinates: COORD_WINDOW,
        };
        let pid = std::process::id();
        let window = [10., 20., 80., 60.];
        assert!(source.password_fields(pid, window, window, &[]).is_err());
        server.at("/field", BoxAt(12, 25, 50, 10)).unwrap();
        let (_, secure, rects) = source.password_fields(pid, window, window, &[]).unwrap();
        assert!(secure);
        let other = [100., 20., 40., 20.];
        assert!(
            source
                .password_fields(pid, window, window, &[other])
                .unwrap()
                .2
                .contains(&other)
        );
        assert_eq!(rects, [[12., 25., 50., 10.]]);
        assert!(
            source
                .password_fields(pid, [0., 0., 80., 60.], [0., 0., 80., 60.], &[])
                .is_err()
        );
        server.remove::<Node, _>("/app").unwrap();
        server.at("/app", node(Some("/both"), 0, 1)).unwrap();
        server
            .at("/other", node(Some("/second"), 1 << state::SHOWING, 23))
            .unwrap();
        server.at("/other", BoxAt(100, 20, 40, 20)).unwrap();
        server.at("/second", node(None, 1 << state::SHOWING, 40)).unwrap();
        server.at("/second", BoxAt(101, 21, 10, 10)).unwrap();
        let (_, _, masks) = source.password_fields(pid, window, window, &[other]).unwrap();
        assert!(masks.contains(&[101., 21., 10., 10.]));
        assert!(masks.contains(&rects[0]));
        assert!(source.password_fields(pid, window, window, &[]).is_err());
        server.remove::<Node, _>("/field").unwrap();
        assert!(source.password_fields(pid, window, window, &[]).is_err());
        server.remove::<Node, _>("/app").unwrap();
        server.at("/app", node(Some("/slow"), 0, 1)).unwrap();
        server.at("/slow", node(None, 99, 23)).unwrap();
        let start = std::time::Instant::now();
        assert!(source.password_fields(pid, window, window, &[]).is_err());
        assert!(
            start.elapsed() < Duration::from_millis(650),
            "slow top levels exhausted the stop budget"
        );
    }
}
