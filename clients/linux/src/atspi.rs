//! AT-SPI accessibles to the core's normalized nodes, and the walk over one
//! application's tree.
//!
//! The walk is pure over [`Source`]: the real source talks D-Bus
//! (`atspi_dbus`, Linux only), tests use a scripted one. Rules it keeps:
//!
//! - Only the application whose D-Bus connection pid is the bound target
//!   (and whose /proc start time matches) is walked. Other applications'
//!   trees are never read: for them only the pid of the connection is asked.
//! - Password text is never read: no Text call is made on it, and nothing
//!   under it is walked or listed. The field itself is listed by role and
//!   frame only (`privacy::SECURE_ROLE`), and whether it has focus is read
//!   from its state set, so typing into it can be refused without a yes.
//! - Hidden subtrees (no SHOWING state) are skipped, and the walk is capped.

use std::collections::HashMap;

use freefall_client_core::privacy::{AxNode, ProcessProbe, SECURE_ROLE, TargetBinding};

/// AT-SPI role name (Accessible.GetRoleName) to a normalized role. The second
/// value is true for protected text, listed by role and frame only.
pub fn role(name: &str) -> (&'static str, bool) {
    match name {
        "password text" => ("field", true),
        "push button" | "toggle button" | "button" => ("button", false),
        "text" | "entry" | "editbar" | "search box" | "text box" => ("field", false),
        "terminal" => ("terminal", false), // not a text field for the focus floor: Return runs a command
        "link" => ("link", false),
        "page tab" | "tab" => ("tab", false),
        "menu item" | "check menu item" | "radio menu item" => ("menuitem", false),
        "table cell" => ("cell", false),
        "list item" | "table row" | "tree item" => ("row", false),
        "check box" | "checkbox" | "switch" => ("checkbox", false),
        "radio button" | "radio" => ("radio", false),
        "combo box" => ("combobox", false),
        "slider" | "scroll bar" | "spin button" => ("slider", false),
        "label" | "static" | "paragraph" | "heading" | "caption" => ("text", false),
        "image" | "icon" => ("image", false),
        "frame" | "window" | "dialog" => ("window", false),
        _ => ("group", false),
    }
}

/// ATSPI_ROLE_PASSWORD_TEXT in AtspiRole (the numeric role, checked as well
/// as the name so a translated role name can not hide a password field).
pub const ROLE_PASSWORD_TEXT: u32 = 40;

/// AtspiRole values of a dialog, an alert and a file chooser: containers
/// whose title and text are the context of the buttons in them (checked as
/// well as the role names, which can be translated).
pub const ROLE_ALERT: u32 = 2;
pub const ROLE_DIALOG: u32 = 16;
pub const ROLE_FILE_CHOOSER: u32 = 19;

/// A dialog, alert or file chooser, by numeric role or role name. Web
/// dialogs (role="dialog", role="alertdialog") map to these in browsers.
pub fn is_dialog(role: u32, role_name: &str) -> bool {
    matches!(role, ROLE_ALERT | ROLE_DIALOG | ROLE_FILE_CHOOSER) || is_dialog_name(role_name)
}

fn is_dialog_name(role_name: &str) -> bool {
    matches!(role_name, "dialog" | "alert" | "file chooser")
}

/// AtspiStateType bits used here.
pub mod state {
    pub const ACTIVE: u32 = 1;
    pub const EDITABLE: u32 = 7;
    pub const ENABLED: u32 = 8;
    pub const FOCUSED: u32 = 12;
    pub const SENSITIVE: u32 = 24;
    pub const SHOWING: u32 = 25;
    pub const VISIBLE: u32 = 30;
}

/// Whether `bit` is set in an AT-SPI state set (`au`, 32 states per word).
pub fn has_state(states: &[u32], bit: u32) -> bool {
    states
        .get((bit / 32) as usize)
        .is_some_and(|w| w & (1 << (bit % 32)) != 0)
}

#[derive(Debug, Clone, Default)]
pub struct Accessible {
    pub role_name: String,
    pub name: String,
    pub description: String,
    /// Text interface contents; never read for protected text.
    pub text: Option<String>,
    /// STATE_ENABLED / STATE_SENSITIVE.
    pub enabled: bool,
    /// STATE_FOCUSED.
    pub focused: bool,
    /// Component.GetExtents mapped to frame pixels by the backend.
    pub rect: [i64; 4],
    /// A dialog, alert or file chooser by its numeric role (`is_dialog`);
    /// the role name is checked in `to_ax` too.
    pub dialog: bool,
    pub children: Vec<Accessible>,
}

/// Every accessible of one application shares its process, so the backend
/// passes the application's binding (D-Bus connection pid plus /proc start
/// time); the tree of any other application is never walked.
pub fn to_ax(a: &Accessible, app: TargetBinding) -> AxNode {
    let (role, secure) = role(&a.role_name);
    AxNode {
        role: role.to_string(),
        title: some(&a.name),
        label: some(&a.description),
        placeholder: None,
        id: None,
        value: if secure { None } else { a.text.clone() },
        enabled: a.enabled,
        secure,
        focused: a.focused,
        owner: Some(app),
        rect: a.rect,
        dialog: !secure && (a.dialog || is_dialog_name(&a.role_name)),
        offscreen: false,
        first_read: false,
        children: if secure {
            Vec::new()
        } else {
            a.children.iter().map(|c| to_ax(c, app)).collect()
        },
    }
}

fn some(s: &str) -> Option<String> {
    (!s.trim().is_empty()).then(|| s.to_string())
}

// ------------------------------------------------------------------ the walk

/// An accessible object: D-Bus unique name of its application plus object path.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ObjRef {
    pub bus: String,
    pub path: String,
}

/// What one Accessible call batch returns for a node.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NodeInfo {
    pub role: u32,
    pub role_name: String,
    pub name: String,
    pub description: String,
    pub states: Vec<u32>,
    pub interfaces: Vec<String>,
    /// Component.GetExtents in the source coordinate system, when it has Component.
    pub extents: Option<[i32; 4]>,
}

