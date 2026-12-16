//! The overlay's decisions, pure: where the highlight ring and its label go,
//! what the status banner says, and which colour means what. The Win32 side
//! (`win::overlay`) only draws what this returns.
//!
//! The ring's window region is the ring and the label only, never the area
//! inside the ring: a click on the target lands on the app below even before
//! WS_EX_TRANSPARENT is considered, and the drive checks that ask which window
//! is under a point still see the app.

use freefall_client_core::overlay::{Highlight, OverlayEvent};

/// Gap between the target and the ring, and the ring's thickness, in pixels.
pub const PAD: i32 = 4;
pub const RING: i32 = 3;
/// The label box above (or below) the ring.
pub const LABEL_H: i32 = 22;
pub const CHAR_W: i32 = 8;
pub const LABEL_MAX_W: i32 = 420;

/// COLORREF values (0x00BBGGRR).
pub const DRY_RUN_COLOUR: u32 = 0x00FF_C800; // azure: planned, nothing posted
pub const LIVE_COLOUR: u32 = 0x0000_8CFF; // orange: about to be posted
pub const STOPPED_COLOUR: u32 = 0x0030_30E0; // red
pub const BANNER_BG: u32 = 0x0020_2020;

/// `[left, top, right, bottom]` in global pixels.
pub type Rect = [i32; 4];

#[derive(Debug, Clone, PartialEq)]
pub struct RingLayout {
    /// The window, in global pixels.
    pub window: Rect,
    /// Outer and inner edges of the ring, the label box: window-relative.
    pub outer: Rect,
    pub inner: Rect,
    pub label: Rect,
}

/// Lay the ring out around `target` (`[x, y, w, h]` global points, which are
/// physical pixels in this per-monitor-DPI-aware process), with the label
/// above it, or below it when there is no room above on `screen`.
pub fn ring_layout(target: [f64; 4], label_chars: usize, screen: Rect) -> RingLayout {
    let [x, y, w, h] = target;
    let (l, t) = (x.floor() as i32, y.floor() as i32);
    let (r, b) = ((x + w).ceil() as i32, (y + h).ceil() as i32);
    let inner = [l - PAD, t - PAD, r + PAD, b + PAD];
    let outer = [inner[0] - RING, inner[1] - RING, inner[2] + RING, inner[3] + RING];
    let label_w = (label_chars as i32 * CHAR_W + 16).clamp(48, LABEL_MAX_W);
    let above = outer[1] - LABEL_H >= screen[1];
    let label_top = if above { outer[1] - LABEL_H } else { outer[3] };
    let label = [outer[0], label_top, outer[0] + label_w, label_top + LABEL_H];
    let window = [
        outer[0].min(label[0]),
        outer[1].min(label[1]),
        outer[2].max(label[2]),
        outer[3].max(label[3]),
    ];
    let rel = |r: Rect| [r[0] - window[0], r[1] - window[1], r[2] - window[0], r[3] - window[1]];
    RingLayout {
        window,
        outer: rel(outer),
        inner: rel(inner),
        label: rel(label),
    }
}

/// What the overlay shows after an event.
#[derive(Debug, Clone, PartialEq)]
pub struct View {
    pub ring: Option<(RingLayout, String, u32)>,
    pub banner: String,
    pub banner_colour: u32,
}

/// The banner and ring for an event. `live`: the session can post input
/// (background or drive); `app`: Private mode's app name.
pub fn view(e: &OverlayEvent, live: bool, app: Option<&str>, screen: Rect) -> View {
    let mode = match (live, app) {
        (false, _) => "Freefall DRY RUN (nothing is clicked or typed)".to_string(),
        (true, Some(app)) => format!("Freefall LIVE in {app} only"),
        (true, None) => "Freefall LIVE".to_string(),
    };
    let stop = "Esc twice to stop";
    let idle = if live { LIVE_COLOUR } else { DRY_RUN_COLOUR };
    match e {
        OverlayEvent::Target(Highlight { rect, label, live: l }) => {
            let colour = if *l { LIVE_COLOUR } else { DRY_RUN_COLOUR };
            let verb = if *l { "next" } else { "would" };
            View {
                ring: rect.map(|r| (ring_layout(r, label.chars().count(), screen), label.clone(), colour)),
                banner: format!("{mode}: {verb} {label}. {stop}"),
                banner_colour: colour,
            }
        }
        OverlayEvent::Clear => View {
            ring: None,
            banner: format!("{mode}. {stop}"),
            banner_colour: idle,
        },
        OverlayEvent::Paused => View {
            ring: None,
            banner: "Freefall paused: you took over, so its queued steps were dropped".into(),
            banner_colour: STOPPED_COLOUR,
        },
        OverlayEvent::Stopped => View {
            ring: None,
            banner: "Freefall stopped. Nothing more will run in this session".into(),
            banner_colour: STOPPED_COLOUR,
        },
    }
}

