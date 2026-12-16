//! The Freefall window and tray icon. One small window: what to do, the app
//! Freefall may use, Dry run or Live, Start and Stop, and what happened.
//! Settings holds the model and the Anthropic key (Credential Manager). The
//! app starts the brain itself, hidden, and stops it when it quits.
//!
//! Every task runs through the same client as the command line (`real`), so
//! the consent prompt, the overlay, Esc twice and the safety gate are the
//! ones already tested. Work that blocks (the brain starting, a task) runs on
//! its own thread and reports back through `post`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    COLOR_WINDOW, CreateFontW, DEFAULT_CHARSET, DeleteObject, FW_NORMAL, FW_SEMIBOLD, GetSysColorBrush, HBRUSH,
    HFONT, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{EM_SCROLLCARET, EM_SETSEL};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetAsyncKeyState, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, RegisterHotKey, SetFocus, VIRTUAL_KEY, VK_CONTROL,
    VK_MENU, VK_SPACE,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::app::{self, Settings};
use crate::audio;
use crate::win::brain::{self, Brain};
use crate::win::{creds, mic};

const WM_WAKE: u32 = WM_APP + 1;
const WM_TRAY: u32 = WM_APP + 2;
const TRAY_ID: u32 = 1;

// Control ids.
const ID_TASK: i32 = 101;
const ID_APP: i32 = 102;
const ID_REFRESH: i32 = 103;
const ID_DRY: i32 = 104;
const ID_LIVE: i32 = 105;
const ID_START: i32 = 106;
const ID_STOP: i32 = 107;
const ID_LOG: i32 = 108;
const ID_SETTINGS: i32 = 109;
const ID_BRAIN: i32 = 110;
const ID_TALK: i32 = 111;
const HOTKEY_TALK: i32 = 1;
const TALK_TIMER: usize = 1;
const ID_MODEL: i32 = 201;
const ID_KEY: i32 = 202;
const ID_SAVE: i32 = 203;
const ID_FORGET: i32 = 204;
const ID_CLOSE: i32 = 205;
const ID_KEY_STATE: i32 = 206;
const ID_RESTART: i32 = 207;
// Not 1 or 2: IsDialogMessage sends IDOK and IDCANCEL for Enter and Esc.
const MENU_OPEN: usize = 901;
const MENU_QUIT: usize = 902;

/// What worker threads tell the window.
enum UiMsg {
    Line(String),
    BrainUp(Box<Brain>),
    BrainFailed(String),
    TaskEnded(Result<(), String>),
}

static INBOX: Mutex<VecDeque<UiMsg>> = Mutex::new(VecDeque::new());
static MAIN: AtomicIsize = AtomicIsize::new(0);

/// From any thread: queue a message and wake the window.
fn post(m: UiMsg) {
    if let Ok(mut q) = INBOX.lock() {
        q.push_back(m);
    }
    let hwnd = HWND(MAIN.load(Ordering::SeqCst) as *mut _);
    // SAFETY: posting to our own window; a stale handle only fails.
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_WAKE, WPARAM(0), LPARAM(0));
    }
}

// The brain holds a job and a process handle; only the UI thread uses it
// after the worker that started it hands it over.
unsafe impl Send for Brain {}

#[derive(Default)]
struct Controls {
    task: HWND,
    app: HWND,
    dry: HWND,
    live: HWND,
    start: HWND,
    stop: HWND,
    talk: HWND,
    log: HWND,
    brain: HWND,
}

#[derive(Default)]
struct SettingsControls {
    window: Option<HWND>,
    vendor: HWND,
    model: HWND,
    hint: HWND,
    key_vendor: HWND,
    key: HWND,
    key_state: HWND,
}

struct App {
    main: HWND,
    c: Controls,
    s: SettingsControls,
    settings: Settings,
    brain: Option<Box<Brain>>,
    brain_starting: bool,
    task_stop: Option<crate::StopFlag>,
    font: HFONT,
    bold: HFONT,
    told_about_tray: bool,
    /// Push to talk in progress.
    rec: Option<mic::Recording>,
    /// Started by the hotkey: sent when the keys are let go.
    hold: bool,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.borrow_mut().as_mut().map(f))
}

fn settings_path() -> Option<PathBuf> {
    brain::data_dir().map(|d| d.join("settings.txt"))
}

fn load_settings() -> Settings {
    settings_path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| Settings::parse(&t))
        .unwrap_or_default()
}

fn save_settings(s: &Settings) {
    if let Some(p) = settings_path() {
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let _ = std::fs::write(p, s.render());
    }
}

/// Is a key saved for this variable (`OPENROUTER_API_KEY`, ...)?
fn saved(key_env: &str) -> bool {
    matches!(creds::read(&app::credential(key_env)), Ok(Some(_)))
}

fn repo(s: &Settings) -> Option<PathBuf> {
    let exists = |p: &std::path::Path| p.exists();
    let exe = std::env::current_exe().ok();
    let home = std::env::var_os("USERPROFILE").map(PathBuf::from);
    app::find_repo(s.repo.as_deref(), exe.as_deref(), home.as_deref(), &exists)
}