impl NodeInfo {
    pub fn secure(&self) -> bool {
        self.role == ROLE_PASSWORD_TEXT || role(&self.role_name).1
    }
    pub fn has(&self, iface: &str) -> bool {
        self.interfaces
            .iter()
            .any(|i| i == iface || i.rsplit('.').next() == Some(iface))
    }
}

/// The D-Bus side of AT-SPI. The walk calls `text` only for nodes that are
/// not password text.
pub trait Source {
    /// Wayland exposes only window-relative positions for a shared window.
    fn window_relative(&self) -> bool {
        false
    }
    /// Applications registered with the AT-SPI registry (their root objects).
    fn apps(&mut self) -> Result<Vec<ObjRef>, String>;
    /// Unix pid of the D-Bus connection that owns `bus`.
    fn pid(&mut self, bus: &str) -> Option<u32>;
    /// Some toolkits keep FOCUSED on a control when its window loses the keyboard.
    fn focus_requires_active_window(&mut self, _app: &ObjRef) -> bool {
        false
    }
    fn info(&mut self, obj: &ObjRef) -> Result<NodeInfo, String>;
    fn children(&mut self, obj: &ObjRef) -> Result<Vec<ObjRef>, String>;
    /// Text interface contents, at most `max` characters.
    fn text(&mut self, obj: &ObjRef, max: i32) -> Option<String>;
    /// Application name (the root accessible's Name), for `--private`.
    fn app_name(&mut self, app: &ObjRef) -> Option<String> {
        self.info(app).ok().map(|i| i.name)
    }
    /// Action.DoAction on the first action named in `preferred`. An element
    /// with none of them is refused: action 0 could be anything.
    fn do_action(&mut self, obj: &ObjRef, preferred: &[&str]) -> Result<(), String>;
    fn grab_focus(&mut self, obj: &ObjRef) -> Result<(), String>;
    fn adjust(&mut self, _obj: &ObjRef, _edit: freefall_client_core::backend::RangeEdit) -> Result<(), String> {
        Err("bad_command: range editing unavailable".into())
    }
    fn edit_field(
        &mut self,
        _obj: &ObjRef,
        _value: &str,
        _edit: freefall_client_core::backend::FieldEdit<'_>,
    ) -> Result<(), String> {
        Err(crate::ax::INSERT_UNAVAILABLE.into())
    }
    /// EditableText.InsertText at the caret (the end when there is none).
    fn insert_text(&mut self, obj: &ObjRef, value: &str, text: &str) -> Result<(), String>;
}

pub const MAX_NODES: usize = 3000;
pub const MAX_DEPTH: usize = 48;
pub const MAX_TEXT: i32 = 500;
// Chromium exposes doDefault even on static text. Only allow it as
// a last resort on roles that represent actionable controls.
const CONTROL_ACTIONS: [&str; 7] = ["click", "press", "activate", "toggle", "jump", "open", "dodefault"];

pub fn press_actions(role: &str) -> &'static [&'static str] {
    match role {
        "button" | "link" | "tab" | "menuitem" | "checkbox" | "radio" => &CONTROL_ACTIONS,
        _ => &CONTROL_ACTIONS[..CONTROL_ACTIONS.len() - 1],
    }
}

/// The most actions read from one element: each is a D-Bus call, and an
/// element offers a handful (a button 1, a check box 2).
pub const MAX_ACTIONS: usize = 32;

/// Index of the first `preferred` action of an element with `count`
/// actions (Action.NActions), matched on each action's untranslated name
/// (Action.GetName). GetLocalizedName gives the desktop language's name
/// ("Klicken" in German, "clicar" in Portuguese), which never matches the
/// English list. `untranslated(i)` is None when GetName fails; only then is
/// that index's `localized(i)` asked. Actions past [`MAX_ACTIONS`] are not read.
///
/// Never Action.GetActions: on Ubuntu 22.04 at-spi2-atk 2.38 writes its
/// a(sss) reply wrongly and libdbus aborts the application, so every press
/// on a GTK3 window crashed it.
pub fn press_action_index(
    count: usize,
    mut untranslated: impl FnMut(i32) -> Option<String>,
    mut localized: impl FnMut(i32) -> Option<String>,
    preferred: &[&str],
) -> Option<i32> {
    let names: Vec<String> = (0..count.min(MAX_ACTIONS) as i32)
        .map(|i| {
            untranslated(i)
                .or_else(|| localized(i))
                .unwrap_or_default()
                .to_lowercase()
        })
        .collect();
    preferred
        .iter()
        .find_map(|p| names.iter().position(|n| n == p))
        .map(|i| i as i32)
}

/// One listed element and the object it came from (for acting on it).
#[derive(Debug, Clone, PartialEq)]
pub struct Listed {
    pub role: String,
    pub title: Option<String>,
    pub label: Option<String>,
    pub rect: [i64; 4],
    pub obj: ObjRef,
    pub focused: bool,
    /// The field bit rechecked before an edit, even in an inactive Chromium window.
    pub field_focused: bool,
}

/// Screen extents to pixels of a frame that shows `region` at `frame` size.
pub fn to_frame(e: [i32; 4], region: [f64; 4], frame: [u32; 2]) -> [i64; 4] {
    let sx = frame[0] as f64 / region[2];
    let sy = frame[1] as f64 / region[3];
    [
        ((e[0] as f64 - region[0]) * sx).round() as i64,
        ((e[1] as f64 - region[1]) * sy).round() as i64,
        (e[2] as f64 * sx).round() as i64,
        (e[3] as f64 * sy).round() as i64,
    ]
}

