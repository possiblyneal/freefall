//! Wayland backends over xdg-desktop-portal (Linux only): ScreenCast capture
//! (frames from PipeWire), RemoteDesktop input for drive mode, and the
//! GlobalShortcuts stop shortcut.
//!
//! Requires KWin guard evidence, a KDE portal and the `pipewire` feature.
//! Exercised only with isolated fixtures.

// The desktop worker reserves stdout for newline-delimited JSON.
#![deny(clippy::print_stdout)]

use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use freefall_client_core::backend::{Capture, Frame, Input};
use freefall_client_core::plan::{Held, PlannedEvent};
use freefall_client_core::privacy::{CapturePlan, TargetBinding, WindowInfo};
use freefall_client_core::protocol::{DisplayInfo, Mode};
use zbus::blocking::{Connection, MessageIterator};
use zbus::proxy::CacheProperties;
use zbus::zvariant::{ObjectPath, OwnedFd, OwnedObjectPath, OwnedValue, Value};

use crate::desktop::{Shortcut, Shortcuts};
use crate::guard::{Evidence, Guard, UNKNOWN, Visibility};
use crate::input::{self, Op};
use crate::keysyms;
use crate::monitor;
use crate::pixels::{self, Canvas};
use crate::portal::{self, DESTINATION, OBJECT, Stream};
use crate::restore;

fn e<E: std::fmt::Display>(err: E) -> String {
    format!("portal: {err}")
}

type Options<'a> = HashMap<&'a str, Value<'a>>;

/// One portal session on the session bus (closed when dropped).
pub struct Portal {
    conn: Connection,
    tokens: u32,
    /// While a start's picker steps run: when the user's time is up
    /// (`portal::PICKER_TIMEOUT`, one wait for all of them).
    picker_until: Option<Instant>,
}

/// A portal method call itself (not the user's answer) must not hang.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);
/// How long any other Response may take (the GlobalShortcuts dialog).
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(120);

impl Portal {
    pub fn connect() -> Result<Portal, String> {
        let conn = crate::bus::connect(zbus::connection::Builder::session().map_err(e)?, CALL_TIMEOUT).map_err(e)?;
        Ok(Portal {
            conn,
            tokens: 0,
            picker_until: None,
        })
    }

    /// Drive mode needs RemoteDesktop; say so before any picker opens when
    /// the portal has none (xdg-desktop-portal-hyprland). Other errors are
    /// left to the calls that follow.
    fn require_remote_desktop(&self) -> Result<(), String> {
        let asked = self.conn.call_method(
            Some(DESTINATION),
            OBJECT,
            Some("org.freedesktop.DBus.Properties"),
            "Get",
            &(RD, "version"),
        );
        match asked {
            Err(err) if portal::no_such_interface(&err.to_string()) => Err(portal::no_remote_desktop()),
            _ => Ok(()),
        }
    }

    fn token(&mut self) -> String {
        self.tokens += 1;
        format!("freefall_{}_{}", std::process::id(), self.tokens)
    }

    /// Call a portal method that answers through a Request object, and wait
    /// for its Response (the user may be looking at a dialog).
    fn request<B>(
        &self,
        iface: &str,
        method: &str,
        token: &str,
        body: &B,
    ) -> Result<HashMap<String, OwnedValue>, String>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        let unique = self
            .conn
            .unique_name()
            .ok_or("no unique name on the session bus")?
            .to_string();
        let path = portal::request_path(&unique, token);
        let proxy = zbus::blocking::proxy::Builder::<zbus::blocking::Proxy>::new(&self.conn)
            .destination(DESTINATION)
            .map_err(e)?
            .path(path)
            .map_err(e)?
            .interface("org.freedesktop.portal.Request")
            .map_err(e)?
            .cache_properties(CacheProperties::No)
            .build()
            .map_err(e)?;
        // Subscribe before the call so the Response can not be missed; wait
        // for it on a helper thread so a portal that never answers times out.
        let mut responses = proxy.receive_signal("Response").map_err(e)?;
        // Only spawn a waiter for an accepted request. Earlier signals are queued.
        self.conn
            .call_method(Some(DESTINATION), OBJECT, Some(iface), method, body)
            .map_err(e)?;
        let (answer, answered) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("freefall-portal-response".into())
            .spawn(move || {
                let _ = answer.send(responses.next());
            })
            .map_err(|err| format!("portal thread: {err}"))?;
        let wait = portal::response_wait(self.picker_until, Instant::now(), RESPONSE_TIMEOUT);
        let msg = portal::wait_response(&answered, wait, method, self.picker_until.is_some()).inspect_err(|_| {
            // Take the dialog away: the run is ending without an answer. No
            // reply is awaited: a portal busy with its picker may answer
            // nothing until the picker closes.
            close_request(&self.conn, proxy.path());
            // The response iterator holds a connection clone until the bus closes.
            let _ = self.conn.clone().close();
        })?;
        let (code, results): (u32, HashMap<String, OwnedValue>) = msg.body().deserialize().map_err(e)?;
        portal::response(code)?;
        Ok(results)
    }

    fn session_handle(results: &HashMap<String, OwnedValue>) -> Result<OwnedObjectPath, String> {
        let v = results.get("session_handle").ok_or("no session handle")?;
        let s: String = match &**v {
            Value::Str(s) => s.to_string(),
            Value::ObjectPath(p) => p.to_string(),
            _ => return Err("bad session handle".into()),
        };
        OwnedObjectPath::try_from(s).map_err(e)
    }

    fn create_session(&mut self, iface: &str) -> Result<OwnedObjectPath, String> {
        let token = self.token();
        let session_token = self.token();
        let mut o = Options::new();
        o.insert("handle_token", Value::from(token.as_str()));
        o.insert("session_handle_token", Value::from(session_token.as_str()));
        let r = self.request(iface, "CreateSession", &token, &(o,))?;
        Self::session_handle(&r)
    }

    /// Private Drive asks for devices alone. Full-screen Drive requests
    /// a screencast and devices together. Only screen-only grants may
    /// reuse a saved token (public #2608, `restore`).
    pub fn start(mut self, private: Option<&str>, remote: bool) -> Result<PortalSession, String> {
        if remote && private.is_some() {
            // KWin alone provides Private pixels. Never request a portal source.
            self.require_remote_desktop()?;
            self.picker_until = Some(Instant::now() + portal::PICKER_TIMEOUT);
            let session = PortalSession {
                conn: self.conn.clone(),
                handle: self.create_session(RD)?,
                stream: Stream::default(),
                #[cfg(feature = "pipewire")]
                others: vec![],
                fd: None,
            };
            let handle = ObjectPath::from(&session.handle);
            self.select_devices(&handle)?;
            let token = self.token();
            let options = Options::from([("handle_token", Value::from(token.as_str()))]);
            let result = self.request(RD, "Start", &token, &(&handle, "", options))?;
            if result.get("devices").and_then(|v| u32::try_from(v).ok())
                != Some(portal::DEVICE_KEYBOARD | portal::DEVICE_POINTER)
                || result
                    .get("streams")
                    .is_some_and(|v| !matches!(&**v, Value::Array(a) if a.is_empty()))
            {
                return Err("Private Drive needs keyboard and pointer access only.".into());
            }
            session.active()?;
            return Ok(session);
        }
        let key = restore::Key::new(remote, private);
        // Drive always goes through a new compositor consent dialog.
        let store = if remote { None } else { restore::store_for(&key) };
        self.start_with_store(&key, store.as_ref())
    }

    fn start_with_store(mut self, key: &restore::Key, store: Option<&restore::Store>) -> Result<PortalSession, String> {
        let remote = key.remote;
        let private = key.window_for.as_deref();
        if remote {
            self.require_remote_desktop()?;
        }
        // CreateSession cannot reject a token. Only enter the retry logic
        // once we have a session in which to present the saved choice.
        let iface = if remote { RD } else { SC };
        let mut first = Some(self.create_session(iface)?);
        let (session, restored) = restore::start_with(store, key, |token| {
            let session = match first.take() {
                Some(session) => session,
                None => self.create_session(iface)?,
            };
            // The portal may show its picker (always without a saved choice,
            // and when the desktop refuses one): say so before waiting on it.
            eprintln!(
                "{}",
                portal::picker_line(private, remote, token.is_some(), portal::PICKER_TIMEOUT)
            );
            self.start_once(session, private.is_some(), remote, token)
        })?;
        // A remembered window skips the picker: say which, and how to pick again.
        if let (true, Some(s)) = (restored, store)
            && let Some(line) = restore::restored_line(key, s)
        {
            eprintln!("{line}");
        }
        Ok(session)
    }

    /// One try at selection and startup, sending `restore_token` when
    /// given: the session and the new token `Start` returned.
    fn start_once(
        &mut self,
        session: OwnedObjectPath,
        private: bool,
        remote: bool,
        restore_token: Option<&str>,
    ) -> Result<(PortalSession, Option<String>), String> {
        self.picker_until = Some(Instant::now() + portal::PICKER_TIMEOUT);
        let started = self.select_and_start(&session, private, remote, restore_token);
        self.picker_until = None;
        if started.is_err() {
            // A session left open would keep its grant (and an indicator).
            close_session(&self.conn, &session);
        }
        let (mut streams, fd, new_token) = started?;
        let stream = streams.pop().ok_or("the portal started no stream")?;
        Ok((
            PortalSession {
                conn: self.conn.clone(),
                handle: session,
                stream,
                #[cfg(feature = "pipewire")]
                others: streams,
                fd: Some(fd),
            },
            new_token,
        ))
    }

    fn select_devices(&mut self, handle: &ObjectPath<'_>) -> Result<(), String> {
        let token = self.token();
        let mut o = Options::new();
        o.insert("handle_token", Value::from(token.as_str()));
        o.insert("types", Value::from(portal::DEVICE_KEYBOARD | portal::DEVICE_POINTER));

        self.request(RD, "SelectDevices", &token, &(handle, o))?;
        Ok(())
    }

    fn select_and_start(
        &mut self,
        session: &OwnedObjectPath,
        private: bool,
        remote: bool,
        restore_token: Option<&str>,
    ) -> Result<(Vec<Stream>, OwnedFd, Option<String>), String> {
        let handle = ObjectPath::from(session);
        if remote {
            self.select_devices(&handle)?;
        }
        // SelectSources is allowed only once per session. An unsupported
        // cursor mode closes it, so check first and let older portals default.
        let modes = self
            .conn
            .call_method(
                Some(DESTINATION),
                OBJECT,
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &(SC, "AvailableCursorModes"),
            )
            .ok()
            .and_then(|reply| reply.body().deserialize::<OwnedValue>().ok())
            .and_then(|value| u32::try_from(value).ok());
        let token = self.token();
        let o = source_options(&token, private, modes, remote, restore_token);
        self.request(SC, "SelectSources", &token, &(&handle, o))?;
        let token = self.token();
        let mut o = Options::new();
        o.insert("handle_token", Value::from(token.as_str()));
        let results = self.request(if remote { RD } else { SC }, "Start", &token, &(&handle, "", o))?;
        let streams = results.get("streams").map(|v| parse_streams(v)).unwrap_or_default();
        if streams.is_empty() || (!remote && streams.len() != 1) {
            return Err("the portal must grant exactly one stream for screen sharing".into());
        }
        for stream in &streams {
            if remote {
                let devices = results.get("devices").and_then(|v| u32::try_from(v).ok());
                validate_drive(stream, devices, private)?;
            } else {
                validate_source(stream, private)?;
            }
        }
        let new_token = results.get("restore_token").and_then(|v| match &**v {
            Value::Str(s) => Some(s.to_string()),
            _ => None,
        });
        let fd: OwnedFd = self
            .conn
            .call_method(
                Some(DESTINATION),
                OBJECT,
                Some(SC),
                "OpenPipeWireRemote",
                &(&handle, Options::new()),
            )
            .map_err(e)?
            .body()
            .deserialize()
            .map_err(e)?;
        Ok((streams, fd, new_token))
    }
}

