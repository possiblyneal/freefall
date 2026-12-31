//! The core's `Accessibility` over AT-SPI: read the bound target's tree, and
//! act on its elements without the pointer (Action, Component.GrabFocus,
//! EditableText). Generic over the D-Bus seam so it is tested on any OS.

use freefall_client_core::backend::{Accessibility, AxAction, FieldEdit};
use freefall_client_core::privacy::{AxNode, ProcessProbe, SECURE_ROLE, TargetBinding};
use freefall_client_core::protocol::AxElement;

use crate::atspi::{self, Listed, Source};

pub const INSERT_UNAVAILABLE: &str =
    "atspi_insert_unavailable: this control cannot accept text through AT-SPI. Enter it manually.";

pub struct AtspiAx<S: Source> {
    pub src: S,
    probe: Box<dyn ProcessProbe>,
    /// Objects behind the last tree read (the session re-reads right before acting).
    listed: Vec<Listed>,
    last_target: Option<TargetBinding>,
    registered: bool,
    pub(crate) visual: Option<crate::window::Layout>,
    pub(crate) window: Option<crate::window::Window>,
}

impl<S: Source> AtspiAx<S> {
    fn lookup(&self, element: &AxElement) -> Option<&Listed> {
        let rect = [element.x, element.y, element.w, element.h];
        atspi::find(
            &self.listed,
            &element.role,
            element.title.as_ref(),
            element.label.as_ref(),
            rect,
        )
    }

    pub fn new(src: S, probe: Box<dyn ProcessProbe>) -> Self {
        AtspiAx {
            src,
            probe,
            listed: Vec::new(),
            last_target: None,
            registered: false,
            visual: None,
            window: None,
        }
    }
}