/// Run the app until it quits. Returns the process exit code.
pub fn main() -> i32 {
    // SAFETY: process-wide setting before any window exists.
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(
            windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
        );
    }
    match run() {
        Ok(()) => 0,
        Err(e) => {
            message_box(None, &e, MB_ICONERROR);
            1
        }
    }
}

fn message_box(owner: Option<HWND>, text: &str, icon: MESSAGEBOX_STYLE) {
    // SAFETY: plain modal message box.
    unsafe {
        MessageBoxW(owner, &HSTRING::from(text), w!("Freefall"), MB_OK | icon);
    }
}

fn run() -> Result<(), String> {
    // SAFETY: standard window class and message loop on this thread.
    unsafe {
        let module = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let icon = LoadIconW(None, IDI_APPLICATION).unwrap_or_default();
        for (name, proc_) in [
            (w!("FreefallMain"), main_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT),
            (w!("FreefallSettings"), settings_proc as unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT),
        ] {
            let class = WNDCLASSW {
                lpfnWndProc: Some(proc_),
                hInstance: module.into(),
                lpszClassName: name,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hIcon: icon,
                hbrBackground: HBRUSH(GetSysColorBrush(COLOR_WINDOW).0),
                ..Default::default()
            };
            RegisterClassW(&class);
        }
        let main = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("FreefallMain"),
            w!("Freefall"),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            100,
            100,
            None,
            None,
            Some(module.into()),
            None,
        )
        .map_err(|e| format!("cannot create the window: {e}"))?;
        MAIN.store(main.0 as isize, Ordering::SeqCst);
        build_main(main);
        add_tray(main, icon);
        let _ = ShowWindow(main, SW_SHOW);
        // Hold to talk from anywhere. Fails quietly if another app has it;
        // the Talk button still works.
        if RegisterHotKey(Some(main), HOTKEY_TALK, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, VK_SPACE.0 as u32).is_err() {
            say("Ctrl+Alt+Space is taken by another app, so use the Talk button to speak.");
        }
        start_brain();
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if IsDialogMessageW(main, &msg).as_bool() {
                continue;
            }
            let settings = with_app(|a| a.s.window).flatten();
            if let Some(s) = settings
                && IsDialogMessageW(s, &msg).as_bool()
            {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    // Stop a task, then the brain (the job object would end it anyway).
    with_app(|a| {
        if let Some(s) = &a.task_stop {
            s.store(true, Ordering::SeqCst);
        }
        a.brain = None;
    });
    Ok(())
}

fn scale(hwnd: HWND, v: i32) -> i32 {
    // SAFETY: plain query on our own window.
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    v * dpi as i32 / 96
}

fn font(hwnd: HWND, size: i32, weight: u32) -> HFONT {
    // SAFETY: creates a font object we keep for the app's lifetime.
    unsafe {
        CreateFontW(
            -scale(hwnd, size),
            0,
            0,
            0,
            weight as i32,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            Default::default(),
            Default::default(),
            Default::default(),
            0,
            w!("Segoe UI"),
        )
    }
}

/// A child control at `[x, y, w, h]` in 96-dpi units.
#[allow(clippy::too_many_arguments)]
fn control(
    parent: HWND,
    class: PCWSTR,
    text: &str,
    style: WINDOW_STYLE,
    ex: WINDOW_EX_STYLE,
    r: [i32; 4],
    id: i32,
    f: HFONT,
) -> HWND {
    let s = |v| scale(parent, v);
    // SAFETY: a child of our own window.
    unsafe {
        let h = CreateWindowExW(
            ex,
            class,
            &HSTRING::from(text),
            WS_CHILD | WS_VISIBLE | style,
            s(r[0]),
            s(r[1]),
            s(r[2]),
            s(r[3]),
            Some(parent),
            Some(HMENU(id as isize as *mut _)),
            None,
            None,
        )
        .unwrap_or_default();
        SendMessageW(h, WM_SETFONT, Some(WPARAM(f.0 as usize)), Some(LPARAM(1)));
        h
    }
}

fn label(parent: HWND, text: &str, r: [i32; 4], f: HFONT) -> HWND {
    control(parent, w!("STATIC"), text, WINDOW_STYLE(0), WINDOW_EX_STYLE(0), r, -1, f)
}

fn button(parent: HWND, text: &str, r: [i32; 4], id: i32, f: HFONT, default: bool) -> HWND {
    let style = if default { BS_DEFPUSHBUTTON } else { BS_PUSHBUTTON };
    control(
        parent,
        w!("BUTTON"),
        text,
        WINDOW_STYLE(style as u32) | WS_TABSTOP,
        WINDOW_EX_STYLE(0),
        r,
        id,
        f,
    )
}

const WIDTH: i32 = 480;
const HEIGHT: i32 = 560;

fn build_main(main: HWND) {
    let settings = load_settings();
    let f = font(main, 10, FW_NORMAL.0);
    let bold = font(main, 10, FW_SEMIBOLD.0);
    let (m, inner) = (16, WIDTH - 32);
    label(main, "What should Freefall do?", [m, 12, inner, 20], bold);
    let task = control(
        main,
        w!("EDIT"),
        "",
        WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32) | WS_TABSTOP,
        WS_EX_CLIENTEDGE,
        [m, 34, inner, 64],
        ID_TASK,
        f,
    );
    label(main, "The one app it may see and use (Private mode):", [m, 108, inner, 20], bold);
    let app_box = control(
        main,
        w!("COMBOBOX"),
        "",
        WINDOW_STYLE(CBS_DROPDOWN as u32 | CBS_AUTOHSCROLL as u32) | WS_TABSTOP | WS_VSCROLL,
        WINDOW_EX_STYLE(0),
        [m, 130, inner - 96, 240],
        ID_APP,
        f,
    );
    button(main, "Refresh", [WIDTH - 16 - 88, 129, 88, 26], ID_REFRESH, f, false);
    label(main, "Mode:", [m, 166, inner, 20], bold);
    let dry = control(
        main,
        w!("BUTTON"),
        "Dry run: plans and highlights each step, never clicks or types",
        WINDOW_STYLE(BS_AUTORADIOBUTTON as u32) | WS_TABSTOP | WS_GROUP,
        WINDOW_EX_STYLE(0),
        [m, 188, inner, 22],
        ID_DRY,
        f,
    );
    let live = control(
        main,
        w!("BUTTON"),
        "Live: moves your mouse and types in that app (asks you first)",
        WINDOW_STYLE(BS_AUTORADIOBUTTON as u32),
        WINDOW_EX_STYLE(0),
        [m, 212, inner, 22],
        ID_LIVE,
        f,
    );
    let start = button(main, "Start", [m, 246, 110, 30], ID_START, bold, true);
    let stop = button(main, "Stop", [m + 120, 246, 110, 30], ID_STOP, f, false);
    let talk = button(main, "Talk", [m + 240, 246, 110, 30], ID_TALK, bold, false);
    label(
        main,
        "Hold Ctrl+Alt+Space anywhere to talk. Esc twice stops everything.",
        [m, 280, inner, 20],
        f,
    );
    let log = control(
        main,
        w!("EDIT"),
        "",
        WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY) as u32) | WS_VSCROLL,
        WS_EX_CLIENTEDGE,
        [m, 306, inner, 186],
        ID_LOG,
        f,
    );
    let brain_label = control(
        main,
        w!("STATIC"),
        "Brain: starting...",
        WINDOW_STYLE(0),
        WINDOW_EX_STYLE(0),
        [m, 504, inner - 110, 48],
        ID_BRAIN,
        f,
    );
    button(main, "Settings", [WIDTH - 16 - 100, 504, 100, 28], ID_SETTINGS, f, false);
    // SAFETY: size the window so its client area is WIDTH x HEIGHT (scaled).
    unsafe {
        let mut r = windows::Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: scale(main, WIDTH),
            bottom: scale(main, HEIGHT),
        };
        let _ = AdjustWindowRectEx(
            &mut r,
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX,
            false,
            WINDOW_EX_STYLE(0),
        );
        let _ = SetWindowPos(
            main,
            None,
            0,
            0,
            r.right - r.left,
            r.bottom - r.top,
            SWP_NOMOVE | SWP_NOZORDER,
        );
        SendMessageW(
            if settings.live { live } else { dry },
            BM_SETCHECK,
            Some(WPARAM(1)),
            None,
        );
        let _ = EnableWindow(stop, false);
        let _ = SetFocus(Some(task));
    }
    APP.with(|a| {
        *a.borrow_mut() = Some(App {
            main,
            c: Controls {
                task,
                app: app_box,
                dry,
                live,
                start,
                stop,
                talk,
                log,
                brain: brain_label,
            },
            s: SettingsControls::default(),
            settings,
            brain: None,
            brain_starting: false,
            task_stop: None,
            font: f,
            bold,
            told_about_tray: false,
            rec: None,
            hold: false,
        })
    });
    refresh_apps();
    say("Freefall only sees and uses the one app you pick. Live mode asks you before it touches anything.");
}