// Reject a virtual display before restore::start_with saves its replacement token.
fn validate_source(stream: &Stream, private: bool) -> Result<(), String> {
    if private {
        return portal::validate_private_source(stream);
    }
    if stream.source_type != Some(portal::SOURCE_MONITOR) {
        return Err("Reconnect and choose an existing monitor. Freefall cannot share a new virtual screen.".into());
    }
    Ok(())
}

fn validate_drive(stream: &Stream, devices: Option<u32>, private: bool) -> Result<(), String> {
    if devices != Some(portal::DEVICE_POINTER | portal::DEVICE_KEYBOARD) {
        return Err("Drive needs explicit permission for both keyboard and pointer".into());
    }
    if private || stream.source_type != Some(portal::SOURCE_MONITOR) || stream.bounds(None).is_none() {
        return Err("Drive needs a verified monitor and logical coordinates".into());
    }
    Ok(())
}

fn source_options<'a>(
    token: &'a str,
    private: bool,
    cursor_modes: Option<u32>,
    remote: bool,
    restore_token: Option<&str>,
) -> Options<'a> {
    let mut o = Options::new();
    o.insert("handle_token", Value::from(token));
    o.insert("types", Value::from(portal::source_type(private)));
    // KDE RemoteDesktop combines monitors into a single workspace
    // unless explicitly asked for separate output nodes.
    o.insert("multiple", Value::from(remote && !private));
    if cursor_modes.is_some_and(|m| m & portal::CURSOR_EMBEDDED != 0) {
        o.insert("cursor_mode", Value::from(portal::CURSOR_EMBEDDED));
    }
    if !remote {
        add_restore(&mut o, remote, restore::Step::SelectSources, restore_token);
    }
    o
}

const SC: &str = "org.freedesktop.portal.ScreenCast";
const RD: &str = "org.freedesktop.portal.RemoteDesktop";

/// `persist_mode` and the saved `restore_token`, on the call `restore`
/// says this kind of session is remembered on.
fn add_restore(o: &mut Options<'_>, remote: bool, step: restore::Step, token: Option<&str>) {
    for (k, v) in restore::options(remote, step, token) {
        let v = match v {
            restore::Opt::U32(n) => Value::from(n),
            restore::Opt::Str(s) => Value::from(s),
        };
        o.insert(k, v);
    }
}

/// Request.Close on `path`, sent without waiting for a reply.
fn close_request(conn: &Connection, path: &ObjectPath<'_>) {
    let msg = zbus::message::Message::method_call(path.clone(), "Close")
        .and_then(|b| b.destination(DESTINATION))
        .and_then(|b| b.interface("org.freedesktop.portal.Request"))
        .and_then(|b| b.with_flags(zbus::message::Flags::NoReplyExpected))
        .and_then(|b| b.build(&()));
    if let Ok(msg) = msg {
        let _ = conn.send(&msg);
    }
}

fn close_session(conn: &Connection, handle: &OwnedObjectPath) {
    let _ = conn.call_method(
        Some(DESTINATION),
        handle,
        Some("org.freedesktop.portal.Session"),
        "Close",
        &(),
    );
}

fn parse_streams(v: &Value) -> Vec<Stream> {
    let v = if let Value::Value(inner) = v { &**inner } else { v };
    let Value::Array(items) = v else { return Vec::new() };
    let mut out = Vec::new();
    for item in items.iter() {
        let item = if let Value::Value(inner) = item { &**inner } else { item };
        let Value::Structure(s) = item else { continue };
        let (Some(Value::U32(node)), Some(Value::Dict(props))) = (s.fields().first(), s.fields().get(1)) else {
            continue;
        };
        let mut stream = Stream {
            node: *node,
            ..Default::default()
        };
        for (k, val) in props.iter() {
            let val = if let Value::Value(inner) = val { &**inner } else { val };
            let pair = |v: &Value| match v {
                Value::Structure(p) => match p.fields() {
                    [Value::I32(a), Value::I32(b)] => Some([*a, *b]),
                    _ => None,
                },
                _ => None,
            };
            match (k, val) {
                (Value::Str(k), v) if k.as_str() == "position" => stream.position = pair(v),
                (Value::Str(k), v) if k.as_str() == "size" => stream.size = pair(v),
                (Value::Str(k), Value::U32(t)) if k.as_str() == "source_type" => stream.source_type = Some(*t),
                (Value::Str(k), Value::U64(n)) if k.as_str() == "pipewire-serial" => stream.serial = Some(*n),
                _ => {}
            }
        }
        out.push(stream);
    }
    out
}

/// BindShortcuts results: `shortcuts` is `a(sa{sv})`; each id with its
/// `trigger_description` (empty when the compositor gives none).
fn parse_shortcuts(v: &Value) -> Vec<(String, String)> {
    let v = if let Value::Value(inner) = v { &**inner } else { v };
    let Value::Array(items) = v else { return Vec::new() };
    let mut out = Vec::new();
    for item in items.iter() {
        let item = if let Value::Value(inner) = item { &**inner } else { item };
        let Value::Structure(s) = item else { continue };
        let (Some(Value::Str(id)), Some(Value::Dict(props))) = (s.fields().first(), s.fields().get(1)) else {
            continue;
        };
        let mut trigger = String::new();
        for (k, val) in props.iter() {
            let val = if let Value::Value(inner) = val { &**inner } else { val };
            if let (Value::Str(k), Value::Str(t)) = (k, val)
                && k.as_str() == "trigger_description"
            {
                trigger = t.to_string();
            }
        }
        out.push((id.to_string(), trigger));
    }
    out
}

/// A started screencast (and remote desktop) session.
pub struct PortalSession {
    conn: Connection,
    handle: OwnedObjectPath,
    pub stream: Stream,
    #[cfg(feature = "pipewire")]
    others: Vec<Stream>,
    /// The PipeWire remote; taken by the frame source.
    pub fd: Option<OwnedFd>,
}

pub(crate) const WAITING_FOR_FRAME: &str = "Screen paused. Waiting for a fresh frame from the compositor.";
pub(crate) const SHARING_REVOKED: &str = "The desktop stopped sharing or revoked permission";

impl PortalSession {
    #[cfg(feature = "pipewire")]
    pub(crate) fn grants(&mut self) -> Vec<Stream> {
        let mut streams = std::mem::take(&mut self.others);
        streams.push(self.stream.clone());
        streams
    }

    pub(crate) fn active(&self) -> Result<(), String> {
        let reply = crate::bus::with_timeout(
            Duration::from_millis(200),
            self.conn.inner().call_method(
                Some(DESTINATION),
                self.handle.as_str(),
                Some("org.freedesktop.DBus.Properties"),
                "Get",
                &(SESSION, "version"),
            ),
        )
        .map_err(|_| SHARING_REVOKED)?;
        let version: OwnedValue = reply.body().deserialize().map_err(e)?;
        u32::try_from(version).map_err(e)?;
        Ok(())
    }

    fn abort(&self) {
        freefall_client_core::session::interrupt_input();
        let _ = crate::bus::with_timeout(
            Duration::from_millis(200),
            self.conn
                .inner()
                .call_method(Some(DESTINATION), self.handle.as_str(), Some(SESSION), "Close", &()),
        );
    }

    fn notify<B>(&self, method: &str, body: &B) -> Result<(), String>
    where
        B: serde::Serialize + zbus::zvariant::DynamicType,
    {
        crate::bus::with_timeout(
            Duration::from_millis(250),
            self.conn.inner().call_method(
                Some(DESTINATION),
                OBJECT,
                Some("org.freedesktop.portal.RemoteDesktop"),
                method,
                body,
            ),
        )
        .map(|_| ())
        .map_err(e)
    }
}

impl Drop for PortalSession {
    fn drop(&mut self) {
        close_session(&self.conn, &self.handle);
    }
}

// ------------------------------------------------------------------ frames

pub use crate::frames::{FrameRead, RawFrame};

/// Frames of the portal stream. There is no way to read the newest frame
/// without waiting: in Private mode the source holds only drawn frames, and
/// [`FrameSource::wait_frame`] is the one way pixels come out.
pub trait FrameSource {
    fn output(&self) -> &str {
        ""
    }
    fn take_frame(&self, timeout: Duration) -> Result<FrameRead, String>;
    fn discard_cached(&self);
    fn latest_size(&self) -> Result<Option<[u32; 2]>, String>;
    fn wait_frame(&self, timeout: Duration) -> Result<RawFrame, String>;
}

/// Capture over a portal stream.
pub struct PortalCapture {
    guard: Rc<Guard>,
    before: Option<Evidence>,
    hold: Option<&'static str>,
    see: Visibility,
    session: Rc<PortalSession>,
    frames: Box<dyn FrameSource>,
    /// Private mode: the app instance the user picked the window for.
    target: Option<TargetBinding>,
    /// Last known valid frame dimensions, so `display_bounds` remains defined
    /// during a resize or after stream termination and `grab` surfaces the real
    /// stream error instead of `"unknown display"`.
    last_size: [u32; 2],
    /// Frame snapshot captured by [`Capture::refresh`] so `display_bounds`,
    /// `windows`, and `grab` all observe the same frame dimensions in one cycle.
    pending: Option<Result<(RawFrame, i64), String>>,
    encoder: crate::delta::Encoder,
}

impl PortalCapture {
    /// Wait for the stream's first valid frame so display dimensions and scale
    /// are known before the session starts.
    pub(crate) fn new(
        session: Rc<PortalSession>,
        frames: Box<dyn FrameSource>,
        target: Option<TargetBinding>,
        guard: Rc<Guard>,
        initial: Option<Evidence>,
    ) -> Result<Self, String> {
        if target.is_some()
            || session.stream.source_type != Some(portal::SOURCE_MONITOR)
            || session.stream.position.is_none()
            || session.stream.bounds(None).is_none()
        {
            return Err("Cannot verify the selected display for password masking".into());
        }
        let first = frames.wait_frame(portal::FIRST_FRAME_TIMEOUT)?;
        Ok(PortalCapture {
            guard,
            before: initial,
            hold: Some(UNKNOWN),
            see: Visibility::default(),
            session,
            frames,
            target,
            last_size: [first.width, first.height],
            pending: None,
            encoder: Default::default(),
        })
    }

    fn frame_size(&self) -> [u32; 2] {
        if let Some(Ok((ref f, _))) = self.pending {
            return [f.width, f.height];
        }
        self.frames.latest_size().ok().flatten().unwrap_or(self.last_size)
    }

    fn bounds_for(&self, size: [u32; 2]) -> Option<[f64; 4]> {
        let b = self.session.stream.bounds(Some(size))?;
        // A window stream is its own display: origin at 0,0.
        Some(if self.target.is_some() {
            [0.0, 0.0, b[2], b[3]]
        } else {
            b
        })
    }

    fn bounds(&self) -> Option<[f64; 4]> {
        self.bounds_for(self.frame_size())
    }
}

fn same_scene(before: &Evidence, after: &Evidence) -> bool {
    before.scene == after.scene
        && before.managers == after.managers
        && before.own == after.own
        && before.drawings == after.drawings
        && before.fields == after.fields
        && before.focus == after.focus
        && before.launcher == after.launcher
        && before.secure == after.secure
}

// Showing or hiding a pause warning changes the launcher's own masks.
// Discard the triggering frame and require fresh, stable evidence again.
fn retry_layer_change(before: &Evidence, after: &Evidence, retries: u8) -> bool {
    if retries >= 2 || before.focus != after.focus {
        return false;
    }
    if before.launcher && after.launcher {
        return before.fields != after.fields || before.scene != after.scene || retries > 0;
    }
    !after.secure
        && (before.own != after.own || before.drawings != after.drawings || (retries > 0 && same_scene(before, after)))
}

