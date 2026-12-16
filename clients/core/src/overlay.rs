//! What the on-screen overlay shows: where the agent is about to act, in
//! global points, with a short label, and when it stopped or paused.
//!
//! OS-neutral. The session sends an [`OverlayEvent`] before every command
//! that posts input, in dry-run as well as live, so a dry run shows each
//! planned target without touching anything. The Windows client draws these
//! (`win::overlay`); a client without an overlay ignores them.
//!
//! Labels never carry what is typed (it can be a message, an address or a
//! password the user dictated): `type` says how many characters, nothing more.

use crate::lines::Line;
use crate::plan::Mapping;

/// Side of the box drawn around a pointer target, in global points.
pub const POINT_BOX: f64 = 36.0;

#[derive(Debug, Clone, PartialEq)]
pub struct Highlight {
    /// `[x, y, w, h]` in global points; None for keys with no target point
    /// (the label alone is shown).
    pub rect: Option<[f64; 4]>,
    pub label: String,
    /// True when the command will really be posted (background or drive).
    pub live: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum OverlayEvent {
    /// The next command's target.
    Target(Highlight),
    /// Nothing is about to happen: hide the highlight.
    Clear,
    /// The user took over (mouse or keyboard): queued work was dropped.
    Paused,
    /// Esc twice (or the hooks were lost): everything stopped for good.
    Stopped,
}

pub type OverlaySink = Box<dyn FnMut(OverlayEvent)>;

/// A content-free label for a command line.
pub fn label(line: &Line) -> String {
    let chars = |t: &str| {
        let n = t.chars().count();
        if n == 1 { "1 character".to_string() } else { format!("{n} characters") }
    };
    match line {
        Line::Move { .. } => "move".into(),
        Line::Click { count: 2, .. } | Line::Double { .. } => "double-click".into(),
        Line::Click { button, .. } => match button {
            crate::lines::Button::Left => "click".into(),
            crate::lines::Button::Right => "right-click".into(),
            crate::lines::Button::Middle => "middle-click".into(),
        },
        Line::Drag { .. } => "drag".into(),
        Line::Scroll { .. } => "scroll".into(),
        Line::Type { text } => format!("type ({})", chars(text)),
        Line::Press { keys } => format!("press {}", keys.join("+")),
        Line::Hold { key } => format!("hold {key}"),
        Line::Release { key } => format!("release {key}"),
        Line::PressElement { n } => format!("press #{n}"),
        Line::TypeElement { n, text } => format!("type into #{n} ({})", chars(text)),
        Line::FocusElement { n } => format!("focus #{n}"),
        Line::Open { .. } => "open an app".into(),
        Line::Wait { .. } => "wait".into(),
        Line::NoInput { verb } => verb.clone(),
    }
}

/// The box around a frame-pixel point, in global points.
pub fn point_rect(m: &Mapping, px: i64, py: i64) -> Option<[f64; 4]> {
    let (x, y) = m.to_global(px, py).ok()?;
    let h = POINT_BOX / 2.0;
    Some([x - h, y - h, POINT_BOX, POINT_BOX])
}

/// An element's frame-pixel rect `[x, y, w, h]`, in global points.
pub fn element_rect(m: &Mapping, x: i64, y: i64, w: i64, h: i64) -> [f64; 4] {
    let [fw, fh] = m.frame;
    let sx = m.region[2] / fw.max(1) as f64;
    let sy = m.region[3] / fh.max(1) as f64;
    [
        m.region[0] + x as f64 * sx,
        m.region[1] + y as f64 * sy,
        (w.max(1) as f64) * sx,
        (h.max(1) as f64) * sy,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lines;

    #[test]
    fn labels_never_carry_typed_text() {
        let l = lines::parse(r#"type "my secret pin 4321""#).unwrap();
        let s = label(&l);
        assert_eq!(s, "type (18 characters)");
        assert!(!s.contains("secret") && !s.contains("4321"));
        let l = lines::parse(r#"type #3 "hello""#).unwrap();
        assert_eq!(label(&l), "type into #3 (5 characters)");
        assert_eq!(label(&lines::parse("press ctrl+s").unwrap()), "press ctrl+s");
        assert_eq!(label(&lines::parse("click 10 20").unwrap()), "click");
    }

    #[test]
    fn rects_map_from_frame_pixels_to_global_points() {
        // A 1000x500 frame of a 2000x1000 area at (100, 50).
        let m = Mapping {
            region: [100.0, 50.0, 2000.0, 1000.0],
            frame: [1000, 500],
        };
        let r = point_rect(&m, 10, 10).unwrap();
        let (cx, cy) = (r[0] + r[2] / 2.0, r[1] + r[3] / 2.0);
        let (gx, gy) = m.to_global(10, 10).unwrap();
        assert!((cx - gx).abs() < 1e-9 && (cy - gy).abs() < 1e-9, "centred on the target");
        assert!(point_rect(&m, -1, 0).is_none(), "outside the frame: nothing drawn");
        assert_eq!(element_rect(&m, 10, 20, 30, 40), [120.0, 90.0, 60.0, 80.0]);
    }
}
