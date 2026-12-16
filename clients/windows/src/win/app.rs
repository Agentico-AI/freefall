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
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
    Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{HSTRING, PCWSTR, w};

use crate::app::{self, ANTHROPIC_CREDENTIAL, Model, Settings};
use crate::win::brain::{self, Brain};
use crate::win::creds;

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
    log: HWND,
    brain: HWND,
}

#[derive(Default)]
struct SettingsControls {
    window: Option<HWND>,
    model: HWND,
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

fn have_key() -> bool {
    matches!(creds::read(ANTHROPIC_CREDENTIAL), Ok(Some(_)))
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
    label(main, "Esc twice stops everything.", [m + 244, 252, inner - 244, 20], f);
    let log = control(
        main,
        w!("EDIT"),
        "",
        WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY) as u32) | WS_VSCROLL,
        WS_EX_CLIENTEDGE,
        [m, 288, inner, 200],
        ID_LOG,
        f,
    );
    let brain_label = control(
        main,
        w!("STATIC"),
        "Brain: starting...",
        WINDOW_STYLE(0),
        WINDOW_EX_STYLE(0),
        [m, 500, inner - 110, 40],
        ID_BRAIN,
        f,
    );
    button(main, "Settings", [WIDTH - 16 - 100, 500, 100, 28], ID_SETTINGS, f, false);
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
    with_app(|a| {
        let key = have_key();
        let running = a.brain.as_mut().map(|b| b.running());
        let text = match (&a.brain, a.brain_starting, running) {
            (_, true, _) => "Brain: starting...".to_string(),
            (Some(b), false, Some(true)) => {
                let mut t = format!("Brain: running, {}", b.model.label());
                if a.settings.model.needs_key() && !key {
                    t.push_str(". Add your Anthropic key in Settings to use Claude.");
                }
                t
            }
            (Some(_), false, _) => "Brain: stopped. Open Settings and press Restart brain.".into(),
            (None, false, _) => "Brain: not running. Open Settings and press Restart brain.".into(),
        };
        set_text(a.c.brain, &text);
    });
}

/// Start (or restart) the brain on a worker thread with the saved model and key.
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
        let key = creds::read(ANTHROPIC_CREDENTIAL).ok().flatten();
        let model = settings.model.effective(key.is_some());
        match Brain::start(&repo, model, key.as_deref()) {
            Ok(b) => post(UiMsg::BrainUp(Box::new(b))),
            Err(e) => post(UiMsg::BrainFailed(e)),
        }
    });
}