// KWin stamps the buffer at submission with the last completed presentation.
// Advancing a stable baseline on every ambiguous buffer would reject every
// repaint on an otherwise idle screen. Changes always need a new baseline.
fn retry_baseline(before: Evidence, after: Evidence) -> Evidence {
    if before.presented > 0 && before.presented <= after.presented && same_scene(&before, &after) {
        before
    } else {
        after
    }
}

fn mask(
    canvas: &mut Canvas,
    plan: &CapturePlan,
    see: Visibility,
    before: &Evidence,
    after: &Evidence,
    previous: Option<&Evidence>,
    presented: i64,
) -> Result<(), &'static str> {
    if !same_scene(before, after)
        || before.presented <= 0
        || presented <= before.presented
        || presented > after.presented
        || (after.secure && (before.fields.is_empty() || after.fields.is_empty()))
    {
        return Err(UNKNOWN);
    }
    let [_, _, w, h] = plan.region;
    if w <= 0. || h <= 0. || (f64::from(canvas.width) * h - f64::from(canvas.height) * w).abs() > w.max(h) {
        return Err("Screen paused. Cannot verify display scaling.");
    }
    let mut masks = plan.hide.clone();
    for evidence in [Some(before), Some(after), previous].into_iter().flatten() {
        masks.extend(evidence.masks(plan.hide_password_managers, see));
    }
    freefall_client_core::privacy::black_out(&mut canvas.rgb, canvas.width, canvas.height, 3, plan.region, &masks);
    Ok(())
}

// KWin and PipeWire supply monotonic nanoseconds. Sample Instant first
// so time spent reading the clock can only make the frame look older.
fn frame_time(now: Instant, now_ns: i64, pts: i64) -> Option<Instant> {
    if pts <= 0 || pts > now_ns {
        return None;
    }
    now.checked_sub(Duration::from_nanos((now_ns - pts) as u64))
}

// Cursor updates and stale timestamps can span several buffers before a
// page flip. Keep one deadline for the whole wait. After damage, silence
// cannot establish that the last frame is still valid.
fn fresh_video(
    lower: i64,
    mut take: impl FnMut(Duration) -> Result<FrameRead, String>,
    mut repaint: impl FnMut() -> bool,
) -> Result<FrameRead, String> {
    let deadline = Instant::now() + Duration::from_millis(180);
    let mut repainted = false;
    loop {
        let wait = deadline.saturating_duration_since(Instant::now());
        if wait.is_zero() || freefall_client_core::session::input_interrupted() {
            return Ok(FrameRead::NeedsRepaint);
        }
        match take(wait)? {
            video @ FrameRead::Video(_, pts) if pts > lower => return Ok(video),
            FrameRead::Quiet => {
                return Ok(if repainted {
                    FrameRead::NeedsRepaint
                } else {
                    FrameRead::Quiet
                });
            }
            _ => {
                if Instant::now() >= deadline || freefall_client_core::session::input_interrupted() || !repaint() {
                    return Ok(FrameRead::NeedsRepaint);
                }
                repainted = true;
            }
        }
    }
}

impl Capture for PortalCapture {
    fn foreground_process(&self) -> Option<TargetBinding> {
        self.session.active().ok()?;
        self.guard.foreground_process()
    }

    fn set_visibility(&mut self, controls: bool, drawings: bool) -> bool {
        // A legacy guard reports both surfaces as ordinary windows.
        // Never unmask all windows to satisfy a drawing request.
        if drawings && !self.guard.read("drawingLayers", &()).is_ok_and(|v| v == ["osd"]) {
            self.see = Visibility::default();
            return false;
        }
        self.see = Visibility { controls, drawings };
        drawings
    }
    fn request_fresh_frame(&mut self) {
        // Start a new verification interval. The next refresh discards
        // cached pixels and requests a repaint, even on an idle screen.
        self.before = None;
        self.pending = None;
        self.hold = Some(WAITING_FOR_FRAME);
    }
    fn unchanged(&self) -> bool {
        self.hold.is_none() && self.pending.is_none()
    }
    fn privacy_hold(&self) -> Option<&'static str> {
        self.hold
    }
    fn user_events(&self, t: f64) -> Vec<freefall_client_core::safety::UserEvent> {
        if self.session.active().is_err() {
            return monitor::stop_events(t).to_vec();
        }
        self.guard.poll(t)
    }
    fn user_press(&self) -> Option<u64> {
        self.guard.counters().ok().map(|a| if a[4] == 1 { a[2] } else { 0 })
    }
    fn supports_context(&self) -> bool {
        self.target.is_none()
    }
    fn desktop_context(
        &mut self,
        identity: &str,
        point: Option<(f64, f64)>,
    ) -> Option<freefall_client_core::backend::DesktopContext> {
        if self.target.is_some() || self.hold.is_some() || self.session.active().is_err() {
            return None;
        }
        let context = self.guard.context(identity, point, self.bounds()?)?;
        self.session.active().ok()?;
        Some(context)
    }
    fn editable_focus_identity(&mut self) -> Result<Option<String>, String> {
        let Some(identity) = self.frame_focus_identity() else {
            return Ok(None);
        };
        if self.desktop_context(&identity, None).is_none() {
            return Ok(None);
        }
        Ok(self.guard.frame.borrow().as_ref().and_then(|e| e.editable.clone()))
    }

    fn visual_context(&self) -> Option<(String, Vec<[f64; 4]>)> {
        self.session.active().ok()?;
        self.guard.visual_context()
    }
    fn frame_focus_identity(&self) -> Option<String> {
        self.guard.frame.borrow().as_ref().map(|e| e.focus.clone())
    }
    fn focus_identity(&mut self) -> Result<Option<String>, String> {
        if let Some(reason) = self.hold {
            return Err(reason.into());
        }
        self.guard.verify().map(Some).map_err(String::from)
    }
    fn focused_password(&self) -> Option<bool> {
        Some(self.guard.frame.borrow().as_ref().is_none_or(|f| f.secure))
    }
    fn refresh(&mut self) {
        let was_ready = self.hold.is_none();
        self.pending = None;
        self.hold = Some(UNKNOWN);
        if self.session.active().is_err() {
            self.hold = Some(SHARING_REVOKED);
            self.before = None;
            return;
        }
        // Keep the last probe across refreshes. It precedes any as-yet
        // unseen damage, including a one-off change on an idle screen.
        if self.before.is_none() {
            match self.guard.probe() {
                Ok(evidence) => self.before = Some(evidence),
                Err(reason) => {
                    self.hold = Some(reason);
                    return;
                }
            }
            self.frames.discard_cached();
        }
        if !was_ready && let Err(reason) = self.guard.repaint() {
            self.hold = Some(reason);
            return;
        }
        let lower = self.before.as_ref().map_or(0, |e| e.presented);
        let next = fresh_video(
            lower,
            |wait| self.frames.take_frame(wait),
            || {
                self.guard
                    .repaint()
                    .inspect_err(|reason| self.hold = Some(*reason))
                    .is_ok()
            },
        );
        match next {
            Ok(FrameRead::Video(frame, pts)) => {
                self.last_size = [frame.width, frame.height];
                self.pending = Some(Ok((frame, pts)));
            }
            Ok(FrameRead::NeedsRepaint) => {}
            Ok(FrameRead::Quiet) => {
                if was_ready && self.guard.verify().is_ok() {
                    self.hold = None;
                } else {
                    self.hold = Some(WAITING_FOR_FRAME);
                    // Retain the lower bound. A one-off frame may arrive
                    // between refreshes while the display is otherwise idle.
                    if was_ready {
                        self.before = self.guard.probe().ok();
                    }
                }
            }
            Err(err) => self.pending = Some(Err(err)),
        }
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        let size = self.frame_size();
        let Some(b) = self.bounds_for(size) else {
            return Vec::new();
        };
        let scale = size[0] as f64 / b[2];
        vec![DisplayInfo {
            id: 1,
            width_pt: b[2],
            height_pt: b[3],
            scale,
            origin: [b[0], b[1]],
        }]
    }

    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        (display == 1).then(|| self.bounds()).flatten()
    }

    fn windows(&self) -> Vec<WindowInfo> {
        match self.target {
            Some(t) => portal::private_window(&self.session.stream, t, Some(self.frame_size())),
            None => Vec::new(),
        }
    }

    fn grab(&mut self, _display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        let (canvas, owner, captured) = self.grab_checked(plan, 0)?;
        crate::delta::whole(canvas, owner, Some(captured))
    }

    fn supports_delta(&self) -> bool {
        true
    }

    fn reset_delta(&mut self) {
        self.encoder.reset();
    }

    fn grab_changed(&mut self, _display: u32, plan: &CapturePlan) -> Result<Option<Frame>, String> {
        let (canvas, owner, captured) = self.grab_checked(plan, 0)?;
        self.encoder.changed(canvas, owner, Some(captured))
    }
}

type VerifiedFrame = (Canvas, Option<TargetBinding>, Instant);

impl PortalCapture {
    fn replacement(
        &mut self,
        plan: &CapturePlan,
        size: [u32; 2],
        retries: u8,
        expected: Option<&Evidence>,
    ) -> Option<Result<VerifiedFrame, String>> {
        self.frames.discard_cached();
        self.refresh();
        if let Some(expected) = expected
            && !self.before.as_ref().is_some_and(|fresh| same_scene(expected, fresh))
        {
            self.pending = None;
            return None;
        }
        if let Some(Ok((frame, _))) = &self.pending
            && [frame.width, frame.height] == size
        {
            return Some(self.grab_checked(plan, retries + 1));
        }
        None
    }

    fn grab_checked(&mut self, plan: &CapturePlan, retries: u8) -> Result<VerifiedFrame, String> {
        let before = self.before.take().ok_or(UNKNOWN)?;
        self.hold = None;
        let (f, presented) = match self.pending.take() {
            Some(res) => res?,
            None => {
                self.hold = Some(WAITING_FOR_FRAME);
                self.before = Some(before);
                return Err(UNKNOWN.into());
            }
        };
        // Private mode, second check after the frame source's own: never send
        // the picked window while it is undrawn (all black).
        if self.target.is_some() && !pixels::is_drawn(&f.data, f.width, f.height, f.stride) {
            return Err(crate::frames::Skip::Undrawn.explain().into());
        }
        self.last_size = [f.width, f.height];
        let bounds = self.bounds_for([f.width, f.height]).ok_or("unknown stream size")?;
        let rgb = pixels::to_rgb(&f.data, f.width, f.height, f.stride, f.format)?;
        let full = Canvas {
            width: f.width,
            height: f.height,
            rgb,
        };
        // The plan's region in buffer pixels (HiDPI buffers are larger than points).
        let region = [
            plan.region[0] - bounds[0],
            plan.region[1] - bounds[1],
            plan.region[2],
            plan.region[3],
        ];
        let r = pixels::to_canvas(region, [0.0, 0.0, bounds[2], bounds[3]], [f.width, f.height]);
        let mut canvas = Canvas::black(r[2].max(1) as u32, r[3].max(1) as u32);
        canvas.paste(&full.rgb, full.width, full.height, -r[0], -r[1], [0, 0, r[2], r[3]]);
        let owner = match (plan.keep.is_some(), self.target) {
            (false, _) => None,
            // The compositor streams only the picked window.
            (true, Some(t)) if self.session.stream.source_type == Some(portal::SOURCE_WINDOW) => Some(t),
            (true, _) => return Err("Private mode without a window stream".into()),
        };
        self.hold = Some(UNKNOWN);
        self.session.active()?;
        let after = match self.guard.probe() {
            Ok(after) => after,
            Err(reason) => {
                self.hold = Some(reason);
                // A control can disappear during an accessibility walk.
                // Throw away this image and both probes. Start over once
                // only if a fresh baseline still matches the previous scene.
                if reason == UNKNOWN
                    && retries == 0
                    && !before.secure
                    && !freefall_client_core::session::input_interrupted()
                    && let Some(result) = self.replacement(plan, [f.width, f.height], retries, Some(&before))
                {
                    return result;
                }
                return Err(reason.into());
            }
        };
        let previous = self.guard.frame.borrow().clone();
        if let Err(reason) = mask(
            &mut canvas,
            plan,
            self.see,
            &before,
            &after,
            previous.as_ref(),
            presented,
        ) {
            // Mapping a Freefall layer changes KWin's scene. Discard that
            // buffer and allow a repaint and a page flip before pausing.
            // Every replacement still needs two stable probes and masking.
            let retry = retry_layer_change(&before, &after, retries);
            let before_stamp = before.presented;
            self.before = Some(retry_baseline(before, after));
            self.hold = Some(if presented <= before_stamp {
                WAITING_FOR_FRAME
            } else {
                reason
            });
            if retry && let Some(result) = self.replacement(plan, [f.width, f.height], retries, None) {
                return result;
            }
            return Err(reason.into());
        }
        let now = Instant::now();
        let clock = rustix::time::clock_gettime(rustix::time::ClockId::Monotonic);
        let now_ns = clock.tv_sec * 1_000_000_000 + i64::from(clock.tv_nsec as u32);
        let Some(captured) = frame_time(now, now_ns, presented) else {
            self.hold = Some(UNKNOWN);
            return Err(UNKNOWN.into());
        };
        self.before = Some(after.clone());
        self.guard.frame.replace(Some(after));
        self.hold = None;
        let canvas = canvas.fit_width(pixels::frame_width());
        Ok((canvas, owner, captured))
    }
}

