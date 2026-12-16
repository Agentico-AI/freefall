//! The command line both client binaries share.
//!
//! ```text
//! freefall-windows --fake [--brain ws://127.0.0.1:8765/v1/session] [--text "..."]
//!                  [--mode dry-run|background|drive] [--private NAME] [--seconds N]
//!                  [--token-file PATH] [--allow-live-input]
//! ```
//!
//! Dry-run is the default. `--fake` uses the fake backends (fixture frame,
//! scripted accessibility tree, input recorder): nothing on this machine is
//! captured or touched. Without `--fake` the OS backends are used once they
//! exist. A headless client denies every confirmation.
//!
//! Live input (background or drive with the OS backends) is off unless all of
//! these hold: `--allow-live-input`, `--private APP` (one app, never the full
//! screen), and the OS client's own consent prompt answered yes by a person
//! for this run ([`Args::drive_consent`], set only by the OS layer, never by a
//! flag). The brain still asks before risky actions and this client denies
//! those asks.

use std::time::{Duration, Instant};

use crate::backend::Backends;
use crate::fakes;
use crate::privacy::{CaptureScope, TargetBinding, private_display};
use crate::protocol::{BrainEvent, DEFAULT_BRAIN_URL, Mode};
use crate::session::{Client, ClientConfig, UserMonitor};
use crate::transport::{Transport, WsTransport, valid_token};

/// The brain token, kept out of `Debug` output.
#[derive(Clone, PartialEq)]
pub struct Token(pub String);

impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Token([redacted])")
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Args {
    pub brain: String,
    pub text: Option<String>,
    /// A spoken request instead of `text`: PCM16, 24 kHz, mono
    /// (`--audio-file PATH`, or the app's microphone).
    pub audio: Option<Vec<u8>>,
    pub mode: Mode,
    pub private: Option<String>,
    pub fake: bool,
    pub seconds: u64,
    /// None: `FREEFALL_BRAIN_TOKEN`, else the brain's token file.
    pub token: Option<Token>,
    /// `--allow-live-input`: live modes may be asked for (still needs consent).
    pub allow_live: bool,
    /// A person said yes to live input for this run in the OS client's own
    /// prompt. No flag sets this.
    pub drive_consent: bool,
}

pub fn parse_args(args: &[String]) -> Result<Args, String> {
    let mut a = Args {
        brain: DEFAULT_BRAIN_URL.into(),
        text: None,
        audio: None,
        mode: Mode::DryRun,
        private: None,
        fake: false,
        seconds: 30,
        token: None,
        allow_live: false,
        drive_consent: false,
    };
    let mut it = args.iter();
    while let Some(flag) = it.next() {
        let mut value = || it.next().cloned().ok_or(format!("{flag} needs a value"));
        match flag.as_str() {
            "--brain" => a.brain = value()?,
            "--text" => a.text = Some(value()?),
            "--audio-file" => {
                let path = value()?;
                let pcm = std::fs::read(&path).map_err(|_| format!("cannot read the audio file {path}"))?;
                if pcm.is_empty() || pcm.len() % 2 != 0 {
                    return Err(format!("{path} is not raw PCM16 audio"));
                }
                a.audio = Some(pcm);
            }
            "--mode" => a.mode = Mode::parse(&value()?).ok_or("mode is dry-run, background, guide or drive")?,
            "--private" => a.private = Some(value()?),
            "--seconds" => a.seconds = value()?.parse().map_err(|_| "seconds must be a number")?,
            "--fake" => a.fake = true,
            "--allow-live-input" => a.allow_live = true,
            "--token-file" => {
                let path = value()?;
                let t = std::fs::read_to_string(&path).map_err(|_| format!("cannot read the token file {path}"))?;
                let t = t.trim().to_string();
                if !valid_token(&t) {
                    return Err(format!("the token file {path} does not hold a valid brain token"));
                }
                a.token = Some(Token(t));
            }
            "--help" | "-h" => return Err(USAGE.into()),
            other => return Err(format!("unknown argument {other}\n{USAGE}")),
        }
    }
    // Live input, real backends: opt-in, one app only. The consent prompt
    // comes later, from the OS layer (`drive_consent`).
    let live_real = !a.fake && matches!(a.mode, Mode::Drive | Mode::Background);
    if live_real && !a.allow_live {
        return Err("live input is off: add --allow-live-input (a consent prompt still asks first)".into());
    }
    if live_real && a.private.is_none() {
        return Err("live input needs --private APP: Freefall acts in one app only".into());
    }
    if a.fake && a.mode == Mode::Drive {
        return Err("drive mode runs with the real backends only".into());
    }
    if a.text.is_some() && a.audio.is_some() {
        return Err("give --text or --audio-file, not both".into());
    }
    if a.text.as_ref().is_some_and(|text| text.trim().is_empty()) {
        return Err("--text needs a non-empty request".into());
    }
    Ok(a)
}