fn set_text(h: HWND, text: &str) {
    // SAFETY: our own control.
    unsafe {
        let _ = SetWindowTextW(h, &HSTRING::from(text));
    }
}

fn get_text(h: HWND) -> String {
    // SAFETY: our own control; the buffer holds len + 1 code units.
    unsafe {
        let len = GetWindowTextLengthW(h).max(0) as usize;
        let mut buf = vec![0u16; len + 1];
        let n = GetWindowTextW(h, &mut buf).max(0) as usize;
        String::from_utf16_lossy(&buf[..n])
    }
}

/// Add a line to the window's log.
fn say(line: &str) {
    with_app(|a| {
        let mut text = get_text(a.c.log);
        if !text.is_empty() {
            text.push_str("\r\n");
        }
        text.push_str(line);
        // Keep the last 200 lines.
        let lines: Vec<&str> = text.split("\r\n").collect();
        let text = lines[lines.len().saturating_sub(200)..].join("\r\n");
        set_text(a.c.log, &text);
        // SAFETY: scroll our own edit control to the end.
        unsafe {
            let n = text.encode_utf16().count();
            SendMessageW(a.c.log, EM_SETSEL, Some(WPARAM(n)), Some(LPARAM(n as isize)));
            SendMessageW(a.c.log, EM_SCROLLCARET, None, None);
        }
    });
}