// ------------------------------------------------------------------ drive-mode input

/// Select only symbols the compositor can produce directly or with
/// explicit Shift. Never let the portal guess a key or leave AltGr down.
#[derive(Default)]
struct Keyboard {
    layout: Vec<String>,
    codes: HashMap<u32, (i32, bool)>,
}

impl Keyboard {
    // A type command is one Unicode event. Choose its route before any
    // key goes down, so even a mixed string has only one delivery attempt.
    fn direct_text<'a>(&self, events: &'a [PlannedEvent], held: &Held) -> Option<&'a str> {
        let [PlannedEvent::Unicode { text }] = events else {
            return None;
        };
        (held.is_empty()
            && !text.chars().any(char::is_control)
            && text
                .chars()
                .any(|c| keysyms::char_keysym(c).is_some_and(|k| !self.codes.contains_key(&k))))
        .then_some(text)
    }
    fn load(layout: Vec<String>) -> Result<Self, String> {
        let mut codes = HashMap::new();
        for row in layout.chunks(3) {
            let [sym, code, level] = row else {
                return Err("invalid layout".into());
            };
            let sym = sym.parse::<u32>().map_err(e)?;
            let code = code.parse::<i32>().map_err(e)?;
            if !(1..=247).contains(&code) || !matches!(level.as_str(), "0" | "1") {
                return Err("invalid layout".into());
            }
            codes.entry(sym).or_insert((code, level == "1"));
        }
        Ok(Self { layout, codes })
    }
    fn key(&self, sym: u32) -> Result<(i32, bool), String> {
        self.codes
            .get(&sym)
            .copied()
            .ok_or_else(|| "bad_command: key unavailable in the active keyboard layout".into())
    }
    fn prepare(&self, events: &[PlannedEvent], held: &Held) -> Result<Vec<PlannedEvent>, String> {
        let mut out = Vec::new();
        for event in events {
            match event {
                PlannedEvent::Unicode { text } => {
                    if !held.keys().is_empty() {
                        return Err("bad_command: release keys before typing".into());
                    }
                    for c in text.chars() {
                        let (_, shift) = self.key(keysyms::char_keysym(c).ok_or("invalid character")?)?;
                        if shift {
                            self.key(0xffe1)?;
                            out.push(PlannedEvent::KeyDown { key: "shift".into() });
                        }
                        out.push(PlannedEvent::Unicode { text: c.into() });
                        if shift {
                            out.push(PlannedEvent::KeyUp { key: "shift".into() });
                        }
                    }
                }
                PlannedEvent::KeyDown { key } | PlannedEvent::KeyUp { key } => {
                    if self.key(keysyms::keysym(key)?)?.1 {
                        return Err("bad_command: explicit modifier required".into());
                    }
                    out.push(event.clone())
                }
                _ => out.push(event.clone()),
            }
        }
        Ok(out)
    }
}

// A poll can advance the guard baseline before the takeover handler
// runs. Compare against the activity at the beginning of this drag.
fn may_return_pointer(held_since: u64, activity: u64) -> bool {
    held_since == activity && !freefall_client_core::session::input_interrupted()
}

/// RemoteDesktop portal input for drive mode (the user allowed it in the
/// compositor's dialog). Tracks what the agent holds and lets go of it on a
/// stop.
pub struct RemoteInput {
    keyboard: Keyboard,
    session: Rc<PortalSession>,
    guard: Rc<Guard>,
    held: Held,
    held_since: u64,
}

impl RemoteInput {
    pub(crate) fn new(session: Rc<PortalSession>, guard: Rc<Guard>) -> Result<Self, String> {
        Ok(Self {
            keyboard: Keyboard::load(guard.layout()?)?,
            session,
            guard,
            held: Held::default(),
            held_since: 0,
        })
    }

    /// The launcher has no HID event on which to run the usual preflight.
    pub fn verify_drive(&self) -> Result<(), String> {
        if !self.held.is_empty() {
            return Err("bad_command: release input before opening an application".into());
        }
        self.session.active()?;
        self.guard.verify_drive().map_err(String::from)
    }

    fn release_with(&mut self, events_for: fn(&Held) -> Vec<PlannedEvent>) -> Result<Vec<String>, String> {
        input::release_with(&mut self.held, events_for, |event| {
            for op in input::ops(std::slice::from_ref(event))? {
                // Drag rollback is itself input. Never move a physical user's
                // pointer, or aim at an unverified surface during cleanup.
                if matches!(op, Op::Motion { .. })
                    && (!may_return_pointer(self.held_since, self.guard.activity())
                        || self.guard.before(&op, &Held::default()).is_err())
                {
                    continue;
                }
                // Ordinary releases must also be recognized as ours. During
                // an emergency post_checked still tries every key/button up.
                post_checked(&self.session, &self.keyboard, &self.guard, op)?;
            }
            Ok(())
        })
        .inspect_err(|_| self.session.abort())
    }
}

fn scroll_args(x_button: u8, count: u32) -> (u32, i32) {
    let steps = if matches!(x_button, 4 | 6) {
        -(count as i32)
    } else {
        count as i32
    };
    (u32::from(x_button >= 6), steps)
}

// The portal's virtual device can be shared with other clients. Expect
// exactly one event and wait for KWin's acknowledgement before continuing.
fn post_checked(session: &PortalSession, keyboard: &Keyboard, guard: &Guard, op: Op) -> Result<(), String> {
    let (kind, a, b) = match op {
        Op::Motion { x, y } => (1, x, y),
        Op::Button { button, press } => (2, f64::from(keysyms::evdev_button(button)), f64::from(press)),
        Op::Scroll { x_button, count } => {
            let (axis, steps) = scroll_args(x_button, count);
            (3, f64::from(axis), f64::from(steps))
        }
        Op::Key { keysym, press } => (4, f64::from(keyboard.key(keysym)?.0), f64::from(press)),
        Op::Sleep { .. } => return notify_op(session, keyboard, op),
    };
    let relative = if let Op::Motion { x, y } = op
        && guard.private.is_some()
    {
        let (cx, cy) = guard.motion_origin.take().ok_or("off_target_window")?;
        if (x, y) == (cx, cy) {
            return Ok(());
        }
        Some((x - cx, y - cy))
    } else {
        None
    };
    if let Err(err) = guard.expect(kind, a, b) {
        // Key/button up must still be attempted after a mid-gesture stop.
        if matches!(op, Op::Key { press: false, .. } | Op::Button { press: false, .. }) {
            let _ = notify_op(session, keyboard, op);
        }
        return Err(err);
    }
    if let Some((dx, dy)) = relative {
        // Absolute motion requires a ScreenCast node. KWin verifies the
        // destination, then checks actual pointer focus again for the press.
        session.notify(
            "NotifyPointerMotion",
            &(&ObjectPath::from(&session.handle), Options::new(), dx, dy),
        )?;
    } else {
        notify_op(session, keyboard, op)?;
    }
    guard.delivered()
}

fn notify_op(s: &PortalSession, keyboard: &Keyboard, op: Op) -> Result<(), String> {
    let handle = ObjectPath::from(&s.handle);
    let origin = s.stream.origin(false);
    match op {
        Op::Motion { x, y } => s.notify(
            "NotifyPointerMotionAbsolute",
            &(&handle, Options::new(), s.stream.node, x - origin[0], y - origin[1]),
        )?,
        Op::Button { button, press } => s.notify(
            "NotifyPointerButton",
            &(&handle, Options::new(), keysyms::evdev_button(button), press as u32),
        )?,
        Op::Scroll { x_button, count } => {
            let (axis, steps) = scroll_args(x_button, count);
            s.notify("NotifyPointerAxisDiscrete", &(&handle, Options::new(), axis, steps))?
        }
        Op::Key { keysym, press } => s.notify(
            "NotifyKeyboardKeycode",
            &(&handle, Options::new(), keyboard.key(keysym)?.0, press as u32),
        )?,
        Op::Sleep { ms } => std::thread::sleep(std::time::Duration::from_millis(ms)),
    }
    Ok(())
}

/// Check each operation (including each character in a Unicode event).
/// An unanswered Notify may already have reached the compositor.
fn guarded_post(
    held: &mut Held,
    events: &[PlannedEvent],
    mut check: impl FnMut(&Op, &Held) -> Result<(), String>,
    mut notify: impl FnMut(Op) -> Result<(), String>,
) -> Result<(), String> {
    let mut attempted = false;
    let outcome = |attempted, err: String| {
        if attempted {
            "action_unverified: delivery".to_owned()
        } else {
            err
        }
    };
    for event in events {
        let mut transient = None;
        for op in input::ops(std::slice::from_ref(event))? {
            if let Err(err) = check(&op, held) {
                if let Some(up) = transient {
                    let _ = notify(up);
                }
                return Err(outcome(attempted, err));
            }
            let up = match op {
                Op::Key { keysym, .. } => Some(Op::Key { keysym, press: false }),
                Op::Button { button, .. } => Some(Op::Button { button, press: false }),
                _ => None,
            };
            attempted |= matches!(op, Op::Key { .. } | Op::Button { .. } | Op::Scroll { .. });
            if let Err(err) = notify(op.clone()) {
                if let Some(up) = up {
                    let _ = notify(up);
                }
                return Err(outcome(attempted, err));
            }
            transient = if matches!(op, Op::Key { press: true, .. }) {
                up
            } else {
                None
            };
        }
        held.apply(event);
    }
    Ok(())
}