pub const USAGE: &str = "usage: --fake [--brain URL] [--text TEXT | --audio-file PCM16_24K] [--mode dry-run|guide|background|drive] [--private NAME] [--seconds N] [--token-file PATH] [--allow-live-input]";

/// The fake app instance `--private` binds to in fake runs.
pub const FAKE_TARGET: TargetBinding = TargetBinding {
    pid: 4242,
    start_time: 1,
};
const TASK_TIMEOUT: &str = "timed out before the task ended";

/// Whether a brain error ends the task, so the client says why at once
/// instead of waiting out the budget. Only voice input hiccups (no speech
/// heard, still transcribing) and a failed paste leave the task running.
/// Every other error ends it: a refusal such as the scripted Demo model asked
/// to drive (`dry_run_only`), a missing key, a crash, or a task that finished
/// badly, which the brain reports with its status as the code (stuck,
/// stopped, timeout).
fn ends_task(code: &str) -> bool {
    !(code.starts_with("audio") || code == "insert")
}

/// The binaries' exit code for a run: 0 when the task finished (or there was
/// no task, only a connection check), 1 with the reason on stderr otherwise.
/// Lines already went to stdout, so a failed task still shows its results.
pub fn exit_code(result: Result<(), String>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("error: {e}");
            1
        }
    }
}

pub fn main(client_name: &str, real: fn() -> Result<Backends, String>) -> i32 {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let a = match parse_args(&args) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("{e}");
            return 2;
        }
    };
    let backends = if a.fake {
        fakes::backends(a.private.as_ref().map(|_| FAKE_TARGET)).0
    } else {
        match real() {
            Ok(b) => b,
            Err(e) => {
                eprintln!("{e}");
                return 2;
            }
        }
    };
    exit_code(run_with_output(client_name, &a, backends, RunHooks::fake(), |line| {
        println!("{line}")
    }))
}

/// What an OS binary adds to [`run`]: the real Private-mode target and the
/// user-input monitor (low-level hooks on Windows).
pub struct RunHooks {
    /// The app instance `--private NAME` binds to.
    pub target: TargetBinding,
    /// User input from the OS monitor. The session owns it and polls it
    /// between brain messages and before every command (Esc twice stops
    /// everything, other input takes over).
    pub user_events: UserMonitor,
    /// The on-screen overlay, when the client has one.
    pub overlay: Option<crate::overlay::OverlaySink>,
}

impl RunHooks {
    /// The hooks of a `--fake` run: the fake target and no user input.
    pub fn fake() -> Self {
        RunHooks {
            target: FAKE_TARGET,
            user_events: Box::new(Vec::new),
            overlay: None,
        }
    }
}

/// Connect, send one request, answer the brain until the task ends or time is up.
/// A timeout or a task the brain stopped is an error; its lines are dropped
/// (the binaries use [`run_with_output`], which prints them first).
pub fn run(client_name: &str, a: &Args, backends: Backends) -> Result<Vec<String>, String> {
    run_with(client_name, a, backends, RunHooks::fake())
}

/// [`run`] with a real target and a user-input monitor.
pub fn run_with(client_name: &str, a: &Args, backends: Backends, hooks: RunHooks) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    run_with_output(client_name, a, backends, hooks, |line| lines.push(line))?;
    Ok(lines)
}

