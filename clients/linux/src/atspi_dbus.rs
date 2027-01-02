//! The AT-SPI bus over zbus (Linux only): the registry's applications, the
//! pid behind each connection, and per-object Accessible, Component, Text,
//! Action and EditableText calls. The walk rules live in `atspi`.
//!
//! Never run on real Linux by its author: cross-checked from macOS; the Xvfb
//! end-to-end test exercises it against at-spi2-core and a GTK app.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use freefall_client_core::backend::RangeEdit;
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

fn same_value(a: f64, b: f64, min: f64, step: Option<f64>) -> bool {
    let tolerance = 4. * f64::EPSILON * a.abs().max(b.abs()).max(min.abs()).max((b - min).abs());
    a.is_finite() && b.is_finite() && (a - b).abs() <= step.map_or(tolerance, |s| tolerance.min(s / 4.))
}

fn range_target((min, max, old, step): (f64, f64, f64, Option<f64>), edit: RangeEdit) -> Result<f64, String> {
    if !(max - min).is_finite() || min >= max || !(min..=max).contains(&old) {
        return Err("stale_target".into());
    }
    let next = match edit {
        RangeEdit::Scroll(d) => old + d as f64,
        RangeEdit::Position(0.) => min,
        RangeEdit::Position(1.) => max,
        RangeEdit::Position(f) => {
            let offset = (max - min) * f;
            min + step.map_or(offset, |s| (offset / s).round() * s)
        }
    }
    .clamp(min, max);
    if !next.is_finite() || same_value(old, next, min, step) {
        return Err("bad_command: no range change".into());
    }
    Ok(next)
}

#[derive(Clone)]
pub struct DbusSource {
    conn: Connection,
    // Per target connection, so a tree read never registers the same event twice.
    chromium: HashMap<String, bool>,
    coordinates: u32,
    read_deadline: Option<Instant>,
}

// A toolkit may reply before it publishes the edit. Poll only its result.
fn verify_readback(mut read: impl FnMut(Instant) -> Result<bool, String>, cancel: impl Fn() -> bool) -> bool {
    let deadline = std::time::Instant::now() + Duration::from_millis(250);
    while !cancel() && std::time::Instant::now() < deadline {
        match read(deadline) {
            Ok(true) => return !cancel() && Instant::now() < deadline,
            Ok(false) => {
                std::thread::sleep(Duration::from_millis(20).min(deadline.saturating_duration_since(Instant::now())))
            }
            Err(_) => return false,
        }
    }
    false
}

// Keep in sync with PROMPT_VALUE_CHARS and whitespace folding in elements.py.
fn fully_shown(value: &str) -> bool {
    !value.is_empty()
        && value.chars().count() <= 60
        && value.split_whitespace().collect::<Vec<_>>().join(" ") == value
        && value
            .chars()
            .all(|c| matches!(c, '\\' | '\'' | '"') || c.escape_debug().count() == 1)
}

fn check_stop() -> Result<(), String> {
    if freefall_client_core::session::input_interrupted() {
        return Err("stale_target".into());
    }
    Ok(())
}

struct MaskNode {
    flags: Vec<u32>,
    role: u32,
    name: String,
    secure: bool,
    children: Vec<ObjRef>,
}

impl DbusSource {
    // All reads that verify one write share the same remaining time.
    pub(crate) fn reader(&self, deadline: Instant) -> Self {
        Self {
            read_deadline: Some(deadline),
            ..self.clone()
        }
    }

    fn check_editable(&self, o: &ObjRef) -> Result<(), String> {
        use crate::atspi::{has_state, state};
        let (b, p) = (&o.bus, &o.path);
        let flags: Vec<u32> = self.call(b, p, ACCESSIBLE, "GetState", &())?;
        let role: u32 = self.call(b, p, ACCESSIBLE, "GetRole", &())?;
        let name: String = self.call(b, p, ACCESSIBLE, "GetRoleName", &())?;
        if role == 0
            || role == crate::atspi::ROLE_PASSWORD_TEXT
            || crate::atspi::role(&name) != ("field", false)
            || ![state::EDITABLE, state::ENABLED, state::SHOWING]
                .into_iter()
                .all(|bit| has_state(&flags, bit))
        {
            return Err("stale_target".into());
        }
        Ok(())
    }

    fn matches_value(&self, o: &ObjRef, expected: &str) -> Result<bool, String> {
        self.check_editable(o)?;
        let n = self.prop::<i32>(&o.bus, &o.path, TEXT, "CharacterCount")?;
        if n < 0 || (n as usize != expected.chars().count() && n as usize != expected.encode_utf16().count()) {
            return Ok(false);
        }
        Ok(self.call::<_, String>(&o.bus, &o.path, TEXT, "GetText", &(0i32, n))? == expected)
    }

    #[cfg(test)]
    pub(crate) fn fixture(conn: Connection) -> Self {
        Self {
            conn,
            chromium: HashMap::new(),
            read_deadline: None,
            coordinates: COORD_SCREEN,
        }
    }

    /// Connect to the accessibility bus (its address comes from the session
    /// bus), turning toolkit accessibility on for apps that wait for it.
    /// Called only for Private mode (an element table of the bound target);
    /// full-screen sessions use the separate connection without enabling AT-SPI.
    pub fn connect() -> Result<DbusSource, String> {
        Self::connect_on(Builder::session().map_err(e)?)
    }

    fn connect_on(bus: Builder<'_>) -> Result<DbusSource, String> {
        Self::open(bus, true, CALL_TIMEOUT)
    }

    pub(crate) fn without_enabling() -> Result<Self, String> {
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
        Ok(DbusSource {
            conn,
            coordinates,
            chromium: HashMap::new(),
            read_deadline: None,
        })
    }

