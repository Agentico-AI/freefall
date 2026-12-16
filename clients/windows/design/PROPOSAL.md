# Freefall for Windows: design proposal (for review before any UI change)

Status: proposal. No design or UI code changes until it is reviewed and Rob
has read the review.

## Goal

Rob's words: Freefall on Windows should run "as an app, just like Skydive and
Freefall work", look "inspirational", and be "voice-activated". The first
Windows app (`src/win/app.rs`, plain Win32 controls) works but looks nothing
like the macOS app. This proposal ports the macOS design to Windows, voice
first, and keeps the Rust client and its safety code as they are.

## What stays exactly as it is

These are tested, reviewed and run on Rob's laptop. The new UI is a view on
top of them and cannot bypass them:

- The Rust client and runner (`clients/core`), the safety gate, the
  one-time input tags, the brain token, Private mode.
- The consent prompt for live input (`win/consent.rs`): a native,
  system-modal message box whose Yes counts only after a physical key or
  button press. It stays native on purpose. A web page can be scripted;
  this prompt must not be answerable by the UI layer.
- Esc twice, "touching the mouse or keyboard pauses it", the hooks
  (`win/monitor.rs`), SendInput and the guarded send (`win/input.rs`).
- The brain launcher (`win/brain.rs`: hidden, job object, token cleanup),
  Credential Manager (`win/creds.rs`), the microphone (`win/mic.rs`),
  the Models catalogue and settings (`src/app.rs`).
- The overlay windows themselves (`win/overlay.rs`: click-through, never
  focused, excluded from capture). Only their drawing is restyled.

## Stack

- **Shell:** the existing Rust process (`freefall-app.exe`), one process,
  no Node, no bundler at runtime.
- **UI layer:** WebView2 (the Edge engine, built into Windows 11 as the
  Evergreen runtime), hosted in a Rust window. The macOS design is SwiftUI
  with blur materials, springs, gradients and a custom glyph set; HTML and
  CSS reproduce those far more closely than Win32 or a Rust immediate-mode
  GUI can, and they follow light and dark mode, text scaling and reduced
  motion for free.
- **Crate:** `webview2-com` (Microsoft's own bindings, same `windows`
  crate family already pinned) rather than `wry`, to keep the dependency
  tree small and auditable. Open question below on the GNU toolchain.
- **Assets:** HTML, CSS, a small plain-JavaScript file and SVG glyphs,
  embedded in the exe with `include_str!` and served from memory through
  `WebResourceRequested` on a private host name (`https://freefall.app.local/`).
  Nothing is loaded from the network.

### The boundary between the page and Rust

The page is treated as untrusted display code:

- Content Security Policy: `default-src 'none'; script-src 'self';
  style-src 'self'; img-src 'self' data:`. No `eval`, no inline script.
- Navigation to anything but the private host is cancelled
  (`NavigationStarting`); new windows are refused; dev tools, the context
  menu, zoom shortcuts and the status bar are off in release builds;
  `AreHostObjectsAllowed` is false.
- One message channel, JSON, both ways (`postMessage` /
  `WebMessageReceived`). Rust parses each message against a closed enum
  and ignores anything else. The page can only ask for what a person could
  ask for with a button: there is no message that posts input, answers the
  consent prompt, reads a key or widens Private mode.
- Page to Rust: `ask {text}`, `talk {start|stop}`, `stop`, `set_mode
  {dry_run|live}`, `set_app {name}`, `refresh_apps`, `set_model {vendor,
  model}`, `save_key {vendor, key}`, `remove_key {vendor}`,
  `restart_brain`, `open {settings|history|onboarding}`, `quit`.
- Rust to page: one `state` snapshot (brain status, planner label, which
  keys are saved as booleans, voice ready, mode, app, apps list, the
  current task with its steps, recent tasks, the last answer, the listening
  level). A saved key is never sent back to the page, only "saved: yes".
- `save_key` is the one message carrying a secret: Rust writes it to
  Credential Manager at once and drops it; the field is cleared in the page.

## Design tokens (from `FreefallClient/UI/Theme.swift`)

Ported one to one into CSS custom properties, light and dark from
`prefers-color-scheme` (which follows the Windows app theme):

| Token | Light | Dark |
| --- | --- | --- |
| canopy (accent) | #FF6233 | #FF7246 |
| canopyHi / canopyDeep | #FF8F61 / #E34A1C | #FF9C73 / #F0582B |
| sky | #5E9BFF | #7EAFFF |
| hold (waiting, paused) | #F2A600 | #FFBB2E |
| cutaway (error, stop) | #E3365A | #FF5577 |
| landed (done) | #1FA971 | #38C98B |
| ink / ink2 / ink3 | #15171C / #5A606C / #8C919C | #F3F4F7 / #A4A9B5 / #6D7380 |
| surface / sunken | #FFFFFF / #F2F3F5 | #1D1F26 / #15171C |
| hairline | ink at 10% | white at 9% |

- **Type:** Segoe UI Variable (the Windows counterpart of SF), the same
  sizes: display 26 semibold, title 15, headline 13 semibold, body 13,
  label 12 semibold, caption 11, mono Cascadia Mono 11.