fn refresh_apps() {
    let names = crate::win::app_names();
    with_app(|a| {
        let current = a.settings.app.clone();
        // SAFETY: our own combo box.
        unsafe {
            SendMessageW(a.c.app, CB_RESETCONTENT, None, None);
            let mut all = names.clone();
            if !all.iter().any(|n| n.eq_ignore_ascii_case(&current)) {
                all.insert(0, current.clone());
            }
            for n in &all {
                let wide: Vec<u16> = n.encode_utf16().chain(Some(0)).collect();
                SendMessageW(a.c.app, CB_ADDSTRING, None, Some(LPARAM(wide.as_ptr() as isize)));
            }
        }
        set_text(a.c.app, &current);
    });
}

fn checked(h: HWND) -> bool {
    // SAFETY: our own button.
    unsafe { SendMessageW(h, BM_GETCHECK, None, None).0 == 1 }
}

fn enable(h: HWND, on: bool) {
    // SAFETY: our own control.
    unsafe {
        let _ = EnableWindow(h, on);
    }
}

fn update_brain_label() {
    let voice = saved(app::STT_KEY);
    with_app(|a| {
        let chosen = a.settings.provider();
        let running = a.brain.as_mut().map(|b| b.running());
        let text = match (&a.brain, a.brain_starting, running) {
            (_, true, _) => "Brain: starting...".to_string(),
            (Some(b), false, Some(true)) => {
                let mut t = format!("Brain: running, {}.", app::spec_label(&b.spec));
                if app::is_demo(&b.spec) && chosen.key_env.is_some() {
                    t.push_str(&format!(" Add your {} key in Settings.", chosen.name));
                }
                if !voice {
                    t.push_str(" Voice needs an OpenAI key.");
                }
                t
            }
            (Some(_), false, _) => "Brain: stopped. Open Settings and press Restart brain.".into(),
            (None, false, _) => "Brain: not running. Open Settings and press Restart brain.".into(),
        };
        set_text(a.c.brain, &text);
    });
}

