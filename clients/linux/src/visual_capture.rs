//! KWin grants are scoped to the requesting bus connection and one Wayland client.
use super::*;
use crate::{
    atspi_dbus::DbusSource,
    guard::{Guard, UNKNOWN},
    proc::ProcProbe,
};
use freefall_client_core::protocol::Mode;
use std::rc::Rc;
use std::time::{Duration, Instant};

pub(crate) struct VisualCapture {
    pub(crate) guard: Rc<Guard>,
    pub(crate) devices: Option<Rc<crate::portal_dbus::PortalSession>>,
    owner: TargetBinding,
    bus: DbusSource,
    current: Option<VisualGrant>,
    pub(crate) layout: Layout,
    held: bool,
    encoder: crate::delta::Encoder,
    masked: std::cell::RefCell<Vec<[f64; 4]>>,
}

fn showing(info: &atspi::NodeInfo) -> Result<bool, String> {
    let visible = has_state(&info.states, state::SHOWING);
    if info.states.is_empty()
        || info.role == 0
        || matches!(info.role_name.as_str(), "" | "invalid" | "unknown")
        || (has_state(&info.states, state::FOCUSED)
            && (!visible || matches!(info.role_name.as_str(), "document web" | "document frame" | "web area")))
    {
        return Err(UNKNOWN.into());
    }
    Ok(visible)
}

// Match each top-level accessible exactly once. Window coordinates are local
// on Wayland. Equal-sized windows cannot be distinguished by size alone.
fn verify(
    src: &mut dyn Source,
    grant: &mut VisualGrant,
    probe: &dyn ProcessProbe,
) -> Result<std::collections::HashMap<ObjRef, [i32; 4]>, String> {
    let apps = atspi::target_apps(src, grant.owner, probe)?;
    let [app] = apps.as_slice() else {
        return Err(UNKNOWN.into());
    };
    let mut roots = std::collections::HashMap::new();
    let mut remaining = grant.windows.clone();
    let mut budget = atspi::MAX_NODES;
    for root in src.children(app)? {
        if root.bus != app.bus {
            return Err(UNKNOWN.into());
        }
        let info = src.info(&root)?;
        if !showing(&info)? {
            continue;
        }
        let [0, 0, w, h] = info.extents.ok_or(UNKNOWN)? else {
            return Err(UNKNOWN.into());
        };
        let mut matches = remaining.iter().enumerate().filter(|(_, (_, r))| r[2..] == [w, h]);
        let (i, _) = matches.next().ok_or(UNKNOWN)?;
        if matches.next().is_some() || info.secure() {
            return Err(UNKNOWN.into());
        }
        let (_, rect @ [left, top, _, _]) = remaining.swap_remove(i);
        let mut stack = src.children(&root)?;
        if roots.insert(root, rect).is_some() {
            return Err(UNKNOWN.into());
        }
        while let Some(obj) = stack.pop() {
            if obj.bus != app.bus || budget == 0 || stack.len() >= budget {
                return Err(UNKNOWN.into());
            }
            budget -= 1;
            let child = src.info(&obj)?;
            if !showing(&child)? {
                continue;
            }
            if child.secure() {
                let [x, y, a, b] = child.extents.ok_or(UNKNOWN)?;
                if x < 0 || y < 0 || a <= 0 || b <= 0 || x > w - a || y > h - b {
                    return Err(UNKNOWN.into());
                }
                grant.masks.push([
                    f64::from(left) + f64::from(x) - 1.,
                    f64::from(top) + f64::from(y) - 1.,
                    f64::from(a) + 2.,
                    f64::from(b) + 2.,
                ]);
            } else {
                stack.extend(src.children(&obj)?);
            }
        }
    }
    if !remaining.is_empty()
        || src.pid(&app.bus) != Some(grant.owner.pid)
        || probe.start_time(grant.owner.pid) != Some(grant.owner.start_time)
    {
        return Err(UNKNOWN.into());
    }
    Ok(roots)
}

