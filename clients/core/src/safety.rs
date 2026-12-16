//! Client-side safety: Esc twice stops everything, user input interrupts the
//! agent, the agent's own input is told apart by one-time tags, the session
//! mode gates every command, and confirmations default to deny. Mirrors `KillSwitch` and `InputArbiter` in the Swift client.

use crate::protocol::Mode;

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long an issued tag waits for its event to reach the hooks.
pub const TAG_TTL: Duration = Duration::from_secs(2);
/// At most this many tags wait at once; the oldest go first.
pub const TAG_CAP: usize = 4096;

/// One-time tags for the agent's own input events.
///
/// Every input record the agent posts carries a fresh random 64-bit tag from
/// the OS random source (`issue`). The user monitor counts an event as the
/// agent's only when the OS marks it injected AND its tag is one we issued and
/// have not seen yet (`claim`, which uses the tag up). Any program with a
/// low-level hook can read the tag of our events, so a fixed or per-session
/// tag could be copied onto its own injected input to hide it from takeover
/// and Esc twice. A used tag is gone, an unknown tag counts as the user's, and
/// so does anything not injected: the safe side in every case.
#[derive(Debug, Default)]
pub struct TagBook {
    waiting: Mutex<VecDeque<(u64, Instant)>>,
}

impl TagBook {
    pub const fn new() -> Self {
        TagBook {
            waiting: Mutex::new(VecDeque::new()),
        }
    }

    /// A new tag for one input record. Never 0 (0 is "no tag" on every OS).
    pub fn issue(&self) -> Result<u64, String> {
        self.issue_at(Instant::now())
    }

    pub fn issue_at(&self, now: Instant) -> Result<u64, String> {
        let tag = loop {
            let t = getrandom::u64().map_err(|e| format!("input tag: no OS randomness: {e}"))?;
            if t != 0 {
                break t;
            }
        };
        let mut w = self.waiting.lock().map_err(|_| "input tag: poisoned")?;
        prune(&mut w, now);
        while w.len() >= TAG_CAP {
            w.pop_front();
        }
        w.push_back((tag, now));
        Ok(tag)
    }

    /// Is this event the agent's own? True at most once per issued tag, and
    /// only for injected events. Called from the hook callback: no allocation,
    /// a short lock, and a poisoned lock answers "the user's".
    pub fn claim(&self, tag: u64, injected: bool) -> bool {
        self.claim_at(tag, injected, Instant::now())
    }

    pub fn claim_at(&self, tag: u64, injected: bool, now: Instant) -> bool {
        if !injected || tag == 0 {
            return false;
        }
        let Ok(mut w) = self.waiting.lock() else {
            return false;
        };
        prune(&mut w, now);
        match w.iter().position(|(t, _)| *t == tag) {
            Some(i) => {
                w.remove(i);
                true
            }
            None => false,
        }
    }

    /// Tags still waiting for their event (tests and diagnostics).
    pub fn waiting(&self) -> usize {
        self.waiting.lock().map(|w| w.len()).unwrap_or(0)
    }
}

fn prune(w: &mut VecDeque<(u64, Instant)>, now: Instant) {
    while w.front().is_some_and(|(_, at)| now.saturating_duration_since(*at) > TAG_TTL) {
        w.pop_front();
    }
}

static TAGS: TagBook = TagBook::new();

/// The process's tag book: the input backend issues, the monitor claims.
pub fn tag_book() -> &'static TagBook {
    &TAGS
}

#[derive(Debug, Clone, Default)]
pub struct KillSwitch {
    window_s: f64,
    last_escape: Option<f64>,
    reason: Option<String>,
}