/// Start (or restart) the brain on a worker thread with the saved model and keys.
fn start_brain() {
    let Some((settings, busy)) = with_app(|a| (a.settings.clone(), a.brain_starting || a.task_stop.is_some())) else {
        return;
    };
    if busy {
        say("Wait for the task to end before restarting the brain.");
        return;
    }
    let Some(repo) = repo(&settings) else {
        with_app(|a| a.brain = None);
        update_brain_label();
        say(
            "The brain was not found. Freefall looks for its folder (with .venv and src\\freefall) next to the app and in your user folder. Set up the brain first (see clients\\windows\\README.md).",
        );
        return;
    };
    with_app(|a| {
        // Stop the old brain first so the port is free.
        a.brain = None;
        a.brain_starting = true;
    });
    update_brain_label();
    std::thread::spawn(move || {
        let spec = settings.spec(&saved);
        let keys: Vec<(&'static str, String)> = app::brain_keys(&spec)
            .into_iter()
            .filter_map(|env| creds::read(&app::credential(env)).ok().flatten().map(|v| (env, v)))
            .collect();
        match Brain::start(&repo, &spec, &keys) {
            Ok(b) => post(UiMsg::BrainUp(Box::new(b))),
            Err(e) => post(UiMsg::BrainFailed(e)),
        }
    });
}

/// Start a task: typed (`audio` None, the task box) or spoken (a recording).
fn start_task(audio: Option<Vec<u8>>) {
    let spoken = audio.is_some();
    let Some(ready) = with_app(|a| {
        if a.task_stop.is_some() {
            return Err("A task is already running.".to_string());
        }
        let brain_ok = a.brain.as_mut().is_some_and(|b| b.running());
        if !brain_ok {
            return Err("The brain is not running yet.".to_string());
        }
        let spec = a.brain.as_ref().map_or("fake:demo".to_string(), |b| b.spec.clone());
        a.settings.app = get_text(a.c.app).trim().trim_end_matches(".exe").to_string();
        a.settings.live = checked(a.c.live);
        save_settings(&a.settings);
        let text = (!spoken).then(|| get_text(a.c.task));
        let args = app::task_args(&a.settings, text.as_deref(), &spec)?;
        let mut parsed = freefall_client_core::runner::parse_args(&args)?;
        parsed.audio = audio;
        let stop: crate::StopFlag = Arc::new(AtomicBool::new(false));
        a.task_stop = Some(stop.clone());
        for h in [a.c.start, a.c.task, a.c.app, a.c.dry, a.c.live, a.c.talk] {
            enable(h, false);
        }
        enable(a.c.stop, true);
        Ok((parsed, stop, a.settings.live))
    }) else {
        return;
    };
    let (args, stop, live) = match ready {
        Ok(r) => r,
        Err(e) => {
            say(&e);
            return;
        }
    };
    say(&format!(
        "{}{} in {}. Esc twice stops it.",
        if live { "Starting live" } else { "Starting a dry run" },
        if spoken { " from what you said" } else { "" },
        args.private.as_deref().unwrap_or("?")
    ));
    std::thread::spawn(move || {
        let result = crate::real(
            &args,
            |line| {
                if let Some(l) = app::status_line(&line) {
                    post(UiMsg::Line(l));
                }
            },
            Some(stop),
            Some(Box::new(move |label: &str| {
                let verb = if live { "Next" } else { "Would" };
                post(UiMsg::Line(format!("{verb}: {label}")));
            })),
        );
        post(UiMsg::TaskEnded(result));
    });
}

// -------------------------------------------------------------------- voice

/// Start listening, from the Talk button or the hold-to-talk hotkey.
fn begin_talk(hold: bool) {
    let busy = with_app(|a| a.task_stop.is_some() || a.rec.is_some()).unwrap_or(true);
    if busy {
        return;
    }
    if !saved(app::STT_KEY) {
        say("Voice needs an OpenAI key for speech to text. Add it in Settings, then press Save.");
        return;
    }
    match mic::Recording::start() {
        Ok(r) => {
            with_app(|a| {
                a.rec = Some(r);
                a.hold = hold;
                set_text(a.c.talk, "Send");
                // Show what happens without taking the focus from the app in front.
                // SAFETY: our own window.
                unsafe {
                    let _ = ShowWindow(a.main, SW_SHOWNOACTIVATE);
                }
                // SAFETY: a timer on our own window, killed in end_talk.
                unsafe {
                    SetTimer(Some(a.main), TALK_TIMER, 50, None);
                }
            });
            say(if hold {
                "Listening... let go of Ctrl+Alt+Space to send."
            } else {
                "Listening... press Send when you're done."
            });
        }
        Err(e) => say(&e),
    }
}

/// Stop listening and send what was said (`send` false: throw it away).
fn end_talk(send: bool) {
    let Some(Some(rec)) = with_app(|a| {
        // SAFETY: our own timer.
        unsafe {
            let _ = KillTimer(Some(a.main), TALK_TIMER);
        }
        set_text(a.c.talk, "Talk");
        a.hold = false;
        a.rec.take()
    }) else {
        return;
    };
    match rec.finish() {
        Ok(pcm) if !send => drop(pcm),
        // Under a third of a second is a tap, not a request.
        Ok(pcm) if pcm.len() < (audio::RATE as usize) * 2 / 3 => say("That was too short to hear. Hold to talk."),
        Ok(pcm) => start_task(Some(pcm)),
        Err(e) => say(&e),
    }
}

/// While holding to talk: send when the space bar or the modifiers are let go.
fn talk_tick() {
    let hold = with_app(|a| a.hold).unwrap_or(false);
    if !hold {
        return;
    }
    // SAFETY: plain key state queries.
    let down = |vk: VIRTUAL_KEY| unsafe { GetAsyncKeyState(vk.0 as i32) } as u16 & 0x8000 != 0;
    if !(down(VK_SPACE) && down(VK_CONTROL) && down(VK_MENU)) {
        end_talk(true);
    }
}

fn task_ended(result: Result<(), String>) {
    with_app(|a| {
        a.task_stop = None;
        for h in [a.c.start, a.c.task, a.c.app, a.c.dry, a.c.live, a.c.talk] {
            enable(h, true);
        }
        enable(a.c.stop, false);
    });
    match result {
        Ok(()) => say("Done."),
        Err(e) => say(&format!("Ended: {e}")),
    }
}

fn drain_inbox() {
    let msgs: Vec<UiMsg> = INBOX.lock().map(|mut q| q.drain(..).collect()).unwrap_or_default();
    for m in msgs {
        match m {
            UiMsg::Line(l) => say(&l),
            UiMsg::BrainUp(b) => {
                let label = app::spec_label(&b.spec);
                with_app(|a| {
                    a.brain = Some(b);
                    a.brain_starting = false;
                });
                say(&format!("The brain is ready: {label}."));
                update_brain_label();
            }
            UiMsg::BrainFailed(e) => {
                with_app(|a| a.brain_starting = false);
                say(&format!("The brain did not start: {e}"));
                update_brain_label();
            }
            UiMsg::TaskEnded(r) => task_ended(r),
        }
    }
}

fn add_tray(main: HWND, icon: HICON) {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: main,
        uID: TRAY_ID,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: WM_TRAY,
        hIcon: icon,
        ..Default::default()
    };
    copy_wide(&mut nid.szTip, "Freefall");
    // SAFETY: our own icon on our own window.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
}