fn start_task() {
    let Some(ready) = with_app(|a| {
        if a.task_stop.is_some() {
            return Err("A task is already running.".to_string());
        }
        let brain_ok = a.brain.as_mut().is_some_and(|b| b.running());
        if !brain_ok {
            return Err("The brain is not running yet.".to_string());
        }
        let model = a.brain.as_ref().map_or(Model::Demo, |b| b.model);
        a.settings.app = get_text(a.c.app).trim().trim_end_matches(".exe").to_string();
        a.settings.live = checked(a.c.live);
        save_settings(&a.settings);
        let text = get_text(a.c.task);
        let args = app::task_args(&a.settings, &text, model)?;
        let parsed = freefall_client_core::runner::parse_args(&args)?;
        let stop: crate::StopFlag = Arc::new(AtomicBool::new(false));
        a.task_stop = Some(stop.clone());
        for h in [a.c.start, a.c.task, a.c.app, a.c.dry, a.c.live] {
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
        "{} in {}. Esc twice stops it.",
        if live { "Starting live" } else { "Starting a dry run" },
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

fn task_ended(result: Result<(), String>) {
    with_app(|a| {
        a.task_stop = None;
        for h in [a.c.start, a.c.task, a.c.app, a.c.dry, a.c.live] {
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
                let label = b.model.label();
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
                ID_START => start_task(),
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

const S_WIDTH: i32 = 440;
const S_HEIGHT: i32 = 300;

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
    let model = control(
        win,
        w!("COMBOBOX"),
        "",
        WINDOW_STYLE(CBS_DROPDOWNLIST as u32) | WS_TABSTOP | WS_VSCROLL,
        WINDOW_EX_STYLE(0),
        [m, 34, inner, 200],
        ID_MODEL,
        f,
    );
    label(win, "Anthropic API key", [m, 72, inner, 20], bold);
    let key = control(
        win,
        w!("EDIT"),
        "",
        WINDOW_STYLE(ES_PASSWORD as u32 | ES_AUTOHSCROLL as u32) | WS_TABSTOP,
        WS_EX_CLIENTEDGE,
        [m, 94, inner, 26],
        ID_KEY,
        f,
    );
    let key_state = control(
        win,
        w!("STATIC"),
        "",
        WINDOW_STYLE(0),
        WINDOW_EX_STYLE(0),
        [m, 126, inner, 40],
        ID_KEY_STATE,
        f,
    );
    button(win, "Save", [m, 172, 100, 28], ID_SAVE, bold, true);
    button(win, "Remove key", [m + 110, 172, 110, 28], ID_FORGET, f, false);
    button(win, "Restart brain", [m + 230, 172, 120, 28], ID_RESTART, f, false);
    let folder = repo(&settings).map_or("not found".into(), |p| p.display().to_string());
    label(
        win,
        &format!("The key is kept in Windows Credential Manager and given only to the brain. Brain folder: {folder}"),
        [m, 212, inner, 48],
        f,
    );
    button(win, "Close", [S_WIDTH - 16 - 90, 262, 90, 28], ID_CLOSE, f, false);
    // SAFETY: fill and size our own controls and window.
    unsafe {
        for (i, mdl) in Model::ALL.iter().enumerate() {
            let wide: Vec<u16> = mdl.label().encode_utf16().chain(Some(0)).collect();
            SendMessageW(model, CB_ADDSTRING, None, Some(LPARAM(wide.as_ptr() as isize)));
            if *mdl == settings.model {
                SendMessageW(model, CB_SETCURSEL, Some(WPARAM(i)), None);
            }
        }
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
            model,
            key,
            key_state,
        }
    });
    update_key_state();
}

fn update_key_state() {
    let saved = have_key();
    with_app(|a| {
        set_text(
            a.s.key_state,
            if saved {
                "A key is saved. Paste a new one to replace it."
            } else {
                "No key saved. Paste your key from console.anthropic.com, then press Save."
            },
        )
    });
}

fn save_from_settings() {
    let Some((model_idx, key)) = with_app(|a| {
        // SAFETY: our own combo box.
        let idx = unsafe { SendMessageW(a.s.model, CB_GETCURSEL, None, None).0 };
        (idx, get_text(a.s.key))
    }) else {
        return;
    };
    let key = key.trim().to_string();
    if !key.is_empty() {
        if !app::plausible_key(&key) {
            say("That doesn't look like an API key, so it was not saved.");
            return;
        }
        if let Err(e) = creds::write(ANTHROPIC_CREDENTIAL, &key) {
            say(&e);
            return;
        }
        say("Key saved in Credential Manager.");
    }
    with_app(|a| {
        if let Some(m) = usize::try_from(model_idx).ok().and_then(|i| Model::ALL.get(i)) {
            a.settings.model = *m;
        }
        save_settings(&a.settings);
        set_text(a.s.key, "");
    });
    update_key_state();
    start_brain();
}

unsafe extern "system" fn settings_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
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
            match (wparam.0 & 0xffff) as i32 {
                ID_SAVE => save_from_settings(),
                ID_FORGET => {
                    match creds::delete(ANTHROPIC_CREDENTIAL) {
                        Ok(()) => say("Key removed. Freefall uses the Demo model until you add one."),
                        Err(e) => say(&e),
                    }
                    update_key_state();
                    start_brain();
                }
                ID_RESTART => start_brain(),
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