impl Input for RemoteInput {
    fn check_open(&self, mode: Mode, _deadline: std::time::Instant) -> Result<(), String> {
        if mode == Mode::Drive {
            self.verify_drive()?;
        }
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn opener(&self) -> Option<freefall_client_core::backend::Opener> {
        self.guard.private.is_none().then_some(crate::input::opener::open)
    }

    fn name(&self) -> &'static str {
        "portal-remote-desktop"
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        if mode != Mode::Drive {
            return input::ElementsOnly.post(events, mode, target);
        }
        if target != self.guard.private {
            return Err("off_target_window".into());
        }
        if self.held.is_empty() {
            self.held_since = self.guard.activity();
        }
        let direct = if target.is_some() && events.iter().any(|e| matches!(e, PlannedEvent::Unicode { .. })) {
            let [PlannedEvent::Unicode { text }] = events else {
                return Err("off_target_window".into());
            };
            if !self.held.is_empty() || text.chars().any(char::is_control) {
                return Err("bad_command: type plain text in a focused editable field".into());
            }
            Some(text.as_str())
        } else {
            self.keyboard.direct_text(events, &self.held)
        };
        if let Some(text) = direct {
            self.verify_drive()?;
            self.guard.type_text(text, || self.session.active())?;
            return Ok("ax-insert");
        }
        let mut failed = false;
        let session = &self.session;
        let result = self.keyboard.prepare(events, &self.held).and_then(|prepared| {
            guarded_post(
                &mut self.held,
                &prepared,
                |op, held| {
                    session.active()?;
                    if matches!(op, Op::Key { .. }) && self.guard.layout()? != self.keyboard.layout {
                        return Err("bad_command: keyboard layout changed".into());
                    }
                    self.guard.before(op, held).map_err(String::from)
                },
                |op| post_checked(session, &self.keyboard, &self.guard, op).inspect_err(|_| failed = true),
            )
        });
        if let Err(err) = result {
            let release = self.let_go();
            if failed {
                self.session.abort();
            }
            // A cleanup failure cannot turn uncertain delivery into a safe retry.
            if !err.starts_with("action_unverified:") {
                release?;
            }
            return Err(err);
        }
        Ok("hid-events")
    }

    fn held(&self) -> Vec<String> {
        self.held.names()
    }

    fn release_all(&mut self) -> Result<Vec<String>, String> {
        self.release_with(Held::release_events)
    }

    fn let_go(&mut self) -> Result<Vec<String>, String> {
        self.release_with(Held::let_go_events)
    }
}

// ------------------------------------------------------------------ stop shortcut

const GS: &str = "org.freedesktop.portal.GlobalShortcuts";
const SESSION: &str = "org.freedesktop.portal.Session";
const BUS: &str = "org.freedesktop.DBus";

/// The shortcut monitor has its own bus connection. Queue the signals before
/// BindShortcuts so an immediate activation or revocation cannot be missed.
fn shortcut_signals(conn: &Connection, session: &OwnedObjectPath) -> zbus::Result<(MessageIterator, String)> {
    use zbus::{MatchRule, message::Type};
    let messages = MessageIterator::from(conn);
    let bus = zbus::blocking::fdo::DBusProxy::new(conn)?;
    let signal = || MatchRule::builder().msg_type(Type::Signal);
    bus.add_match_rule(
        signal()
            .sender(BUS)?
            .interface(BUS)?
            .member("NameOwnerChanged")?
            .add_arg(DESTINATION)?
            .build(),
    )?;
    let owner = bus.get_name_owner(DESTINATION.try_into()?)?.to_string();
    bus.add_match_rule(signal().sender(owner.as_str())?.path(OBJECT)?.interface(GS)?.build())?;
    bus.add_match_rule(
        signal()
            .sender(owner.as_str())?
            .path(session.as_str())?
            .interface(SESSION)?
            .member("Closed")?
            .build(),
    )?;
    Ok((messages, owner))
}

fn shortcut_stop(msg: &zbus::Message, owner: &str, session: &OwnedObjectPath) -> bool {
    if msg.message_type() != zbus::message::Type::Signal {
        return false;
    }
    let h = msg.header();
    let sender = h.sender().map(|s| s.as_str());
    let interface = h.interface().map(|i| i.as_str());
    let member = h.member().map(|m| m.as_str());
    let path = h.path().map(|p| p.as_str());
    if (sender, interface, member) == (Some(BUS), Some(BUS), Some("NameOwnerChanged")) {
        return msg
            .body()
            .deserialize::<(&str, &str, &str)>()
            .is_ok_and(|(name, old, _)| name == DESTINATION && old == owner);
    }
    if sender != Some(owner) {
        return false;
    }
    match (interface, member, path) {
        (Some(SESSION), Some("Closed"), Some(p)) => p == session.as_str(),
        (Some(GS), Some("Activated"), Some(OBJECT)) => msg
            .body()
            .deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedValue>)>()
            .is_ok_and(|(handle, id, _, _)| handle == *session && monitor::shortcut_activated(&id).is_some()),
        (Some(GS), Some("ShortcutsChanged"), Some(OBJECT)) => {
            type Shortcuts = Vec<(String, HashMap<String, OwnedValue>)>;
            let Ok((handle, shortcuts)) = msg.body().deserialize::<(OwnedObjectPath, Shortcuts)>() else {
                return true;
            };
            handle == *session
                && !shortcuts.iter().any(|(id, props)| {
                    id == monitor::STOP_SHORTCUT_ID
                        && props
                            .get("trigger_description")
                            .is_some_and(|v| matches!(&**v, Value::Str(s) if !s.as_str().trim().is_empty()))
                })
        }
        _ => false,
    }
}

fn activation(msg: &zbus::Message, owner: &str, session: &OwnedObjectPath) -> Option<Shortcut> {
    let h = msg.header();
    if msg.message_type() != zbus::message::Type::Signal
        || h.sender()?.as_str() != owner
        || h.interface()?.as_str() != GS
        || h.path()?.as_str() != OBJECT
    {
        return None;
    }
    let down = match h.member()?.as_str() {
        "Activated" => true,
        "Deactivated" => false,
        _ => return None,
    };
    let (handle, id, _, _) = msg
        .body()
        .deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedValue>)>()
        .ok()?;
    if handle != *session {
        return None;
    }
    match id.as_str() {
        "freefall-talk" => Some(Shortcut::Talk(down)),
        "freefall-open" if down => Some(Shortcut::Open),
        monitor::STOP_SHORTCUT_ID if down => Some(Shortcut::Stop),
        _ => None,
    }
}

// The binding response and subsequent portal signals arrive on different
// threads. Once either sees Stop, losing it must end the session.
struct BindingPolicy {
    require_stop: AtomicBool,
}

impl BindingPolicy {
    fn new(require_stop: bool) -> Self {
        Self {
            require_stop: require_stop.into(),
        }
    }

    fn retain(&self, keys: &[(String, String)]) -> bool {
        if monitor::bound_trigger(keys).is_ok() {
            self.require_stop.store(true, Ordering::Release);
            return true;
        }
        !self.require_stop.load(Ordering::Acquire)
            && keys
                .iter()
                .any(|(id, key)| matches!(id.as_str(), "freefall-talk" | "freefall-open") && !key.trim().is_empty())
    }
}

fn deliver_key(key: Shortcut, panel: impl FnOnce(Shortcut) -> bool, tx: &Sender<monitor::Signal>) -> bool {
    let sent = panel(key);
    if key == Shortcut::Stop {
        // A panel launched without Stop has no separate stop monitor.
        // Its shortcut event still immediately interrupts input and audio.
        let _ = tx.send(monitor::Signal::Stop);
    }
    sent
}

/// Bind the stop shortcut through the GlobalShortcuts portal and report its
/// activations from a thread: the keys the compositor bound. Fails when the
/// portal backend lacks it or binds no keys.
pub fn start_shortcut_monitor(tx: Sender<monitor::Signal>) -> Result<String, String> {
    bind_shortcuts(tx, None)
}