fn tray_balloon(main: HWND, text: &str) {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: main,
        uID: TRAY_ID,
        uFlags: NIF_INFO,
        dwInfoFlags: NIIF_INFO,
        ..Default::default()
    };
    copy_wide(&mut nid.szInfoTitle, "Freefall");
    copy_wide(&mut nid.szInfo, text);
    // SAFETY: as above.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn remove_tray(main: HWND) {
    let nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: main,
        uID: TRAY_ID,
        ..Default::default()
    };
    // SAFETY: as above.
    unsafe {
        let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
    }
}

fn copy_wide(dst: &mut [u16], src: &str) {
    let wide: Vec<u16> = src.encode_utf16().take(dst.len() - 1).collect();
    dst[..wide.len()].copy_from_slice(&wide);
    dst[wide.len()] = 0;
}

fn show_main(main: HWND) {
    // SAFETY: our own window.
    unsafe {
        let _ = ShowWindow(main, SW_SHOW);
        let _ = ShowWindow(main, SW_RESTORE);
        let _ = SetForegroundWindow(main);
    }
}

fn tray_menu(main: HWND) {
    // SAFETY: a popup menu owned by our window, destroyed after use.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, MENU_OPEN, w!("Open Freefall"));
        let _ = AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("Quit Freefall"));
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let _ = SetForegroundWindow(main);
        let _ = TrackPopupMenu(menu, TPM_RIGHTBUTTON, p.x, p.y, Some(0), main, None);
        let _ = DestroyMenu(menu);
    }
}

