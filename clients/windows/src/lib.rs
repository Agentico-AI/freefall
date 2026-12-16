//! Freefall client for Windows.
//!
//! The session, protocol, safety and privacy rules come from
//! `freefall-client-core`. This crate adds the Windows backends:
//!
//! - capture: Windows.Graphics.Capture. Full screen (the default): one
//!   monitor item. Private mode (opt-in): one item per top-level window of
//!   the bound process (pid plus creation time), composited on black; no
//!   window, no frame ([`frame`], [`winlist`], `win::capture`).
//! - accessibility: UI Automation, one cache request on the target's own
//!   windows; password fields are never read ([`uia`], `win::ax`).
//! - input: UIA patterns (Invoke, Toggle, Select, Value, SetFocus) for
//!   element lines and posted window messages for raw lines in background
//!   mode, never moving the pointer ([`background`]); SendInput tagged with
//!   a one-time random tag per record only in drive mode, refused while a
//!   modifier is held ([`keys`], `safety::tag_book`).
//! - user monitor: low-level keyboard and mouse hooks; Esc twice stops
//!   everything, user input takes over ([`hooks`], `win::monitor`).
//! - overlay: a click-through ring around the next target and a banner
//!   (dry run or live, what is next, Esc twice to stop), left out of screen
//!   capture ([`overlay`], `win::overlay`).
//!
//! Everything that decides something is OS-neutral and tested on any OS.
//! The `win` module only calls the Windows APIs and is compiled on Windows
//! (checked from a Mac with `make check-windows`).

pub mod app;
pub mod audio;
pub mod background;
pub mod frame;
pub mod hooks;
pub mod keys;
pub mod overlay;
pub mod uia;
pub mod winlist;

#[cfg(windows)]
pub mod win;

use freefall_client_core::fakes;
use freefall_client_core::runner::{self, Args, FAKE_TARGET, RunHooks};

pub const CLIENT_NAME: &str = "freefall-windows/0.1";

/// Shown before the first frame: what is shared, with whom, and how to stop.
pub fn disclosure(a: &Args) -> String {
    let what = match &a.private {
        Some(name) => format!("only the windows of {name} (Private mode)"),
        None => "your full screen (display 1)".into(),
    };
    format!(
        "Freefall is sharing {what} with the brain at {} until this run ends. \
         Windows draws a yellow border around what is shared. Press Esc twice to stop everything. \
         Esc twice may not reach Freefall while a window running as administrator has focus; \
         click another window first, or close this terminal to stop.",
        a.brain
    )
}

/// `FREEFALL_TRACE=1`: startup checkpoints on stderr (no content, no keys).
pub fn trace(step: &str) {
    if std::env::var_os("FREEFALL_TRACE").is_some_and(|v| v == "1") {
        eprintln!("trace: {step}");
    }
}

/// How long a dry run holds each highlight, so a person can see where it
/// would act (each planned command takes microseconds otherwise).
pub const DRY_RUN_DWELL: std::time::Duration = std::time::Duration::from_millis(700);

/// In a dry run, wait after each target is shown. Live runs never wait here:
/// a wait between the highlight and the input would only delay a stop.
pub fn dwell(
    mut sink: freefall_client_core::overlay::OverlaySink,
    live: bool,
) -> freefall_client_core::overlay::OverlaySink {
    use freefall_client_core::overlay::OverlayEvent;
    Box::new(move |e| {
        let hold = !live && matches!(&e, OverlayEvent::Target(h) if h.rect.is_some());
        sink(e);
        if hold {
            std::thread::sleep(DRY_RUN_DWELL);
        }
    })
}

/// How long the consent prompt waits for a person before it counts as No.
pub const CONSENT_TIMEOUT_S: u64 = 60;

