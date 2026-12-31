//! Linux Background resolves coordinates to a single accessible action.
//! No pointer down, movement or keyboard event is ever scheduled.
use super::*;
use crate::backend::RangeEdit;

fn hit(table: &privacy::ActionTable, x: i64, y: i64) -> Option<&AxElement> {
    let inside =
        |[left, top, w, h]: [i64; 4]| x >= left && y >= top && x < left.saturating_add(w) && y < top.saturating_add(h);
    if table.omitted.iter().any(|(_, rect)| inside(*rect)) {
        return None;
    }
    let mut rows = table.elements.iter().filter(|e| inside([e.x, e.y, e.w, e.h]));
    let row = rows.next()?;
    if rows.next().is_some() || row.enabled == Some(false) || row.role == privacy::SECURE_ROLE {
        return None;
    }
    table.identities.get(row.n? as usize - 1)?.as_ref()?;
    Some(row)
}

impl<T: Transport> Client<T> {
    pub(super) fn background_point(&mut self, c: &WireCommand, line: &Line, m: Mapping) -> Result<Value, String> {
        let target = self.binding().ok_or("no_target_app")?;
        let (_, before) = self.tables.back().ok_or("stale_target")?;
        if c.frame_seq.or(c.seq).is_none_or(|seq| seq < self.table_since) {
            return Err("stale_target".into());
        }
        let (x, y) = line.point().ok_or("bad_command")?;
        // A blank dialog can cover the only accessible control at this
        // point. Both ends of a drag must resolve to the same single window.
        let window_at = |x, y| {
            let (px, py) = m.to_global(x, y).ok()?;
            let mut windows = self
                .last_keep
                .as_ref()?
                .iter()
                .filter(|&&[left, top, w, h]| px >= left && py >= top && px < left + w && py < top + h);
            let window = windows.next()?;
            windows.next().is_none().then_some(window)
        };
        let window = window_at(x, y).ok_or("off_target_window")?;
        if let Line::Drag { x2, y2, .. } = *line
            && window_at(x2, y2) != Some(window)
        {
            return Err("off_target_window".into());
        }
        let row = hit(before, x, y).ok_or("off_target_window")?;
        let tree = self.b.ax.tree(target, m.region, m.frame)?;
        let now = privacy::action_table(self.b.ax.as_ref(), &tree, target, m.frame);
        if hit(&now, x, y) != Some(row)
            || unique_target(before, &now, row) != Some(row)
            || self.b.capture.privacy_hold().is_some()
            || input_interrupted()
        {
            return Err("stale_target".into());
        }
        match *line {
            Line::Click {
                button: lines::Button::Left,
                count: 1,
                ..
            } if matches!(
                row.role.as_str(),
                "button" | "checkbox" | "radio" | "tab" | "link" | "menuitem"
            ) =>
            {
                if self
                    .button_presses
                    .iter()
                    .any(|(prev, until)| *until > Instant::now() && near(prev, [row.x, row.y, row.w, row.h]))
                {
                    return Err("bad_command: button still activating".into());
                }
                let via = self.b.ax.act(target, row, &AxAction::Press)?;
                if row.role == "button" {
                    self.button_presses.retain(|(_, until)| *until > Instant::now());
                    self.button_presses
                        .push((row.clone(), Instant::now() + Duration::from_millis(300)));
                }
                self.record_action();
                Ok(json!({"via":via}))
            }
            Line::Scroll { dx, dy, .. } if row.role == "slider" => {
                let delta = match (row.w.cmp(&row.h), dx, dy) {
                    (std::cmp::Ordering::Greater, d, 0) | (std::cmp::Ordering::Less, 0, d) if d != 0 => d,
                    _ => return Err("bad_command: scroll along the range axis".into()),
                };
                self.adjust_range(target, &row.clone(), RangeEdit::Scroll(delta))
            }
            Line::Drag { x2, y2, .. }
                if row.role == "slider" && hit(before, x2, y2) == Some(row) && hit(&now, x2, y2) == Some(row) =>
            {
                let fraction = if row.w > row.h {
                    (x2 - row.x) as f64 / (row.w - 1) as f64
                } else if row.h > row.w {
                    (y2 - row.y) as f64 / (row.h - 1) as f64
                } else {
                    return Err("bad_command: ambiguous range axis".into());
                };
                self.adjust_range(target, &row.clone(), RangeEdit::Position(fraction))
            }
            _ => Err("bad_command: unsupported Background gesture on this control".into()),
        }
    }

    pub(super) fn adjust_range(
        &mut self,
        target: TargetBinding,
        row: &AxElement,
        edit: RangeEdit,
    ) -> Result<Value, String> {
        if row.enabled == Some(false) || self.b.capture.privacy_hold().is_some() || input_interrupted() {
            return Err("stale_target".into());
        }
        self.b.ax.adjust(target, row, edit)?;
        self.record_action();
        Ok(json!({"via":"ax-value","verified":true}))
    }
}