    fn call<B, R>(&self, dest: &str, path: &str, iface: &str, method: &str, body: &B) -> Result<R, String>
    where
        B: Serialize + DynamicType,
        R: DeserializeOwned + Type,
    {
        let reply = if let Some(deadline) = self.read_deadline {
            check_stop()?;
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .ok_or("readback expired")?;
            crate::bus::with_timeout(
                remaining,
                self.conn
                    .inner()
                    .call_method(Some(dest), path, Some(iface), method, body),
            )
        } else {
            self.conn.call_method(Some(dest), path, Some(iface), method, body)
        };
        reply.map_err(e)?.body().deserialize::<R>().map_err(e)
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

    fn focus_requires_active_window(&mut self, app: &ObjRef) -> bool {
        if let Some(&chromium) = self.chromium.get(&app.bus) {
            return chromium;
        }
        let Ok(toolkit) = self.prop::<String>(&app.bus, &app.path, APPLICATION, "ToolkitName") else {
            return false;
        };
        let chromium = toolkit.eq_ignore_ascii_case("Chromium");
        if chromium {
            // Chromium can leave ACTIVE unset until an accessibility client
            // registers interest. Request no properties and only this app.
            // The registry removes the subscription on disconnect.
            let _ = self.call::<_, ()>(
                REGISTRY,
                "/org/a11y/atspi/registry",
                REGISTRY,
                "RegisterEvent",
                &("object:state-changed:focused", Vec::<&str>::new(), &app.bus),
            );
        }
        self.chromium.insert(app.bus.clone(), chromium);
        chromium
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
        check_stop()?;
        let ok: bool = self
            .call(&o.bus, &o.path, ACTION, "DoAction", &(index,))
            .map_err(|_| "action_unverified: delivery")?;
        if ok {
            Ok(())
        } else {
            Err("bad_command: the action was refused".into())
        }
    }

    fn adjust(&mut self, o: &ObjRef, edit: freefall_client_core::backend::RangeEdit) -> Result<(), String> {
        use crate::atspi::{has_state, state};

        const VALUE: &str = "org.a11y.atspi.Value";
        let info = self.info(o)?;
        if !matches!(info.role_name.as_str(), "slider" | "scroll bar")
            || info.secure()
            || !info.has("Value")
            || !has_state(&info.states, state::ENABLED)
            || !has_state(&info.states, state::SHOWING)
        {
            return Err("bad_command: requires an enabled scrollbar or slider".into());
        }
        let get = |this: &Self, name: &str| this.prop::<f64>(&o.bus, &o.path, VALUE, name);
        let read = |this: &Self| -> Result<_, String> {
            Ok((
                get(this, "MinimumValue")?,
                get(this, "MaximumValue")?,
                get(this, "CurrentValue")?,
                get(this, "MinimumIncrement")
                    .ok()
                    .filter(|step| step.is_finite() && *step > 0.),
            ))
        };
        let range = read(self)?;
        let next = range_target(range, edit)?;
        if self.info(o)? != info || read(self)? != range {
            return Err("stale_target".into());
        }
        check_stop()?;
        self.call::<_, ()>(
            &o.bus,
            &o.path,
            "org.freedesktop.DBus.Properties",
            "Set",
            &(VALUE, "CurrentValue", Value::from(next)),
        )
        .map_err(|_| "action_unverified: delivery")?;
        if !get(self, "CurrentValue").is_ok_and(|actual| same_value(actual, next, range.0, range.3)) {
            return Err("action_unverified: readback".into());
        }
        Ok(())
    }

    fn grab_focus(&mut self, o: &ObjRef) -> Result<(), String> {
        check_stop()?;
        let ok: bool = self.call(&o.bus, &o.path, COMPONENT, "GrabFocus", &())?;
        if ok {
            Ok(())
        } else {
            Err("bad_command: focus was refused".into())
        }
    }

    fn edit_field(
        &mut self,
        o: &ObjRef,
        value: &str,
        edit: freefall_client_core::backend::FieldEdit<'_>,
    ) -> Result<(), String> {
        use crate::ax::INSERT_UNAVAILABLE;
        use freefall_client_core::backend::FieldEdit;
        const SELECTION: &str = "selection_unverified";
        const WRITE: &str = "action_unverified: could not confirm replacement";
        if let FieldEdit::Answer(text) = edit {
            return self.insert_checked(o, Some(value), text, true, || Ok(()));
        }
        if matches!(edit, FieldEdit::Destination) {
            if value.encode_utf16().count() >= crate::atspi::MAX_TEXT as usize
                || self.matches_value(o, value) != Ok(true)
                || self.call::<_, i32>(&o.bus, &o.path, TEXT, "GetNSelections", &()) != Ok(0)
            {
                return Err(INSERT_UNAVAILABLE.into());
            }
            return Ok(());
        }
        if !fully_shown(value) {
            return Err(INSERT_UNAVAILABLE.into());
        }
        let (b, p) = (o.bus.as_str(), o.path.as_str());
        let count = || self.prop::<i32>(b, p, TEXT, "CharacterCount");
        // A table value can be a prefix. Never select more than was shown.
        let length = count().map_err(|_| INSERT_UNAVAILABLE)?;
        if !(1..=crate::atspi::MAX_TEXT).contains(&length) {
            return Err(INSERT_UNAVAILABLE.into());
        }
        if self.matches_value(o, value) != Ok(true) {
            return Err("stale_target".into());
        }
        if matches!(edit, FieldEdit::Bind) {
            return Ok(());
        }
        // SetSelection and AddSelection can take PRIMARY from the foreground
        // app. Select the verified whole value in the client only. A partial
        // or ambiguous native selection still rules out replacement.
        match self.call::<_, i32>(b, p, TEXT, "GetNSelections", &()) {
            Ok(0) => {}
            Ok(1) if self.call::<_, (i32, i32)>(b, p, TEXT, "GetSelection", &(0i32,)) == Ok((0, length)) => {}
            _ => return Err(SELECTION.into()),
        }
        check_stop()?;
        if self.matches_value(o, value) != Ok(true) {
            return Err("stale_target".into());
        }
        if let FieldEdit::Replace(text) = edit {
            if freefall_client_core::session::input_interrupted() {
                return Err("stale_target".into());
            }
            // Never delete and then insert. A lost reply may follow a successful write.
            if self.call::<_, bool>(b, p, EDITABLE, "SetTextContents", &(text,)) != Ok(true)
                || !verify_readback(
                    |deadline| self.reader(deadline).matches_value(o, text),
                    freefall_client_core::session::input_interrupted,
                )
            {
                return Err(WRITE.into());
            }
        }
        Ok(())
    }

    fn insert_text(&mut self, o: &ObjRef, value: &str, text: &str) -> Result<(), String> {
        self.insert_checked(o, Some(value), text, false, || Ok(()))
    }
}

impl DbusSource {
    pub(crate) fn type_text(
        &self,
        o: &ObjRef,
        text: &str,
        verify: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let interfaces: Vec<String> = self.call(&o.bus, &o.path, ACCESSIBLE, "GetInterfaces", &())?;
        if !interfaces.iter().any(|i| i == EDITABLE) {
            return Err("bad_command: field does not support Unicode typing".into());
        }
        self.insert_checked(o, None, text, true, verify)
    }

