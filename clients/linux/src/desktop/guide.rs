//! Only projected coordinates and plain text cross the desktop IPC boundary.
use freefall_client_core::{lines::Guide, plan::Mapping};
use serde_json::{Value, json};

fn project(mark: &Guide, map: Mapping) -> Option<(&'static str, Vec<f64>, (f64, f64))> {
    let [w, h] = map.frame.map(i64::from);
    let [left, top, width, height] = map.region;
    let (sx, sy) = (width / w as f64, height / h as f64);
    let point = |x, y| map.to_global(x, y).ok();
    Some(match *mark {
        Guide::Point(x, y, _) => {
            let p = point(x, y)?;
            ("point", vec![p.0, p.1], p)
        }
        Guide::Circle(x, y, r) if x >= r && y >= r && x + r < w && y + r < h => {
            let p = point(x, y)?;
            ("circle", vec![p.0, p.1, r as f64 * sx, r as f64 * sy], p)
        }
        Guide::Arrow(x, y, u, v) => {
            let start = point(x, y)?;
            let end = point(u, v)?;
            ("arrow", vec![start.0, start.1, end.0, end.1], end)
        }
        Guide::Highlight(x, y, a, b) if x + a <= w && y + b <= h => {
            let rect = [left + x as f64 * sx, top + y as f64 * sy, a as f64 * sx, b as f64 * sy];
            (
                "highlight",
                rect.to_vec(),
                (rect[0] + rect[2] / 2., rect[1] + rect[3] / 2.),
            )
        }
        _ => return None,
    })
}

pub(super) fn instruction(mark: Guide, frame: Option<(Mapping, Vec<[f64; 4]>)>) -> Value {
    if matches!(mark, Guide::Clear) {
        return json!({"type":"visual_clear"});
    }
    let label = match &mark {
        Guide::Point(_, _, label) => label.as_str(),
        _ => "",
    };
    let target = if label.is_empty() {
        "the control".to_owned()
    } else {
        format!("“{label}”")
    };
    if let Some((map, avoid)) = frame
        && let Some((shape, coords, (x, y))) = project(&mark, map)
    {
        let [left, top, width, height] = map.region;
        let column = ((x - left) * 3. / width) as usize;
        let row = ((y - top) * 3. / height) as usize;
        let area = [
            "top left",
            "top center",
            "top right",
            "middle left",
            "center",
            "middle right",
            "bottom left",
            "bottom center",
            "bottom right",
        ][row * 3 + column];
        let direction = format!("Look for {target} near the {area} of the shared display.");
        return json!({"type":"guide","shape":shape,"coords":coords,"label":label,"direction":direction,"region":map.region,"avoid":avoid});
    }
    let direction = if label.is_empty() {
        "Follow the answer above. Share the full display again to refresh the target.".to_owned()
    } else {
        format!("Look for {target}. Its location could not be verified.")
    };
    json!({"type":"guide","direction":direction})
}

#[cfg(test)]
mod tests {
    use super::*;
    use freefall_client_core::lines::guide;
    #[test]
    fn guide_and_input_agree_on_offset_fractional_frames() {
        let map = Mapping {
            region: [-1200., -30., 1200., 800.],
            frame: [1800, 1200],
        };
        let event = |s| instruction(guide(s).unwrap(), Some((map, vec![])));
        assert_eq!(event("point 40, 18: 'Here'")["label"], "Here");
        for length in [120, 121] {
            assert_eq!(
                guide(&format!("point 40 18 '{}'", "a".repeat(length))).is_some(),
                length == 120
            );
        }
        let point = event("point 100 200 \"Find file\"");
        assert_eq!(point["coords"], json!(map.to_global(100, 200).unwrap()));
        assert_eq!(point["label"], "Find file");
        assert!(point["direction"].as_str().unwrap().contains("top left"));
        assert_eq!(event("arrow 0 1 100 200")["coords"][2], point["coords"][0]);
        assert_eq!(
            event("highlight 150 300 60 90")["coords"],
            json!([-1100., 170., 40., 60.])
        );
        assert_eq!(event("circle 100 200 30")["coords"][2], 20.);
        assert_eq!(event("clear")["type"], "visual_clear");
        for s in ["arrow 0 1 1800 10", "circle 2 2 10", "highlight 0 0 1801 5"] {
            assert!(event(s).get("region").is_none());
        }
        let stale = instruction(guide("point 1 2 \"File\"").unwrap(), None);
        assert!(stale["direction"].as_str().unwrap().contains("File") && stale.get("region").is_none());
        for s in [
            "clear all",
            "point #1",
            "point -3 2",
            "point 1 2 \"a\\nb\"",
            "arrow 1 2 1 2",
            "circle 1 2 0",
            "highlight 1 2 3",
            "click 0 0",
        ] {
            assert!(guide(s).is_none(), "{s}");
        }
    }
}