// Find the first pixel whose center reaches each clipped edge. Inverting
// the scale can round a center on the boundary into the neighboring window.
// Use the dispatch mapping, including its global origin, for both axes.
fn visual_rect(rect: [i32; 4], window: [i32; 4], region: [f64; 4], frame: [u32; 2]) -> [i64; 4] {
    let map = freefall_client_core::plan::Mapping { region, frame };
    let axis = |i: usize| {
        let edge = |p: i32| {
            let boundary = f64::from(window[i]) + f64::from(p.clamp(0, window[i + 2]));
            let (mut low, mut high) = (0, i64::from(frame[i]));
            while low < high {
                let mid = low + (high - low) / 2;
                let mut pixel = [0, 0];
                pixel[i] = mid;
                let Ok((x, y)) = map.to_global(pixel[0], pixel[1]) else {
                    return 0;
                };
                if [x, y][i] < boundary {
                    low = mid + 1;
                } else {
                    high = mid;
                }
            }
            low
        };
        let start = edge(rect[i]);
        let end = edge(rect[i].saturating_add(rect[i + 2].max(0)));
        (start, end - start)
    };
    let (x, w) = axis(0);
    let (y, h) = axis(1);
    [x, y, w, h]
}

/// The bound target's application roots: only connections whose pid is the
/// target and whose process start time still matches.
pub fn target_apps(
    src: &mut dyn Source,
    target: TargetBinding,
    probe: &dyn ProcessProbe,
) -> Result<Vec<ObjRef>, String> {
    let mut out = Vec::new();
    for app in src.apps()? {
        if src.pid(&app.bus) == Some(target.pid) && probe.start_time(target.pid) == Some(target.start_time) {
            out.push(app);
        }
    }
    Ok(out)
}

pub(crate) enum Placement<'a> {
    Single(Option<&'a ObjRef>),
    Visual(&'a crate::window::Layout),
}
struct Walk<'a> {
    placement: Placement<'a>,
    src: &'a mut dyn Source,
    target: TargetBinding,
    probe: &'a dyn ProcessProbe,
    /// Every bus name met so far, and whether it is the target's.
    buses: HashMap<String, bool>,
    region: [f64; 4],
    frame: [u32; 2],
    nodes: usize,
    windows: usize,
    incomplete_windows: bool,
    visual_window: Option<[i32; 4]>,
    listed: Vec<Listed>,
}

impl Walk<'_> {
    /// A child can live on another connection (an embedded plug, a
    /// misbehaving toolkit): it is walked only when that connection's pid
    /// is the target too.
    fn owned_by_target(&mut self, bus: &str) -> bool {
        if let Some(ok) = self.buses.get(bus) {
            return *ok;
        }
        let ok = self.src.pid(bus) == Some(self.target.pid)
            && self.probe.start_time(self.target.pid) == Some(self.target.start_time);
        self.buses.insert(bus.to_string(), ok);
        ok
    }

    fn node(&mut self, obj: &ObjRef, depth: usize, focus_allowed: bool) -> Option<Accessible> {
        // A large first window must not hide a second one from the
        // ambiguity check, even if we hit the traversal budget.
        if depth > MAX_DEPTH || self.nodes >= MAX_NODES {
            self.incomplete_windows |= depth <= 1;
            return None;
        }
        self.nodes += 1;
        let Ok(info) = self.src.info(obj) else {
            self.incomplete_windows |= depth <= 1;
            return None;
        };
        // The application root has no SHOWING state; below it, hidden
        // subtrees (other tabs, closed menus) are skipped.
        if depth > 0 && !has_state(&info.states, state::SHOWING) {
            return None;
        }
        if depth == 1 && self.src.window_relative() {
            match self.placement {
                Placement::Visual(layout) => {
                    let layout = layout.borrow();
                    let Some(&[left, top, width, height]) = layout.get(obj) else {
                        self.incomplete_windows = true;
                        return None;
                    };
                    if info.extents != Some([0, 0, width, height]) {
                        self.incomplete_windows = true;
                        return None;
                    }
                    self.windows += 1;
                    self.visual_window = Some([left, top, width, height]);
                }
                Placement::Single(pinned) => {
                    if pinned.is_some_and(|root| root != obj) {
                        self.incomplete_windows = true;
                        return None;
                    }
                    // The portal may report physical pixels or omit its size.
                    // Scale from the logical top-level allocation instead.
                    self.windows += 1;
                    let [_, _, w, h] = info.extents.unwrap_or_default();
                    let [fw, fh] = self.frame.map(f64::from);
                    // Allow pixel rounding at fractional scale, but never stretch
                    // a window across a differently proportioned video buffer.
                    if w <= 0
                        || h <= 0
                        || fw == 0.
                        || fh == 0.
                        || (fw * f64::from(h) - fh * f64::from(w)).abs() > f64::from(w.max(h))
                    {
                        self.incomplete_windows = true;
                        return None;
                    }
                    self.region = [0., 0., w.into(), h.into()];
                }
            }
        }
        // Only the application's top-level window can vouch for its subtree.
        // ACTIVE on a nested tab or control does not mean it has the keyboard.
        let focus_allowed = focus_allowed || (depth == 1 && has_state(&info.states, state::ACTIVE));
        let secure = info.secure();
        let rect = info
            .extents
            .map(|e| match self.visual_window {
                Some(window) => visual_rect(e, window, self.region, self.frame),
                None => to_frame(e, self.region, self.frame),
            })
            .unwrap_or([0, 0, 0, 0]);
        let role_name = if secure {
            "password text".to_string()
        } else {
            info.role_name.clone()
        };
        let (norm, _) = role(&role_name);
        // Password text: no Text call, no children, never listed.
        let text = if !secure && matches!(norm, "field" | "terminal") && info.has("Text") {
            self.src.text(obj, MAX_TEXT)
        } else {
            None
        };
        let enabled = has_state(&info.states, state::ENABLED) || has_state(&info.states, state::SENSITIVE);
        let field_focused = has_state(&info.states, state::FOCUSED);
        let mut a = Accessible {
            role_name,
            name: info.name.clone(),
            description: info.description.clone(),
            text,
            enabled,
            // Keep the password guard conservative even if ACTIVE is missing.
            focused: (focus_allowed || secure) && field_focused,
            rect,
            dialog: !secure && is_dialog(info.role, &info.role_name),
            children: Vec::new(),
        };
        if secure {
            // Listed by role and frame only (focus #N, press #N, a confirmed
            // type #N); its children are never asked for.
            self.listed.push(Listed {
                role: SECURE_ROLE.to_string(),
                title: None,
                label: None,
                rect,
                obj: obj.clone(),
                focused: a.focused,
                field_focused,
            });
            return Some(a);
        }
        self.listed.push(Listed {
            role: norm.to_string(),
            title: some(&a.name),
            label: some(&a.description),
            rect,
            obj: obj.clone(),
            focused: a.focused,
            field_focused,
        });
        let children = self.src.children(obj).unwrap_or_else(|_| {
            self.incomplete_windows |= depth == 0;
            Vec::new()
        });
        for child in children {
            if child.bus != obj.bus && !self.owned_by_target(&child.bus) {
                continue;
            }
            if let Some(c) = self.node(&child, depth + 1, focus_allowed) {
                a.children.push(c);
            }
        }
        Some(a)
    }
}