/// [`run_with`] that hands each line to `output` as it comes, so command
/// results and replies stay visible even when the task fails.
pub fn run_with_output(
    client_name: &str,
    a: &Args,
    backends: Backends,
    hooks: RunHooks,
    mut output: impl FnMut(String),
) -> Result<(), String> {
    // Don't submit a task the client would abandon at once.
    if (a.text.is_some() || a.audio.is_some()) && a.seconds == 0 {
        return Err(TASK_TIMEOUT.into());
    }
    let mut cfg = ClientConfig::new(client_name);
    cfg.mode = a.mode;
    if a.mode == Mode::Drive && !a.drive_consent {
        return Err("drive mode needs a person's yes in the consent prompt".into());
    }
    cfg.drive_consent = a.drive_consent;
    if let Some(name) = &a.private {
        // Select once. Capture still checks the bound instance on every frame.
        let display = if cfg.platform.as_deref() == Some("windows") {
            match backends.capture.displays().as_slice() {
                [] => return Err("no display".into()),
                [only] => only.id,
                displays => private_display(hooks.target, displays, &backends.capture.windows())
                    .ok_or_else(|| format!("no visible window of {name:?} on any display"))?,
            }
        } else {
            1
        };
        cfg.scope = CaptureScope::Private {
            display,
            binding: hooks.target,
            name: name.clone(),
        };
    }
    let t = match &a.token {
        Some(Token(token)) => WsTransport::connect_with_token(&a.brain, token, Duration::from_secs(5))?,
        None => WsTransport::connect(&a.brain, Duration::from_secs(5))?,
    };
    let mut c = Client::new(cfg, t, backends);
    c.set_user_monitor(hooks.user_events);
    if let Some(sink) = hooks.overlay {
        c.set_overlay(sink);
    }
    let created = c.start(Duration::from_secs(5))?;
    output(format!("session {} with {}", created.session, created.brain));
    c.capture_once()?;
    let voice = a.audio.is_some();
    let sent = match (&a.text, &a.audio) {
        (Some(text), _) => c.send_text(text).map(|_| true)?,
        (None, Some(pcm)) => c.send_audio(pcm).map(|_| true)?,
        (None, None) => false, // a connection check
    };
    let outcome = if sent {
        let start = Instant::now();
        wait_for_task(&mut c, Duration::from_secs(a.seconds), voice, &mut output, || {
            start.elapsed()
        })
    } else {
        Ok(())
    };
    // Exit: let go of anything the agent still holds (the Drop does it too,
    // for error paths; this one reports what was released).
    let released = c.release_input();
    for r in &c.results {
        output(format!(
            "{} ok={} {}",
            r.cmd_id,
            r.ok,
            r.error.as_deref().unwrap_or_default()
        ));
    }
    for s in &c.said {
        output(format!("say: {s}"));
    }
    if c.stopped() {
        output("stopped: Esc pressed twice".into());
    }
    if !released.is_empty() {
        output(format!("released: {}", released.join(", ")));
    }
    outcome
}