impl<S: Source> Accessibility for AtspiAx<S> {
    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.last_target = None;
        if let Some(window) = &self.window {
            window.check(&mut self.src, self.probe.as_ref())?;
        }
        let apps = atspi::target_apps(&mut self.src, target, self.probe.as_ref())?;
        self.registered = !apps.is_empty();
        let (roots, listed) = atspi::read_apps(
            &mut self.src,
            target,
            self.probe.as_ref(),
            region,
            frame,
            &apps,
            if let Some(layout) = &self.visual {
                atspi::Placement::Visual(layout)
            } else {
                atspi::Placement::Single(self.window.as_ref().map(|w| &w.root))
            },
        )?;
        if let Some(window) = &self.window {
            window.check(&mut self.src, self.probe.as_ref())?;
        }
        self.listed = listed;
        self.last_target = Some(target);
        Ok(roots)
    }

    fn identity(&self, element: &AxElement) -> Option<String> {
        let row = self.lookup(element)?;
        Some(format!(
            "{}:{}:{}:{}",
            row.obj.bus, row.obj.path, row.focused, row.field_focused
        ))
    }

    fn edit_field(&mut self, target: TargetBinding, element: &AxElement, edit: FieldEdit<'_>) -> Result<(), String> {
        let row = self.lookup(element).ok_or("stale_target")?;
        let o = row.obj.clone();
        let focused = row.field_focused;
        if self.last_target != Some(target)
            || self.probe.start_time(target.pid) != Some(target.start_time)
            || self.src.pid(&o.bus) != Some(target.pid)
        {
            return Err("stale_target".into());
        }
        let info = self.src.info(&o).map_err(|_| "stale_target")?;
        if element.role != "field"
            || info.secure()
            || atspi::role(&info.role_name).0 != "field"
            || !atspi::has_state(&info.states, atspi::state::EDITABLE)
            || !atspi::has_state(&info.states, atspi::state::ENABLED)
            || !info.has("Text")
            || !info.has("EditableText")
            || element.enabled == Some(false)
            || !atspi::has_state(&info.states, atspi::state::SHOWING)
            || atspi::has_state(&info.states, atspi::state::FOCUSED) != focused
        {
            return Err(INSERT_UNAVAILABLE.into());
        }
        self.src
            .edit_field(&o, element.value.as_deref().ok_or(INSERT_UNAVAILABLE)?, edit)
    }

    fn adjust(
        &mut self,
        target: TargetBinding,
        element: &AxElement,
        edit: freefall_client_core::backend::RangeEdit,
    ) -> Result<(), String> {
        let obj = self.lookup(element).ok_or("stale_target")?.obj.clone();
        if self.last_target != Some(target)
            || self.probe.start_time(target.pid) != Some(target.start_time)
            || self.src.pid(&obj.bus) != Some(target.pid)
            || element.role != "slider"
        {
            return Err("stale_target".into());
        }
        self.src.adjust(&obj, edit)
    }

    fn empty_table_hint(&self) -> Option<&'static str> {
        Some(if self.registered {
            "The app registered with AT-SPI but exposed no usable controls. Open the target view and retry."
        } else {
            "The app is not registered with AT-SPI. Enable accessibility in the app, restart it and retry."
        })
    }

    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        if self.last_target != Some(target) || self.probe.start_time(target.pid) != Some(target.start_time) {
            return Err("stale_target".into());
        }
        let found = self.lookup(element).ok_or("stale_target")?;
        let preferred = atspi::press_actions(&found.role);
        let found = found.obj.clone();
        if element.role == SECURE_ROLE {
            // A password field: focus only. Its text is never read or set
            // through AT-SPI; the session types keys after the user's yes.
            return match action {
                AxAction::Press | AxAction::Focus => self.src.grab_focus(&found).map(|_| "ax-focus"),
                AxAction::Insert(_) => Err("bad_command: a password field is never typed into by element".into()),
            };
        }
        match action {
            AxAction::Press => self.src.do_action(&found, preferred).map(|_| "ax-press"),
            AxAction::Focus => self.src.grab_focus(&found).map(|_| "ax-focus"),
            // Qt's AT-SPI bridge answers EditableText.InsertText with true on
            // objects that have no EditableText at all (KWrite's File menu
            // item, a toolbar button): the text goes nowhere and the planner
            // would be told it was typed. Only an object that lists
            // EditableText gets the call.
            AxAction::Insert(text) => match self.src.info(&found) {
                Ok(info) if info.secure() => Err("stale_target".into()),
                Ok(info)
                    if info.has("EditableText")
                        && atspi::has_state(&info.states, atspi::state::EDITABLE)
                        && atspi::has_state(&info.states, atspi::state::ENABLED) =>
                {
                    let value = element.value.as_deref().ok_or("stale_target")?;
                    if self.src.pid(&found.bus) != Some(target.pid)
                        // The table may end mid-field at the read limit.
                        // Qt counts UTF-16 units, GTK counts Unicode scalars.
                        || value.encode_utf16().count() >= atspi::MAX_TEXT as usize
                        || self.src.text(&found, atspi::MAX_TEXT) != element.value
                    {
                        return Err("stale_target".into());
                    }
                    self.src.insert_text(&found, value, text).map(|_| "ax-insert")
                }
                Ok(_) => Err(INSERT_UNAVAILABLE.into()),
                Err(_) => Err("stale_target".into()),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atspi::tests::{Alive, FakeBus, obj};
    use freefall_client_core::privacy::element_table;
    use std::collections::HashMap;

    #[test]
    fn wayland_maps_logical_window_positions_into_the_shared_frame() {
        let target = TargetBinding { pid: 10, start_time: 7 };
        let mut bus = FakeBus::fixture();
        bus.window_relative = true;
        let second = obj(":1.5", "/again");
        bus.add(second.clone(), "button", 43, "Go", [0, 30, 200, 30], vec![], None);
        bus.nodes.get_mut(&obj(":1.5", "/go")).unwrap().0.extents = Some([0, 0, 200, 30]);
        let window = bus.nodes.get_mut(&obj(":1.5", "/w")).unwrap();
        window.0.extents = Some([0, 0, 200, 146]);
        window.1.push(second.clone());
        let mut ax = AtspiAx::new(bus, Box::new(Alive(HashMap::from([(10, 7)]))));
        for scale in [1, 2] {
            let size = [200 * scale, 146 * scale];
            let roots = ax.tree(target, [-800., 50., 400., 292.], size).unwrap();
            let (rows, _) = element_table(&roots, target, size);
            let buttons: Vec<_> = rows.iter().filter(|e| e.title.as_deref() == Some("Go")).collect();
            assert_eq!(buttons.len(), 2);
            assert_eq!((buttons[0].x, buttons[0].y), (0, 0));
            assert_eq!((buttons[1].x, buttons[1].y), (0, 30 * i64::from(scale)));
            ax.act(target, buttons[1], &AxAction::Press).unwrap();
            assert_eq!(ax.src.acted.last().unwrap().1, second);
        }
    }

    #[test]
    fn background_task_needs_a_registered_target_with_usable_controls() {
        use freefall_client_core::privacy::CaptureScope;
        use freefall_client_core::protocol::Mode;
        use freefall_client_core::transport::{Incoming, Transport, mem_pair};
        use freefall_client_core::{Client, ClientConfig, fakes};
        use std::time::Duration;

        let target = TargetBinding { pid: 10, start_time: 7 };
        let mut empty = FakeBus::fixture();
        for (_, children, _) in empty.nodes.values_mut() {
            children.clear();
        }
        for (bus, hint) in [
            (FakeBus::default(), Some("not registered with AT-SPI")),
            (empty, Some("exposed no usable controls")),
            (FakeBus::fixture(), None),
        ] {
            let (mut backends, handles) = fakes::backends(Some(target));
            backends.ax = Box::new(AtspiAx::new(bus, Box::new(Alive(HashMap::from([(10, 7)])))));
            let mut cfg = ClientConfig::new(crate::CLIENT_NAME);
            cfg.mode = Mode::Background;
            cfg.scope = CaptureScope::Private {
                display: 1,
                binding: target,
                name: "FixtureApp".into(),
            };
            let (client, mut brain) = mem_pair();
            let mut client = Client::new(cfg, client, backends);
            assert!(client.capture_once().unwrap());
            let result = client.send_text("press Go");
            if let Some(hint) = hint {
                assert!(result.unwrap_err().contains(hint));
            } else {
                result.unwrap();
            }
            let mut submitted = false;
            while let Some(event) = brain.recv(Duration::ZERO).unwrap() {
                if let Incoming::Text(line) = event {
                    submitted |= line.contains("input.text.append");
                }
            }
            assert_eq!(submitted, hint.is_none());
            assert!(handles.posted.borrow().is_empty());
        }
    }

    #[test]
    fn wayland_refuses_unverified_windows_and_padded_frames() {
        let target = TargetBinding { pid: 10, start_time: 7 };
        let mut bus = FakeBus::fixture();
        bus.window_relative = true;
        let mut ax = AtspiAx::new(bus, Box::new(Alive(HashMap::from([(10, 7)]))));
        let region = [0., 0., 400., 300.];
        assert!(ax.tree(target, region, [1280, 800]).is_err());
        let root = obj(":1.5", "/org/a11y/atspi/accessible/root");
        ax.src.nodes.get_mut(&root).unwrap().1.push(obj(":1.5", "/unknown"));
        assert!(ax.tree(target, region, [400, 300]).is_err());
        ax.src.nodes.get_mut(&obj(":1.5", "/w")).unwrap().1 = vec![obj(":1.5", "/go"); 3000];
        assert!(ax.tree(target, region, [400, 300]).is_err());
    }

    #[test]
    fn inactive_chromium_rechecks_the_fields_own_focus_before_editing() {
        let target = TargetBinding { pid: 10, start_time: 7 };
        let mut bus = FakeBus::fixture();
        bus.chromium = true;
        let field = obj(":1.5", "/name");
        let focused = 1 << atspi::state::FOCUSED;
        bus.nodes.get_mut(&field).unwrap().0.states[0] |= focused;
        let mut ax = AtspiAx::new(bus, Box::new(Alive(HashMap::from([(10, 7)]))));
        let roots = ax.tree(target, [100., 100., 400., 300.], [400, 300]).unwrap();
        assert_eq!(freefall_client_core::privacy::focused_element(&roots, target), None);
        let (table, _) = element_table(&roots, target, [400, 300]);
        let name = table.iter().find(|e| e.title.as_deref() == Some("Name")).unwrap();
        ax.edit_field(target, name, FieldEdit::Bind).unwrap();
        let original = ax.identity(name).unwrap();
        ax.src.nodes.get_mut(&field).unwrap().0.states[0] &= !focused;
        assert!(ax.edit_field(target, name, FieldEdit::Bind).is_err());
        assert_eq!(ax.src.acted, [("edit".into(), field)]);
        ax.tree(target, [100., 100., 400., 300.], [400, 300]).unwrap();
        assert_ne!(ax.identity(name).unwrap(), original);
    }

    #[test]
    fn a_capped_field_is_not_enough_to_authorize_insertion() {
        let target = TargetBinding { pid: 10, start_time: 7 };
        let mut ax = AtspiAx::new(FakeBus::fixture(), Box::new(Alive(HashMap::from([(10, 7)]))));
        let field = obj(":1.5", "/name");
        let prefix = "x".repeat(atspi::MAX_TEXT as usize);
        ax.src.nodes.get_mut(&field).unwrap().2 = Some(prefix.clone() + "old");
        let roots = ax.tree(target, [100., 100., 400., 300.], [400, 300]).unwrap();
        let (table, _) = element_table(&roots, target, [400, 300]);
        let name = table.iter().find(|e| e.title.as_deref() == Some("Name")).unwrap();
        ax.src.nodes.get_mut(&field).unwrap().2 = Some(prefix + "new");
        assert_eq!(
            ax.act(target, name, &AxAction::Insert("!".into())),
            Err("stale_target".into())
        );
        assert!(ax.src.acted.is_empty());
    }

    #[test]
    fn acts_on_the_listed_object_and_refuses_stale_ones() {
        let target = TargetBinding { pid: 10, start_time: 7 };
        let mut ax = AtspiAx::new(FakeBus::fixture(), Box::new(Alive(HashMap::from([(10, 7)]))));
        let region = [100.0, 100.0, 400.0, 300.0];
        let roots = ax.tree(target, region, [400, 300]).unwrap();
        let (table, _) = element_table(&roots, target, [400, 300]);
        let go = table.iter().find(|e| e.title.as_deref() == Some("Go")).unwrap().clone();
        let name = table
            .iter()
            .find(|e| e.title.as_deref() == Some("Name"))
            .unwrap()
            .clone();
        assert_eq!(ax.act(target, &go, &AxAction::Press), Ok("ax-press"));
        assert_eq!(ax.act(target, &name, &AxAction::Focus), Ok("ax-focus"));
        assert_eq!(ax.act(target, &name, &AxAction::Insert("hi".into())), Ok("ax-insert"));
        assert_eq!(
            ax.src.acted,
            vec![
                ("press".into(), obj(":1.5", "/go")),
                ("focus".into(), obj(":1.5", "/name")),
                ("insert hi".into(), obj(":1.5", "/name"))
            ]
        );
        // A button has no EditableText: typing into it is refused, never
        // reported as typed (Qt answers InsertText with true there).
        assert_eq!(
            ax.act(target, &go, &AxAction::Insert("hi".into())),
            Err(INSERT_UNAVAILABLE.into())
        );
        assert_eq!(ax.src.acted.len(), 3, "no InsertText call for the button");
        // Chrome can list a field with Text but no EditableText.
        let field = &mut ax.src.nodes.get_mut(&obj(":1.5", "/name")).unwrap().0;
        field.interfaces.retain(|i| !i.ends_with(".EditableText"));
        assert_eq!(
            ax.act(target, &name, &AxAction::Insert("hi".into())),
            Err(INSERT_UNAVAILABLE.into())
        );
        assert_eq!(ax.src.acted.len(), 3);
        // A Qt field can change role while retaining the same object path.
        ax.src.nodes.get_mut(&obj(":1.5", "/name")).unwrap().0.role = atspi::ROLE_PASSWORD_TEXT;
        assert_eq!(
            ax.act(target, &name, &AxAction::Insert("hi".into())),
            Err("stale_target".into())
        );
        assert_eq!(ax.src.acted.len(), 3);
        let mut moved = go.clone();
        moved.x += 5;
        assert_eq!(ax.act(target, &moved, &AxAction::Press), Err("stale_target".into()));
        let other = TargetBinding { pid: 20, start_time: 9 };
        assert_eq!(ax.act(other, &go, &AxAction::Press), Err("stale_target".into()));
        // A password field is listed by role and frame only: focus and
        // press only focus it; it is never typed into through AT-SPI (the
        // session posts keys after the user's yes).
        let pw = table.iter().find(|e| e.role == "password").unwrap().clone();
        assert_eq!((pw.title.as_ref(), pw.value.as_ref()), (None, None));
        ax.src.acted.clear();
        assert_eq!(ax.act(target, &pw, &AxAction::Focus), Ok("ax-focus"));
        assert_eq!(ax.act(target, &pw, &AxAction::Press), Ok("ax-focus"));
        assert!(
            ax.edit_field(target, &pw, freefall_client_core::backend::FieldEdit::Destination)
                .is_err()
        );
        assert!(ax.act(target, &pw, &AxAction::Insert("x".into())).is_err());
        assert_eq!(
            ax.src.acted,
            vec![
                ("focus".into(), obj(":1.5", "/pw")),
                ("focus".into(), obj(":1.5", "/pw"))
            ]
        );
        // The old named row is not there.
        let named = AxElement {
            role: "field".into(),
            title: Some("Password".into()),
            ..pw
        };
        assert_eq!(
            ax.act(target, &named, &AxAction::Insert("x".into())),
            Err("stale_target".into())
        );
    }

    #[test]
    fn identical_buttons_on_different_paths_are_ambiguous() {
        let target = TargetBinding { pid: 10, start_time: 7 };
        let mut bus = FakeBus::fixture();
        let other = obj(":1.5", "/other");
        bus.nodes.insert(other.clone(), bus.nodes[&obj(":1.5", "/go")].clone());
        bus.nodes.get_mut(&obj(":1.5", "/w")).unwrap().1.push(other);
        let mut ax = AtspiAx::new(bus, Box::new(Alive(HashMap::from([(10, 7)]))));
        let roots = ax.tree(target, [100.0, 100.0, 400.0, 300.0], [400, 300]).unwrap();
        let (table, _) = element_table(&roots, target, [400, 300]);
        let buttons: Vec<_> = table.iter().filter(|e| e.title.as_deref() == Some("Go")).collect();
        assert_eq!(buttons.len(), 2);
        for action in [AxAction::Press, AxAction::Focus, AxAction::Insert("text".into())] {
            assert_eq!(ax.act(target, buttons[1], &action), Err("stale_target".into()));
        }
        assert!(ax.src.acted.is_empty());

        // The same object reachable twice is still one target.
        *ax.src.nodes.get_mut(&obj(":1.5", "/w")).unwrap().1.last_mut().unwrap() = obj(":1.5", "/go");
        ax.tree(target, [100.0, 100.0, 400.0, 300.0], [400, 300]).unwrap();
        assert_eq!(ax.act(target, buttons[1], &AxAction::Press), Ok("ax-press"));
        assert_eq!(ax.src.acted, vec![("press".into(), obj(":1.5", "/go"))]);
    }
}