/// Walk the target's applications into nodes (rects in frame pixels), and
/// the objects behind every listable node.
pub fn read_tree(
    src: &mut dyn Source,
    target: TargetBinding,
    probe: &dyn ProcessProbe,
    region: [f64; 4],
    frame: [u32; 2],
) -> Result<(Vec<AxNode>, Vec<Listed>), String> {
    let apps = target_apps(src, target, probe)?;
    read_apps(src, target, probe, region, frame, &apps, Placement::Single(None))
}

pub(crate) fn read_apps(
    src: &mut dyn Source,
    target: TargetBinding,
    probe: &dyn ProcessProbe,
    region: [f64; 4],
    frame: [u32; 2],
    apps: &[ObjRef],
    placement: Placement<'_>,
) -> Result<(Vec<AxNode>, Vec<Listed>), String> {
    let buses = apps.iter().map(|a| (a.bus.clone(), true)).collect();
    let mut w = Walk {
        placement,
        src,
        target,
        probe,
        buses,
        region,
        frame,
        nodes: 0,
        windows: 0,
        incomplete_windows: false,
        visual_window: None,
        listed: Vec::new(),
    };
    let mut roots = Vec::new();
    for app in apps {
        let focus_allowed = !w.src.focus_requires_active_window(app);
        if let Some(a) = w.node(app, 0, focus_allowed) {
            roots.push(to_ax(&a, target));
        }
    }
    let expected = match w.placement {
        Placement::Visual(layout) => layout.borrow().len(),
        Placement::Single(_) => 1,
    };
    if !apps.is_empty() && w.src.window_relative() && (w.windows != expected || w.incomplete_windows) {
        return Err("ambiguous target: share an app with a single visible window on Wayland".into());
    }
    Ok((roots, w.listed))
}

/// The listed object an element of the table refers to (same role, title,
/// label and rect as the last walk saw).
pub fn find<'a>(
    listed: &'a [Listed],
    role: &str,
    title: Option<&String>,
    label: Option<&String>,
    rect: [i64; 4],
) -> Option<&'a Listed> {
    // The table has no bus or object path. Two controls can have the same
    // description and bounds, especially when the toolkit omits extents.
    let mut matches = listed
        .iter()
        .filter(|l| l.role == role && l.title.as_ref() == title && l.label.as_ref() == label && l.rect == rect);
    let first = matches.next()?;
    matches.all(|l| l.obj == first.obj).then_some(first)
}

#[cfg(test)]
pub mod tests {
    #[test]
    fn scroll_bars_are_addressable_ranges() {
        assert_eq!(super::role("scroll bar"), ("slider", false));
    }
    use super::*;
    use freefall_client_core::privacy::element_table;
    use std::collections::HashMap;

    /// GetLocalizedName from a list, as the app would answer it.
    fn listed(names: &[&str]) -> impl FnMut(i32) -> Option<String> {
        let names: Vec<String> = names.iter().map(|n| n.to_string()).collect();
        move |i| names.get(i as usize).cloned()
    }

    #[test]
    fn chromium_default_is_only_a_fallback_on_controls() {
        for role in [
            "button", "link", "tab", "menuitem", "checkbox", "radio", "text", "image", "field",
        ] {
            let pick =
                |actions: &[&str]| press_action_index(actions.len(), listed(actions), |_| None, press_actions(role));
            assert_eq!(pick(&["doDefault", "click"]), Some(1));
            assert_eq!(pick(&["showContextMenu"]), None);
            let control = !matches!(role, "text" | "image" | "field");
            assert_eq!(pick(&["doDefault", "showContextMenu"]), control.then_some(0));
        }
    }

    #[test]
    fn a_press_is_found_whatever_the_desktop_language() {
        // #1142: GTK under LANG=de_DE names a button's action "Klicken"
        // (GetLocalizedName); GetName(0) still says "click".
        let untranslated = |i: i32| (i == 0).then(|| "click".to_string());
        assert_eq!(
            press_action_index(1, untranslated, listed(&["Klicken"]), press_actions("button")),
            Some(0)
        );

        // A check box under pt_BR: "alternar" is "toggle", and the
        // preferred order still holds across indexes.
        let names = ["toggle", "click"];
        let untranslated = |i: i32| names.get(i as usize).map(|n| n.to_string());
        assert_eq!(
            press_action_index(
                2,
                untranslated,
                listed(&["alternar", "clicar"]),
                press_actions("button")
            ),
            Some(1)
        );
    }

    #[test]
    fn an_unknown_action_is_never_pressed_in_any_language() {
        // "Löschen" is "delete": no press-like name, so nothing is chosen,
        // even though it is action 0.
        let untranslated = |_: i32| Some("delete".to_string());
        assert_eq!(
            press_action_index(1, untranslated, listed(&["Löschen"]), press_actions("button")),
            None
        );
        assert_eq!(
            press_action_index(0, |_: i32| None, |_: i32| None, press_actions("button")),
            None
        );
    }

    #[test]
    fn a_failed_get_name_falls_back_to_the_localized_name() {
        // An English desktop's localized names are the untranslated ones.
        assert_eq!(
            press_action_index(2, |_: i32| None, listed(&["expand", "Press"]), press_actions("button")),
            Some(1)
        );
    }