impl KillSwitch {
    pub fn new() -> Self {
        KillSwitch {
            window_s: 1.0,
            last_escape: None,
            reason: None,
        }
    }
    pub fn stopped(&self) -> bool {
        self.reason.is_some()
    }
    pub fn reason(&self) -> Option<&str> {
        self.reason.as_deref()
    }
    /// Returns true when this Esc is the second within the window.
    pub fn on_escape(&mut self, t: f64) -> bool {
        if let Some(last) = self.last_escape
            && t - last >= 0.0
            && t - last <= self.window_s
        {
            self.trigger("Esc pressed twice");
            self.last_escape = None;
            return true;
        }
        self.last_escape = Some(t);
        false
    }
    pub fn trigger(&mut self, why: &str) {
        if self.reason.is_none() {
            self.reason = Some(why.to_string());
        }
    }
    pub fn reset(&mut self) {
        self.reason = None;
        self.last_escape = None;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserEventKind {
    KeyDown { escape: bool },
    KeyUp,
    MouseDown,
    MouseUp,
    MouseMove,
    Scroll,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UserEvent {
    pub kind: UserEventKind,
    /// The agent's own input: injected, with an unused tag from [`tag_book`].
    /// Only the OS monitor sets this, after `TagBook::claim`.
    pub ours: bool,
    pub t: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    Ignore,
    /// The user took over: NACK pending commands, release held input.
    Interrupt,
    /// Esc twice: stop everything, end Live, release everything.
    KillAll,
}

#[derive(Debug, Clone, Default)]
pub struct InputArbiter {
    pub kill: KillSwitch,
    moves: Vec<f64>,
}

impl InputArbiter {
    pub fn new() -> Self {
        InputArbiter {
            kill: KillSwitch::new(),
            moves: Vec::new(),
        }
    }
    pub fn observe(&mut self, e: UserEvent, agent_busy: bool) -> Decision {
        if e.ours {
            return Decision::Ignore;
        }
        if let UserEventKind::KeyDown { escape: true } = e.kind {
            if self.kill.on_escape(e.t) {
                return Decision::KillAll;
            }
            return if agent_busy {
                Decision::Interrupt
            } else {
                Decision::Ignore
            };
        }
        if !agent_busy {
            return Decision::Ignore;
        }
        match e.kind {
            UserEventKind::KeyDown { .. } | UserEventKind::MouseDown | UserEventKind::Scroll => Decision::Interrupt,
            UserEventKind::MouseMove => {
                self.moves.retain(|t| e.t - t <= 0.25);
                self.moves.push(e.t);
                if self.moves.len() >= 3 {
                    Decision::Interrupt
                } else {
                    Decision::Ignore
                }
            }
            UserEventKind::KeyUp | UserEventKind::MouseUp => Decision::Ignore,
        }
    }
}

/// What a client without UI answers to `confirm.request`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConfirmPolicy {
    #[default]
    Deny,
    Approve,
}

/// May a command with `cmd_mode` run in a session in `session_mode`?
/// Err is the `bad_command` reason sent back.
pub fn check_mode(session_mode: Mode, cmd_mode: Option<Mode>, drive_consent: bool, bound: bool) -> Result<(), String> {
    if let Some(m) = cmd_mode
        && m != session_mode
    {
        return Err(format!(
            "bad_command: mode {} in a {} session",
            m.as_str(),
            session_mode.as_str()
        ));
    }
    match session_mode {
        Mode::DryRun => Ok(()),
        // Defense in depth: the brain never sends acting lines in guide, and
        // the client refuses them anyway (like the Swift Executor).
        Mode::Guide => Err("bad_command: guide mode never acts".into()),
        Mode::Background if !bound => Err("no_target_app".into()),
        Mode::Background => Ok(()),
        Mode::Drive if !drive_consent => Err("bad_command: drive needs consent".into()),
        Mode::Drive => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(escape: bool, t: f64) -> UserEvent {
        UserEvent {
            kind: UserEventKind::KeyDown { escape },
            ours: false,
            t,
        }
    }

    #[test]
    fn escape_twice_within_a_second_kills() {
        let mut a = InputArbiter::new();
        assert_eq!(a.observe(key(true, 0.0), false), Decision::Ignore);
        assert_eq!(a.observe(key(true, 1.5), false), Decision::Ignore); // too slow: starts again
        assert_eq!(a.observe(key(true, 2.2), true), Decision::KillAll);
        assert!(a.kill.stopped());
    }

    #[test]
    fn agent_input_is_ignored_and_user_input_interrupts() {
        let mut a = InputArbiter::new();
        let ours = UserEvent {
            kind: UserEventKind::MouseDown,
            ours: true,
            t: 0.0,
        };
        assert_eq!(a.observe(ours, true), Decision::Ignore);
        assert_eq!(
            a.observe(
                UserEvent {
                    kind: UserEventKind::MouseDown,
                    ours: false,
                    t: 0.1
                },
                true
            ),
            Decision::Interrupt
        );
        assert_eq!(a.observe(key(false, 0.2), false), Decision::Ignore);
        let mv = |t| UserEvent {
            kind: UserEventKind::MouseMove,
            ours: false,
            t,
        };
        assert_eq!(a.observe(mv(1.0), true), Decision::Ignore);
        assert_eq!(a.observe(mv(1.1), true), Decision::Ignore);
        assert_eq!(a.observe(mv(1.2), true), Decision::Interrupt);
    }

    #[test]
    fn a_tag_counts_once_only_when_injected_and_only_if_we_issued_it() {
        let book = TagBook::new();
        let t0 = Instant::now();
        let a = book.issue_at(t0).unwrap();
        let b = book.issue_at(t0).unwrap();
        assert_ne!(a, b, "every record gets its own tag");
        assert_ne!(a, 0);
        assert!(!book.claim_at(a, false, t0), "not injected: the user's, even with our tag");
        assert!(book.claim_at(a, true, t0), "ours");
        assert!(!book.claim_at(a, true, t0), "a copied tag is used up: the copy is the user's");
        assert!(!book.claim_at(0x05C7_D1FE, true, t0), "the old fixed tag means nothing");
        assert!(!book.claim_at(0, true, t0));
        assert!(book.claim_at(b, true, t0), "claims in any order");
        assert_eq!(book.waiting(), 0);
    }

    #[test]
    fn tags_expire_and_the_book_is_bounded() {
        let book = TagBook::new();
        let t0 = Instant::now();
        let late = book.issue_at(t0).unwrap();
        assert!(!book.claim_at(late, true, t0 + TAG_TTL + Duration::from_millis(1)), "expired");
        for _ in 0..TAG_CAP + 10 {
            book.issue_at(t0).unwrap();
        }
        assert_eq!(book.waiting(), TAG_CAP);
    }

    #[test]
    fn tags_are_not_predictable_from_earlier_ones() {
        // A smoke check, not a proof: 64 tags, all distinct, both halves used.
        let book = TagBook::new();
        let tags: Vec<u64> = (0..64).map(|_| book.issue().unwrap()).collect();
        let mut sorted = tags.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), 64);
        assert!(tags.iter().any(|t| t >> 32 != 0) && tags.iter().any(|t| t & 0xFFFF_FFFF != 0));
    }

    #[test]
    fn modes_gate_commands() {
        assert!(check_mode(Mode::DryRun, Some(Mode::DryRun), false, false).is_ok());
        assert!(check_mode(Mode::DryRun, Some(Mode::Drive), true, true).is_err());
        assert_eq!(
            check_mode(Mode::Background, None, false, false),
            Err("no_target_app".into())
        );
        assert!(check_mode(Mode::Drive, None, false, true).is_err());
        assert!(check_mode(Mode::Drive, None, true, false).is_ok());
        assert!(
            check_mode(Mode::Guide, None, true, true).is_err(),
            "guide never acts, even bound and consented"
        );
        assert!(check_mode(Mode::Guide, Some(Mode::Guide), true, true).is_err());
        assert_eq!(ConfirmPolicy::default(), ConfirmPolicy::Deny);
    }
}
