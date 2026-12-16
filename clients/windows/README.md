# Freefall for Windows

The Windows client: the shared Rust core (`../core`) plus real Windows
backends. One binary, `freefall-windows`, talks to the brain over the loopback
WebSocket like the macOS app does.

```
freefall-windows [--brain ws://127.0.0.1:8765/v1/session] [--text "..."]
                 [--mode dry-run|guide|background|drive] [--private APP] [--seconds N]
                 [--token-file PATH] [--allow-live-input]
freefall-windows --fake ...      # fake backends, any OS: nothing captured or touched
```

Dry-run is the default. Full screen is the default capture scope; `--private
APP` (the executable name, e.g. `notepad`) binds the session to the topmost
running instance of that app (pid plus process creation time). The client
prints what it shares before the first frame, and Windows draws its yellow
capture border around it while the run lasts. Esc twice stops everything.

Command results and replies go to stdout. The exit status is 0 when the task
is done, when you stopped it with Esc twice, or when there was no `--text`
(a connection check); 1 when the brain stopped the task, `--seconds` ran out
first or the run failed (no brain, for one), with the reason on stderr; 2 for bad arguments, including a blank
`--text`. The Linux client (`freefall-linux`) shares this runner.

If every build script fails on Windows with `LNK1104: cannot open file
...build_script_build-*.exe`, the checkout path is too long: files under
`clients\target` add about 130 characters, and the linker cannot open paths
over 260. Clone to a shorter path, or point Cargo at a short folder for the
session:

```powershell
$env:CARGO_TARGET_DIR = "C:\ft"
```

## The app

`freefall-app` is Freefall as a Windows app: a window and a tray icon, with
no console. It starts the brain itself (`.venv\Scripts\python.exe -m
freefall serve` on 127.0.0.1, hidden, tied to the app by a job object so it
ends when the app ends) and runs each task through the same client as the
command line, so the consent prompt, the overlay, Esc twice and the safety
gate are the same.

- **The window:** what to do, the one app Freefall may see and use (Private
  mode, always), Dry run or Live, Start and Stop, and what happened. Closing
  the window keeps Freefall in the tray; right-click the icon to quit.
- **Settings (Models):** the planner, as in the macOS app: OpenRouter (the
  default, `google/gemini-3.1-flash-lite`), OpenAI, Anthropic, Gemini,
  DeepSeek or Demo, with an editable model name, and an API key per vendor.
  Keys are kept in Windows Credential Manager (`Freefall/<VARIABLE>`, such as
  `Freefall/OPENROUTER_API_KEY`; this user, this PC). A key already set as a
  user or system environment variable (`OPENROUTER_API_KEY`, ...) is used
  when Credential Manager has none. The brain gets only the
  planner's key and the OpenAI key, in its environment; every other key
  variable is removed from it. Without the planner's key the brain runs the
  Demo model, which only plans (dry run).
- **Voice:** hold Ctrl+Alt+Space anywhere, or press Talk, and say the task.
  The default microphone is recorded (WASAPI, shared mode) only while you
  hold the keys or until you press Send, at most 60 seconds, then sent to the
  brain as PCM16 24 kHz mono. The brain transcribes it with OpenAI's
  `gpt-transcribe` (so voice needs the OpenAI key) and starts the task. The
  window shows what was heard ("Task: ...") and each step.
- **Live** is Drive mode in Private mode with `--allow-live-input`, and still
  asks in the consent prompt every run.