    #[test]
    fn names_are_read_one_at_a_time_and_only_as_far_as_needed() {
        // Ubuntu 22.04's at-spi2-atk aborts the app on Action.GetActions, so
        // each name is asked by index; the localized one only when GetName
        // fails, and no more than MAX_ACTIONS of an element that claims more.
        let (mut asked, mut fallback) = (Vec::new(), Vec::new());
        let untranslated = |i: i32| {
            asked.push(i);
            (i != 1).then(|| ["click", "", "press"][i.min(2) as usize].to_string())
        };
        let localized = |i: i32| {
            fallback.push(i);
            Some("Drücken".to_string())
        };
        assert_eq!(
            press_action_index(3, untranslated, localized, press_actions("button")),
            Some(0)
        );
        assert_eq!((asked, fallback), (vec![0, 1, 2], vec![1]));
        let mut count = 0;
        let many = |_: i32| {
            count += 1;
            Some("expand".to_string())
        };
        assert_eq!(
            press_action_index(1 << 20, many, |_: i32| None, press_actions("button")),
            None
        );
        assert_eq!(count, MAX_ACTIONS);
        let source = include_str!("atspi_dbus.rs");
        assert!(
            !source.contains(&["\"Get", "Actions\""].concat()),
            "a GetActions call is back"
        );
    }

    #[test]
    fn a_terminal_is_not_a_text_field() {
        // The brain treats "field" as a text field that keeps focus; Return
        // in a terminal runs a command, so it gets its own role.
        assert_eq!(role("terminal"), ("terminal", false));
        assert_eq!(role("entry"), ("field", false));
    }

    #[test]
    fn protected_text_is_listed_by_role_and_frame_only() {
        let app = TargetBinding { pid: 3, start_time: 4 };
        let acc = |role: &str, name: &str, rect| Accessible {
            role_name: role.into(),
            name: name.into(),
            enabled: true,
            rect,
            ..Default::default()
        };
        let mut pw = acc("password text", "Password", [0, 30, 100, 20]);
        pw.text = Some("secret".into());
        let mut win = acc("frame", "Login", [0, 0, 300, 200]);
        win.children = vec![
            acc("entry", "User", [0, 0, 100, 20]),
            pw,
            acc("push button", "Log in", [0, 60, 80, 20]),
        ];
        let node = to_ax(&win, app);
        assert!(node.children[1].secure && node.children[1].value.is_none());
        let (table, _) = element_table(&[node], app, [300, 200]);
        let names: Vec<_> = table
            .iter()
            .map(|e| (e.role.as_str(), e.title.clone(), e.value.clone()))
            .collect();
        assert_eq!(
            names,
            [
                ("field", Some("User".to_string()), None),
                (SECURE_ROLE, None, None),
                ("button", Some("Log in".to_string()), None)
            ]
        );
        assert_eq!(role("spin button"), ("slider", false));
        assert_eq!(role("unknown thing"), ("group", false));
    }

    #[test]
    fn a_button_in_a_dialog_or_alert_carries_its_text() {
        let app = TargetBinding { pid: 3, start_time: 4 };
        let acc = |role: &str, name: &str, rect| Accessible {
            role_name: role.into(),
            name: name.into(),
            enabled: true,
            rect,
            ..Default::default()
        };
        for (role_name, numeric) in [
            ("dialog", false),
            ("alert", false),
            ("file chooser", false),
            ("Dialogfenster", true),
        ] {
            let mut d = acc(role_name, "Delete report?", [0, 0, 300, 200]);
            d.dialog = numeric; // a translated role name: the walk sets it from the numeric role
            d.children = vec![
                acc("label", "This cannot be undone.", [10, 10, 200, 20]),
                acc("push button", "OK", [10, 100, 80, 20]),
            ];
            let mut win = acc("frame", "Reports", [0, 0, 300, 200]);
            win.children = vec![acc("push button", "New", [200, 150, 80, 20]), d];
            let (table, _) = element_table(&[to_ax(&win, app)], app, [300, 200]);
            let by = |t: &str| {
                table
                    .iter()
                    .find(|e| e.title.as_deref() == Some(t))
                    .unwrap()
                    .dialog
                    .clone()
            };
            assert_eq!(
                by("OK").as_deref(),
                Some("Delete report? This cannot be undone."),
                "{role_name}"
            );
            assert_eq!(by("New"), None, "{role_name}: outside the dialog");
        }
        assert!(is_dialog(ROLE_DIALOG, "Dialog") && is_dialog(ROLE_ALERT, "") && is_dialog(ROLE_FILE_CHOOSER, ""));
        assert!(!is_dialog(23, "frame") && !is_dialog(39, "panel"));
    }

    /// A scripted AT-SPI bus: two applications, one of them the target.
    #[derive(Default)]
    pub struct FakeBus {
        pub chromium: bool,
        pub window_relative: bool,
        pub pids: HashMap<String, u32>,
        pub nodes: HashMap<ObjRef, (NodeInfo, Vec<ObjRef>, Option<String>)>,
        pub text_reads: Vec<ObjRef>,
        pub info_reads: Vec<ObjRef>,
        pub acted: Vec<(String, ObjRef)>,
    }

    pub fn obj(bus: &str, path: &str) -> ObjRef {
        ObjRef {
            bus: bus.into(),
            path: path.into(),
        }
    }

    pub fn showing() -> Vec<u32> {
        vec![
            (1 << state::ENABLED) | (1 << state::SENSITIVE) | (1 << state::SHOWING) | (1 << state::VISIBLE),
            0,
        ]
    }

    impl FakeBus {
        #[allow(clippy::too_many_arguments)]
        pub fn add(
            &mut self,
            o: ObjRef,
            role_name: &str,
            role: u32,
            name: &str,
            ext: [i32; 4],
            kids: Vec<ObjRef>,
            text: Option<&str>,
        ) {
            let mut interfaces = vec![
                "org.a11y.atspi.Accessible".to_string(),
                "org.a11y.atspi.Component".to_string(),
            ];
            if text.is_some() {
                interfaces.push("org.a11y.atspi.Text".into());
                interfaces.push("org.a11y.atspi.EditableText".into());
            }
            let info = NodeInfo {
                role,
                role_name: role_name.into(),
                name: name.into(),
                description: String::new(),
                states: if role_name == "application" {
                    vec![0, 0]
                } else {
                    let mut flags = showing();
                    if text.is_some() {
                        flags[0] |= 1 << state::EDITABLE;
                    }
                    flags
                },
                interfaces,
                extents: Some(ext),
            };
            self.nodes.insert(o, (info, kids, text.map(str::to_string)));
        }

