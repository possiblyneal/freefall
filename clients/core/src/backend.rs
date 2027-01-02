//! The OS seams. Each client implements these for its platform; `fakes`
//! implements them for tests on any OS.

use crate::plan::PlannedEvent;
use crate::privacy::{AxNode, CapturePlan, ProcessProbe, TargetBinding, WindowInfo};
use crate::protocol::{AxElement, DisplayInfo, Mode};

/// One encoded frame.
#[derive(Debug, Clone)]
pub struct Frame {
    /// When a buffered source acquired these pixels. Synchronous grabs use the session clock.
    pub captured: Option<std::time::Instant>,
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// The process the pixels came from: Some(binding) for a Private-mode
    /// frame built only from that process's windows, None for full screen.
    pub owner: Option<TargetBinding>,
    /// Region-delta capture: Some([x, y, w, h]) when `jpeg` holds only this
    /// region of the full frame, in frame pixels; None when it holds the
    /// whole frame.
    pub delta: Option<[u32; 4]>,
    /// The client's `changed_rect` for `media.frame.meta`: [] for an
    /// unchanged heartbeat, the whole frame for the first frame or a new
    /// size, else the box that changed. None: not reported, as before.
    pub changed_rect: Option<Vec<i64>>,
}

/// Role-only desktop evidence. Geometry is in global logical points.
#[derive(Clone, Debug)]
pub struct DesktopContext {
    pub app: String,
    pub role: String,
    pub pointer: Option<crate::protocol::Point>,
    pub hit: Option<(String, [f64; 4])>,
}
pub trait Capture {
    /// Optional compositor evidence for routing ordinary web links locally.
    fn foreground_process(&self) -> Option<TargetBinding> {
        None
    }

    /// Local comparison only. Re-read before insertion, including after returning from the panel.
    fn editable_focus_identity(&mut self) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn supports_context(&self) -> bool {
        false
    }
    /// Verify the supplied frame identity against live focus and the front window.
    /// None as the point requests the compositor's current pointer.
    fn desktop_context(&mut self, _identity: &str, _point: Option<(f64, f64)>) -> Option<DesktopContext> {
        None
    }