/// Answer the brain until the task ends. `Ok` when it is done or the user
/// pressed Esc twice (their own stop, reported as a line); an error when the
/// brain stopped it or `budget` ran out. Polls take the remaining budget, so a
/// huge `--seconds` never overflows an `Instant`.
/// `voice`: the request was spoken, so a speech error ("No speech heard")
/// also ends it. The task's title is reported once, as `task: TITLE`, so a
/// spoken request shows what was heard.
fn wait_for_task<T: Transport>(
    c: &mut Client<T>,
    budget: Duration,
    voice: bool,
    output: &mut dyn FnMut(String),
    mut elapsed: impl FnMut() -> Duration,
) -> Result<(), String> {
    let mut last_frame = Duration::ZERO;
    let mut titled = false;
    loop {
        let remaining = budget.saturating_sub(elapsed());
        if remaining.is_zero() {
            break;
        }
        c.poll_user()?;
        if c.stopped() {
            return Ok(());
        }
        let event = c.pump(remaining.min(Duration::from_millis(100)))?;
        if c.stopped() {
            return Ok(()); // Esc twice while a batch ran
        }
        if let Some(BrainEvent::TaskUpdated(t)) = &event
            && !titled
            && !t.title.trim().is_empty()
        {
            titled = true;
            output(format!("task: {}", t.title.trim()));
        }
        match &event {
            Some(BrainEvent::TaskUpdated(t)) => match t.state.as_str() {
                "done" => return Ok(()),
                "stopped" => return Err("task stopped".into()),
                _ => {}
            },
            Some(BrainEvent::Error(e)) if voice || ends_task(&e.code) => {
                return Err(format!("the brain ended the task ({}): {}", e.code, e.message));
            }
            _ => {}
        }
        // A read can cross both the refresh interval and the task timeout.
        let now = elapsed();
        if now >= budget {
            break;
        }
        if now.saturating_sub(last_frame) >= Duration::from_secs(1) {
            c.capture_once()?;
            last_frame = elapsed();
        }
    }
    Err(TASK_TIMEOUT.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn refresh_only_while_the_task_is_pending() {
        use crate::protocol::{encode, ev};
        use crate::transport::mem_pair;
        use serde_json::json;

        let check = |states: &[&str], seconds, expected, frames| {
            let (transport, mut brain) = mem_pair();
            let (backends, h) = fakes::backends(Some(FAKE_TARGET));
            let mut cfg = ClientConfig::new("test");
            cfg.scope = CaptureScope::Private {
                display: 1,
                binding: FAKE_TARGET,
                name: "Fixture".into(),
            };
            let mut c = Client::new(cfg, transport, backends);
            let created = json!({"session": "s_1", "brain": "test"});
            brain
                .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created))
                .unwrap();
            c.start(Duration::from_secs(1)).unwrap();
            c.capture_once().unwrap();
            for (i, state) in states.iter().enumerate() {
                let task = json!({"task_id": 1, "state": state, "title": "test"});
                brain
                    .send_text(encode(ev::TASK_UPDATED, Some("s_1"), 1.0, i as u64 + 2, &task))
                    .unwrap();
            }
            // The first read reaches the one-second refresh boundary.
            let budget = Duration::from_secs(seconds);
            let mut clock = [0, 1, 1, 1].into_iter().map(Duration::from_secs);
            let outcome = wait_for_task(&mut c, budget, false, &mut |_| {}, || clock.next().unwrap_or(budget));
            assert_eq!(outcome, expected);
            assert_eq!(*h.grabs.borrow(), frames);
            assert_eq!(h.ax_reads.borrow().len(), frames as usize);
        };
        check(&["done"], u64::MAX, Ok(()), 1);
        check(&["stopped"], 2, Err("task stopped".into()), 1);
        check(&["active"], 1, Err(TASK_TIMEOUT.into()), 1);
        check(&["active", "done"], 2, Ok(()), 2);
    }

    #[test]
    fn a_brain_refusal_ends_the_run_with_its_reason() {
        use crate::protocol::{encode, ev};
        use crate::transport::mem_pair;
        use serde_json::json;

        let (transport, mut brain) = mem_pair();
        let (backends, _h) = fakes::backends(Some(FAKE_TARGET));
        let mut c = Client::new(ClientConfig::new("test"), transport, backends);
        let created = json!({"session": "s_1", "brain": "test"});
        brain
            .send_text(encode(ev::SESSION_CREATED, Some("s_1"), 0.0, 1, &created))
            .unwrap();
        c.start(Duration::from_secs(1)).unwrap();
        let refusal = json!({"code": "dry_run_only", "message": "The Demo model runs in dry-run only."});
        brain
            .send_text(encode(ev::ERROR, Some("s_1"), 1.0, 2, &refusal))
            .unwrap();
        let outcome = wait_for_task(&mut c, Duration::from_secs(30), false, &mut |_| {}, || Duration::ZERO);
        assert_eq!(
            outcome,
            Err("the brain ended the task (dry_run_only): The Demo model runs in dry-run only.".into())
        );
        // A task that ended badly is reported with its status as the code.
        assert!(ends_task("stuck") && ends_task("dry_run_only") && ends_task("missing_key"));
        // Passing errors (no speech heard, a paste that failed) do not end it.
        assert!(!ends_task("audio") && !ends_task("audio_empty") && !ends_task("insert"));
    }

    #[test]
    fn dry_run_is_the_default_and_drive_is_refused() {
        let a = parse_args(&s(&["--fake", "--text", "hi"])).unwrap();
        assert_eq!(
            (a.mode, a.fake, a.brain.as_str()),
            (Mode::DryRun, true, DEFAULT_BRAIN_URL)
        );
        assert!(parse_args(&s(&["--text", "  "])).is_err());
        assert!(parse_args(&s(&["--mode", "drive"])).is_err(), "no --allow-live-input");
        assert!(
            parse_args(&s(&["--mode", "drive", "--allow-live-input"])).is_err(),
            "live input is one app only"
        );
        assert!(
            parse_args(&s(&["--mode", "background", "--private", "notepad"])).is_err(),
            "background is live too"
        );
        let a = parse_args(&s(&["--mode", "drive", "--allow-live-input", "--private", "notepad"])).unwrap();
        assert!(!a.drive_consent, "no flag gives consent");
        assert!(
            parse_args(&s(&[
                "--fake",
                "--mode",
                "drive",
                "--allow-live-input",
                "--private",
                "x"
            ]))
            .is_err()
        );
        assert!(parse_args(&s(&["--mode"])).is_err());
        assert!(parse_args(&s(&["--bogus"])).is_err());
        assert!(parse_args(&s(&["--token-file", "no/such/file"])).is_err());
        let t = Token("t".repeat(40));
        assert_eq!(format!("{t:?}"), "Token([redacted])", "the token never shows in Debug");
        assert_eq!(
            parse_args(&s(&["--fake", "--mode", "background", "--private", "FixtureApp"]))
                .unwrap()
                .private
                .as_deref(),
            Some("FixtureApp")
        );
    }
}