        /// Target app `:1.5` (pid 10): window > [Name entry, password, Go button, hidden panel > secret button,
        /// a plug embedded from the other app, a plug on the target's second connection `:1.7`].
        /// Other app `:1.9` (pid 20): one button.
        pub fn fixture() -> FakeBus {
            let mut b = FakeBus::default();
            b.pids.insert(":1.5".into(), 10);
            b.pids.insert(":1.7".into(), 10);
            b.pids.insert(":1.9".into(), 20);
            let root = "/org/a11y/atspi/accessible/root";
            b.add(
                obj(":1.5", root),
                "application",
                75,
                "gtk_fixture",
                [0, 0, 0, 0],
                vec![obj(":1.5", "/w")],
                None,
            );
            b.add(
                obj(":1.5", "/w"),
                "frame",
                23,
                "Freefall Fixture",
                [100, 100, 400, 300],
                vec![
                    obj(":1.5", "/name"),
                    obj(":1.5", "/pw"),
                    obj(":1.5", "/go"),
                    obj(":1.5", "/hidden"),
                    obj(":1.9", "/b"),
                    obj(":1.7", "/plug"),
                ],
                None,
            );
            b.add(
                obj(":1.7", "/plug"),
                "push button",
                43,
                "Plug",
                [110, 210, 80, 30],
                vec![],
                None,
            );
            b.add(
                obj(":1.5", "/name"),
                "text",
                61,
                "Name",
                [110, 110, 200, 24],
                vec![],
                Some("Ada"),
            );
            b.add(
                obj(":1.5", "/pw"),
                "password text",
                ROLE_PASSWORD_TEXT,
                "Password",
                [110, 140, 200, 24],
                vec![obj(":1.5", "/pw/inner")],
                Some("hunter2"),
            );
            b.add(
                obj(":1.5", "/pw/inner"),
                "label",
                29,
                "inner",
                [110, 140, 10, 10],
                vec![],
                None,
            );
            b.add(
                obj(":1.5", "/go"),
                "push button",
                43,
                "Go",
                [110, 170, 80, 30],
                vec![],
                None,
            );
            b.add(
                obj(":1.5", "/hidden"),
                "panel",
                39,
                "Hidden",
                [0, 0, 10, 10],
                vec![obj(":1.5", "/secret")],
                None,
            );
            b.nodes.get_mut(&obj(":1.5", "/hidden")).unwrap().0.states = vec![1 << state::ENABLED, 0];
            b.add(
                obj(":1.5", "/secret"),
                "push button",
                43,
                "Secret",
                [0, 0, 10, 10],
                vec![],
                None,
            );
            b.add(
                obj(":1.9", root),
                "application",
                75,
                "other",
                [0, 0, 0, 0],
                vec![obj(":1.9", "/b")],
                None,
            );
            b.add(
                obj(":1.9", "/b"),
                "push button",
                43,
                "Other app",
                [0, 0, 50, 20],
                vec![],
                None,
            );
            b
        }
    }

    impl Source for FakeBus {
        fn window_relative(&self) -> bool {
            self.window_relative
        }
        fn apps(&mut self) -> Result<Vec<ObjRef>, String> {
            let root = "/org/a11y/atspi/accessible/root";
            let mut apps: Vec<ObjRef> = self
                .pids
                .keys()
                .map(|b| obj(b, root))
                .filter(|o| self.nodes.contains_key(o))
                .collect();
            apps.sort_by(|a, b| a.bus.cmp(&b.bus));
            Ok(apps)
        }
        fn pid(&mut self, bus: &str) -> Option<u32> {
            self.pids.get(bus).copied()
        }
        fn focus_requires_active_window(&mut self, _app: &ObjRef) -> bool {
            self.chromium
        }
        fn info(&mut self, o: &ObjRef) -> Result<NodeInfo, String> {
            self.info_reads.push(o.clone());
            self.nodes.get(o).map(|n| n.0.clone()).ok_or("gone".into())
        }
        fn children(&mut self, o: &ObjRef) -> Result<Vec<ObjRef>, String> {
            self.nodes.get(o).map(|n| n.1.clone()).ok_or("gone".into())
        }
        fn text(&mut self, o: &ObjRef, max: i32) -> Option<String> {
            self.text_reads.push(o.clone());
            self.nodes
                .get(o)?
                .2
                .as_ref()
                .map(|s| s.chars().take(max as usize).collect())
        }
        fn do_action(&mut self, o: &ObjRef, _preferred: &[&str]) -> Result<(), String> {
            self.acted.push(("press".into(), o.clone()));
            Ok(())
        }
        fn grab_focus(&mut self, o: &ObjRef) -> Result<(), String> {
            self.acted.push(("focus".into(), o.clone()));
            Ok(())
        }
        fn edit_field(
            &mut self,
            o: &ObjRef,
            _value: &str,
            _edit: freefall_client_core::backend::FieldEdit<'_>,
        ) -> Result<(), String> {
            self.acted.push(("edit".into(), o.clone()));
            Ok(())
        }
        fn insert_text(&mut self, o: &ObjRef, _value: &str, text: &str) -> Result<(), String> {
            self.acted.push((format!("insert {text}"), o.clone()));
            Ok(())
        }
    }

    pub struct Alive(pub HashMap<u32, u64>);
    impl ProcessProbe for Alive {
        fn start_time(&self, pid: u32) -> Option<u64> {
            self.0.get(&pid).copied()
        }
    }

