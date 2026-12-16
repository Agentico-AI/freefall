//! The on-screen overlay: a highlight ring around the next target and a
//! status banner (dry run or live, what is next, Esc twice to stop).
//!
//! Two popup windows on a thread of their own: topmost, never activated,
//! click-through (WS_EX_TRANSPARENT | WS_EX_LAYERED), not in the taskbar, and
//! left out of screen capture (WDA_EXCLUDEFROMCAPTURE), so the brain never
//! sees them. The ring's region is the ring and its label only
//! ([`crate::overlay`]). Every layout decision is made in `crate::overlay`.

use std::cell::RefCell;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use freefall_client_core::overlay::{OverlayEvent, OverlaySink};
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CombineRgn, CreateRectRgn, CreateSolidBrush, DEFAULT_GUI_FONT, DT_CENTER, DT_END_ELLIPSIS,
    DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW, EndPaint, FillRect, GetMonitorInfoW, GetStockObject,
    InvalidateRect, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, PAINTSTRUCT, RGN_DIFF, RGN_OR,
    SelectObject, SetBkMode, SetTextColor, SetWindowRgn, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_TOPMOST, LWA_ALPHA, MSG,
    PostThreadMessageW, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SetLayeredWindowAttributes,
    SetWindowDisplayAffinity, SetWindowPos, ShowWindow, WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_PAINT, WM_QUIT,
    WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::w;

use crate::hooks::{self, Pumped};
use crate::overlay::{self as decide, BANNER_BG, Rect, View};

const WAKE: u32 = WM_APP + 7;

/// What WM_PAINT draws, per window. Lives on the overlay thread only.
#[derive(Default)]
struct Paint {
    ring: isize,
    banner: isize,
    ring_label: Vec<u16>,
    ring_colour: u32,
    label_box: [i32; 4],
    banner_text: Vec<u16>,
    banner_colour: u32,
}

thread_local! {
    static PAINT: RefCell<Paint> = RefCell::new(Paint::default());
}

pub struct Overlay {
    tx: Sender<OverlayEvent>,
    thread: u32,
}