fn quit(main: HWND) {
    remove_tray(main);
    // Outside with_app: destroying it runs settings_proc, which uses the app.
    if let Some(Some(s)) = with_app(|a| a.s.window) {
        // SAFETY: our own window.
        unsafe {
            let _ = DestroyWindow(s);
        }
    }
    with_app(|a| {
        if let Some(s) = &a.task_stop {
            s.store(true, Ordering::SeqCst);
        }
        // SAFETY: fonts we created.
        unsafe {
            let _ = DeleteObject(HGDIOBJ(a.font.0));
            let _ = DeleteObject(HGDIOBJ(a.bold.0));
        }
    });
    // SAFETY: our own window.
    unsafe {
        let _ = DestroyWindow(main);
    }
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_WAKE => {
            drain_inbox();
            LRESULT(0)
        }
        WM_CTLCOLORSTATIC => {
            // Labels, radio buttons and the read-only log on the window's own
            // colour, not grey bars.
            // SAFETY: the DC Windows passes for this paint.
            unsafe {
                let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
                windows::Win32::Graphics::Gdi::SetBkColor(
                    hdc,
                    windows::Win32::Foundation::COLORREF(windows::Win32::Graphics::Gdi::GetSysColor(COLOR_WINDOW)),
                );
                LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize)
            }
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xffff) as i32;
            match id {
                ID_START => start_task(None),
                ID_TALK => {
                    if with_app(|a| a.rec.is_some()).unwrap_or(false) {
                        end_talk(true);
                    } else {
                        begin_talk(false);
                    }
                }
                ID_STOP => {
                    with_app(|a| {
                        if let Some(s) = &a.task_stop {
                            s.store(true, Ordering::SeqCst);
                        }
                    });
                    say("Stopping...");
                }
                ID_REFRESH => refresh_apps(),
                ID_SETTINGS => open_settings(),
                _ if id as usize == MENU_OPEN => show_main(hwnd),
                _ if id as usize == MENU_QUIT => quit(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_HOTKEY if wparam.0 == HOTKEY_TALK as usize => {
            begin_talk(true);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TALK_TIMER => {
            talk_tick();
            LRESULT(0)
        }
        WM_TRAY => {
            match (lparam.0 & 0xffff) as u32 {
                WM_LBUTTONUP => show_main(hwnd),
                WM_RBUTTONUP => tray_menu(hwnd),
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // Closing the window keeps Freefall in the tray, like the Mac menu bar app.
            // SAFETY: our own window.
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            let first = with_app(|a| !std::mem::replace(&mut a.told_about_tray, true)).unwrap_or(false);
            if first {
                tray_balloon(
                    hwnd,
                    "Freefall is still running here. Right-click the icon and pick Quit Freefall to close it.",
                );
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: ends this thread's message loop.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

// ----------------------------------------------------------------- settings

const S_WIDTH: i32 = 460;
const S_HEIGHT: i32 = 420;
const ID_VENDOR: i32 = 208;
const ID_KEY_VENDOR: i32 = 209;
const ID_HINT: i32 = 210;

/// The vendors that take a key, in the order of the key picker.
fn key_providers() -> Vec<app::Provider> {
    app::PROVIDERS.iter().copied().filter(|p| p.key_env.is_some()).collect()
}

fn combo_add(h: HWND, text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    // SAFETY: our own combo box; the string outlives the call.
    unsafe {
        SendMessageW(h, CB_ADDSTRING, None, Some(LPARAM(wide.as_ptr() as isize)));
    }
}

fn combo_index(h: HWND) -> Option<usize> {
    // SAFETY: our own combo box.
    usize::try_from(unsafe { SendMessageW(h, CB_GETCURSEL, None, None).0 }).ok()
}

fn combo_select(h: HWND, i: usize) {
    // SAFETY: our own combo box.
    unsafe {
        SendMessageW(h, CB_SETCURSEL, Some(WPARAM(i)), None);
    }
}

fn open_settings() {
    if let Some(Some(existing)) = with_app(|a| a.s.window) {
        show_main(existing);
        return;
    }
    let Some((main, f, bold, settings)) = with_app(|a| (a.main, a.font, a.bold, a.settings.clone())) else {
        return;
    };
    // SAFETY: a top-level window owned by the main window.
    let win = unsafe {
        let module = GetModuleHandleW(None).ok();
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("FreefallSettings"),
            w!("Freefall Settings"),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            100,
            100,
            Some(main),
            None,
            module.map(Into::into),
            None,
        )
    };
    let Ok(win) = win else { return };
    let (m, inner) = (16, S_WIDTH - 32);
    label(win, "Model", [m, 12, inner, 20], bold);
    let vendor = control(
        win,
        w!("COMBOBOX"),
        "",
        WINDOW_STYLE(CBS_DROPDOWNLIST as u32) | WS_TABSTOP | WS_VSCROLL,
        WINDOW_EX_STYLE(0),
        [m, 34, 150, 240],
        ID_VENDOR,
        f,
    );
    let model = control(
        win,
        w!("EDIT"),
        &settings.model,
        WINDOW_STYLE(ES_AUTOHSCROLL as u32) | WS_TABSTOP,
        WS_EX_CLIENTEDGE,
        [m + 160, 34, inner - 160, 26],
        ID_MODEL,
        f,
    );
    let hint = control(
        win,
        w!("STATIC"),
        settings.provider().hint,
        WINDOW_STYLE(0),
        WINDOW_EX_STYLE(0),
        [m, 66, inner, 20],
        ID_HINT,
        f,
    );
    label(win, "API keys", [m, 100, inner, 20], bold);
    let key_vendor = control(
        win,
        w!("COMBOBOX"),
        "",
        WINDOW_STYLE(CBS_DROPDOWNLIST as u32) | WS_TABSTOP | WS_VSCROLL,
        WINDOW_EX_STYLE(0),
        [m, 122, 150, 240],
        ID_KEY_VENDOR,
        f,
    );
    let key = control(
        win,
        w!("EDIT"),
        "",
        WINDOW_STYLE(ES_PASSWORD as u32 | ES_AUTOHSCROLL as u32) | WS_TABSTOP,
        WS_EX_CLIENTEDGE,
        [m + 160, 122, inner - 160, 26],
        ID_KEY,
        f,
    );
    let key_state = control(
        win,
        w!("STATIC"),
        "",
        WINDOW_STYLE(0),
        WINDOW_EX_STYLE(0),
        [m, 156, inner, 60],
        ID_KEY_STATE,
        f,
    );
    button(win, "Save", [m, 224, 100, 28], ID_SAVE, bold, true);
    button(win, "Remove key", [m + 110, 224, 110, 28], ID_FORGET, f, false);
    button(win, "Restart brain", [m + 230, 224, 120, 28], ID_RESTART, f, false);
    let folder = repo(&settings).map_or("not found".into(), |p| p.display().to_string());
    label(
        win,
        &format!(
            "Voice uses OpenAI speech to text ({}), so it needs the OpenAI key. Keys are kept in Windows Credential Manager and given only to the brain: the model's key and the OpenAI key, nothing else.\n\nBrain folder: {folder}",
            app::STT_SPEC
        ),
        [m, 264, inner, 110],
        f,
    );
    button(win, "Close", [S_WIDTH - 16 - 90, 382, 90, 28], ID_CLOSE, f, false);
    for p in app::PROVIDERS {
        combo_add(vendor, p.name);
    }
    if let Some(i) = app::PROVIDERS.iter().position(|p| p.vendor == settings.vendor) {
        combo_select(vendor, i);
    }
    let keyed = key_providers();
    for p in &keyed {
        combo_add(key_vendor, p.name);
    }
    // Start on the chosen model's key, or the first one.
    combo_select(key_vendor, keyed.iter().position(|p| p.vendor == settings.vendor).unwrap_or(0));
    // SAFETY: size and show our own window.
    unsafe {
        let mut r = windows::Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: scale(win, S_WIDTH),
            bottom: scale(win, S_HEIGHT),
        };
        let _ = AdjustWindowRectEx(&mut r, WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU, false, WINDOW_EX_STYLE(0));
        let _ = SetWindowPos(win, None, 0, 0, r.right - r.left, r.bottom - r.top, SWP_NOMOVE | SWP_NOZORDER);
        let _ = ShowWindow(win, SW_SHOW);
    }
    with_app(|a| {
        a.s = SettingsControls {
            window: Some(win),
            vendor,
            model,
            hint,
            key_vendor,
            key,
            key_state,
        }
    });
    update_key_state();
}

/// Which keys are saved, and what the key box is for.
fn update_key_state() {
    let keyed = key_providers();
    let saved_names: Vec<&str> = keyed
        .iter()
        .filter(|p| p.key_env.is_some_and(saved))
        .map(|p| p.name)
        .collect();
    with_app(|a| {
        let which = combo_index(a.s.key_vendor).and_then(|i| keyed.get(i).copied());
        let mut text = match &saved_names[..] {
            [] => "No keys saved yet.".to_string(),
            names => format!("Saved: {}.", names.join(", ")),
        };
        if let Some(p) = which {
            let has = p.key_env.is_some_and(saved);
            text.push_str(&format!(
                "\n{} key: {}. Get one at {}.",
                p.name,
                if has { "saved (paste a new one to replace it)" } else { "not saved" },
                p.hint.split(" (").next().unwrap_or(p.hint)
            ));
        }
        set_text(a.s.key_state, &text);
    });
}

/// The vendor picker changed: suggest its default model and show its hint.
fn vendor_changed() {
    with_app(|a| {
        if let Some(p) = combo_index(a.s.vendor).and_then(|i| app::PROVIDERS.get(i)) {
            set_text(a.s.model, p.default_model);
            set_text(a.s.hint, p.hint);
            // Point the key picker at this vendor's key.
            if let Some(k) = key_providers().iter().position(|k| k.vendor == p.vendor) {
                combo_select(a.s.key_vendor, k);
            }
        }
    });
    update_key_state();
}

fn save_from_settings() {
    let Some((vendor, model, key_vendor, key)) = with_app(|a| {
        (
            combo_index(a.s.vendor).and_then(|i| app::PROVIDERS.get(i).copied()),
            get_text(a.s.model).trim().to_string(),
            combo_index(a.s.key_vendor).and_then(|i| key_providers().get(i).copied()),
            get_text(a.s.key),
        )
    }) else {
        return;
    };
    let key = key.trim().to_string();
    if !key.is_empty() {
        let Some(env) = key_vendor.and_then(|p| p.key_env) else { return };
        if !app::plausible_key(&key) {
            say("That doesn't look like an API key, so it was not saved.");
            return;
        }
        if let Err(e) = creds::write(&app::credential(env), &key) {
            say(&e);
            return;
        }
        say(&format!(
            "{} key saved in Credential Manager.",
            key_vendor.map_or("The", |p| p.name)
        ));
    }
    if let Some(p) = vendor {
        let model = if p.vendor == "fake" { p.default_model.to_string() } else { model };
        if !app::valid_model(&model) {
            say("That model name has spaces or odd characters, so the model was not changed.");
        } else {
            with_app(|a| {
                a.settings.vendor = p.vendor.into();
                a.settings.model = model;
            });
        }
    }
    with_app(|a| {
        save_settings(&a.settings);
        set_text(a.s.key, "");
    });
    update_key_state();
    start_brain();
}

fn forget_key() {
    let which = with_app(|a| combo_index(a.s.key_vendor).and_then(|i| key_providers().get(i).copied())).flatten();
    let Some(p) = which else { return };
    let Some(env) = p.key_env else { return };
    match creds::delete(&app::credential(env)) {
        Ok(()) => say(&format!("{} key removed.", p.name)),
        Err(e) => say(&e),
    }
    update_key_state();
    start_brain();
}

unsafe extern "system" fn settings_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_CTLCOLORSTATIC => {
            // SAFETY: the DC Windows passes for this paint.
            unsafe {
                let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
                windows::Win32::Graphics::Gdi::SetBkColor(
                    hdc,
                    windows::Win32::Foundation::COLORREF(windows::Win32::Graphics::Gdi::GetSysColor(COLOR_WINDOW)),
                );
                LRESULT(GetSysColorBrush(COLOR_WINDOW).0 as isize)
            }
        }
        WM_COMMAND => {
            let id = (wparam.0 & 0xffff) as i32;
            let code = ((wparam.0 >> 16) & 0xffff) as u32;
            match id {
                ID_SAVE => save_from_settings(),
                ID_FORGET => forget_key(),
                ID_RESTART => start_brain(),
                ID_VENDOR if code == CBN_SELCHANGE => vendor_changed(),
                ID_KEY_VENDOR if code == CBN_SELCHANGE => update_key_state(),
                ID_CLOSE => {
                    // SAFETY: our own window.
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            with_app(|a| a.s = SettingsControls::default());
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