- **Files:** `%LOCALAPPDATA%\Freefall\settings.txt` (model, mode, app, brain
  folder; never a key) and `brain.log` (the brain's output, keys scrubbed).
- **The brain folder** is found next to the app's exe or at
  `%USERPROFILE%\freefall-windows`, and must hold `.venv` and
  `src\freefall`. The app never uses a brain it did not start: if something
  already listens on port 8765, it says so and waits for you to close it.

Not there yet: the Mac app's design (a proposal goes to review first), an
installer, start with Windows, and its own icon.

## What each part does

| Part | Windows API | Decisions (tested on any OS) |
|---|---|---|
| Process identity, window list | `OpenProcess` + `GetProcessTimes` (exited processes refused), `EnumWindows`, `IsWindowVisible`, `IsIconic`, `DWMWA_CLOAKED`, `DWMWA_EXTENDED_FRAME_BOUNDS` | `winlist.rs` |
| Capture, full screen | Windows.Graphics.Capture monitor item, D3D11 staging readback, WIC JPEG | `frame.rs` (crop, downscale to 1920 wide) |
| Capture, Private mode | one capture item per top-level window of the target, composited on black; no window or a failed window capture means no frame; `Frame.owner` is the target | `frame.rs` (composite), `winlist.rs` (paint order) |
| Accessibility | `IUIAutomation`, `ElementFromHandleBuildCache` on the target's windows, one cache request (control view, subtree) | `uia.rs` (`to_ax`, rect mapping, re-locating an element) |
| Secure fields | `IsPassword` cached; the value is never in the cache request and is read afterwards for plain fields only, never for a password field or under one; a password field is never acted on by element | `uia.rs` (`reads_value`, `plan_act`) |
| Act, background | `InvokePattern`, `TogglePattern`, `SelectionItemPattern`, `ExpandCollapsePattern`, `ValuePattern.SetValue`, `SetFocus`; raw lines as messages posted to the target's own windows (`WindowFromPoint` checked against the target; keys go to the target thread's focus window, or, when Windows reports none because the app is in the background, its caret window, active window, then topmost window). The pointer never moves. Shortcuts with modifiers need drive mode. | `uia.rs` (`plan_act`), `background.rs`, `winlist.rs` (`first_window`) |
| Act, drive | `SendInput`, every record tagged `EVENT_TAG` in `dwExtraInfo`; refused while the user holds left or right Shift, Ctrl, Alt or Win (keys the agent holds itself are left out); in Private mode every point and press must be on the target's window and keys go out only while it is in front; punctuation through `VkKeyScanExW` on the foreground layout | `keys.rs` (`drive`, `modifier_guard`, `require_on_target`) |
| Held keys and buttons | what the agent holds (`hold control`, `hold mouse`) is tracked and let go of on Esc twice, takeover, `release all`, a `SendInput` that Windows cuts short (including a character left half typed) and exit; `computer.input.nack` lists what was released | core `plan::Held`, `Input::release_all`; `keys.rs` |
| Esc twice, takeover | `WH_KEYBOARD_LL` and `WH_MOUSE_LL` on their own thread, never swallowing input; the session polls them between brain messages and before every command; if the hook loop fails (`GetMessageW` returns -1) the session stops as if Esc was pressed twice | `hooks.rs`, core `safety.rs`, `session.rs` (`poll_user`) |

Esc twice stops the session in every mode. Takeover (user input interrupting
the agent) applies while commands run or the agent holds a key or button,
and not in background or guide mode, as in the macOS app: the rest of the
batch never runs and held keys are let go.

Esc twice may not reach Freefall while a window running as administrator
has focus: Windows does not pass input meant for an elevated window to a
non-elevated process's hooks. Click a normal window first, or close the
terminal running `freefall-windows`. The client says so before the first frame.

Live input is off by default. Background and drive (real backends) need
all three of: `--allow-live-input`, `--private APP` (one app, never the full
screen), and a Yes in the consent prompt the client shows before anything is
posted (system-modal, No by default, No after 60 seconds with no answer). No
flag can stand in for the prompt. In drive mode, keys are re-checked before
every SendInput chunk: if the app is no longer in front, no more keys go out
and anything held is let go of. The brain still asks before risky steps
(send, delete, pay, post and the like), and this headless client answers No.

### Input tags

Every SendInput record carries its own random 64-bit tag in `dwExtraInfo`
(`core::safety::TagBook`). The hooks count an event as the agent's only when
Windows flags it injected (`LLKHF_INJECTED`, `LLMHF_INJECTED`) and its tag is
one the agent issued and has not seen yet; the tag is then used up. Another
program that copies a tag it saw onto its own injected input gets counted as
the user, so it cannot hide from takeover or Esc twice.

### Overlay

While a run lasts, a banner at the top of the primary monitor says whether
this is a dry run or live, what is next, and "Esc twice to stop". A ring
around the next target shows where it would act (dry run, azure) or is about
to act (live, orange). Labels never show typed text, only its length. Both
windows are click-through, never take focus, and are left out of screen
capture, so the brain never sees them. The ring's window region excludes its
inside, so the target stays clickable.

### Brain token