impl VisualGrant {
    pub(crate) fn read(guard: &Guard, owner: TargetBinding) -> Option<VisualGrant> {
        let data = guard.read("sharedWindows", &()).ok()?;
        let (generation, rows) = data.split_first()?;
        let (rows, extra) = rows.as_chunks::<7>();
        let names = crate::proc::names(owner.pid);
        if !extra.is_empty()
            || rows.is_empty()
            || names.is_empty()
            || names.iter().any(|s| crate::guard::manager(s))
            || ProcProbe.start_time(owner.pid) != Some(owner.start_time)
        {
            return None;
        }
        let mut windows = Vec::new();
        let mut budget = 16_000_000;
        for [id, x, y, w, h, class, desktop] in rows {
            if crate::guard::manager(class) || crate::guard::manager(desktop) || id.is_empty() {
                return None;
            }
            let rect: [i32; 4] = [x.parse().ok()?, y.parse().ok()?, w.parse().ok()?, h.parse().ok()?];
            if !(1..=8192).contains(&rect[2]) || !(1..=8192).contains(&rect[3]) {
                return None;
            }
            budget -= rect[2] * rect[3];
            if budget < 0 {
                return None;
            }
            windows.push((id.clone(), rect));
        }
        Some(VisualGrant {
            owner,
            generation: generation.parse().ok()?,
            windows,
            masks: vec![],
        })
    }
}

impl VisualCapture {
    pub fn start(owner: TargetBinding, mode: Mode) -> Result<Self, String> {
        let mut guard = Guard::connect()?;
        if matches!(mode, Mode::Guide | Mode::Drive) {
            guard.bind_private(owner, mode == Mode::Guide)?;
        }
        let guard = Rc::new(guard);
        if guard.read("requestWindows", &(owner.pid,))? != ["pending"] {
            return Err("KWin could not request Private window sharing.".into());
        }
        Self::wait_for_approval(&guard, Instant::now() + Duration::from_secs(31))?;
        Ok(Self {
            guard,
            devices: None,
            owner,
            bus: DbusSource::without_enabling()?,
            current: None,
            layout: Layout::default(),
            held: true,
            encoder: Default::default(),
            masked: Default::default(),
        })
    }

