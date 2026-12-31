//! Only projected coordinates and plain text cross the desktop IPC boundary.
use freefall_client_core::{
    lines::{Guide, Shape},
    plan::Mapping,
};
use serde_json::{Value, json};

fn project(mark: &Guide, map: Mapping) -> Option<(&'static str, Vec<f64>, (f64, f64))> {
    let [w, h] = map.frame.map(i64::from);
    let [left, top, width, height] = map.region;
    let (sx, sy) = (width / w as f64, height / h as f64);
    let point = |x, y| map.to_global(x, y).ok();
    Some(match mark.shape {
        Shape::Answer => {
            let p = (left + width / 2., top + height / 2.);
            ("answer", vec![p.0, p.1], p)
        }
        Shape::Point(x, y) | Shape::Card(x, y) | Shape::Label(x, y) | Shape::Step(x, y, _) => {
            let name = match mark.shape {
                Shape::Step(..) => "step",
                Shape::Card(..) => "card",
                Shape::Label(..) => "label",
                _ => "point",
            };
            let p = point(x, y)?;
            (name, vec![p.0, p.1], p)
        }
        Shape::Circle(x, y, r) if x >= r && y >= r && x + r < w && y + r < h => {
            let p = point(x, y)?;
            ("circle", vec![p.0, p.1, r as f64 * sx, r as f64 * sy], p)
        }
        Shape::Arrow(x, y, u, v) => {
            let start = point(x, y)?;
            let end = point(u, v)?;
            ("arrow", vec![start.0, start.1, end.0, end.1], end)
        }
        Shape::Highlight(x, y, a, b) if x + a <= w && y + b <= h => {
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

pub(super) fn instruction(mark: Guide, frame: Option<(Mapping, Vec<[f64; 4]>)>, client: Option<[f64; 4]>) -> Value {
    if matches!(mark.shape, Shape::Clear) {
        return json!({"type":"visual_clear"});
    }
    if matches!(mark.shape, Shape::Erase) {
        return json!({"type":"guide_erase","id":mark.id});
    }
    let number = if let Shape::Step(_, _, number) = mark.shape {
        Some(number)
    } else {
        None
    };
    let label = mark.label.as_str();
    let target = if label.is_empty() {
        "the control".to_owned()
    } else {
        format!("“{label}”")
    };
    if let Some((map, avoid)) = frame
        && let Some((shape, coords, anchor)) = project(&mark, map)
        && let [left, top, width, height] = client.unwrap_or(map.region)
        && let (x, y) = if shape == "answer" {
            (left + width / 2., top + height / 2.)
        } else {
            anchor
        }
        && x >= left
        && y >= top
        && x < left + width
        && y < top + height
    {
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
        let surface = if client.is_some() { "app window" } else { "display" };
        let direction = match shape {
            "answer" => label.to_owned(),
            "step" => format!(
                "Step {} — {target} near the {area} of the shared {surface}.",
                number.unwrap()
            ),
            _ => format!("Look for {target} near the {area} of the shared {surface}."),
        };
        return json!({"type":"guide","shape":shape,"number":number,"id":mark.id,"coords":coords,"label":label,"direction":direction,"region":client.unwrap_or(map.region),"private":client.is_some(),"avoid":avoid});
    }
    let direction = if label.is_empty() || !matches!(mark.shape, Shape::Point(..)) {
        "Follow the answer above. The location could not be verified.".to_owned()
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
    fn extended_guide_uses_frame_pixels_and_rejects_stale_notes() {
        let map = Mapping {
            region: [-900., 100., 900., 500.],
            frame: [1800, 1000],
        };
        let event = |s| instruction(guide(s).unwrap(), Some((map, vec![])), None);
        assert_eq!(event(r#"answer "Contact @alice" @note"#)["id"], "note");
        assert_eq!(event(r#"answer "Contact @alice""#)["label"], "Contact @alice");
        let badge = event("step 3 200 300 'Save' @save");
        assert_eq!(badge["coords"], json!([-799.75, 250.25]));
        assert_eq!(badge["number"], 3);
        assert_eq!(badge["id"], "save");
        assert_eq!(event("erase @save")["type"], "guide_erase");
        assert_eq!(event("card 2 4 'First\\nNext'")["label"], "First\nNext");
        assert_eq!(event("label 2 4 'Tag'")["shape"], "label");
        assert_eq!(event("answer 'Done'")["shape"], "answer");
        assert_eq!(event("box 2 4 20 20 'Name'")["label"], "Name");
        assert!(event("step 1 1800 1").get("region").is_none());
        assert!(
            instruction(guide("answer 'Expired'").unwrap(), None, None)
                .get("label")
                .is_none()
        );
        for invalid in [
            "card 2 4 ''",
            "step 0 1 2",
            "step 100 1 2",
            "answer 'x' @?",
            "label 2 4 'a\\nb'",
            "note 'hi'",
            "step 1 #2",
        ] {
            assert!(guide(invalid).is_none(), "{invalid}");
        }
    }

    #[test]
    fn private_guide_maps_the_crop_then_limits_the_layer_to_the_active_client() {
        let map = Mapping {
            region: [100., 50., 900., 600.],
            frame: [1800, 1200],
        };
        let client = [400., 250., 400., 300.];
        let event = |s| instruction(guide(s).unwrap(), Some((map, vec![])), Some(client));
        let point = event("point 650 450");
        assert_eq!(point["coords"], json!([425.25, 275.25]));
        assert_eq!(point["region"], json!(client));
        assert_eq!(point["private"], true);
        assert!(point["direction"].as_str().unwrap().contains("top left"));
        assert!(event("point 100 50").get("region").is_none());
    }

    #[test]
    fn stale_guide_does_not_ask_to_widen_sharing() {
        let event = instruction(guide("circle 100 100 10").unwrap(), None, None);
        assert!(event.get("coords").is_none());
        assert!(event["direction"].as_str().unwrap().contains("could not be verified"));
    }

    #[test]
    fn guide_and_input_agree_on_offset_fractional_frames() {
        let map = Mapping {
            region: [-1200., -30., 1200., 800.],
            frame: [1800, 1200],
        };
        let event = |s| instruction(guide(s).unwrap(), Some((map, vec![])), None);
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
        let stale = instruction(guide("point 1 2 \"File\"").unwrap(), None, None);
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