The client sends `Authorization: Bearer <token>` on the WebSocket handshake.
The token is `FREEFALL_BRAIN_TOKEN` if set, else `--token-file`, else the file
the brain writes when it starts, `%LOCALAPPDATA%\Freefall\brain-<port>.token`.

Trust boundary: the token keeps out other users, browsers and anything that
cannot read your own LocalAppData. It does not keep out a program already
running as you: that program can read the token file, and if the brain is
not running it could listen on the port first and receive the token from
the client. Same-user programs are inside the trust boundary today, as they
are for most desktop software. Closing that gap needs the brain to prove its
identity to the client (mutual auth) or a broker with per-session
credentials; neither is built yet. Live input is still bound by the consent
prompt, which only a person can answer.

### Consent and live input checks

- The prompt names the exact app (image path and process id). Live input
  needs exactly one running instance; it is checked again after Yes.
- Yes counts only if the hooks saw a physical key or button press while the
  prompt was open and no injected input from another program.
- While posting, keys go out in slices of at most 16 records; a person's key
  or click stops the rest at once (the hooks set a flag the input backend
  reads between slices). Keys need the app in front, and every press or
  scroll is hit-tested against the app right before it goes out.
- If Windows blocks releasing a held key, it stays on the held list, so the
  next stop, takeover or exit tries again.

The session sends `platform: "windows"` in `session.create`, so the brain plans
ctrl shortcuts (`cmd` is the Windows key there), the safety gate confirms
Shift+Delete and checks other combos for risk, and typed text goes through
the Windows shell deny rules.

Coordinates: the client is per-monitor DPI aware (v2), so global points are
physical pixels and every display reports scale 1. Full-screen capture uses
the primary monitor (display 1). At startup, `--private APP` picks the monitor
showing the largest part of the app's topmost visible window. It stays on
that monitor for the session. If you move the app to another monitor, start
a new session there.

## Tests

```
make test-windows      # every decision above, on any OS
make check-windows     # the real backends type-check for x86_64-pc-windows-msvc, warnings denied
make test-clients      # plus the real brain: tests/brain_platform.rs checks ctrl is planned for this client
```

`tests/e2e_windows.rs` runs on a real Windows desktop only (the
`windows-latest` CI job sets `FREEFALL_WINDOWS_E2E=1`): it starts the brain
with a scripted fake model and the fixture app (`src/bin/fixture.rs`: a Name
field, a Password field holding a known secret, a button), binds to the
fixture in Private mode, types into the field and presses the button through
UI Automation, and checks that the fixture saw the press, the secret never
appeared in any tree, every read and frame was the fixture's, a full-screen
frame is a JPEG of the primary display, and the hooks turn the user's Esc
twice into a stop while ignoring the agent's own tagged Esc.

## What has never run on real Windows

Everything under `src/win/`, the fixture app and `tests/e2e_windows.rs` have
only been type-checked (`make check-windows`); there was no Windows machine
and the `windows-latest` CI job is waiting on GitHub Actions billing. The
first run there is the real test of: capture (monitor and per-window, the
first-frame wait, resize handling), the WIC JPEG settings, the UIA cache
request and pattern calls, posted background messages, SendInput, the hooks,
the fixture's element numbering, and the MSI. The OS-neutral modules listed
above are fully tested on macOS.

## Packaging

`packaging/build-msi.ps1` builds `Freefall-<version>-x64.msi` (WiX 5, pinned):
the release client in `bin\` (added to PATH), a standalone CPython in
`brain\python\` checked against the SHA-256 you pass, the brain installed into
it from this checkout with its exactly pinned dependencies (wheels only), and
`freefall-brain.cmd` to start it on loopback. No path of the build machine
ships: the client is built with `--remap-path-prefix` for the checkout and
the cargo home, pip installs with `--no-compile`, `direct_url.json` and the
`Scripts\` launchers are removed, byte-code is compiled once with
`python -B -m compileall -f -s <stage> -p brain\python --invalidation-mode unchecked-hash`,
the brain runs with `-B`, and the build fails if any staged file still names
the checkout, the stage folder or the cargo home. It builds a file; it does
not sign, upload or publish. The `windows-msi` CI job runs it when the
`FREEFALL_PY_URL` and `FREEFALL_PY_SHA256` repository variables are set.

```
pwsh clients/windows/packaging/build-msi.ps1 -PythonUrl <install_only archive URL> -PythonSha256 <hex>
```
