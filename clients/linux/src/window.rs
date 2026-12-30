//! Private Background on Wayland. Like upstream #2868, use a blank frame
//! for table coordinates. No portal, screen pixels or global input grant.
use crate::atspi::{self, ObjRef, Source, has_state, state};
#[cfg(target_os = "linux")]
use crate::pixels::Canvas;
#[cfg(target_os = "linux")]
use freefall_client_core::backend::{Capture, Frame};
#[cfg(target_os = "linux")]
use freefall_client_core::privacy::{CapturePlan, WindowInfo};
use freefall_client_core::privacy::{ProcessProbe, TargetBinding};
#[cfg(target_os = "linux")]
use freefall_client_core::protocol::DisplayInfo;

const UNAVAILABLE: &str =
    "Private Background needs one visible, accessible app window. Check accessibility and reconnect.";

#[derive(Clone, PartialEq)]
pub(crate) struct Window {
    owner: TargetBinding,
    pub(crate) root: ObjRef,
    size: [u32; 2],
}

impl Window {
    pub fn resolve(src: &mut dyn Source, owner: TargetBinding, probe: &dyn ProcessProbe) -> Result<Self, String> {
        let apps = atspi::target_apps(src, owner, probe)?;
        let [app] = apps.as_slice() else {
            return Err(UNAVAILABLE.into());
        };
        let mut window = None;
        for root in src.children(app)? {
            if root.bus != app.bus {
                return Err(UNAVAILABLE.into());
            }
            let info = src.info(&root)?;
            if !has_state(&info.states, state::SHOWING) {
                continue;
            }
            let [_, _, w, h] = info.extents.ok_or(UNAVAILABLE)?;
            if i64::from(w) * i64::from(h) > 16_000_000
                || window.is_some()
                || !(1..=8192).contains(&w)
                || !(1..=8192).contains(&h)
            {
                return Err(UNAVAILABLE.into());
            }
            window = Some(Self {
                owner,
                root,
                size: [w as u32, h as u32],
            });
        }
        window.ok_or_else(|| UNAVAILABLE.into())
    }