    #[test]
    fn gtk4_roles_preserve_labels_and_bounds_without_reading_passwords() {
        let mut bus = FakeBus::fixture();
        let target = TargetBinding { pid: 10, start_time: 7 };
        let probe = Alive(HashMap::from([(10, 7)]));
        bus.nodes.get_mut(&obj(":1.5", "/pw")).unwrap().0.role_name = "text box".into();
        let cases = [
            ("checkbox", "checkbox"),
            ("radio", "radio"),
            ("tab", "tab"),
            ("search box", "field"),
            ("text box", "field"),
            ("switch", "checkbox"),
        ];
        for (i, (role, _)) in cases.iter().enumerate() {
            let id = obj(":1.5", &format!("/gtk{i}"));
            bus.add(
                id.clone(),
                role,
                0,
                role,
                [110, 200 + 25 * i as i32, 100, 22],
                vec![],
                None,
            );
            bus.nodes.get_mut(&obj(":1.5", "/w")).unwrap().1.push(id);
        }
        let (roots, _) = read_tree(&mut bus, target, &probe, [100., 100., 400., 300.], [400, 300]).unwrap();
        let (rows, _) = element_table(&roots, target, [400, 300]);
        for (i, (name, role)) in cases.into_iter().enumerate() {
            let row = rows.iter().find(|e| e.title.as_deref() == Some(name)).unwrap();
            assert_eq!(row.role, role);
            assert_eq!([row.x, row.y, row.w, row.h], [10, 100 + 25 * i as i64, 100, 22]);
        }
        assert!(rows.iter().any(|e| e.role == SECURE_ROLE && e.value.is_none()));
        assert!(!bus.text_reads.contains(&obj(":1.5", "/pw")));
        assert!(!format!("{rows:?}").contains("hunter2"));
    }

    #[test]
    fn visual_rows_share_the_click_boundary_at_half_pixels() {
        for (width, pixels, edge, stop) in [(3956, 1318, 2967, 988), (4522, 1507, 2261, 753)] {
            let region = [0., 0., f64::from(width), f64::from(width)];
            let frame = [pixels, pixels];
            let map = freefall_client_core::plan::Mapping { region, frame };
            assert_eq!(map.to_global(stop, stop).unwrap(), (f64::from(edge), f64::from(edge)));
            let [x, y, w, h] = visual_rect([edge - 57, edge - 57, 80, 80], [0, 0, edge, edge], region, frame);
            let neighbor = visual_rect([0, 0, 80, 80], [edge, edge, 100, 100], region, frame);
            assert_eq!(neighbor[..2], [stop, stop]);
            assert!(x < stop && y < stop);
            assert_eq!((x + w, y + h), (stop, stop));
        }
    }

    #[test]
    fn visual_rows_stop_at_their_own_window_even_when_scaled() {
        let mut bus = FakeBus::fixture();
        bus.window_relative = true;
        let app = obj(":1.5", "/org/a11y/atspi/accessible/root");
        let a = obj(":1.5", "/w");
        let b = obj(":1.5", "/second");
        let go = obj(":1.5", "/go");
        let root = bus.nodes.get_mut(&a).unwrap();
        root.0.extents = Some([0, 0, 200, 200]);
        root.1 = vec![go.clone()];
        let mut second = root.clone();
        second.0.extents = Some([0, 0, 300, 200]);
        second.1.clear();
        bus.nodes.insert(b.clone(), second);
        bus.nodes.get_mut(&app).unwrap().1.push(b.clone());
        let layout = crate::window::Layout::default();
        layout
            .borrow_mut()
            .extend([(a, [0, 0, 200, 200]), (b, [200, 0, 300, 200])]);
        let target = TargetBinding { pid: 10, start_time: 7 };
        let probe = Alive(HashMap::from([(10, 7)]));
        let region = [0., 0., 500., 200.];
        for (extent, fw, expected) in [
            ([180, 50, 80, 30], 500, [180, 50, 20, 30]),
            ([120, 50, 80, 30], 500, [120, 50, 80, 30]),
            ([181, 50, 19, 30], 201, [73, 50, 7, 30]),
            ([220, 50, 60, 30], 500, [200, 50, 0, 30]),
        ] {
            bus.nodes.get_mut(&go).unwrap().0.extents = Some(extent);
            let frame = [fw, 200];
            let (roots, listed) = read_apps(
                &mut bus,
                target,
                &probe,
                region,
                frame,
                std::slice::from_ref(&app),
                Placement::Visual(&layout),
            )
            .unwrap();
            assert_eq!(listed.iter().find(|row| row.obj == go).unwrap().rect, expected);
            let (rows, _) = freefall_client_core::privacy::element_table(&roots, target, frame);
            assert!(rows.iter().all(|row| row.x + row.w <= expected[0] + expected[2]));
        }
    }