/// The consent prompt for live input, shown before anything is posted.
/// `instance`: the bound process's image path and pid.
pub fn consent_text(a: &Args, instance: Option<(&str, u32)>) -> String {
    let app = a.private.as_deref().unwrap_or("?");
    let which = instance
        .map(|(path, pid)| format!("\n\nApp: {path} (process {pid})"))
        .unwrap_or_default();
    let how = match a.mode {
        freefall_client_core::protocol::Mode::Drive => "move your mouse pointer and type with your keyboard",
        _ => "send clicks and keys to it in the background",
    };
    format!(
        "Freefall wants to {how} in {app} only, for this run (at most {} seconds).\n\n\
         It refuses anything outside {app}, and it refuses risky steps such as send, delete, pay or post.\n\
         Press Esc twice at any time to stop everything. Touching your mouse or keyboard pauses it.\n\n\
         Allow live input for this run? If nobody answers in {CONSENT_TIMEOUT_S} seconds, the answer is No.{which}",
        a.seconds
    )
}

/// The binary: `--fake` runs the fake backends on any OS; otherwise the real
/// Windows backends (Windows only).
pub fn main() -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a = match runner::parse_args(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let print = |line: String| println!("{line}");
    let result = if a.fake {
        let backends = fakes::backends(a.private.as_ref().map(|_| FAKE_TARGET)).0;
        runner::run_with_output(CLIENT_NAME, &a, backends, RunHooks::fake(), print)
    } else {
        eprintln!("{}", disclosure(&a));
        real(&a, print, None, None)
    };
    runner::exit_code(result)
}

/// A Stop request from the app's own button: seen like Esc twice.
pub type StopFlag = std::sync::Arc<std::sync::atomic::AtomicBool>;

/// Each step as it is shown, by its content-free label ("click", "type (5
/// characters)"), so the app can say what a run does while it runs.
pub type StepSink = Box<dyn FnMut(&str)>;

/// Also tell `steps` about every target the overlay shows.
pub fn with_steps(
    mut sink: freefall_client_core::overlay::OverlaySink,
    steps: Option<StepSink>,
) -> freefall_client_core::overlay::OverlaySink {
    let Some(mut steps) = steps else { return sink };
    Box::new(move |e| {
        if let freefall_client_core::overlay::OverlayEvent::Target(h) = &e {
            steps(&h.label);
        }
        sink(e)
    })
}

/// One run with the real Windows backends: the command line's `--mode` run
/// and the app's Start button both come here. `stop`, when set, stops the
/// run exactly as Esc pressed twice does.
#[cfg(windows)]
pub fn real(
    a: &Args,
    output: impl FnMut(String),
    stop: Option<StopFlag>,
    steps: Option<StepSink>,
) -> Result<(), String> {
    use freefall_client_core::protocol::Mode;
    trace("init");
    win::init()?;
    trace("init done; starting the hooks");
    // The hooks run first: Esc twice works from the start, and the consent
    // prompt can tell a person's Yes from a program's.
    let monitor = win::monitor::Monitor::start()?;
    trace("hooks started");
    let mut a = a.clone();
    let target = if a.mode.posts_nothing() {
        a.private.as_deref().map(win::find_target).transpose()?
    } else {
        // parse_args already required --allow-live-input and --private.
        // Exactly one instance, named in the prompt, and the same one after.
        let name = a.private.clone().unwrap_or_default();
        let (t, path) = win::only_instance(&name)?;
        if !win::consent::ask(
            &consent_text(&a, Some((&path, t.pid))),
            CONSENT_TIMEOUT_S,
            &win::monitor::input_counts,
        ) {
            return Err("live input was not allowed in the consent prompt (a person must click Yes)".into());
        }
        if win::only_instance(&name)?.0 != t {
            return Err("the app changed while the consent prompt was open; start again".into());
        }
        a.drive_consent = true;
        Some(t)
    };
    let a = &a;
    if a.mode == Mode::Drive
        && let Some(t) = target
    {
        win::input::bring_to_front(t)?;
    }
    trace("target resolved; starting capture and UI Automation");
    let backends = win::backends(target, a.mode == Mode::Background)?;
    trace("backends ready");
    let live = !a.mode.posts_nothing();
    // FREEFALL_NO_OVERLAY=1 runs without the ring and banner (diagnostics).
    let overlay = if std::env::var_os("FREEFALL_NO_OVERLAY").is_some_and(|v| v == "1") {
        trace("overlay skipped");
        None
    } else {
        trace("starting the overlay");
        let o = win::overlay::Overlay::start(live, a.private.clone())?;
        trace("overlay started");
        Some(o)
    };
    let hooks = RunHooks {
        // Unused without --private (full screen binds nothing).
        target: target.unwrap_or(FAKE_TARGET),
        // The session owns the monitor; the hooks come off when it ends.
        user_events: Box::new(move || {
            let mut events = monitor.drain();
            if stop
                .as_ref()
                .is_some_and(|s| s.swap(false, std::sync::atomic::Ordering::SeqCst))
            {
                events.extend(win::monitor::stop_events());
            }
            events
        }),
        overlay: overlay.as_ref().map(|o| dwell(with_steps(o.sink(), steps), live)),
    };
    trace("connecting to the brain");
    let result = runner::run_with_output(CLIENT_NAME, a, backends, hooks, output);
    trace("run ended");
    // Leave the last banner (done, paused or stopped) up for a moment.
    std::thread::sleep(std::time::Duration::from_millis(1500));
    drop(overlay);
    result
}