    fn wait_for_approval(guard: &Guard, deadline: Instant) -> Result<(), String> {
        loop {
            let state = guard.read("sharedWindows", &())?;
            if state.is_empty() || Instant::now() >= deadline || freefall_client_core::session::input_interrupted() {
                return Err("KWin window sharing was declined or expired.".into());
            }
            if state != ["pending"] {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn visual_identity(&self, focus: String) -> String {
        if self.devices.is_some() {
            return focus;
        }
        // Keep the original capture masks in the Guide identity as well
        // as the active field masks checked by Guard.
        format!("{focus}:{:?}", self.masked.borrow())
    }

    fn snapshot(&self) -> Option<VisualGrant> {
        VisualGrant::read(&self.guard, self.owner)
    }

    fn capture(&self, plan: &CapturePlan) -> Result<Canvas, String> {
        let mut before = self.current.clone().ok_or(UNKNOWN)?;
        let evidence = self.guard.private.map(|_| self.guard.probe()).transpose()?;
        let verify_now = |grant: &mut VisualGrant| {
            verify(
                &mut self.bus.reader(Instant::now() + Duration::from_millis(700)),
                grant,
                &ProcProbe,
            )
        };
        let roots = verify_now(&mut before)?;
        let mut layers = Vec::new();
        for (id, [_, _, w, h]) in &before.windows {
            let rgba = self.guard.window_pixels(before.generation, id)?;
            let stride = *w as usize * 4;
            if rgba.len() != stride * *h as usize {
                return Err(UNKNOWN.into());
            }
            let mut rgb = Vec::with_capacity(rgba.len() / 4 * 3);
            for row in rgba.chunks_exact(stride).rev() {
                for pixel in row.as_chunks::<4>().0 {
                    rgb.extend_from_slice(&pixel[..3])
                }
            }
            layers.push((id.clone(), rgb));
        }
        let mut after = self.snapshot().ok_or(UNKNOWN)?;
        if verify_now(&mut after)? != roots {
            return Err(UNKNOWN.into());
        }
        let mut canvas = before.compose(Some(&after), &layers, plan.region.map(|x| x as i32))?;
        freefall_client_core::privacy::black_out(
            &mut canvas.rgb,
            canvas.width,
            canvas.height,
            3,
            plan.region,
            &plan.hide,
        );
        let canvas = canvas.fit_width(crate::pixels::frame_width());
        if let Some(first) = evidence {
            let last = self.guard.probe()?;
            if !last.matches_frame(Some(&first)) {
                return Err(UNKNOWN.into());
            }
            *self.guard.frame.borrow_mut() = Some(last);
        }
        if self.snapshot() != self.current {
            return Err(UNKNOWN.into());
        }
        self.masked.replace(before.masks);
        *self.layout.borrow_mut() = roots;
        Ok(canvas)
    }
}

impl Capture for VisualCapture {
    fn refresh(&mut self) {
        self.current = self.snapshot();
        if self.guard.private.is_some() {
            self.guard.frame.replace(None);
            self.guard.grant.replace(self.current.clone());
        }
        self.held = self.current.is_none();
        self.layout.borrow_mut().clear();
    }
    fn frame_focus_identity(&self) -> Option<String> {
        self.guard
            .frame
            .borrow()
            .as_ref()
            .map(|f| self.visual_identity(f.focus.clone()))
    }
    fn visual_context(&self) -> Option<(String, Vec<[f64; 4]>)> {
        self.guard.private?;
        let (focus, mut masks) = self.guard.visual_context()?;
        masks.extend_from_slice(&self.masked.borrow());
        Some((self.visual_identity(focus), masks))
    }
    fn private_visual_bounds(&self) -> Option<[f64; 4]> {
        self.guard.private_client.get()
    }
    fn focus_identity(&mut self) -> Result<Option<String>, String> {
        if self.guard.private.is_none() {
            return Ok(None);
        }
        self.guard
            .verify()
            .map(|focus| Some(self.visual_identity(focus)))
            .map_err(String::from)
    }
    fn editable_focus_identity(&mut self) -> Result<Option<String>, String> {
        if self.guard.private.is_none() {
            return Ok(None);
        }
        self.guard.verify()?;
        Ok(self.guard.frame.borrow().as_ref().and_then(|e| e.editable.clone()))
    }
    fn focused_password(&self) -> Option<bool> {
        self.guard.frame.borrow().as_ref().map(|e| e.secure)
    }
    fn privacy_hold(&self) -> Option<&'static str> {
        (self.held || self.current.is_none() || self.snapshot() != self.current)
            .then_some("Private capture paused. Check KWin approval and app accessibility.")
    }
    fn user_events(&self, t: f64) -> Vec<freefall_client_core::safety::UserEvent> {
        if self.devices.as_ref().is_some_and(|s| s.active().is_err()) {
            return crate::monitor::stop_events(t).to_vec();
        }
        self.guard.poll(t)
    }
    fn user_press(&self) -> Option<u64> {
        self.guard.counters().ok().map(|a| if a[4] == 1 { a[2] } else { 0 })
    }
    fn displays(&self) -> Vec<DisplayInfo> {
        let [x, y, width_pt, height_pt] = self.bounds();
        vec![DisplayInfo {
            id: 1,
            origin: [x, y],
            width_pt,
            height_pt,
            scale: 1.,
        }]
    }
    fn display_bounds(&self, id: u32) -> Option<[f64; 4]> {
        (id == 1).then(|| self.bounds())
    }
    fn windows(&self) -> Vec<WindowInfo> {
        self.current
            .iter()
            .flat_map(|g| g.windows.iter())
            .map(|(_, r)| WindowInfo {
                owner: self.owner,
                rect: r.map(f64::from),
                on_screen: true,
            })
            .collect()
    }
    fn grab(&mut self, id: u32, plan: &CapturePlan) -> Result<Frame, String> {
        crate::delta::whole(self.checked_canvas(id, plan)?, Some(self.owner), None)
    }

    fn supports_delta(&self) -> bool {
        true
    }

    fn reset_delta(&mut self) {
        self.encoder.reset();
    }

    fn grab_changed(&mut self, id: u32, plan: &CapturePlan) -> Result<Option<Frame>, String> {
        let canvas = self.checked_canvas(id, plan)?;
        self.encoder.changed(canvas, Some(self.owner), None)
    }
}

impl VisualCapture {
    fn checked_canvas(&mut self, id: u32, plan: &CapturePlan) -> Result<Canvas, String> {
        self.held = true;
        if id != 1
            || plan.target_pid != Some(self.owner.pid)
            || plan.keep.as_ref() != Some(&self.windows().iter().map(|w| w.rect).collect())
        {
            return Err(UNKNOWN.into());
        }
        let result = self.capture(plan);
        self.held = result.is_err();
        result
    }
}
impl VisualCapture {
    fn bounds(&self) -> [f64; 4] {
        let windows = self.windows();
        let Some(first) = windows.first() else {
            return [0., 0., 1., 1.];
        };
        let [mut x, mut y, w, h] = first.rect;
        let (mut right, mut bottom) = (x + w, y + h);
        for window in windows {
            let [a, b, c, d] = window.rect;
            x = x.min(a);
            y = y.min(b);
            right = right.max(a + c);
            bottom = bottom.max(b + d);
        }
        [x, y, right - x, bottom - y]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::atspi::tests::{Alive, FakeBus, obj};
    use std::collections::HashMap;

    struct Pending;
    #[zbus::interface(name = "ai.freefall.Guard")]
    impl Pending {
        #[zbus(name = "sharedWindows")]
        fn shared(&self) -> Vec<String> {
            vec!["pending".into()]
        }

        #[zbus(name = "windowPixels")]
        async fn pixels(&self, _epoch: u64, _id: &str) -> Vec<u8> {
            async_io::Timer::after(Duration::from_secs(5)).await;
            vec![1]
        }
    }

    #[test]
    #[ignore = "starts a private dbus-daemon"]
    fn pending_approval_expires_and_silent_pixel_requests_time_out() {
        let bus = crate::test_bus::TestBus::start();
        let builder = bus.connection().serve_at("/FreefallGuard", Pending).unwrap();
        let service = crate::bus::connect(builder, Duration::from_secs(5)).unwrap();
        let owner = service.unique_name().unwrap().to_string();
        let conn = crate::bus::connect(bus.connection(), Duration::from_millis(500)).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let guard = Guard::fixture(conn, owner);
            let deadline = Instant::now() + Duration::from_millis(50);
            let result = VisualCapture::wait_for_approval(&guard, deadline);
            assert!(Instant::now() >= deadline);
            assert!(result.unwrap_err().contains("expired"));
            let start = Instant::now();
            assert!(guard.window_pixels(1, "target").is_err());
            assert!(start.elapsed() >= Duration::from_millis(450));
            tx.send(()).unwrap();
        });
        rx.recv_timeout(Duration::from_secs(3)).expect("KWin request stalled");
    }

    #[test]
    fn private_grant_maps_secure_fields_in_overlapping_dialogs_and_refuses_ambiguous_roots() {
        let mut bus = FakeBus::fixture();
        bus.window_relative = true;
        let app = obj(":1.5", "/org/a11y/atspi/accessible/root");
        let main = obj(":1.5", "/w");
        let dialog = obj(":1.5", "/dialog");
        let mut node = bus.nodes[&main].clone();
        node.0.extents = Some([0, 0, 400, 300]);
        node.1 = vec![obj(":1.5", "/go")];
        bus.nodes.insert(main.clone(), node.clone());
        node.0.extents = Some([0, 0, 320, 200]);
        node.1 = vec![obj(":1.5", "/pw")];
        bus.nodes.insert(dialog.clone(), node);
        bus.nodes.get_mut(&app).unwrap().1.push(dialog.clone());
        let mut grant = VisualGrant {
            owner: TargetBinding { pid: 10, start_time: 7 },
            generation: 1,
            windows: vec![
                ("main".into(), [5, 10, 400, 300]),
                ("dialog".into(), [20, 50, 320, 200]),
            ],
            masks: vec![],
        };
        let probe = Alive(HashMap::from([(10, 7)]));
        let layout = verify(&mut bus, &mut grant, &probe).unwrap();
        assert_eq!(layout[&dialog], [20, 50, 320, 200]);
        assert_eq!(grant.masks, [[129., 189., 202., 26.]]);
        assert!(bus.text_reads.is_empty());
        bus.nodes.get_mut(&dialog).unwrap().0.role_name = "unknown".into();
        assert!(verify(&mut bus, &mut grant, &probe).is_err());
        bus.nodes.get_mut(&dialog).unwrap().0.role_name = "dialog".into();
        let button = obj(":1.5", "/go");
        for role in ["document web", "document frame", "web area"] {
            let info = &mut bus.nodes.get_mut(&button).unwrap().0;
            info.role_name = role.into();
            info.states[0] |= 1 << state::FOCUSED;
            assert!(verify(&mut bus, &mut grant, &probe).is_err(), "{role}");
        }
        bus.nodes.get_mut(&button).unwrap().0.role_name = "unknown".into();
        assert!(verify(&mut bus, &mut grant, &probe).is_err());
        bus.nodes.get_mut(&button).unwrap().0.role_name = "push button".into();
        assert!(verify(&mut bus, &mut grant, &Alive(HashMap::from([(10, 8)]))).is_err());
        bus.nodes.get_mut(&obj(":1.5", "/pw")).unwrap().0.extents = None;
        assert!(verify(&mut bus, &mut grant, &probe).is_err());
        grant.windows[1].1 = [20, 50, 400, 300];
        assert!(verify(&mut bus, &mut grant, &probe).is_err());
    }
}