impl Overlay {
    /// Start the overlay. `live`: the session can post input; `app`: the
    /// Private-mode app, named on the banner.
    pub fn start(live: bool, app: Option<String>) -> Result<Overlay, String> {
        let (tx, rx) = channel::<OverlayEvent>();
        let (ready_tx, ready_rx) = channel::<Result<u32, String>>();
        std::thread::Builder::new()
            .name("freefall-overlay".into())
            .spawn(move || {
                // SAFETY: the windows are created, used and destroyed on this thread.
                let r = unsafe { run(rx, &ready_tx, live, app.as_deref()) };
                if let Err(e) = r {
                    let _ = ready_tx.send(Err(e));
                }
            })
            .map_err(|e| format!("overlay: {e}"))?;
        let thread = ready_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "overlay: thread did not start")??;
        let o = Overlay { tx, thread };
        o.send(OverlayEvent::Clear);
        Ok(o)
    }

    pub fn send(&self, e: OverlayEvent) {
        if self.tx.send(e).is_ok() {
            // SAFETY: wakes the overlay thread's message loop.
            unsafe {
                let _ = PostThreadMessageW(self.thread, WAKE, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// A sink for the session.
    pub fn sink(&self) -> OverlaySink {
        let tx = self.tx.clone();
        let thread = self.thread;
        Box::new(move |e| {
            if tx.send(e).is_ok() {
                // SAFETY: as in `send`.
                unsafe {
                    let _ = PostThreadMessageW(thread, WAKE, WPARAM(0), LPARAM(0));
                }
            }
        })
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        // SAFETY: ends the overlay thread's loop; it destroys its windows.
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

unsafe fn primary_work() -> Rect {
    // SAFETY: plain monitor queries.
    unsafe {
        let m = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(m, &mut mi).as_bool() {
            let r = mi.rcWork;
            [r.left, r.top, r.right, r.bottom]
        } else {
            [0, 0, 1920, 1080]
        }
    }
}

unsafe fn popup(module: HINSTANCE) -> Result<HWND, String> {
    // SAFETY: the class was registered by `run` on this thread.
    unsafe {
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT | WS_EX_LAYERED,
            w!("FreefallOverlay"),
            w!("Freefall"),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(module),
            None,
        )
        .map_err(|e| format!("overlay: CreateWindowExW: {e}"))?;
        SetLayeredWindowAttributes(hwnd, COLORREF(0), 235, LWA_ALPHA).map_err(|e| format!("overlay: alpha: {e}"))?;
        // Not fatal on old Windows: the overlay then shows in full-screen frames.
        let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
        Ok(hwnd)
    }
}

unsafe fn run(rx: Receiver<OverlayEvent>, ready: &Sender<Result<u32, String>>, live: bool, app: Option<&str>) -> Result<(), String> {
    // SAFETY: everything below runs on the overlay thread that owns the windows.
    unsafe {
        let module = GetModuleHandleW(None).map(|m| HINSTANCE(m.0)).map_err(|e| format!("overlay: {e}"))?;
        let class = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: module,
            lpszClassName: w!("FreefallOverlay"),
            ..Default::default()
        };
        // 0 also when already registered by an earlier overlay: fine.
        crate::trace("overlay: register class");
        RegisterClassW(&class);
        crate::trace("overlay: create ring");
        let ring = popup(module)?;
        crate::trace("overlay: create banner");
        let banner = popup(module)?;
        crate::trace("overlay: windows created");
        PAINT.with(|p| {
            let mut p = p.borrow_mut();
            p.ring = ring.0 as isize;
            p.banner = banner.0 as isize;
        });
        let _ = ready.send(Ok(GetCurrentThreadId()));
        let mut msg = MSG::default();
        loop {
            match hooks::pumped(GetMessageW(&mut msg, None, 0, 0).0) {
                Pumped::Message if msg.hwnd.is_invalid() && msg.message == WAKE => {
                    while let Ok(e) = rx.try_recv() {
                        let work = primary_work();
                        let v = decide::view(&e, live, app, work);
                        // Labels are content-free (no typed text), so they may be traced.
                        crate::trace(&format!(
                            "overlay: apply: banner {:?}, ring {}",
                            v.banner,
                            v.ring.as_ref().map(|(l, label, _)| format!("{label:?} at {:?}", l.window)).unwrap_or("none".into())
                        ));
                        apply(ring, banner, &v, work);
                    }
                }
                Pumped::Message => {
                    DispatchMessageW(&msg);
                }
                Pumped::Quit | Pumped::Failed => break,
            }
        }
        let _ = DestroyWindow(ring);
        let _ = DestroyWindow(banner);
        Ok(())
    }
}

unsafe fn apply(ring: HWND, banner: HWND, v: &View, work: Rect) {
    // SAFETY: both windows belong to this thread.
    unsafe {
        let b = decide::banner_rect(work, v.banner.chars().count());
        PAINT.with(|p| {
            let mut p = p.borrow_mut();
            p.banner_text = wide(&v.banner);
            p.banner_colour = v.banner_colour;
        });
        let _ = SetWindowPos(banner, Some(HWND_TOPMOST), b[0], b[1], b[2] - b[0], b[3] - b[1], SWP_NOACTIVATE);
        let _ = ShowWindow(banner, SW_SHOWNOACTIVATE);
        let _ = InvalidateRect(Some(banner), None, true);

        let Some((layout, label, colour)) = &v.ring else {
            let _ = ShowWindow(ring, SW_HIDE);
            return;
        };
        let w = &layout.window;
        let (o, i, l) = (layout.outer, layout.inner, layout.label);
        let region = CreateRectRgn(o[0], o[1], o[2], o[3]);
        let hole = CreateRectRgn(i[0], i[1], i[2], i[3]);
        let tag = CreateRectRgn(l[0], l[1], l[2], l[3]);
        CombineRgn(Some(region), Some(region), Some(hole), RGN_DIFF);
        CombineRgn(Some(region), Some(region), Some(tag), RGN_OR);
        let _ = DeleteObject(hole.into());
        let _ = DeleteObject(tag.into());
        PAINT.with(|p| {
            let mut p = p.borrow_mut();
            p.ring_label = wide(label);
            p.ring_colour = *colour;
            p.label_box = l;
        });
        let _ = SetWindowPos(ring, Some(HWND_TOPMOST), w[0], w[1], w[2] - w[0], w[3] - w[1], SWP_NOACTIVATE);
        // The window owns the region from here on.
        SetWindowRgn(ring, Some(region), true);
        let _ = ShowWindow(ring, SW_SHOWNOACTIVATE);
        let _ = InvalidateRect(Some(ring), None, true);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg != WM_PAINT {
        // SAFETY: default handling for everything else.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    crate::trace("overlay: paint");
    PAINT.with(|p| {
        let mut p = p.borrow_mut();
        // SAFETY: a WM_PAINT on this thread's own window.
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            let font = SelectObject(hdc, GetStockObject(DEFAULT_GUI_FONT));
            SetBkMode(hdc, TRANSPARENT);
            let whole = ps.rcPaint;
            let is_ring = hwnd.0 as isize == p.ring;
            crate::trace(if is_ring { "overlay: paint ring" } else { "overlay: paint banner" });
            // A paint can come before the first event (the loop starts as soon
            // as the windows exist): draw nothing until there is something to
            // say, and never hand DrawTextW an empty slice (its pointer is
            // dangling, and DrawTextW may read it).
            let ready = if is_ring { !p.ring_label.is_empty() } else { !p.banner_text.is_empty() };
            if !ready {
                SelectObject(hdc, font);
                let _ = EndPaint(hwnd, &ps);
                crate::trace("overlay: paint skipped (nothing to show yet)");
                return;
            }
            if is_ring {
                let brush = CreateSolidBrush(COLORREF(p.ring_colour));
                FillRect(hdc, &whole, brush);
                let _ = DeleteObject(brush.into());
                let [l, t, r, b] = p.label_box;
                let mut rect = RECT { left: l, top: t, right: r, bottom: b };
                let dark = CreateSolidBrush(COLORREF(BANNER_BG));
                FillRect(hdc, &rect, dark);
                let _ = DeleteObject(dark.into());
                SetTextColor(hdc, COLORREF(p.ring_colour));
                crate::trace("overlay: ring text");
                let mut text = p.ring_label.clone();
                DrawTextW(hdc, &mut text, &mut rect, DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_END_ELLIPSIS);
            } else if hwnd.0 as isize == p.banner {
                let dark = CreateSolidBrush(COLORREF(BANNER_BG));
                let mut rect = RECT::default();
                let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rect);
                FillRect(hdc, &rect, dark);
                let _ = DeleteObject(dark.into());
                // A coloured strip on the left says dry run, live or stopped.
                let strip = RECT { right: rect.left + 6, ..rect };
                let colour = CreateSolidBrush(COLORREF(p.banner_colour));
                FillRect(hdc, &strip, colour);
                let _ = DeleteObject(colour.into());
                SetTextColor(hdc, COLORREF(0x00F0_F0F0));
                rect.left += 12;
                crate::trace("overlay: banner text");
                let mut text = p.banner_text.clone();
                DrawTextW(hdc, &mut text, &mut rect, DT_SINGLELINE | DT_VCENTER | DT_CENTER | DT_END_ELLIPSIS);
            }
            SelectObject(hdc, font);
            let _ = EndPaint(hwnd, &ps);
            crate::trace("overlay: paint done");
        }
        let _ = &mut p;
    });
    LRESULT(0)
}