- **Radii:** popover 14, window 12, card 10, field 8, button 7, keycap 8.
- **Spacing:** 4, 6, 8, 12, 16, 20, 24, 32; popover padding 14.
- **Motion:** the four springs (snappy 0.28/0.82, buddy 0.42/0.72, soft
  0.55/0.90, pop 0.32/0.60) as CSS `linear()` spring curves; durations
  0.12 to 0.40 s; all replaced by a 0.2 s ease-out under
  `prefers-reduced-motion`.
- **Surfaces:** the macOS ultra-thin material becomes the Windows 11
  Acrylic (or Mica) system backdrop on the window
  (`DWMWA_SYSTEMBACKDROP_TYPE`) under a translucent tint, with the same
  hairline border and two soft shadows. High contrast (`forced-colors`)
  and "Transparency effects off" draw solid surfaces instead, as
  `FloatingSurface` does on macOS.
- **The Drop:** the brand mark and companion, from `DropShape` (a circle,
  r 9 at 16,16 in a 28 box, with a tangent point at 3,3), as one SVG path
  with the canopy gradient, state glyphs (pause bars, check, "!") and the
  shimmer band.

## Screens

### 1. The popover (the main surface; `PopoverView.swift`, 360 wide)

A frameless, rounded window that opens just above the tray icon (or centred
near the pointer when opened by the shortcut), closes when it loses focus,
and never shows in the taskbar. Top to bottom, as on macOS:

1. Header: the Drop mark, "Freefall", a status dot and word (Ready,
   Listening, Thinking, Working, Waiting for you, Paused, Error), a gear
   for Settings.
2. A notice card when something is missing, with one button: "Add your
   OpenRouter key", "Voice needs an OpenAI key", "The brain did not
   start: Retry".
3. The ask field: a 40 high sunken field, a round canopy mic button on the
   left (filled while listening, with a live level ring), "Ask Freefall to
   do something" as the placeholder. Enter sends.
4. The talk hint: "Hold [Ctrl] [Alt] [Space] to talk from any app", with
   keycaps.
5. Mode: segments "Dry run | Live" (Live = Drive in Private mode, still
   behind the consent prompt), the one-line note under it, and the app
   chip: "Only in: Notepad", which opens a list of running apps.
6. Answer card when the brain answers in words: Copy (Insert later).
7. "Now" card while a task runs: the title (what was heard), elapsed time,
   a Stop pill, and the step timeline (glyph per step: to do, active,
   done, failed) as steps arrive.
8. Recent: the last few tasks with a glyph, duration and age. See all opens
   History.
9. Footer: History, Settings, Quit.

### 2. Voice first: the listening pill

Holding Ctrl+Alt+Space works with the popover closed. A small floating
pill (the macOS `LabelPill`: state dot, word, stop button) appears near the
bottom centre of the screen showing "Listening" with the level meter, then
"Thinking", then the current step, then "Done" or the reason it ended. It is
click-through except its Stop button, never takes focus, and is excluded
from capture like the overlay. Releasing the keys sends; Esc twice cancels.
This is the main way to use Freefall; the popover is for reading and
settings.

### 3. The overlay (restyled, same windows)

The target ring and banner keep their behaviour and move to the theme: the
ring in canopy with a soft glow, the banner as a rounded pill with the
state dot ("Dry run: would click", "Live in Notepad. Esc twice to stop").
Later, the Drop companion flies to each target along the `Flight.swift`
arc (pure math, ported to Rust and unit tested) on a per-pixel-alpha
layered window. The flight is phase 2.

### 4. Settings (`SettingsView.swift`, 700 x 520, sidebar)

Sidebar sections as on macOS, Windows-native in feel (rounded, Mica):
General (start with Windows, the app list), Voice (the talk shortcut, the
speech model `openai:gpt-transcribe`, a mic test with a level meter),
Models (vendor, model, a key per vendor with saved state and a link to get
one), Safety (what always asks, why confirmations cannot be turned off,
the consent prompt), Shortcuts, Privacy (what leaves the PC, the token,
Private mode), About.

### 5. First run (`OnboardingView.swift`, 720 x 700)

Three steps with the sky gradient art: Model (pick a vendor, paste a key,
or try Demo), Microphone (Windows mic privacy check, the shortcut, a test
phrase), and a practice dry run on Notepad that clicks nothing. It can be
skipped except the disclosure of what is shared.

## Phases

1. Shell and popover: WebView2 host, the boundary, tokens, the popover, the
   listening pill, restyled overlay. About 2 to 3 days.
2. Settings and History windows, onboarding. About 2 days.
3. The Drop companion flight, an app icon, an installer (per user, with the
   brain's Python set up), start with Windows. About 2 days.

Each phase is built here, trialled on Rob's laptop by the runner (dry run,
screenshots), then given to Rob.

## Open questions for the review

1. Is WebView2 the right UI stack here, against WinUI 3 (needs the Windows
   App SDK and is awkward from Rust) or a Rust GUI (egui, Slint, iced)?
2. Is the page-to-Rust boundary above enough, given the page can never
   post input or answer the consent prompt? What is missing?
3. Build: the laptops use the GNU Rust toolchain until Rob approves the
   Visual Studio Build Tools. `webview2-com` links `WebView2Loader`;
   does that work on the GNU target, or should this wait for MSVC?
4. Windows conventions: a tray popover that closes on focus loss, Acrylic
   versus Mica, where the listening pill goes, the default shortcut.
5. Anything in the macOS design that does not translate, or that this
   proposal drops without saying so.
6. Accessibility: Narrator, keyboard-only use, high contrast, text scaling.