    pub fn check(&self, src: &mut dyn Source, probe: &dyn ProcessProbe) -> Result<(), String> {
        if *self != Self::resolve(src, self.owner, probe)? {
            return Err("stale_target".into());
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
pub(crate) struct Controls {
    window: Window,
    jpeg: Vec<u8>,
}

#[cfg(target_os = "linux")]
impl Controls {
    pub fn new(window: Window) -> Result<Self, String> {
        let [width, height] = window.size;
        Ok(Self {
            window,
            jpeg: Canvas::black(width, height).jpeg(75)?,
        })
    }
    fn bounds(&self) -> [f64; 4] {
        let [w, h] = self.window.size;
        [0., 0., w.into(), h.into()]
    }
}

#[cfg(target_os = "linux")]
impl Capture for Controls {
    fn displays(&self) -> Vec<DisplayInfo> {
        let [_, _, width_pt, height_pt] = self.bounds();
        vec![DisplayInfo {
            id: 1,
            origin: [0., 0.],
            width_pt,
            height_pt,
            scale: 1.,
        }]
    }
    fn display_bounds(&self, id: u32) -> Option<[f64; 4]> {
        (id == 1).then(|| self.bounds())
    }
    fn windows(&self) -> Vec<WindowInfo> {
        vec![WindowInfo {
            owner: self.window.owner,
            rect: self.bounds(),
            on_screen: true,
        }]
    }
    fn grab(&mut self, id: u32, plan: &CapturePlan) -> Result<Frame, String> {
        if id != 1 || plan.keep.is_none() || plan.target_pid != Some(self.window.owner.pid) {
            return Err(UNAVAILABLE.into());
        }
        let [width, height] = self.window.size;
        Ok(Frame {
            captured: None,
            jpeg: self.jpeg.clone(),
            width,
            height,
            owner: Some(self.window.owner),
        })
    }
}
/// An accessibility-only grant does not authorize launching or activating apps.
#[cfg(target_os = "linux")]
pub(crate) struct NoDesktopInput {
    pub window: Window,
    pub src: crate::atspi_dbus::DbusSource,
}

#[cfg(target_os = "linux")]
impl freefall_client_core::backend::Input for NoDesktopInput {
    fn opener_for(&self, target: Option<TargetBinding>, name: &str) -> Option<freefall_client_core::backend::Opener> {
        if target == Some(self.window.owner) && crate::input::opener::web_link(name) {
            Some(crate::input::opener::open)
        } else {
            None
        }
    }

    fn check_open(
        &self,
        _mode: freefall_client_core::protocol::Mode,
        deadline: std::time::Instant,
    ) -> Result<(), String> {
        self.window
            .check(&mut self.src.reader(deadline), &crate::proc::ProcProbe)
    }

    fn name(&self) -> &'static str {
        "at-spi"
    }
    fn post(
        &mut self,
        _: &[freefall_client_core::plan::PlannedEvent],
        _: freefall_client_core::protocol::Mode,
        _: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        Err(crate::input::BACKGROUND_REFUSAL.into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atspi::tests::{Alive, FakeBus, obj};
    use std::collections::HashMap;

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn private_controls_only_offer_web_links_for_the_bound_owner() {
        use freefall_client_core::backend::Input;
        let owner = TargetBinding { pid: 10, start_time: 7 };
        let bus = crate::test_bus::TestBus::start();
        let input = NoDesktopInput {
            window: Window {
                owner,
                root: obj(":1.5", "/w"),
                size: [400, 300],
            },
            src: crate::atspi_dbus::DbusSource::fixture(bus.connect()),
        };
        assert!(input.opener().is_none());
        assert!(input.opener_for(Some(owner), "https://example.org").is_some());
        assert!(input.opener_for(None, "https://example.org").is_none());
        assert!(
            input
                .opener_for(Some(TargetBinding { start_time: 8, ..owner }), "https://example.org")
                .is_none()
        );
        for other in ["Kate", "/home", "mailto:a@example.org"] {
            assert!(input.opener_for(Some(owner), other).is_none());
        }
        use std::time::{Duration, Instant};
        struct SlowRegistry;
        #[zbus::interface(name = "org.a11y.atspi.Accessible")]
        impl SlowRegistry {
            fn get_children(&self) -> Vec<(String, zbus::zvariant::OwnedObjectPath)> {
                std::thread::sleep(Duration::from_secs(2));
                vec![]
            }
        }
        let registry = bus.connect();
        registry
            .object_server()
            .at("/org/a11y/atspi/accessible/root", SlowRegistry)
            .unwrap();
        registry.request_name("org.a11y.atspi.Registry").unwrap();
        let start = Instant::now();
        assert!(
            input
                .check_open(
                    freefall_client_core::protocol::Mode::Background,
                    start + Duration::from_millis(100)
                )
                .is_err()
        );
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn one_window_only_and_no_rebinding_by_size_or_name() {
        let owner = TargetBinding { pid: 10, start_time: 7 };
        let probe = Alive(HashMap::from([(10, 7)]));
        let mut bus = FakeBus::fixture();
        bus.window_relative = true;
        let first = Window::resolve(&mut bus, owner, &probe).unwrap();
        assert_eq!(first.size, [400, 300]);
        assert!(bus.text_reads.is_empty());
        assert!(bus.info_reads.iter().all(|o| o.bus == ":1.5"));
        let root = obj(":1.5", "/org/a11y/atspi/accessible/root");
        let other = obj(":1.5", "/replacement");
        bus.nodes.insert(other.clone(), bus.nodes[&obj(":1.5", "/w")].clone());
        bus.nodes.get_mut(&root).unwrap().1.push(other.clone());
        assert!(Window::resolve(&mut bus, owner, &probe).is_err());
        bus.nodes.get_mut(&root).unwrap().1 = vec![other];
        assert!(
            crate::atspi::read_apps(
                &mut bus,
                owner,
                &probe,
                [0., 0., 400., 300.],
                [400, 300],
                &[root],
                Some(&first.root)
            )
            .is_err()
        );
        assert!(bus.text_reads.is_empty());
        assert!(first.check(&mut bus, &probe).is_err());
    }
}