/// The consent prompt's Yes stands only if a person pressed a key or button
/// while it was open (`after.0 > before.0`) and no other program injected
/// input meanwhile (`after.1 == before.1`). Counts are (physical, foreign).
pub fn person_answered(yes: bool, before: (u64, u64), after: (u64, u64)) -> bool {
    yes && after.0 > before.0 && after.1 == before.1
}

/// The banner's window: top centre of the primary monitor `work` area.
pub fn banner_rect(work: Rect, chars: usize) -> Rect {
    let w = (chars as i32 * CHAR_W + 32).clamp(240, (work[2] - work[0]).max(240));
    let left = work[0] + ((work[2] - work[0]) - w) / 2;
    [left, work[1] + 8, left + w, work[1] + 8 + 28]
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCREEN: Rect = [0, 0, 1920, 1080];

    #[test]
    fn the_ring_surrounds_the_target_and_leaves_its_inside_out() {
        let l = ring_layout([100.0, 200.0, 50.0, 20.0], 5, SCREEN);
        let to_global = |r: Rect| [r[0] + l.window[0], r[1] + l.window[1], r[2] + l.window[0], r[3] + l.window[1]];
        let inner = to_global(l.inner);
        assert!(inner[0] < 100 && inner[1] < 200 && inner[2] > 150 && inner[3] > 220, "{inner:?}");
        let label = to_global(l.label);
        assert!(label[3] <= to_global(l.outer)[1], "label above the ring");
        // The centre of the target is inside the hole, so not in the region.
        let (cx, cy) = (125, 210);
        assert!(cx > inner[0] && cx < inner[2] && cy > inner[1] && cy < inner[3]);
    }

    #[test]
    fn at_the_top_of_the_screen_the_label_goes_below() {
        let l = ring_layout([10.0, 2.0, 30.0, 30.0], 5, SCREEN);
        assert!(l.label[1] >= l.outer[3], "{l:?}");
        assert!(l.window[1] >= SCREEN[1] - PAD - RING);
    }

    #[test]
    fn the_banner_says_dry_run_or_live_and_how_to_stop() {
        let h = |live| {
            OverlayEvent::Target(Highlight {
                rect: Some([10.0, 10.0, 20.0, 20.0]),
                label: "click".into(),
                live,
            })
        };
        let v = view(&h(false), false, None, SCREEN);
        assert!(v.banner.contains("DRY RUN") && v.banner.contains("would click") && v.banner.contains("Esc twice"));
        assert_eq!(v.ring.unwrap().2, DRY_RUN_COLOUR);
        let v = view(&h(true), true, Some("notepad"), SCREEN);
        assert!(v.banner.contains("LIVE in notepad only") && v.banner.contains("next click"));
        assert_eq!(v.ring.unwrap().2, LIVE_COLOUR);
        let v = view(&OverlayEvent::Stopped, true, None, SCREEN);
        assert!(v.ring.is_none() && v.banner.contains("stopped"));
        let v = view(&OverlayEvent::Paused, true, None, SCREEN);
        assert!(v.banner.contains("took over") && v.banner.contains("dropped"));
    }

    #[test]
    fn only_a_person_can_say_yes() {
        assert!(person_answered(true, (3, 0), (4, 0)));
        assert!(!person_answered(false, (3, 0), (4, 0)), "No is No");
        assert!(!person_answered(true, (3, 0), (3, 0)), "Yes with no physical press: automation");
        assert!(!person_answered(true, (3, 0), (5, 1)), "another program injected input meanwhile");
    }

    #[test]
    fn the_banner_sits_top_centre() {
        let r = banner_rect([0, 0, 1920, 1040], 40);
        assert_eq!(r[1], 8);
        assert_eq!((r[0] + r[2]) / 2, 960);
    }
}