    fn insert_checked(
        &self,
        o: &ObjRef,
        value: Option<&str>,
        text: &str,
        check_caret: bool,
        verify: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let caret: i32 = self.prop(&o.bus, &o.path, TEXT, "CaretOffset").unwrap_or(-1);
        let count = || self.prop::<i32>(&o.bus, &o.path, TEXT, "CharacterCount");
        let before = count().map_err(|_| crate::ax::INSERT_UNAVAILABLE)?;
        let position = if caret >= 0 { caret } else { before };
        if !(0..crate::atspi::MAX_TEXT).contains(&before) || position > before {
            return Err(crate::ax::INSERT_UNAVAILABLE.into());
        }
        let length = insert_length(text, || self.prop(&o.bus, ROOT, APPLICATION, "ToolkitName"))?;
        // Ask the toolkit for the split in its own offset units (UTF-16
        // for Qt and scalar values for GTK). Compare the entire original
        // field before the write, then the entire result on each readback.
        self.check_editable(o)?;
        let part = |start, end| -> Result<String, String> {
            if start == end {
                return Ok(String::new());
            }
            self.call(&o.bus, &o.path, TEXT, "GetText", &(start, end))
                .map_err(|_| "stale_target".into())
        };
        let prefix = part(0, position)?;
        let suffix = part(position, before)?;
        if value.is_some_and(|v| v.strip_prefix(&prefix) != Some(suffix.as_str())) {
            return Err("stale_target".into());
        }
        let expected = format!("{prefix}{text}{suffix}");
        // A portal and focus check can take several bus round trips. The
        // application may have moved its caret or selected text meanwhile.
        verify()?;
        if check_caret
            && (caret < 0
                || self.call::<_, i32>(&o.bus, &o.path, TEXT, "GetNSelections", &()) != Ok(0)
                || self.prop::<i32>(&o.bus, &o.path, TEXT, "CaretOffset") != Ok(caret)
                || self.matches_value(o, &format!("{prefix}{suffix}")) != Ok(true))
        {
            return Err("stale_target".into());
        }
        if value.is_none() {
            let flags: Vec<u32> = self.call(&o.bus, &o.path, ACCESSIBLE, "GetState", &())?;
            if !crate::atspi::has_state(&flags, crate::atspi::state::FOCUSED) {
                return Err("off_target_window".into());
            }
        }
        check_stop()?;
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
        const UNCONFIRMED: &str = "action_unverified: could not confirm insertion";
        match result {
            // Firefox can acknowledge InsertText without changing the field.
            Ok(true) => {
                let confirmed = |deadline| self.reader(deadline).matches_value(o, &expected);
                if verify_readback(confirmed, freefall_client_core::session::input_interrupted) {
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

    #[test]
    fn fractional_drag_uses_the_increment_instead_of_integer_endpoints() {
        assert!(range_target((0., 1., 0.3, Some(0.1)), RangeEdit::Position(0.3)).is_err());
        assert!(same_value(0.3, 3. * 0.1, 0., Some(0.1)));
        assert!(!same_value(0.3, 0.4, 0., Some(0.1)));
        assert!(range_target((-0.3, 0.3, 0., Some(0.1)), RangeEdit::Position(0.5)).is_err());
        let drag = RangeEdit::Position(0.125);
        assert_eq!(range_target((0., 2., 0., Some(0.25)), drag), Ok(0.25));
        assert_eq!(range_target((0., 2., 0., None), drag), Ok(0.25));
        assert_eq!(range_target((0., 100., 0., Some(1.)), drag), Ok(13.));
    }

    #[test]
    fn replacement_requires_the_entire_visible_value() {
        assert!(fully_shown(&"é".repeat(60)));
        assert!(!fully_shown(&"a".repeat(61)));
        for value in ["", "a  b", "a\nb", "a\u{200b}b", "a "] {
            assert!(!fully_shown(value));
        }
    }

    #[test]
    fn stop_or_a_changed_target_ends_readback() {
        let reads = std::cell::Cell::new(0);
        assert!(!verify_readback(
            |_| {
                reads.set(reads.get() + 1);
                Ok(false)
            },
            || reads.get() > 0
        ));
        assert_eq!(reads.get(), 1);
        assert!(!verify_readback(
            |_| {
                reads.set(reads.get() + 1);
                Err("stale_target".into())
            },
            || false
        ));
        assert_eq!(reads.get(), 2);
        assert!(!verify_readback(
            |_| {
                std::thread::sleep(Duration::from_millis(300));
                Ok(true)
            },
            || false
        ));
    }

    #[derive(Clone, Default)]
    struct Field(
        std::sync::Arc<std::sync::Mutex<String>>,
        std::sync::Arc<std::sync::atomic::AtomicBool>,
    );

    struct Text(Field);

    #[zbus::interface(name = "org.a11y.atspi.Text")]
    impl Text {
        #[zbus(property)]
        fn character_count(&self) -> i32 {
            self.0.0.lock().unwrap().len() as i32
        }

        #[zbus(property)]
        fn caret_offset(&self) -> i32 {
            let value = self.0.0.lock().unwrap();
            if *value == "AB" { 0 } else { value.len() as i32 }
        }

        fn get_n_selections(&self) -> i32 {
            i32::from(!self.0.1.load(std::sync::atomic::Ordering::Relaxed) && !self.0.0.lock().unwrap().is_empty())
        }

        fn get_selection(&self, _index: i32) -> (i32, i32) {
            (0, 2)
        }

        async fn get_text(&self, start: i32, end: i32) -> String {
            let slice = self.0.0.lock().unwrap()[start as usize..end as usize].to_owned();
            if slice.ends_with("stalled") {
                return std::future::pending().await;
            }
            slice
        }
    }

    #[derive(Default)]
    struct Accessible(std::sync::Arc<std::sync::atomic::AtomicBool>);

    #[zbus::interface(name = "org.a11y.atspi.Accessible")]
    impl Accessible {
        fn get_interfaces(&self) -> Vec<String> {
            vec![EDITABLE.into()]
        }
        fn get_state(&self) -> Vec<u32> {
            use crate::atspi::state;
            let focused = !self.0.load(std::sync::atomic::Ordering::Relaxed);
            vec![
                (1 << state::ENABLED)
                    | (1 << state::EDITABLE)
                    | (1 << state::SHOWING)
                    | (u32::from(focused) << state::FOCUSED),
            ]
        }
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
                "supported" | "stalled" | "A" => {
                    self.0.lock().unwrap().push_str(text);
                    Ok(true)
                }
                "later" => {
                    let value = self.0.clone();
                    std::thread::spawn(move || {
                        std::thread::sleep(Duration::from_millis(60));
                        value.lock().unwrap().push_str("later");
                    });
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
    #[ignore = "run through linux/scripts/e2e.sh after the widget tests"]
    fn drive_widget_text() {
        if std::env::var("FREEFALL_LINUX_E2E").as_deref() != Ok("1") {
            return;
        }
        let mut src = DbusSource::connect().unwrap();
        for key in ["FREEFALL_FIXTURE_STATUS", "FREEFALL_QT_STATUS"] {
            let Ok(path) = std::env::var(key) else { continue };
            let status = || serde_json::from_slice::<serde_json::Value>(&std::fs::read(&path).unwrap()).unwrap();
            let pid = status()["pid"].as_u64().unwrap() as u32;
            let root = src
                .apps()
                .unwrap()
                .into_iter()
                .find(|o| src.pid(&o.bus) == Some(pid))
                .unwrap();
            let mut stack = vec![root];
            let field = loop {
                let o = stack.pop().expect("fixture entry");
                assert_eq!(src.pid(&o.bus), Some(pid));
                let info = src.info(&o).unwrap();
                if info.name == "Name" && info.has("EditableText") {
                    break o;
                }
                stack.extend(src.children(&o).unwrap());
            };
            use x11rb::protocol::xproto::{ConnectionExt as _, InputFocus};
            let (conn, _) = x11rb::connect(None).unwrap();
            let window = crate::x11::X11::connect()
                .unwrap()
                .list()
                .into_iter()
                .find(|w| w.pid == Some(pid) && w.viewable)
                .unwrap();
            conn.set_input_focus(InputFocus::PARENT, window.id, x11rb::CURRENT_TIME)
                .unwrap()
                .check()
                .unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while !crate::atspi::has_state(&src.info(&field).unwrap().states, crate::atspi::state::FOCUSED) {
                assert!(Instant::now() < deadline, "{key} did not focus");
                std::thread::sleep(Duration::from_millis(10));
            }
            let text = "café e\u{301} 李明🙂!";
            assert_eq!(status()["name"], "新月🙂");
            src.type_text(&field, text, || Ok(())).unwrap();
            // SetTextContents leaves the caret at opposite ends across toolkits.
            let actual = status()["name"].as_str().unwrap().to_owned();
            assert!(
                actual == format!("{text}新月🙂") || actual == format!("新月🙂{text}"),
                "{actual}"
            );
        }
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn drive_checks_focus_and_stop_after_preparing_the_edit() {
        let bus = crate::test_bus::TestBus::start();
        let app = bus.connect();
        let widget = Field::default();
        app.object_server().at("/field", widget.clone()).unwrap();
        app.object_server().at("/field", Text(widget.clone())).unwrap();
        let accessible = Accessible::default();
        let lost = accessible.0.clone();
        app.object_server().at("/field", accessible).unwrap();
        let field = ObjRef {
            bus: app.unique_name().unwrap().to_string(),
            path: "/field".into(),
        };
        let src = DbusSource::fixture(bus.connect());
        for error in ["off_target_window", crate::guard::INTERRUPT] {
            assert_eq!(
                src.type_text(&field, "supported", || Err(error.into())),
                Err(error.into())
            );
            assert!(widget.0.lock().unwrap().is_empty());
        }
        let moved = src.type_text(&field, "supported", || {
            lost.store(true, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        });
        assert!(widget.0.lock().unwrap().is_empty(), "typed after focus moved");
        assert_eq!(moved, Err("off_target_window".into()));
        lost.store(false, std::sync::atomic::Ordering::Relaxed);
        assert!(src.type_text(&field, "unsupported", || Ok(())).is_err());
        assert!(widget.0.lock().unwrap().is_empty());
        assert_eq!(src.type_text(&field, "supported", || Ok(())), Ok(()));
        // The app selects text without changing focus during the guard walk.
        widget.1.store(true, std::sync::atomic::Ordering::Relaxed);
        let result = src.type_text(&field, "supported", || {
            widget.1.store(false, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        });
        assert_eq!(*widget.0.lock().unwrap(), "supported");
        assert_eq!(result, Err("stale_target".into()));
        // A native selection must prevent a second write.
        assert!(src.type_text(&field, "supported", || Ok(())).is_err());
        assert_eq!(*widget.0.lock().unwrap(), "supported");
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn local_selection_requires_a_compatible_native_range() {
        use freefall_client_core::backend::FieldEdit;
        let bus = crate::test_bus::TestBus::start();
        let app = bus.connect();
        let widget = Field::default();
        app.object_server().at("/field", Text(widget.clone())).unwrap();
        app.object_server().at("/field", Accessible::default()).unwrap();
        let field = ObjRef {
            bus: app.unique_name().unwrap().to_string(),
            path: "/field".into(),
        };
        let mut src = DbusSource::fixture(bus.connect());
        // Only the first two characters are selected. No selection setters.
        *widget.0.lock().unwrap() = "ABC".into();
        for edit in [FieldEdit::SelectAll, FieldEdit::Replace("new")] {
            assert_eq!(src.edit_field(&field, "ABC", edit), Err("selection_unverified".into()));
        }
        *widget.0.lock().unwrap() = "AB".into();
        assert_eq!(src.edit_field(&field, "AB", FieldEdit::SelectAll), Ok(()));
        assert!(src.edit_field(&field, "AB", FieldEdit::Answer("x")).is_err());
        assert_eq!(
            src.edit_field(&field, "ABC", FieldEdit::Replace("new")),
            Err("stale_target".into())
        );
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn a_silent_insert_is_unconfirmed_and_never_repeated() {
        let bus = crate::test_bus::TestBus::start();
        let app = bus.connect();
        let widget = Field::default();
        app.object_server().at("/field", widget.clone()).unwrap();
        app.object_server().at("/field", Text(widget.clone())).unwrap();
        app.object_server().at("/field", Accessible::default()).unwrap();
        let field = ObjRef {
            bus: app.unique_name().unwrap().to_string(),
            path: "/field".into(),
        };
        let conn = crate::bus::connect(bus.connection(), CALL_TIMEOUT).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(DbusSource::fixture(conn).insert_text(&field, "", "silent"));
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
        app.object_server().at("/field", Text(widget.clone())).unwrap();
        app.object_server().at("/field", Accessible::default()).unwrap();
        let field = ObjRef {
            bus: app.unique_name().unwrap().to_string(),
            path: "/field".into(),
        };
        let mut src = DbusSource::fixture(bus.connect());
        // This widget always appends. A at offset zero must give AAB.
        *widget.0.lock().unwrap() = "AB".into();
        let error = src.insert_text(&field, "AB", "A").unwrap_err();
        assert!(error.starts_with("action_unverified:"));
        assert_eq!(*widget.0.lock().unwrap(), "ABA");
        widget.0.lock().unwrap().clear();
        assert_eq!(src.insert_text(&field, "", "supported"), Ok(()));
        assert_eq!(src.insert_text(&field, "supported", "later"), Ok(()));
        assert_eq!(*widget.0.lock().unwrap(), "supportedlater");
        assert!(
            src.insert_text(&field, "supportedlater", "noop")
                .unwrap_err()
                .contains("could not confirm")
        );
        for text in ["refused", "unsupported"] {
            let error = src.insert_text(&field, "supportedlater", text).unwrap_err();
            assert!(error.starts_with("atspi_insert_unavailable:"), "{error}");
        }
        assert!(
            !src.insert_text(&field, "supportedlater", "uncertain")
                .unwrap_err()
                .starts_with("atspi_insert_unavailable:")
        );
        let start = Instant::now();
        let error = src.insert_text(&field, "supportedlater", "stalled").unwrap_err();
        assert!(error.starts_with("action_unverified:"));
        assert!(start.elapsed() < Duration::from_secs(1));
        assert_eq!(*widget.0.lock().unwrap(), "supportedlaterstalled");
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

pub(crate) struct WindowInspection {
    pub field: ObjRef,
    pub identity: String,
    pub role: &'static str,
    pub secure: bool,
    pub editable: bool,
    pub masks: Vec<[f64; 4]>,
    pub hit: Option<(&'static str, [f64; 4])>,
}

impl DbusSource {
    /// Accept only an immediate child visited by the ordinary privacy walk.
    /// Never follow a reference supplied by another bus owner.
    fn child_at(&self, parent: &ObjRef, (x, y): (f64, f64)) -> Option<String> {
        let (bus, path): (String, OwnedObjectPath) = self
            .call(
                &parent.bus,
                &parent.path,
                COMPONENT,
                "GetAccessibleAtPoint",
                &(x.floor() as i32, y.floor() as i32, COORD_SCREEN),
            )
            .ok()?;
        (bus.is_empty() || bus == parent.bus).then(|| path.to_string())
    }

    #[cfg(test)]
    fn password_fields(
        &mut self,
        pid: u32,
        window: [f64; 4],
        client: [f64; 4],
        siblings: &[[f64; 4]],
    ) -> Result<WindowInspection, &'static str> {
        self.inspect_window(pid, window, client, siblings, None)
    }

    async fn mask_metadata<T: DeserializeOwned + Type>(&self, node: &ObjRef, method: &str) -> Result<T, &'static str> {
        use crate::guard::UNKNOWN;
        self.conn
            .inner()
            .call_method(
                Some(node.bus.as_str()),
                node.path.as_str(),
                Some(ACCESSIBLE),
                method,
                &(),
            )
            .await
            .map_err(|_| UNKNOWN)?
            .body()
            .deserialize()
            .map_err(|_| UNKNOWN)
    }

    async fn mask_state(&self, node: &ObjRef) -> Result<Vec<u32>, &'static str> {
        let flags: Vec<u32> = self.mask_metadata(node, "GetState").await?;
        if flags.is_empty() {
            return Err(crate::guard::UNKNOWN);
        }
        Ok(flags)
    }

    async fn mask_role(&self, node: &ObjRef) -> Result<(u32, String), &'static str> {
        let (role, name): (u32, String) = futures_lite::future::try_zip(
            self.mask_metadata(node, "GetRole"),
            self.mask_metadata(node, "GetRoleName"),
        )
        .await?;
        if role == 0 || matches!(name.as_str(), "" | "unknown" | "invalid") {
            return Err(crate::guard::UNKNOWN);
        }
        Ok((role, name))
    }

    async fn mask_node(
        &self,
        node: &ObjRef,
        root: &ObjRef,
        check: &impl Fn() -> Result<(), &'static str>,
    ) -> Result<Option<MaskNode>, &'static str> {
        use crate::atspi::{ROLE_PASSWORD_TEXT, has_state, state};
        use crate::guard::UNKNOWN;
        if node.bus != root.bus {
            return Err(UNKNOWN);
        }
        check()?;
        let (flags, role) = futures_lite::future::zip(self.mask_state(node), self.mask_role(node)).await;
        let flags = flags?;
        if node != root && !has_state(&flags, state::SHOWING) {
            if has_state(&flags, state::FOCUSED) {
                return Err(UNKNOWN);
            }
            return Ok(None);
        }
        let (role, name) = role?;
        let secure = role == ROLE_PASSWORD_TEXT || name == "password text";
        let children = if secure {
            Vec::new()
        } else {
            check()?;
            let children: Vec<(String, OwnedObjectPath)> = self.mask_metadata(node, "GetChildren").await?;
            children
                .into_iter()
                .map(|(bus, path)| ObjRef {
                    bus,
                    path: path.as_str().to_owned(),
                })
                .collect()
        };
        Ok(Some(MaskNode {
            flags,
            role,
            name,
            secure,
            children,
        }))
    }

    /// Like SecureFieldMask, inspect roles and geometry without requesting
    /// names, descriptions, values or text. Bind the walk to one active
    /// top-level object (upstream #2868) and one bus owner.
    pub(crate) fn inspect_window(
        &mut self,
        pid: u32,
        window: [f64; 4],
        client: [f64; 4],
        siblings: &[[f64; 4]],
        point: Option<(f64, f64)>,
    ) -> Result<WindowInspection, &'static str> {
        use crate::atspi::{has_state, state};
        use crate::guard::UNKNOWN;
        let deadline = std::time::Instant::now() + Duration::from_millis(300);
        let check = || {
            if std::time::Instant::now() >= deadline || freefall_client_core::session::input_interrupted() {
                return Err(UNKNOWN);
            }
            Ok(())
        };
        check()?;
        const ROLE_FRAME: u32 = 23;
        let mut budget: usize = 1500;
        let mut active = None;
        let mut others = Vec::new();
        let mut owners = Vec::new();
        let mut top_count = 0;
        let mut frame_visible = false;
        let states = |s: &Self, o: &ObjRef| -> Result<Vec<u32>, &'static str> {
            check()?;
            async_io::block_on(s.mask_state(o))
        };
        let apps = self.apps().map_err(|_| UNKNOWN)?;
        for app in &apps {
            check()?;
            if self.pid(&app.bus) != Some(pid) {
                continue;
            }
            owners.push(app.clone());
            check()?;
            // Monitor sharing uses a separate connection from the Private tree.
            // Ask Chromium for focus updates before checking the active window.
            self.focus_requires_active_window(app);
            check()?;
            for top in self.children(app).map_err(|_| UNKNOWN)? {
                if top.bus != app.bus || budget == 0 {
                    return Err(UNKNOWN);
                }
                budget -= 1;
                top_count += 1;
                let flags = states(self, &top)?;
                if has_state(&flags, state::ACTIVE) {
                    if active.replace(top).is_some() {
                        return Err(UNKNOWN);
                    }
                } else if has_state(&flags, state::SHOWING) {
                    frame_visible = has_state(&flags, state::VISIBLE);
                    others.push(top);
                }
            }
        }
        // Chromium can expose a focused entry without marking its frame
        // ACTIVE. KWin independently verifies keyboard focus before and
        // after this walk. Only accept one exact, visible frame in this case.
        let (root, chromium_owner) = if let Some(root) = active {
            (root, None)
        } else {
            let [app] = owners.as_slice() else { return Err(UNKNOWN) };
            if !siblings.is_empty()
                || top_count != 1
                || !frame_visible
                || self
                    .prop::<String>(&app.bus, &app.path, APPLICATION, "ToolkitName")
                    .as_deref()
                    != Ok("Chromium")
            {
                return Err(UNKNOWN);
            }
            (others.pop().ok_or(UNKNOWN)?, Some(app))
        };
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
            && (chromium_owner.is_some()
                || !siblings.is_empty()
                || !others.is_empty()
                || rect != [0., 0., client[2], client[3]]
                || extents(self, &root, COORD_WINDOW)? != rect)
        {
            return Err(UNKNOWN);
        }
        let mut hit = None;
        let mut hit_path = Vec::new();
        let mut stack = vec![(root.clone(), if local { client } else { rect }, true, point)];
        let mapped_rect = |source: &Self, o: &ObjRef, bounds: [f64; 4]| -> Option<[f64; 4]> {
            let rect = extents(source, o, COORD_SCREEN).ok()?;
            let [mut x, mut y, w, h] = rect;
            let [left, top, width, height] = bounds;
            if local {
                if extents(source, o, COORD_WINDOW).ok()? != rect {
                    return None;
                }
                x += left;
                y += top;
            }
            (w > 0. && h > 0. && x >= left && y >= top && x + w <= left + width && y + h <= top + height)
                .then_some([x, y, w, h])
        };
        let mut remaining = siblings.to_vec();
        for other in others {
            check()?;
            if other.bus != root.bus {
                return Err(UNKNOWN);
            }
            let bounds = extents(self, &other, COORD_SCREEN)?;
            let i = remaining.iter().position(|r| *r == bounds).ok_or(UNKNOWN)?;
            remaining.swap_remove(i);
            stack.push((other, bounds, false, None));
        }
        let role_of = |source: &Self, o: &ObjRef| {
            check()?;
            async_io::block_on(source.mask_role(o))
        };
        let mut focus = None;
        // An unrepresented sibling is opaque to AT-SPI. Cover its whole frame.
        let mut masks = remaining;
        // Keep two independent branches in flight on large trees. Each
        // branch checks visibility and password status before descending.
        while let Some(first) = stack.pop() {
            let second = stack.pop();
            budget = budget.checked_sub(1 + usize::from(second.is_some())).ok_or(UNKNOWN)?;
            type Branch = (ObjRef, [f64; 4], bool, Option<(f64, f64)>);
            let read = async |entry: Option<Branch>| {
                let Some(entry) = entry else { return Ok(None) };
                let node = self.mask_node(&entry.0, &root, &check).await?;
                Ok::<_, &'static str>(node.map(|n| (entry, n)))
            };
            let (one, two) = async_io::block_on(futures_lite::future::try_zip(read(Some(first)), read(second)))?;
            for (
                (o, bounds, primary, point),
                MaskNode {
                    flags,
                    role,
                    name,
                    secure,
                    children,
                },
            ) in [one, two].into_iter().flatten()
            {
                check()?;
                let focused = has_state(&flags, state::FOCUSED);
                if chromium_owner.is_some()
                    && o == root
                    && (role != ROLE_FRAME
                        || name != "frame"
                        || !has_state(&flags, state::SHOWING)
                        || !has_state(&flags, state::VISIBLE))
                {
                    return Err(UNKNOWN);
                }
                let kind = crate::atspi::role(&name).0;
                let rect = if secure || focused || (point.is_some() && o != root) {
                    check()?;
                    mapped_rect(self, &o, bounds)
                } else {
                    None
                };
                if focused {
                    if !primary
                        || o == root
                        || (chromium_owner.is_some() && !has_state(&flags, state::VISIBLE))
                        || rect.is_none()
                        || matches!(name.as_str(), "document web" | "document frame" | "web area")
                        || focus.is_some()
                    {
                        return Err(UNKNOWN);
                    }
                    let editable = !secure
                        && kind == "field"
                        && has_state(&flags, state::EDITABLE)
                        && has_state(&flags, state::ENABLED);
                    let identity = format!("{}:{}:{}:{role}:{kind}:{editable}:{rect:?}", o.bus, root.path, o.path);
                    focus = Some((
                        o.clone(),
                        role,
                        name.clone(),
                        flags.clone(),
                        rect,
                        identity,
                        kind,
                        secure,
                        editable,
                    ));
                }
                if secure {
                    let [x, y, w, h] = rect.ok_or("Screen paused: a password field is focused")?;
                    // Client origins can be fractional on KWin. Cover both possible edges.
                    masks.push(if local {
                        [x - 1., y - 1., w + 2., h + 2.]
                    } else {
                        [x, y, w, h]
                    });
                    continue;
                }
                if let (Some((px, py)), Some([x, y, w, h])) = (point, rect)
                    && !matches!(kind, "window" | "group" | "text" | "image")
                    && px >= x
                    && px < x + w
                    && py >= y
                    && py < y + h
                {
                    hit = Some((o.clone(), role, name, flags, kind, [x, y, w, h]));
                }
                if children.len() + stack.len() > budget {
                    return Err(UNKNOWN);
                }
                let at = point.filter(|_| !children.is_empty()).and_then(|(x, y)| {
                    let pos = if local { (x - client[0], y - client[1]) } else { (x, y) };
                    let path = self.child_at(&o, pos)?;
                    hit_path.push((o, pos, path.clone()));
                    Some(path)
                });
                stack.extend(children.into_iter().map(|child| {
                    let matched = point.filter(|_| at.as_ref() == Some(&child.path));
                    (child, bounds, primary, matched)
                }));
            }
        }
        // The focus may be stationary while another control moves or
        // is covered. Recheck the path and the hit itself before reporting.
        let hit_bounds = if local { client } else { window };
        let mut hit = hit.and_then(|(node, role, name, flags, kind, rect)| {
            for (parent, pos, path) in hit_path {
                check().ok()?;
                if self.child_at(&parent, pos)? != path {
                    return None;
                }
            }
            (role_of(self, &node).ok()? == (role, name)
                && states(self, &node).ok()? == flags
                && mapped_rect(self, &node, hit_bounds)? == rect)
                .then_some((kind, rect))
        });
        let (field, number, name, flags, bounds, identity, role, secure, editable) = focus.ok_or(UNKNOWN)?;
        // Focus can move between controls without a KWin activation.
        let root_flags = states(self, &root)?;
        if let Some(app) = chromium_owner {
            if !has_state(&root_flags, state::SHOWING)
                || !has_state(&root_flags, state::VISIBLE)
                || role_of(self, &root)? != (ROLE_FRAME, "frame".into())
                || self.children(app).map_err(|_| UNKNOWN)?.as_slice() != std::slice::from_ref(&root)
                || extents(self, &root, COORD_SCREEN)? != window
            {
                return Err(UNKNOWN);
            }
        } else if !has_state(&root_flags, state::ACTIVE) {
            return Err(UNKNOWN);
        }
        if role_of(self, &field)? != (number, name)
            || mapped_rect(self, &field, if local { client } else { window }) != bounds
            || states(self, &field)? != flags
        {
            return Err(UNKNOWN);
        }
        check()?;
        // D-Bus unique names are stable. A registry change could add a
        // second owner for this PID, even if the first frame did not move.
        if chromium_owner.is_some() && self.apps().map_err(|_| UNKNOWN)? != apps {
            return Err(UNKNOWN);
        }
        check()?;
        if self.pid(&root.bus) != Some(pid) {
            return Err(UNKNOWN);
        }
        check()?;
        if masks
            .iter()
            .any(|&[x, y, w, h]| point.is_some_and(|(px, py)| px >= x && px < x + w && py >= y && py < y + h))
        {
            hit = None;
        }
        Ok(WindowInspection {
            field,
            identity,
            role,
            secure,
            editable,
            masks,
            hit,
        })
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
            if matches!(self.child, Some("/both" | "/controls")) {
                let paths = if self.child == Some("/both") {
                    ["/top", "/other"]
                } else {
                    ["/field", "/button"]
                };
                return paths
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
            // A frame stops showing for just the middle read.
            if matches!(self.state, 96 | 97) {
                use crate::atspi::state;
                let visible = 1 << state::VISIBLE;
                let showing = visible | (1 << state::SHOWING);
                if self.state == 96 {
                    self.state = 97;
                    return vec![showing, 0];
                }
                self.state = showing;
                return vec![visible, 0];
            }
            if self.state == 98 {
                self.state = 0;
                return vec![
                    (1 << crate::atspi::state::FOCUSED)
                        | (1 << crate::atspi::state::SHOWING)
                        | (1 << crate::atspi::state::VISIBLE),
                    0,
                ];
            }
            if self.state == 99 {
                std::thread::sleep(Duration::from_millis(45));
                return vec![0, 0];
            }
            vec![self.state, 0]
        }
        fn get_role(&self) -> zbus::fdo::Result<u32> {
            if self.role == 0 {
                return Err(zbus::fdo::Error::Failed("role unavailable".into()));
            }
            Ok(self.role)
        }
        fn get_role_name(&self) -> &str {
            match self.role {
                40 => "password text",
                61 => "text",
                79 => "entry",
                43 => "button",
                _ => "frame",
            }
        }
    }
    struct BoxAt(i32, i32, i32, i32);
    #[zbus::interface(name = "org.a11y.atspi.Component")]
    impl BoxAt {
        fn get_accessible_at_point(&self, x: i32, y: i32, coord: u32) -> (String, OwnedObjectPath) {
            assert_eq!(coord, COORD_SCREEN);
            let path = if self.0 == 10 && x == 15 && y == 52 {
                "/button"
            } else if (self.0 == 10 && (12..62).contains(&x) && (25..35).contains(&y))
                || (self.0 == 0 && x == 12 && y == 228)
            {
                "/field"
            } else {
                "/org/a11y/atspi/null"
            };
            (String::new(), OwnedObjectPath::try_from(path).unwrap())
        }
        fn get_extents(&self, coord: u32) -> (i32, i32, i32, i32) {
            assert!(matches!(coord, COORD_SCREEN | COORD_WINDOW));
            (self.0, self.1, self.2, self.3)
        }
    }

    struct ChangingApps {
        owner: String,
        second: String,
        first_read: bool,
    }

    #[zbus::interface(name = "org.a11y.atspi.Accessible")]
    impl ChangingApps {
        fn get_children(&mut self) -> Vec<(String, OwnedObjectPath)> {
            let path = OwnedObjectPath::try_from("/app").unwrap();
            let mut apps = vec![(self.owner.clone(), path.clone())];
            if !std::mem::take(&mut self.first_read) {
                apps.push((self.second.clone(), path));
            }
            apps
        }
    }

    struct Toolkit(&'static str);

    #[zbus::interface(name = "org.a11y.atspi.Application")]
    impl Toolkit {
        #[zbus(property)]
        fn toolkit_name(&self) -> &str {
            self.0
        }
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn chromium_frame_requires_unique_focus_and_exact_kwin_bounds() {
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
        let visible = (1 << state::SHOWING) | (1 << state::VISIBLE);
        let focused = visible | (1 << state::FOCUSED);
        server.at(ROOT, node(Some("/app"), 0, 1)).unwrap();
        server.at("/app", node(Some("/top"), 0, 1)).unwrap();
        server.at("/app", Toolkit("Other")).unwrap();
        server.at("/top", node(Some("/field"), visible, 23)).unwrap();
        server.at("/top", BoxAt(10, 20, 80, 60)).unwrap();
        server.at("/field", node(None, focused, 40)).unwrap();
        server.at("/field", BoxAt(12, 25, 50, 10)).unwrap();
        let mut source = DbusSource {
            conn: bus.connect(),
            chromium: HashMap::new(),
            coordinates: COORD_WINDOW,
            read_deadline: None,
        };
        let pid = std::process::id();
        let window = [10., 20., 80., 60.];
        let mut probe = |frame, siblings: &[[f64; 4]]| source.password_fields(pid, frame, frame, siblings);
        assert!(probe(window, &[]).is_err());
        server.remove::<Toolkit, _>("/app").unwrap();
        server.at("/app", Toolkit("Chromium")).unwrap();
        let info = probe(window, &[]).unwrap();
        assert!(info.secure);
        assert_eq!(info.masks, [[12., 25., 50., 10.]]);
        assert!(probe(window, &[window]).is_err());
        assert!(probe([0., 0., 80., 60.], &[]).is_err());
        server.remove::<Node, _>("/field").unwrap();
        server.at("/field", node(None, focused, 79)).unwrap();
        assert!(!probe(window, &[]).unwrap().secure);
        let second = bus.connect();
        server.remove::<Node, _>(ROOT).unwrap();
        server
            .at(
                ROOT,
                ChangingApps {
                    owner: service.unique_name().unwrap().to_string(),
                    second: second.unique_name().unwrap().to_string(),
                    first_read: true,
                },
            )
            .unwrap();
        assert!(probe(window, &[]).is_err(), "a second owner appeared during inspection");
        server.remove::<ChangingApps, _>(ROOT).unwrap();
        server.at(ROOT, node(Some("/app"), 0, 1)).unwrap();
        assert!(!probe(window, &[]).unwrap().secure);
        server.remove::<Node, _>("/field").unwrap();
        server.at("/field", node(Some("/second"), focused, 79)).unwrap();
        server.at("/second", node(None, focused, 79)).unwrap();
        server.at("/second", BoxAt(12, 36, 50, 10)).unwrap();
        assert!(probe(window, &[]).is_err());
        for flags in [visible, focused & !(1 << state::VISIBLE), 98] {
            server.remove::<Node, _>("/field").unwrap();
            server.at("/field", node(None, flags, 79)).unwrap();
            assert!(probe(window, &[]).is_err());
        }
        server.remove::<Node, _>("/field").unwrap();
        server.at("/field", node(None, focused, 79)).unwrap();
        for (child, flags) in [
            ("/org/a11y/atspi/null", visible),
            ("/field", 1 << state::SHOWING),
            ("/field", 96),
        ] {
            server.remove::<Node, _>("/top").unwrap();
            server.at("/top", node(Some(child), flags, 23)).unwrap();
            assert!(probe(window, &[]).is_err());
        }
        server.remove::<Node, _>("/top").unwrap();
        server.at("/top", node(Some("/field"), visible, 23)).unwrap();
        server.remove::<Node, _>("/app").unwrap();
        server.at("/app", node(Some("/both"), 0, 1)).unwrap();
        server.at("/other", node(None, visible, 23)).unwrap();
        assert!(probe(window, &[]).is_err());
    }

    struct MovingButton(bool);
    #[zbus::interface(name = "org.a11y.atspi.Component")]
    impl MovingButton {
        fn get_extents(&mut self, _coord: u32) -> (i32, i32, i32, i32) {
            let y = if self.0 { 65 } else { 50 };
            self.0 = true;
            (12, y, 40, 10)
        }
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn role_only_hit_and_editable_identity_follow_the_field() {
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
        server.at("/top", node(Some("/controls"), 2, 23)).unwrap();
        server.at("/button", node(None, 1 << state::SHOWING, 43)).unwrap();
        server.at("/button", MovingButton(false)).unwrap();
        server.at("/top", BoxAt(10, 20, 80, 60)).unwrap();
        server.at("/field", BoxAt(12, 25, 50, 10)).unwrap();
        let mut source = DbusSource::fixture(bus.connect());
        let pid = std::process::id();
        let window = [10., 20., 80., 60.];
        let flags = (1 << state::FOCUSED) | (1 << state::SHOWING) | (1 << state::ENABLED);
        server.at("/field", node(None, flags, 61)).unwrap();
        let info = source
            .inspect_window(pid, window, window, &[], Some((15., 52.)))
            .unwrap();
        assert!(info.hit.is_none(), "the button moved during the walk");
        // A hidden sibling may lack role metadata. A visible one must provide it.
        server.remove::<Node, _>("/button").unwrap();
        server.at("/button", node(None, 1 << state::SHOWING, 0)).unwrap();
        assert!(source.inspect_window(pid, window, window, &[], None).is_err());
        server.remove::<Node, _>("/button").unwrap();
        server.at("/button", node(None, 0, 0)).unwrap();
        assert!(source.inspect_window(pid, window, window, &[], None).is_ok());
        server.remove::<Node, _>("/button").unwrap();
        server.at("/button", node(None, 1 << state::SHOWING, 43)).unwrap();
        server.remove::<BoxAt, _>("/field").unwrap();
        assert!(source.inspect_window(pid, window, window, &[], None).is_err());
        server.remove::<Node, _>("/field").unwrap();
        server.at("/field", BoxAt(12, 25, 50, 10)).unwrap();
        for (role, extra, editable) in [(61, 1 << 7, true), (61, 0, false), (40, 1 << 7, false)] {
            server.at("/field", node(None, flags | extra, role)).unwrap();
            let info = source
                .inspect_window(pid, window, window, &[], Some((12.5, 25.25)))
                .unwrap();
            assert_eq!(info.editable, editable);
            assert_eq!(info.hit.is_some(), role != 40);
            assert!(
                source
                    .inspect_window(pid, window, window, &[], Some((62., 25.)))
                    .unwrap()
                    .hit
                    .is_none()
            );
            server.remove::<Node, _>("/field").unwrap();
            assert!(source.inspect_window(pid, window, window, &[], None).is_err());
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
            chromium: HashMap::new(),
            read_deadline: None,
            coordinates: COORD_WINDOW,
        };
        let pid = std::process::id();
        let frame = [765., 110., 492., 289.];
        let client = [766., 138., 490., 260.];
        let WindowInspection { secure, masks, .. } = source.password_fields(pid, frame, client, &[]).unwrap();
        assert!(secure);
        assert_eq!(masks, [[776., 364., 470., 24.]]);
        assert!(source.password_fields(pid, frame, frame, &[]).is_err());
        assert!(source.password_fields(pid, frame, client, &[frame]).is_err());
        server.remove::<Node, _>("/field").unwrap();
        server
            .at(
                "/field",
                node(
                    None,
                    (1 << state::SHOWING) | (1 << state::FOCUSED) | (1 << state::EDITABLE) | (1 << state::ENABLED),
                    61,
                ),
            )
            .unwrap();
        let info = source
            .inspect_window(pid, frame, client, &[], Some((778.5, 366.75)))
            .unwrap();
        assert_eq!(info.hit, Some(("field", [777., 365., 468., 22.])));
        assert!(info.editable);
        server.remove::<Node, _>("/field").unwrap();
        server.at("/field", node(None, 98, 40)).unwrap();
        assert!(
            source.password_fields(pid, frame, client, &[]).is_err(),
            "focus moved during traversal"
        );
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn chromium_monitor_registers_once_and_still_requires_active() {
        use std::sync::{Arc, Mutex};

        struct Browser;
        #[zbus::interface(name = "org.a11y.atspi.Application")]
        impl Browser {
            #[zbus(property)]
            fn toolkit_name(&self) -> &str {
                "Chromium"
            }
        }
        struct Registry(Arc<Mutex<Vec<(String, String)>>>);
        #[zbus::interface(name = "org.a11y.atspi.Registry")]
        impl Registry {
            fn register_event(&self, event: String, _props: Vec<String>, owner: String) {
                self.0.lock().unwrap().push((event, owner));
            }
        }

        let bus = crate::test_bus::TestBus::start();
        let service = bus.connect();
        service.request_name(REGISTRY).unwrap();
        let owner = service.unique_name().unwrap().to_string();
        let server = service.object_server();
        let calls = Arc::new(Mutex::new(Vec::new()));
        server.at("/org/a11y/atspi/registry", Registry(calls.clone())).unwrap();
        for (path, child) in [(ROOT, Some("/app")), ("/app", Some("/top")), ("/top", None)] {
            server
                .at(
                    path,
                    Node {
                        owner: owner.clone(),
                        child,
                        state: 0,
                        role: 23,
                    },
                )
                .unwrap();
        }
        server.at("/app", Browser).unwrap();
        let mut source = DbusSource::fixture(bus.connect());
        let window = [10., 20., 80., 60.];
        for _ in 0..2 {
            assert!(source.password_fields(std::process::id(), window, window, &[]).is_err());
        }
        assert_eq!(*calls.lock().unwrap(), [("object:state-changed:focused".into(), owner)]);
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
            chromium: HashMap::new(),
            read_deadline: None,
            coordinates: COORD_WINDOW,
        };
        let pid = std::process::id();
        let window = [10., 20., 80., 60.];
        assert!(source.password_fields(pid, window, window, &[]).is_err());
        server.at("/field", BoxAt(12, 25, 50, 10)).unwrap();
        let WindowInspection {
            secure, masks: rects, ..
        } = source.password_fields(pid, window, window, &[]).unwrap();
        assert!(secure);
        let other = [100., 20., 40., 20.];
        assert!(
            source
                .password_fields(pid, window, window, &[other])
                .unwrap()
                .masks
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
        let WindowInspection { masks, .. } = source.password_fields(pid, window, window, &[other]).unwrap();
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