pub(crate) fn bind_shortcuts(tx: Sender<monitor::Signal>, desktop: Option<Shortcuts>) -> Result<String, String> {
    let mut p = Portal::connect()?;
    // An unsandboxed client must name an app id on the bus before it can bind
    // GlobalShortcuts; GNOME refuses with "An app id is required" (public
    // #906). Registering must be the connection's first portal call, and it
    // is best-effort: older portals have no Registry (monitor::bind_error).
    let app_id = monitor::app_id(std::env::var("FREEFALL_APP_ID").ok());
    let registered = p
        .conn
        .call_method(
            Some(DESTINATION),
            OBJECT,
            Some("org.freedesktop.host.portal.Registry"),
            "Register",
            &(app_id.as_str(), Options::new()),
        )
        .map(|_| ())
        .map_err(e);
    let session = p.create_session(GS)?;
    let (messages, owner) = shortcut_signals(&p.conn, &session).map_err(e)?;
    let token = p.token();
    let mut o = Options::new();
    o.insert("handle_token", Value::from(token.as_str()));
    fn binding<'a>(id: &'static str, description: &'static str, trigger: &'a str) -> (&'static str, Options<'a>) {
        let mut props = Options::new();
        props.insert("description", Value::from(description));
        props.insert("preferred_trigger", Value::from(trigger));
        (id, props)
    }
    let stop = desktop
        .as_ref()
        .map_or(monitor::STOP_SHORTCUT_TRIGGER, |d| d.stop.as_str());
    let mut shortcuts = vec![binding(
        monitor::STOP_SHORTCUT_ID,
        "Stop Freefall (everything it is doing)",
        stop,
    )];
    if let Some(d) = &desktop {
        shortcuts.push(binding("freefall-talk", "Hold to talk to Freefall", &d.talk));
        shortcuts.push(binding("freefall-open", "Open Freefall", &d.open));
    }
    let events = desktop.as_ref().map(|d| d.events.clone());
    // Drain the bounded message queue while the dialog is open. The
    // iterator keeps this dedicated connection alive after binding.
    let policy = std::sync::Arc::new(BindingPolicy::new(desktop.as_ref().is_none_or(|d| d.require_stop)));
    let changes = policy.clone();
    let watched = session.clone();
    let (bound_tx, bound_rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("freefall-stop-shortcut".into())
        .spawn(move || {
            for message in messages {
                let Ok(msg) = message else { break };
                if let Some(events) = &events {
                    if let Some(key) = activation(&msg, &owner, &watched) {
                        if !deliver_key(key, |key| events.shortcut(key), &tx) {
                            break;
                        }
                        continue;
                    }
                    let h = msg.header();
                    if h.sender().is_some_and(|s| s.as_str() == owner)
                        && h.interface().is_some_and(|i| i.as_str() == GS)
                        && h.member().is_some_and(|m| m.as_str() == "ShortcutsChanged")
                        && h.path().is_some_and(|p| p.as_str() == OBJECT)
                        && let Ok((path, keys)) = msg
                            .body()
                            .deserialize::<(OwnedObjectPath, Vec<(String, HashMap<String, OwnedValue>)>)>()
                        && path == watched
                    {
                        let bindings = keys
                            .into_iter()
                            .map(|(id, mut props)| {
                                let key = props
                                    .remove("trigger_description")
                                    .and_then(|v| String::try_from(v).ok())
                                    .unwrap_or_default();
                                (id, key)
                            })
                            .collect::<Vec<_>>();
                        events.shortcut(Shortcut::Changed);
                        Shortcuts::report(&bindings);
                        if !changes.retain(&bindings) {
                            break;
                        }
                        continue;
                    }
                }
                if shortcut_stop(&msg, &owner, &watched) {
                    break;
                }
            }
            // ChannelMonitor reports the disconnected sender as one stop,
            // including when the bus itself disappears.
            freefall_client_core::session::interrupt_input();
            if let Some(events) = events
                && bound_rx.recv() == Ok(true)
            {
                events.shortcut(Shortcut::Lost);
            }
            drop(tx);
        })
        .map_err(|err| format!("shortcut thread: {err}"))?;
    // As in upstream #1916, reuse Plasma's saved bindings on launch.
    // Preserve deliberate unbindings too. Only ask for missing actions.
    let existing = desktop.as_ref().and_then(|_| {
        let list = p.token();
        let opts = Options::from([("handle_token", Value::from(list.as_str()))]);
        p.request(GS, "ListShortcuts", &list, &(ObjectPath::from(&session), opts))
            .ok()
            .and_then(|result| result.get("shortcuts").map(|v| parse_shortcuts(v)))
    });
    let result = if let Some(keys) =
        existing.filter(|keys| shortcuts.iter().all(|(id, _)| keys.iter().any(|(key, _)| key == id)))
    {
        Ok(keys)
    } else {
        p.request(
            GS,
            "BindShortcuts",
            &token,
            &(ObjectPath::from(&session), shortcuts, "", o),
        )
        .map(|results| results.get("shortcuts").map(|v| parse_shortcuts(v)).unwrap_or_default())
    };
    let keep = result.as_ref().is_ok_and(|keys| policy.retain(keys));
    let bound = result.and_then(|keys| {
        if desktop.is_some() {
            Shortcuts::report(&keys);
        }
        monitor::bound_trigger(&keys)
    });
    let _ = bound_tx.send(keep);
    bound.map_err(|err| {
        // Do not leave a blocked signal reader behind after cancellation.
        if !keep {
            let _ = p.conn.close();
        }
        monitor::bind_error(err, &app_id, &registered)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buffer_queued_before_click_keeps_its_presentation_time() {
        let read = Instant::now();
        let click = read - Duration::from_millis(100);
        let now = 120_000_000_000;
        assert!(frame_time(read, now, now - 400_000_000).unwrap() < click);
        assert!(frame_time(read, now, now - 25_000_000).unwrap() > click);
        for invalid in [i64::MIN, 0, now + 1] {
            assert_eq!(frame_time(read, now, invalid), None);
        }
    }

    use zbus::Message;

    const OWNER: &str = ":1.42";
    const HERE: &str = "/org/freedesktop/portal/desktop/session/test/here";
    const OTHER: &str = "/org/freedesktop/portal/desktop/session/test/other";

    #[test]
    fn partial_desktop_bindings_keep_talk_without_claiming_stop() {
        let keys = [
            ("freefall-talk".into(), "Ctrl+Space".into()),
            (monitor::STOP_SHORTCUT_ID.into(), "".into()),
        ];
        assert!(monitor::bound_trigger(&keys).is_err());
        assert!(!BindingPolicy::new(true).retain(&keys));
        assert!(BindingPolicy::new(false).retain(&keys));
        assert!(!BindingPolicy::new(false).retain(&[("freefall-talk".into(), " ".into())]));
    }

    #[test]
    fn partial_talk_rebind_preserves_session_until_stop_is_lost() {
        let mut keys = [
            ("freefall-talk".into(), "Ctrl+Space".into()),
            (monitor::STOP_SHORTCUT_ID.into(), "".into()),
        ];
        let panel = BindingPolicy::new(false);
        let drive = BindingPolicy::new(true);
        assert!(panel.retain(&keys));
        assert!(!drive.retain(&keys));
        keys[0].1 = "Meta+Shift+T".into();
        assert!(panel.retain(&keys));
        assert!(!drive.retain(&keys));
        keys[1].1 = "Meta+Escape".into();
        assert!(panel.retain(&keys));
        let bound = BindingPolicy::new(false);
        assert!(bound.retain(&keys));
        keys[1].1.clear();
        assert!(!panel.retain(&keys));
        assert!(!bound.retain(&keys));
        assert!(!drive.retain(&keys));
    }

    #[test]
    fn stop_added_after_partial_binding_reaches_the_panel() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut keys = Vec::new();
        let mut send = |key| {
            keys.push(key);
            true
        };
        assert!(deliver_key(Shortcut::Stop, &mut send, &tx));
        assert_eq!(rx.try_recv(), Ok(monitor::Signal::Stop));
        drop(rx);
        assert!(deliver_key(Shortcut::Stop, &mut send, &tx));
        assert!(keys == [Shortcut::Stop, Shortcut::Stop]);
    }

    fn stops(msg: Message) -> bool {
        shortcut_stop(&msg, OWNER, &OwnedObjectPath::try_from(HERE).unwrap())
    }

    #[test]
    fn desktop_keys_are_scoped_to_the_portal_owner_and_session() {
        let key = |sender: &str, path: &str, id: &str, edge: &str| {
            let msg = Message::signal(OBJECT, GS, edge)
                .unwrap()
                .sender(sender)
                .unwrap()
                .build(&(ObjectPath::try_from(path).unwrap(), id, 1u64, Options::new()))
                .unwrap();
            activation(&msg, OWNER, &OwnedObjectPath::try_from(HERE).unwrap())
        };
        assert!(key(OWNER, HERE, "freefall-talk", "Activated") == Some(Shortcut::Talk(true)));
        assert!(key(OWNER, HERE, "freefall-talk", "Deactivated") == Some(Shortcut::Talk(false)));
        assert!(key(OWNER, HERE, "freefall-open", "Activated") == Some(Shortcut::Open));
        assert!(key(OWNER, HERE, monitor::STOP_SHORTCUT_ID, "Activated") == Some(Shortcut::Stop));
        assert!(key(OWNER, OTHER, "freefall-talk", "Activated").is_none());
        assert!(key(":1.66", HERE, "freefall-talk", "Activated").is_none());
        assert!(key(OWNER, HERE, "freefall-open", "Deactivated").is_none());
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn both_talk_edges_reach_the_global_shortcut_subscription() {
        let bus = crate::test_bus::TestBus::start();
        let portal = bus.connect();
        portal.request_name(DESTINATION).unwrap();
        let session = OwnedObjectPath::try_from(HERE).unwrap();
        let (messages, owner) = shortcut_signals(&bus.connect(), &session).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for msg in messages {
                let Ok(msg) = msg else { break };
                if let Some(key) = activation(&msg, &owner, &session) {
                    tx.send(key).unwrap();
                    if key == Shortcut::Talk(false) {
                        break;
                    }
                }
            }
        });
        for (edge, down) in [("Activated", true), ("Deactivated", false)] {
            portal
                .emit_signal(
                    None::<&str>,
                    OBJECT,
                    GS,
                    edge,
                    &(
                        ObjectPath::try_from(HERE).unwrap(),
                        "freefall-talk",
                        1u64,
                        Options::new(),
                    ),
                )
                .unwrap();
            assert!(rx.recv_timeout(Duration::from_secs(5)).unwrap() == Shortcut::Talk(down));
        }
    }

    #[test]
    fn changes_must_leave_a_bound_stop_shortcut() {
        let changed = |path: &str, trigger: Option<&str>| {
            let mut shortcuts = Vec::new();
            if let Some(t) = trigger {
                let props = HashMap::from([("trigger_description", Value::from(t))]);
                shortcuts.push((monitor::STOP_SHORTCUT_ID, props));
            }
            Message::signal(OBJECT, GS, "ShortcutsChanged")
                .unwrap()
                .sender(OWNER)
                .unwrap()
                .build(&(ObjectPath::try_from(path).unwrap(), shortcuts))
                .unwrap()
        };
        assert!(stops(changed(HERE, None)));
        assert!(stops(changed(HERE, Some(" "))));
        assert!(!stops(changed(HERE, Some("Ctrl+Alt+X"))));
        assert!(!stops(changed(OTHER, None)));
    }

    #[test]
    fn stop_only_for_our_shortcut_and_session() {
        let activated = |path: &str, id: &str| {
            Message::signal(OBJECT, GS, "Activated")
                .unwrap()
                .sender(OWNER)
                .unwrap()
                .build(&(ObjectPath::try_from(path).unwrap(), id, 1u64, Options::new()))
                .unwrap()
        };
        assert!(stops(activated(HERE, monitor::STOP_SHORTCUT_ID)));
        assert!(!stops(activated(HERE, "other")));
        assert!(!stops(activated(OTHER, monitor::STOP_SHORTCUT_ID)));

        let closed = |path: &str, sender: &str| {
            Message::signal(path, SESSION, "Closed")
                .unwrap()
                .sender(sender)
                .unwrap()
                .build(&Options::new())
                .unwrap()
        };
        assert!(stops(closed(HERE, OWNER)));
        assert!(!stops(closed(OTHER, OWNER)));
        assert!(!stops(closed(HERE, ":1.77")));
    }

    #[test]
    fn portal_exit_or_replacement_ends_the_session() {
        let change = |name: &str, old: &str, new: &str| {
            Message::signal("/org/freedesktop/DBus", BUS, "NameOwnerChanged")
                .unwrap()
                .sender(BUS)
                .unwrap()
                .build(&(name, old, new))
                .unwrap()
        };
        assert!(stops(change(DESTINATION, OWNER, "")));
        assert!(stops(change(DESTINATION, OWNER, ":1.12")));
        assert!(!stops(change(DESTINATION, "", OWNER)));
        assert!(!stops(change("org.example.Other", OWNER, "")));
    }

    #[test]
    fn select_sources_only_requests_an_advertised_embedded_cursor() {
        // Missing on ScreenCast v1, hidden only, or hidden and metadata.
        for modes in [None, Some(1), Some(1 | 4)] {
            let options = source_options("token", true, modes, false, Some("saved"));
            assert_eq!(options["restore_token"], Value::from("saved"));
            assert!(!options.contains_key("cursor_mode"));
            assert_eq!(options["types"], Value::from(portal::SOURCE_WINDOW));
            assert_eq!(options["multiple"], Value::from(false));
        }
        let options = source_options("token", false, Some(1 | 2 | 4), true, Some("saved"));
        assert!(!options.contains_key("restore_token")); // Remote restores on SelectDevices.
        assert_eq!(options["cursor_mode"], Value::from(portal::CURSOR_EMBEDDED));
        assert_eq!(options["types"], Value::from(portal::SOURCE_MONITOR));
    }

    fn streams(props: HashMap<&'static str, Value<'static>>) -> Vec<Stream> {
        parse_streams(&Value::Value(Box::new(Value::from(vec![(99u32, props)]))))
    }

    #[test]
    fn restored_virtual_display_reopens_the_picker_and_only_saves_the_monitor() {
        let dir = std::env::temp_dir().join(format!("freefall-virtual-display-{}", std::process::id()));
        let store = restore::Store::at(dir.clone());
        let key = restore::Key::new(false, None);
        store.save(&key, "virtual").unwrap();
        let (source, restored) = restore::start_with(Some(&store), &key, |token| {
            let (kind, next) = match token {
                Some("virtual") => (4u32, "virtual-again"),
                None => (portal::SOURCE_MONITOR, "monitor"),
                _ => panic!("unexpected token"),
            };
            let grant = streams(HashMap::from([("source_type", Value::from(kind))]));
            validate_source(&grant[0], false)?;
            Ok((kind, Some(next.to_owned())))
        })
        .unwrap();
        assert_eq!(source, portal::SOURCE_MONITOR);
        assert!(!restored);
        assert_eq!(store.load(&key).as_deref(), Some("monitor"));
        store.forget(&key);
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn a_stream_keeps_its_pipewire_serial() {
        let props = HashMap::from([
            ("source_type", Value::from(portal::SOURCE_MONITOR)),
            ("pipewire-serial", Value::from(4242u64)),
        ]);
        let want = Stream {
            node: 99,
            source_type: Some(portal::SOURCE_MONITOR),
            serial: Some(4242),
            ..Default::default()
        };
        assert_eq!(streams(props), vec![want]);
    }

    #[test]
    fn a_stream_without_a_serial_still_parses() {
        let props = HashMap::from([("size", Value::from((1920i32, 1080i32)))]);
        let want = Stream {
            node: 99,
            size: Some([1920, 1080]),
            ..Default::default()
        };
        assert_eq!(streams(props), vec![want]);
    }

    struct EarlyPortal;

    #[zbus::interface(name = "org.freedesktop.portal.ScreenCast")]
    impl EarlyPortal {
        async fn create_session(
            &self,
            options: HashMap<String, OwnedValue>,
            #[zbus(header)] header: zbus::message::Header<'_>,
            #[zbus(connection)] conn: &zbus::Connection,
        ) -> OwnedObjectPath {
            let token = <&str>::try_from(&options["handle_token"]).unwrap();
            let path = portal::request_path(header.sender().unwrap().as_str(), token);
            let results = HashMap::from([("session_handle", Value::from("/session/early"))]);
            // Queue the signal before zbus sends the method reply.
            conn.emit_signal(
                None::<&str>,
                path.as_str(),
                "org.freedesktop.portal.Request",
                "Response",
                &(0u32, results),
            )
            .await
            .unwrap();
            OwnedObjectPath::try_from(path).unwrap()
        }
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn response_before_method_reply_reaches_the_waiter() {
        let bus = crate::test_bus::TestBus::start();
        let service = bus.connect();
        service.object_server().at(OBJECT, EarlyPortal).unwrap();
        service.request_name(DESTINATION).unwrap();
        let mut client = Portal {
            conn: bus.connect(),
            tokens: 0,
            picker_until: None,
        };
        // Bound a missed signal without waiting out the full picker timeout.
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(client.create_session("org.freedesktop.portal.ScreenCast"));
        });
        let session = rx
            .recv_timeout(Duration::from_secs(3))
            .expect("missed early Response")
            .unwrap();
        assert_eq!(session.as_str(), "/session/early");
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn rejected_request_releases_the_bus_connection() {
        use zbus::blocking::fdo::DBusProxy;

        let bus = crate::test_bus::TestBus::start();
        // Own the name on the private bus, but expose no portal methods.
        let service = bus.connect();
        service.request_name(DESTINATION).unwrap();
        let _server = service.object_server();
        let client = Portal {
            conn: bus.connect(),
            tokens: 0,
            picker_until: None,
        };
        let name = client.conn.unique_name().unwrap().to_owned();
        let dbus = DBusProxy::new(&service).unwrap();
        assert!(dbus.name_has_owner(name.clone().into()).unwrap());
        let err = client
            .request("org.freedesktop.portal.ScreenCast", "CreateSession", "test", &())
            .unwrap_err();
        assert!(err.contains("Unknown"), "{err}");
        drop(client);
        // A thread still waiting for Response would keep the name alive.
        for _ in 0..100 {
            if !dbus.name_has_owner(name.clone().into()).unwrap() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("a rejected portal call kept its connection open");
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn failed_create_session_keeps_the_unused_token() {
        let bus = crate::test_bus::TestBus::start();
        let service = bus.connect();
        service.request_name(DESTINATION).unwrap();
        // Own the name but never answer CreateSession.
        let client = Portal {
            conn: crate::bus::connect(bus.connection(), Duration::from_millis(200)).unwrap(),
            tokens: 0,
            picker_until: None,
        };
        let dir = std::env::temp_dir().join(format!("freefall-create-session-{}", std::process::id()));
        let key = restore::Key::new(false, None);
        let store = restore::Store::at(dir.clone());
        store.save(&key, "saved").unwrap();
        let error = client.start_with_store(&key, Some(&store)).err().unwrap();
        assert!(error.contains("timed out"), "{error}");
        assert_eq!(store.load(&key).as_deref(), Some("saved"));
        store.forget(&key);
        std::fs::remove_dir(dir).unwrap();
    }

    struct SilentPortal;

    #[zbus::interface(name = "org.freedesktop.portal.ScreenCast")]
    impl SilentPortal {
        fn create_session(&self) -> OwnedObjectPath {
            OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/test/test").unwrap()
        }
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn timed_out_request_releases_its_bus_connection() {
        use zbus::blocking::fdo::DBusProxy;

        let bus = crate::test_bus::TestBus::start();
        let service = bus.connect();
        service.request_name(DESTINATION).unwrap();
        service.object_server().at(OBJECT, SilentPortal).unwrap();
        let client = Portal {
            conn: bus.connect(),
            tokens: 0,
            picker_until: Some(Instant::now()),
        };
        let name = client.conn.unique_name().unwrap().to_owned();
        let dbus = DBusProxy::new(&service).unwrap();
        assert!(dbus.name_has_owner(name.clone().into()).unwrap());
        let error = client.request(SC, "CreateSession", "test", &()).unwrap_err();
        assert!(error.contains(portal::PICKER_TIMED_OUT), "{error}");
        drop(client);
        for _ in 0..100 {
            if !dbus.name_has_owner(name.clone().into()).unwrap() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("timed-out request kept its bus connection alive");
    }
}

#[cfg(test)]
mod guarded_tests {
    use super::*;

    #[test]
    fn screencast_is_never_a_remote_grant() {
        let stream = Stream {
            size: Some([1200, 800]),
            source_type: Some(portal::SOURCE_MONITOR),
            ..Default::default()
        };
        for devices in [None, Some(1), Some(2), Some(0)] {
            assert!(validate_drive(&stream, devices, false).is_err());
        }
        assert!(validate_drive(&stream, Some(3), true).is_err());
        assert!(validate_drive(&stream, Some(3), false).is_ok());
        let options = source_options("test", false, None, true, Some("old"));
        assert_eq!(options["multiple"], Value::from(true));
        assert!(!options.contains_key("restore_token"));
        assert!(!options.contains_key("persist_mode"));
    }

    #[test]
    fn repaint_burst_waits_for_new_video_within_one_deadline() {
        let video = |pts| {
            FrameRead::Video(
                RawFrame {
                    width: 1,
                    height: 1,
                    stride: 4,
                    format: pixels::PixelFormat::BGRX,
                    data: vec![0; 4],
                },
                pts,
            )
        };
        let mut reads = [video(9), FrameRead::NeedsRepaint, video(10), video(11)].into_iter();
        let mut repaints = 0;
        let next = fresh_video(
            10,
            |_| Ok(reads.next().unwrap()),
            || {
                repaints += 1;
                true
            },
        );
        assert_eq!(next, Ok(video(11)));
        assert_eq!(repaints, 3);

        let mut idle = [video(10), FrameRead::Quiet].into_iter();
        assert_eq!(
            fresh_video(10, |_| Ok(idle.next().unwrap()), || true),
            Ok(FrameRead::NeedsRepaint)
        );
        assert_eq!(
            fresh_video(10, |_| Ok(FrameRead::Quiet), || false),
            Ok(FrameRead::Quiet)
        );
    }

    #[test]
    fn scaled_capture_masks_fields_and_both_manager_positions_before_encoding() {
        let mut pixels = Canvas {
            width: 200,
            height: 100,
            rgb: vec![255; 200 * 100 * 3],
        };
        let before = Evidence {
            scene: 7,
            presented: 12,
            focus: "only local".into(),
            editable: None,
            field: None,
            app: None,
            role: "field",
            hit: None,
            launcher: false,
            secure: true,
            fields: vec![[15., 5., 10., 10.]],
            managers: vec![[25., 5., 10., 10.]],
            drawings: vec![],
            own: vec![[45., 5., 10., 10.]],
        };
        let mut panel = before.clone();
        panel.launcher = true;
        let mut warning = panel.clone();
        warning.scene += 1;
        warning.fields[0][3] += 38.;
        assert!(retry_layer_change(&panel, &warning, 0));
        assert!(retry_layer_change(&warning, &panel, 0));
        assert!(!retry_layer_change(&panel, &warning, 2));
        assert!(!retry_layer_change(&before, &warning, 0));
        warning.focus = "other".into();
        assert!(!retry_layer_change(&panel, &warning, 0));
        let mut after = before.clone();
        after.presented = 15;
        let plan = CapturePlan {
            region: [10., 0., 100., 50.],
            keep: None,
            windows: None,
            hide: vec![],
            target_pid: None,
            hide_password_managers: true,
        };
        // A queued image can show the vault between the sampled positions.
        // Neither endpoint alone covers those pixels.
        after.managers[0][0] = 65.;
        assert!(mask(&mut pixels, &plan, Visibility::default(), &before, &after, None, 14).is_err());
        after.managers = before.managers.clone();
        let mut previous = before.clone();
        previous.managers[0][0] = 35.;
        for stale in [0, 11, 12, 16] {
            assert!(mask(&mut pixels, &plan, Visibility::default(), &before, &after, None, stale).is_err());
        }
        // The first damage after idle is stamped *before* page flip.
        // Its replacement must still be newer than the original probe.
        let retry = retry_baseline(before.clone(), after.clone());
        assert!(mask(&mut pixels, &plan, Visibility::default(), &retry, &after, None, 12).is_err());
        mask(&mut pixels, &plan, Visibility::default(), &retry, &after, None, 15).unwrap();
        after.scene += 1;
        assert!(after.same_target(Some(&before)));
        assert!(!after.matches_frame(Some(&before)));
        assert_eq!(retry_baseline(before.clone(), after.clone()), after);
        assert!(mask(&mut pixels, &plan, Visibility::default(), &before, &after, None, 14).is_err());
        after.scene = before.scene;
        mask(
            &mut pixels,
            &plan,
            Visibility::default(),
            &before,
            &after,
            Some(&previous),
            14,
        )
        .unwrap();
        for x in [12, 32, 52, 72] {
            assert_eq!(pixels.rgb[(200 * 12 + x) * 3], 0);
        }
        assert_eq!(pixels.rgb[(200 * 12 + 94) * 3], 255);
        let jpeg = pixels.jpeg(pixels::JPEG_QUALITY).unwrap();
        assert!(!jpeg.windows(10).any(|s| s == b"only local"));
        let mut layer = before.clone();
        layer.drawings = vec![[55., 5., 10., 10.]];
        let mut idle = before.clone();
        idle.secure = false;
        let mut marked = layer.clone();
        marked.secure = false;
        assert!(!retry_layer_change(&idle, &layer, 0));
        assert!(retry_layer_change(&idle, &marked, 0));
        assert!(retry_layer_change(&marked, &idle, 0));
        assert!(!retry_layer_change(&idle, &marked, 2));
        let mut later = layer.clone();
        later.presented = 15;
        for visible in [true, false] {
            pixels.rgb.fill(255);
            mask(
                &mut pixels,
                &plan,
                Visibility {
                    controls: false,
                    drawings: visible,
                },
                &layer,
                &later,
                None,
                15,
            )
            .unwrap();
            assert_eq!(pixels.rgb[(200 * 12 + 92) * 3], if visible { 255 } else { 0 });
            for x in [12, 32, 72] {
                assert_eq!(pixels.rgb[(200 * 12 + x) * 3], 0);
            }
        }
        after.focus = "new".into();
        assert!(!after.same_target(Some(&before)));
        assert!(
            mask(
                &mut pixels,
                &plan,
                Visibility {
                    controls: true,
                    drawings: false
                },
                &before,
                &after,
                None,
                14
            )
            .is_err()
        );
        after = before.clone();
        after.presented = 15;
        after.fields.clear();
        assert!(
            mask(
                &mut pixels,
                &plan,
                Visibility {
                    controls: true,
                    drawings: false
                },
                &before,
                &after,
                None,
                14
            )
            .is_err()
        );
    }
}

#[cfg(test)]
mod drive_tests {
    use super::*;
    use freefall_client_core::lines::Button;
    use std::sync::{Arc, Mutex};
    struct DevicesOnly {
        selected: std::sync::atomic::AtomicBool,
        devices: u32,
        unexpected_stream: bool,
    }

    async fn respond(
        header: zbus::message::Header<'_>,
        conn: &zbus::Connection,
        options: HashMap<String, OwnedValue>,
        results: Options<'_>,
    ) -> OwnedObjectPath {
        assert!(!options.contains_key("restore_token") && !options.contains_key("persist_mode"));
        let token = <&str>::try_from(&options["handle_token"]).unwrap();
        let path = portal::request_path(header.sender().unwrap().as_str(), token);
        conn.emit_signal(
            None::<&str>,
            path.as_str(),
            "org.freedesktop.portal.Request",
            "Response",
            &(0u32, results),
        )
        .await
        .unwrap();
        OwnedObjectPath::try_from(path).unwrap()
    }

    #[zbus::interface(name = "org.freedesktop.portal.RemoteDesktop")]
    impl DevicesOnly {
        #[zbus(property, name = "version")]
        fn version(&self) -> u32 {
            2
        }

        async fn create_session(
            &self,
            options: HashMap<String, OwnedValue>,
            #[zbus(header)] header: zbus::message::Header<'_>,
            #[zbus(connection)] conn: &zbus::Connection,
        ) -> OwnedObjectPath {
            respond(
                header,
                conn,
                options,
                Options::from([("session_handle", Value::from("/grant"))]),
            )
            .await
        }

        async fn select_devices(
            &self,
            handle: OwnedObjectPath,
            options: HashMap<String, OwnedValue>,
            #[zbus(header)] header: zbus::message::Header<'_>,
            #[zbus(connection)] conn: &zbus::Connection,
        ) -> OwnedObjectPath {
            assert_eq!(handle.as_str(), "/grant");
            assert_eq!(
                u32::try_from(&options["types"]).unwrap(),
                portal::DEVICE_KEYBOARD | portal::DEVICE_POINTER
            );
            self.selected.store(true, std::sync::atomic::Ordering::Relaxed);
            respond(header, conn, options, Options::new()).await
        }

        async fn start(
            &self,
            handle: OwnedObjectPath,
            _parent: &str,
            options: HashMap<String, OwnedValue>,
            #[zbus(header)] header: zbus::message::Header<'_>,
            #[zbus(connection)] conn: &zbus::Connection,
        ) -> OwnedObjectPath {
            assert_eq!(handle.as_str(), "/grant");
            assert!(self.selected.load(std::sync::atomic::Ordering::Relaxed));
            let mut results = Options::from([("devices", Value::from(self.devices))]);
            if self.unexpected_stream {
                results.insert("streams", Value::from(vec![(42u32, Options::new())]));
            }
            respond(header, conn, options, results).await
        }
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn private_drive_requests_only_devices() {
        // There is no ScreenCast interface on this bus.
        for (devices, unexpected_stream, allowed) in [
            (3, false, true),
            (1, false, false),
            (2, false, false),
            (3, true, false),
            (7, false, false),
        ] {
            let bus = crate::test_bus::TestBus::start();
            let service = bus.connect();
            service
                .object_server()
                .at(
                    OBJECT,
                    DevicesOnly {
                        selected: Default::default(),
                        devices,
                        unexpected_stream,
                    },
                )
                .unwrap();
            service.object_server().at("/grant", Grant).unwrap();
            service.request_name(DESTINATION).unwrap();
            let portal = Portal {
                conn: bus.connect(),
                tokens: 0,
                picker_until: Some(Instant::now() + Duration::from_secs(3)),
            };
            let result = portal.start(Some("Editor"), true);
            assert_eq!(result.is_ok(), allowed, "{:?}", result.as_ref().err());
            if let Ok(session) = result {
                assert!(session.fd.is_none());
                session.active().unwrap();
                service.object_server().remove::<Grant, _>("/grant").unwrap();
                assert!(session.active().is_err());
            }
        }
    }

    struct FakePortal(Arc<Mutex<Vec<String>>>);
    #[zbus::interface(name = "org.freedesktop.portal.RemoteDesktop")]
    impl FakePortal {
        fn notify_pointer_motion(&self, _h: OwnedObjectPath, _o: HashMap<String, OwnedValue>, dx: f64, dy: f64) {
            self.0.lock().unwrap().push(format!("relative {dx},{dy}"));
        }
        fn notify_pointer_motion_absolute(
            &self,
            _h: OwnedObjectPath,
            _o: HashMap<String, OwnedValue>,
            node: u32,
            x: f64,
            y: f64,
        ) {
            self.0.lock().unwrap().push(format!("{node}@{x},{y}"));
        }
        fn notify_pointer_button(&self, _h: OwnedObjectPath, _o: HashMap<String, OwnedValue>, button: i32, press: u32) {
            self.0.lock().unwrap().push(format!("button {button} {press}"));
        }
        fn notify_keyboard_keycode(&self, _h: OwnedObjectPath, _o: HashMap<String, OwnedValue>, key: i32, press: u32) {
            self.0.lock().unwrap().push(format!("key {key} {press}"));
        }
        fn notify_pointer_axis_discrete(
            &self,
            _h: OwnedObjectPath,
            _o: HashMap<String, OwnedValue>,
            axis: u32,
            steps: i32,
        ) {
            self.0.lock().unwrap().push(format!("scroll {axis} {steps}"));
        }
    }
    struct FakeGuard(Arc<Mutex<Vec<String>>>);
    #[zbus::interface(name = "ai.freefall.Guard")]
    impl FakeGuard {
        #[zbus(name = "expect")]
        fn expect(&self, kind: u32, code: f64, down: f64, _activity: u64) -> Vec<String> {
            self.0.lock().unwrap().push(format!("expect {kind} {code} {down}"));
            vec!["1".into()]
        }
        #[zbus(name = "delivered")]
        fn delivered(&self) -> Vec<String> {
            self.0.lock().unwrap().push("delivered".into());
            vec!["1".into()]
        }
    }
    struct Grant;
    #[zbus::interface(name = "org.freedesktop.portal.Session")]
    impl Grant {
        #[zbus(property, name = "version")]
        fn version(&self) -> u32 {
            1
        }
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn scaled_click_drag_scroll_typing_and_revocation() {
        let bus = crate::test_bus::TestBus::start();
        let service = bus.connect();
        let posted = Arc::new(Mutex::new(Vec::new()));
        service.object_server().at(OBJECT, FakePortal(posted.clone())).unwrap();
        service.object_server().at("/grant", Grant).unwrap();
        service.request_name(DESTINATION).unwrap();
        let s = PortalSession {
            conn: bus.connect(),
            handle: OwnedObjectPath::try_from("/grant").unwrap(),
            stream: Stream {
                node: 8,
                position: Some([-100, 0]),
                size: Some([100, 80]),
                source_type: Some(portal::SOURCE_MONITOR),
                ..Default::default()
            },
            #[cfg(feature = "pipewire")]
            others: Vec::new(),
            fd: None,
        };
        let mut held = Held::default();
        let keyboard = Keyboard::load(
            ["97", "30", "0", "65", "30", "1", "65505", "42", "0"]
                .map(String::from)
                .to_vec(),
        )
        .unwrap();
        let text = |s: &str| PlannedEvent::Unicode { text: s.into() };

        assert!(keyboard.prepare(&[text("a?")], &held).is_err());
        assert_eq!(keyboard.prepare(&[text("A")], &held).unwrap().len(), 3);
        let events = [
            PlannedEvent::MouseMove { x: -90., y: 15. },
            PlannedEvent::MouseDown { button: Button::Left },
            PlannedEvent::MouseMove { x: -80., y: 30. },
            PlannedEvent::MouseUp { button: Button::Left },
            PlannedEvent::Scroll { dx: 0, dy: 1 },
            PlannedEvent::Unicode { text: "a".into() },
        ];
        guarded_post(&mut held, &events, |_, _| s.active(), |op| notify_op(&s, &keyboard, op)).unwrap();
        assert!(held.is_empty());
        let actual = posted.lock().unwrap().clone();
        assert_eq!(&actual[..4], ["8@10,15", "button 272 1", "8@20,30", "button 272 0"]);
        assert!(actual[4].starts_with("scroll 0 "));
        assert_eq!(&actual[5..], ["key 30 1", "key 30 0"]);
        service
            .object_server()
            .at("/FreefallGuard", FakeGuard(posted.clone()))
            .unwrap();
        let mut remote = RemoteInput {
            session: Rc::new(s),
            guard: Rc::new(Guard::fixture(
                bus.connect(),
                service.unique_name().unwrap().to_string(),
            )),
            keyboard,
            held: Held::default(),
            held_since: 0,
        };
        remote.held.apply(&PlannedEvent::KeyDown { key: "shift".into() });
        remote.release_all().unwrap();
        let s = &remote.session;
        let keyboard = &remote.keyboard;
        post_checked(
            s,
            keyboard,
            &remote.guard,
            Op::Key {
                keysym: 97,
                press: true,
            },
        )
        .unwrap();
        post_checked(
            s,
            keyboard,
            &remote.guard,
            Op::Key {
                keysym: 97,
                press: false,
            },
        )
        .unwrap();
        let actual = posted.lock().unwrap().clone();
        assert_eq!(
            &actual[7..],
            [
                "expect 4 42 0",
                "key 42 0",
                "delivered",
                "expect 4 30 1",
                "key 30 1",
                "delivered",
                "expect 4 30 0",
                "key 30 0",
                "delivered"
            ]
        );
        let mut guard = Guard::fixture(bus.connect(), service.unique_name().unwrap().to_string());
        guard.private = Some(TargetBinding { pid: 2, start_time: 1 });
        let destination = Op::Motion { x: -90., y: 15. };
        guard.motion_origin.set(Some((-90., 15.)));
        post_checked(s, keyboard, &guard, destination.clone()).unwrap();
        assert_eq!(*posted.lock().unwrap(), actual);
        guard.motion_origin.set(Some((-80., 10.)));
        post_checked(s, keyboard, &guard, destination).unwrap();
        let actual = posted.lock().unwrap().clone();
        assert_eq!(&actual[16..], ["expect 1 -90 15", "relative -10,5", "delivered"]);
        service.object_server().remove::<Grant, _>("/grant").unwrap();
        assert!(guarded_post(&mut held, &events, |_, _| s.active(), |op| notify_op(s, keyboard, op)).is_err());
        assert_eq!(*posted.lock().unwrap(), actual);
    }

    #[test]
    fn mixed_text_uses_one_edit_and_shortcuts_stay_on_the_portal() {
        let keyboard = Keyboard::load(["97", "30", "0"].map(String::from).to_vec()).unwrap();
        let mut held = Held::default();
        let text = |s: &str| PlannedEvent::Unicode { text: s.into() };
        assert_eq!(
            keyboard.direct_text(&[text("aé e\u{301}新🙂")], &held),
            Some("aé e\u{301}新🙂")
        );
        assert_eq!(keyboard.direct_text(&[text("a")], &held), None);
        let key = PlannedEvent::KeyDown { key: "a".into() };
        assert_eq!(keyboard.direct_text(std::slice::from_ref(&key), &held), None);
        held.apply(&key);
        assert_eq!(keyboard.direct_text(&[text("a🙂")], &held), None);
        assert!(keyboard.prepare(&[text("a🙂")], &held).is_err());
    }

    #[test]
    fn drag_cleanup_never_moves_after_takeover_even_after_poll() {
        assert!(may_return_pointer(7, 7));
        assert!(!may_return_pointer(7, 8));
    }

    #[test]
    fn interrupted_unicode_and_uncertain_delivery_release_before_next_character() {
        for lost in [false, true] {
            let mut n = 0;
            let mut posted = Vec::new();
            let result = guarded_post(
                &mut Held::default(),
                &[PlannedEvent::Unicode { text: "ab".into() }],
                |_, _| {
                    n += 1;
                    if n == 2 { Err("takeover".into()) } else { Ok(()) }
                },
                |op| {
                    posted.push(op);
                    if lost && posted.len() == 1 {
                        Err("timeout".into())
                    } else {
                        Ok(())
                    }
                },
            );
            assert!(result.unwrap_err().starts_with("action_unverified:"));
            assert_eq!(
                posted,
                [
                    Op::Key {
                        keysym: 97,
                        press: true
                    },
                    Op::Key {
                        keysym: 97,
                        press: false
                    }
                ]
            );
        }
    }
}