#[cfg(not(windows))]
pub fn real(_: &Args, _: impl FnMut(String), _: Option<StopFlag>, _: Option<StepSink>) -> Result<(), String> {
    let _ = RunHooks {
        target: FAKE_TARGET,
        user_events: Box::new(Vec::new),
        overlay: None,
    };
    Err("the real Windows backends run on Windows only; use --fake here".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_disclosure_names_what_is_shared() {
        let full = runner::parse_args(&["--fake".to_string()]).unwrap();
        assert!(disclosure(&full).contains("full screen"));
        assert!(disclosure(&full).contains("Esc twice"));
        assert!(
            disclosure(&full).contains("running as administrator has focus"),
            "the hooks' known gap is said"
        );
        let private = runner::parse_args(&["--private".to_string(), "notepad".to_string()]).unwrap();
        assert!(disclosure(&private).contains("only the windows of notepad"));
    }

    #[test]
    fn only_dry_run_targets_are_held_on_screen() {
        use freefall_client_core::overlay::{Highlight, OverlayEvent};
        use std::time::Instant;
        let target = |live| {
            OverlayEvent::Target(Highlight {
                rect: Some([0.0, 0.0, 10.0, 10.0]),
                label: "click".into(),
                live,
            })
        };
        let timed = |live: bool, e: OverlayEvent| {
            let mut s = dwell(Box::new(|_| {}), live);
            let t = Instant::now();
            s(e);
            t.elapsed()
        };
        assert!(timed(false, target(false)) >= DRY_RUN_DWELL);
        assert!(timed(true, target(true)) < DRY_RUN_DWELL, "live never waits");
        assert!(timed(false, OverlayEvent::Clear) < DRY_RUN_DWELL);
    }

    #[test]
    fn the_consent_prompt_names_the_app_the_limits_and_the_stop() {
        let a: Vec<String> = ["--mode", "drive", "--allow-live-input", "--private", "notepad", "--seconds", "45"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let t = consent_text(&runner::parse_args(&a).unwrap(), Some((r"C:\Windows\notepad.exe", 42)));
        assert!(t.contains(r"C:\Windows\notepad.exe (process 42)"), "{t}");
        assert!(t.contains("in notepad only") && t.contains("45 seconds"), "{t}");
        assert!(t.contains("Esc twice") && t.contains("pauses"));
        assert!(t.contains("risky steps"));
        assert!(t.contains("the answer is No"));
    }

    #[test]
    fn real_backends_say_where_they_run() {
        #[cfg(not(windows))]
        assert!(
            real(&runner::parse_args(&[]).unwrap(), |_| {})
                .unwrap_err()
                .contains("Windows only")
        );
    }
}