    #[test]
    fn walks_only_the_target_and_never_reads_password_text() {
        let mut bus = FakeBus::fixture();
        let target = TargetBinding { pid: 10, start_time: 7 };
        let probe = Alive(HashMap::from([(10, 7), (20, 9)]));
        // Frame shows global [100,100,400,300] at 800x600 (scale 2).
        let (roots, listed) = read_tree(&mut bus, target, &probe, [100.0, 100.0, 400.0, 300.0], [800, 600]).unwrap();
        assert!(
            bus.info_reads.iter().all(|o| o.bus != ":1.9"),
            "the other app's objects are never read, even embedded"
        );
        assert!(
            bus.info_reads.contains(&obj(":1.7", "/plug")),
            "the target's own second connection is read"
        );
        assert_eq!(
            bus.text_reads,
            vec![obj(":1.5", "/name")],
            "password text is never read"
        );
        assert!(
            !bus.info_reads.contains(&obj(":1.5", "/pw/inner")),
            "nothing under a password field is walked"
        );
        assert!(
            !bus.info_reads.contains(&obj(":1.5", "/secret")),
            "hidden subtrees are skipped"
        );
        let (table, _) = freefall_client_core::privacy::element_table(&roots, target, [800, 600]);
        let rows: Vec<_> = table
            .iter()
            .map(|e| (e.role.as_str(), e.title.clone(), e.value.clone(), [e.x, e.y, e.w, e.h]))
            .collect();
        assert_eq!(
            rows,
            vec![
                (
                    "field",
                    Some("Name".to_string()),
                    Some("Ada".to_string()),
                    [20, 20, 400, 48]
                ),
                // The password field: role and frame, no name, no value.
                ("password", None, None, [20, 80, 400, 48]),
                ("button", Some("Go".to_string()), None, [20, 140, 160, 60]),
                ("button", Some("Plug".to_string()), None, [20, 220, 160, 60]),
            ]
        );
        let go = find(&listed, "button", Some(&"Go".to_string()), None, [20, 140, 160, 60]).unwrap();
        assert_eq!(go.obj, obj(":1.5", "/go"));
        assert!(find(&listed, "field", Some(&"Password".to_string()), None, [20, 80, 400, 48]).is_none());
        let pw = find(&listed, "password", None, None, [20, 80, 400, 48]).unwrap();
        assert_eq!(pw.obj, obj(":1.5", "/pw"));
        let wire = serde_json::to_string(&table).unwrap();
        assert!(!wire.contains("hunter2") && !wire.contains("Password") && !wire.contains("inner"));
        // Not focused yet: typing lands nowhere secure; a click on it does.
        use freefall_client_core::privacy::types_into_secure;
        assert!(!types_into_secure(&roots, target, None));
        assert!(types_into_secure(&roots, target, Some((30, 100))));
        assert!(
            !types_into_secure(&roots, target, Some((30, 30))),
            "a click in the Name field"
        );

        // STATE_FOCUSED on the password field: typing lands there.
        let mut bus = FakeBus::fixture();
        bus.nodes.get_mut(&obj(":1.5", "/pw")).unwrap().0.states[0] |= 1 << state::FOCUSED;
        let (roots, _) = read_tree(&mut bus, target, &probe, [100.0, 100.0, 400.0, 300.0], [800, 600]).unwrap();
        assert!(types_into_secure(&roots, target, None));
        assert!(bus.text_reads.iter().all(|o| o.path != "/pw"), "still never read");

        // A reused pid (other start time) reads nothing at all.
        let mut bus = FakeBus::fixture();
        let reused = TargetBinding {
            pid: 10,
            start_time: 99,
        };
        let (roots, listed) = read_tree(&mut bus, reused, &probe, [0.0, 0.0, 10.0, 10.0], [10, 10]).unwrap();
        assert!(roots.is_empty() && listed.is_empty() && bus.info_reads.is_empty());
    }

    #[test]
    fn chromium_focus_requires_an_active_window() {
        use freefall_client_core::privacy::{focused_element, types_into_secure};

        let target = TargetBinding { pid: 10, start_time: 7 };
        let probe = Alive(HashMap::from([(10, 7)]));
        let read = |bus: &mut FakeBus| {
            read_tree(bus, target, &probe, [0.0, 0.0, 800.0, 600.0], [800, 600])
                .unwrap()
                .0
        };
        let mut bus = FakeBus::fixture();
        bus.nodes.get_mut(&obj(":1.5", "/name")).unwrap().0.states[0] |= 1 << state::FOCUSED;
        let field = Some(("field".to_string(), "Name".to_string()));
        assert_eq!(focused_element(&read(&mut bus), target), field, "other toolkits");
        bus.chromium = true;
        assert_eq!(focused_element(&read(&mut bus), target), None);
        bus.nodes.get_mut(&obj(":1.5", "/w")).unwrap().0.states[0] |= 1 << state::ACTIVE;
        assert_eq!(focused_element(&read(&mut bus), target), field);

        // A missing ACTIVE bit must never relax the password check.
        bus.nodes.get_mut(&obj(":1.5", "/w")).unwrap().0.states = showing();
        bus.nodes.get_mut(&obj(":1.5", "/pw")).unwrap().0.states[0] |= 1 << state::FOCUSED;
        assert!(types_into_secure(&read(&mut bus), target, None));
    }

    #[test]
    fn the_walk_marks_a_dialog_by_its_numeric_role() {
        // A translated role name: the numeric role still makes it a dialog.
        let mut bus = FakeBus::fixture();
        bus.add(
            obj(":1.5", "/dlg"),
            "Dialogfenster",
            ROLE_DIALOG,
            "Delete report?",
            [150, 150, 200, 100],
            vec![obj(":1.5", "/dlg/msg"), obj(":1.5", "/dlg/ok")],
            None,
        );
        bus.add(
            obj(":1.5", "/dlg/msg"),
            "label",
            29,
            "This cannot be undone.",
            [160, 160, 150, 20],
            vec![],
            None,
        );
        bus.add(
            obj(":1.5", "/dlg/ok"),
            "push button",
            43,
            "OK",
            [160, 200, 60, 20],
            vec![],
            None,
        );
        bus.nodes
            .get_mut(&obj(":1.5", "/w"))
            .unwrap()
            .1
            .push(obj(":1.5", "/dlg"));
        let target = TargetBinding { pid: 10, start_time: 7 };
        let probe = Alive(HashMap::from([(10, 7)]));
        let (roots, _) = read_tree(&mut bus, target, &probe, [100.0, 100.0, 400.0, 300.0], [400, 300]).unwrap();
        let (table, _) = element_table(&roots, target, [400, 300]);
        let dialog = |t: &str| {
            table
                .iter()
                .find(|e| e.title.as_deref() == Some(t))
                .unwrap()
                .dialog
                .clone()
        };
        assert_eq!(dialog("OK").as_deref(), Some("Delete report? This cannot be undone."));
        assert_eq!(dialog("Go"), None);
    }

    #[test]
    fn states_and_mapping() {
        assert!(has_state(&showing(), state::SHOWING));
        assert!(!has_state(&[0, 0], state::ENABLED));
        assert!(!has_state(&[], state::ENABLED));
        assert!(has_state(&[0, 1], 32));
        assert_eq!(
            to_frame([150, 150, 10, 10], [100.0, 100.0, 200.0, 200.0], [400, 400]),
            [100, 100, 20, 20]
        );
        let info = NodeInfo {
            role: ROLE_PASSWORD_TEXT,
            role_name: "Passworttext".into(),
            ..Default::default()
        };
        assert!(info.secure(), "the numeric role wins over a translated name");
    }
}