    /// Return whether the capture backend can include the drawing layer.
    fn set_visibility(&mut self, _controls: bool, _drawings: bool) -> bool {
        false
    }
    /// A capture privacy check failed. Send no frame, table or input until recovery.
    fn privacy_hold(&self) -> Option<&'static str> {
        None
    }
    /// Discard stale buffers and request damage for a new desktop connection.
    fn request_fresh_frame(&mut self) {}
    /// A verified static stream has no new buffer to encode.
    fn unchanged(&self) -> bool {
        false
    }
    /// Verified current focus and areas reserved for controls or masked content.
    /// A backend without compositor evidence cannot place an overlay.
    fn visual_context(&self) -> Option<(String, Vec<[f64; 4]>)> {
        None
    }
    /// Global bounds of the verified active client for Private Guide.
    fn private_visual_bounds(&self) -> Option<[f64; 4]> {
        None
    }
    /// Local-only focus identity associated with the last masked frame.
    fn frame_focus_identity(&self) -> Option<String> {
        None
    }
    fn focus_identity(&mut self) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn focused_password(&self) -> Option<bool> {
        None
    }
    fn user_press(&self) -> Option<u64> {
        None
    }
    fn user_events(&self, _t: f64) -> Vec<crate::safety::UserEvent> {
        Vec::new()
    }
    /// Re-read the display layout before bounds are used for a frame
    /// (#748). Default: no-op for backends that already read live
    /// coordinates (X11) or cannot change (portal snapshots). The session
    /// calls this at the top of every capture cycle.
    fn refresh(&mut self) {}
    fn displays(&self) -> Vec<DisplayInfo>;
    /// `[x, y, w, h]` of a display in global points.
    fn display_bounds(&self, display: u32) -> Option<[f64; 4]>;
    /// Top-level windows with their owning process (for Private mode).
    fn windows(&self) -> Vec<WindowInfo>;
    /// On-screen windows of password managers (`privacy::is_password_manager`),
    /// `[x, y, w, h]` in global points: `grab` blacks them out when the plan
    /// lists them. Default: none, for a backend that cannot list windows
    /// (the Wayland portal hands over finished frames).
    fn password_manager_windows(&self) -> Vec<[f64; 4]> {
        Vec::new()
    }
    /// Private mode: password manager windows when only `target_pid`'s own
    /// windows can cover its vaults. Default: same as `password_manager_windows`.
    fn password_manager_windows_for(&self, _target_pid: Option<u32>) -> Vec<[f64; 4]> {
        self.password_manager_windows()
    }
    /// Capture what `plan` allows: its region, masked to `plan.keep` when set,
    /// with `plan.hide` blacked out (`privacy::black_out`) before encoding.
    /// Windows: Windows.Graphics.Capture (per window in Private mode).
    /// Linux: X11 per-window capture, or the ScreenCast portal on Wayland.
    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String>;
    /// Force a new full frame after a hold or change of scope.
    fn reset_delta(&mut self) {}
    /// Whether this backend can send region-delta frames ([`Capture::grab_changed`]).
    /// Default: no.
    fn supports_delta(&self) -> bool {
        false
    }
    /// Capture what `plan` allows, as a region delta when the backend supports
    /// it: Ok(None) when nothing changed since the last frame (the session
    /// sends nothing), else the frame, with `Frame::delta` set when only that
    /// region is encoded and `Frame::changed_rect` saying where it changed.
    /// Default: [`Capture::grab`] (a full frame, no delta).
    fn grab_changed(&mut self, display: u32, plan: &CapturePlan) -> Result<Option<Frame>, String> {
        self.grab(display, plan).map(Some)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum AxAction {
    Press,
    Focus,
    Insert(String),
}

/// Local Background editing. Binding a field never requests keyboard focus.
pub enum FieldEdit<'a> {
    Bind,
    /// A Background answer may be inserted into an empty field too.
    Destination,
    Answer(&'a str),
    /// Validate the entire range for local replacement. Leave PRIMARY untouched.
    SelectAll,
    Replace(&'a str),
}

#[derive(Clone, Copy, Debug)]
pub enum RangeEdit {
    Scroll(i64),
    Position(f64),
}

pub trait Accessibility {
    fn adjust(&mut self, _target: TargetBinding, _element: &AxElement, _edit: RangeEdit) -> Result<(), String> {
        Err("bad_command: unsupported range control".into())
    }

    /// Local only. Distinguish identical-looking controls recreated between reads.
    fn identity(&self, _element: &AxElement) -> Option<String> {
        None
    }

    fn edit_field(&mut self, _target: TargetBinding, _element: &AxElement, _edit: FieldEdit<'_>) -> Result<(), String> {
        Err("background_focus: no local field binding".into())
    }

    /// The bound target's accessibility tree, rects in pixels of the frame
    /// that shows `region` at `frame` size. Reads only that process.
    /// Windows: UI Automation. Linux: AT-SPI.
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String>;
    /// Guidance when the most recent tree yielded no Background controls.
    fn empty_table_hint(&self) -> Option<&'static str> {
        None
    }
    /// Act on an element without the pointer (invoke, focus, set value).
    /// Returns the `observed.via` value: ax-press, ax-focus, ax-insert, ax-value.
    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String>;
}

/// What a typed text line's read-back told (`observed.verified`, public #3454).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypedCheck {
    /// A fresh read of the target control shows the typed text.
    Verified,
    /// The text went out, but nothing showed that it arrived; the reason is
    /// `observed.unverified` (a short code, never field or typed text).
    Unverified(&'static str),
}

/// Resolve and optionally launch a target. The last app id belongs only to this task.
pub type Opener = fn(
    &str,
    Mode,
    bool,
    Option<TargetBinding>,
    &mut Option<String>,
    &dyn Fn() -> Option<TargetBinding>,
    &dyn Fn(std::time::Instant) -> Result<(), String>,
) -> Result<&'static str, String>;

pub trait Input {
    /// Recheck desktop-specific authority after lookup and before dispatch.
    fn check_open(&self, _mode: Mode, _deadline: std::time::Instant) -> Result<(), String> {
        Ok(())
    }

    fn opener(&self) -> Option<Opener> {
        None
    }
    /// An accessibility-only backend may offer a narrower route for a bound process.
    fn opener_for(&self, _target: Option<TargetBinding>, _name: &str) -> Option<Opener> {
        self.opener()
    }
    /// `input_backend` in session.create.
    fn name(&self) -> &'static str;
    /// The read-back of the text the last `post` typed: `None` when it typed
    /// none, when the target is a password field (never read), or when this
    /// backend does not read typed text back. Taken once per post.
    fn take_typed_check(&mut self) -> Option<TypedCheck> {
        None
    }
    /// Post events. Background mode delivers to `target` only (no pointer
    /// takeover); drive mode posts system input. Returns `observed.via`.
    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String>;
    /// Keys and buttons the agent holds down now (`plan::Held::names`). A
    /// backend that posts system input tracks them, leaves them out of its
    /// "user holds a modifier" check, and lets go of them in `release_all`.
    fn held(&self) -> Vec<String> {
        Vec::new()
    }
    /// Let go of everything the agent holds; returns what was released. The
    /// session calls it on Esc twice, user takeover, a failed post, `release
    /// all` and exit. A backend whose post fails part way through also
    /// releases before returning the error.
    fn release_all(&mut self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }
    /// Let go as a stop does (Esc twice, takeover, a failed post, exit): a
    /// held mouse button first goes back to where it went down
    /// (`Held::let_go_events`), so the control it was dragged onto does not
    /// fire. Backends that hold a button override it.
    fn let_go(&mut self) -> Result<Vec<String>, String> {
        self.release_all()
    }
    /// Frame `seq` went out in full-screen Drive mode, where pointer input
    /// goes to whatever window is under the point. A backend that checks
    /// pointer lines against their frame (`check_frame`) remembers the
    /// windows and controls on screen now; it may forget frames before
    /// `oldest_kept`, which the session no longer maps.
    fn frame_sent(&mut self, _seq: u32, _oldest_kept: u32) {}
    /// Full-screen Drive mode, before a pointer line planned on frame `seq`
    /// is posted: `Err("stale_target")` when the window or control under one
    /// of its points is not the one that was there when `seq` went out, or
    /// when that is unknown. Nothing is posted then; the brain waits for a
    /// newer frame and plans again. Default: no check.
    fn check_frame(&mut self, _seq: u32, _events: &[PlannedEvent]) -> Result<(), String> {
        Ok(())
    }
}

/// Every OS seam a client needs, boxed so the session is OS-neutral.
pub struct Backends {
    pub capture: Box<dyn Capture>,
    pub ax: Box<dyn Accessibility>,
    pub input: Box<dyn Input>,
    pub probe: Box<dyn ProcessProbe>,
}
