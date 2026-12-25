//! The floating readout: a borderless layered window that can be dragged
//! anywhere. It sticks to nearby screen edges, comes back when its monitor is
//! gone, and steps aside for full-screen programs.

use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{
    GetMonitorInfoW, HMONITOR, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
    MonitorFromWindow,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_EXSTYLE, GWL_STYLE, GetForegroundWindow,
    GetShellWindow, GetWindowLongPtrW, GetWindowRect, HTCAPTION, HTCLIENT, HWND_NOTOPMOST, HWND_TOPMOST,
    MA_NOACTIVATE, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, WM_DPICHANGED, WM_EXITSIZEMOVE, WM_LBUTTONDBLCLK,
    WM_MOUSEACTIVATE, WM_NCHITTEST, WM_NCLBUTTONDBLCLK, WM_NCRBUTTONUP, WM_RBUTTONUP, WS_CAPTION, WS_EX_LAYERED,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::config::Settings;
use crate::draw::{Background, Cell, FontSpec, Grid, Painter, luma};
use crate::win::{self, hinstance, px, wide};

const CLASS: &str = "GatiMeter.Floating";

/// Read by WM_NCHITTEST, which may arrive while the app state is in use.
static LOCKED: AtomicBool = AtomicBool::new(false);

pub fn register() {
    win::register_class(CLASS, Some(proc), CS_DBLCLKS, null_mut());
}

pub struct Float {
    pub hwnd: HWND,
    painter: Painter,
    size: (i32, i32),
    hidden: bool,
}

fn monitor_info(m: HMONITOR) -> MONITORINFO {
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(m, &mut mi) };
    mi
}

/// Keeps `size` at `pos` inside `area`; an edge closer than `snap` pulls it in.
fn fit(pos: (i32, i32), size: (i32, i32), area: &RECT, snap: i32) -> (i32, i32) {
    let axis = |p: i32, len: i32, lo: i32, hi: i32| {
        let last = (hi - len).max(lo);
        if p - lo < snap {
            lo
        } else if last - p < snap {
            last
        } else {
            p
        }
    };
    (axis(pos.0, size.0, area.left, area.right), axis(pos.1, size.1, area.top, area.bottom))
}

/// A window that fills its monitor without a title bar is a full-screen
/// program; a maximised window has a title bar.
fn covers(win: &RECT, monitor: &RECT, style: u32) -> bool {
    style & WS_CAPTION != WS_CAPTION
        && win.left <= monitor.left
        && win.top <= monitor.top
        && win.right >= monitor.right
        && win.bottom >= monitor.bottom
}

impl Float {
    pub fn create(s: &Settings) -> Option<Float> {
        let ex = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let (class, title) = (wide(CLASS), wide("GatiMeter"));
        let hwnd = unsafe {
            CreateWindowExW(
                ex,
                class.as_ptr(),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                1,
                1,
                null_mut(),
                null_mut(),
                hinstance(),
                null(),
            )
        };
        if hwnd.is_null() {
            return None;
        }
        let mut f = Float { hwnd, painter: Painter::default(), size: (0, 0), hidden: true };
        f.apply_style(s);
        Some(f)
    }

    /// Topmost, click-through and lock follow the settings.
    pub fn apply_style(&mut self, s: &Settings) {
        LOCKED.store(s.float_locked, Ordering::Relaxed);
        let mut ex = WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        if s.float_topmost {
            ex |= WS_EX_TOPMOST;
        }
        if s.float_clickthrough {
            ex |= WS_EX_TRANSPARENT;
        }
        let after = if s.float_topmost { HWND_TOPMOST } else { HWND_NOTOPMOST };
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, ex as isize);
            SetWindowPos(self.hwnd, after, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    pub fn update(&mut self, cells: &[Cell], s: &Settings) {
        let dpi = win::dpi_of(self.hwnd);
        let p = |v| px(v, dpi);
        let spec = FontSpec { face: s.font_face.clone(), size10: s.font_size10, bold: s.font_bold, dpi };
        let grid = Grid {
            rows: usize::MAX,
            pad_x: p(8),
            pad_y: p(5),
            col_gap: 0,
            label_gap: p(10),
            min_w: 0,
            min_h: 0,
        };
        let (bg, auto_text) = if s.float_transparent {
            (Background { color: 0, alpha: 1, radius: 0 }, 0x00FF_FFFF)
        } else {
            let text = if luma(s.float_bg) > 150 { 0 } else { 0x00FF_FFFF };
            (Background { color: s.float_bg, alpha: 255, radius: p(6) }, text)
        };
        let opacity = (u32::from(s.float_opacity) * 255 / 100) as u8;
        let text = s.text_color.unwrap_or(auto_text);
        let scene = self.painter.layout(&spec, cells, &grid, text, bg, opacity);
        let first = self.size == (0, 0);
        self.size = (scene.w, scene.h);
        self.painter.show(self.hwnd, scene);
        if first {
            self.restore(s);
        }
    }

    /// Puts the window where the user left it, or near the bottom right corner
    /// of the main screen. A place no monitor shows any more is moved into view
    /// without forgetting it, so the window returns with the monitor.
    pub fn restore(&self, s: &Settings) {
        let (pos, how) = match s.float_pos {
            Some(p) => (p, MONITOR_DEFAULTTONEAREST),
            None => ((i32::MAX / 2, i32::MAX / 2), MONITOR_DEFAULTTOPRIMARY),
        };
        let area = monitor_info(unsafe { MonitorFromPoint(POINT { x: pos.0, y: pos.1 }, how) }).rcWork;
        let (x, y) = fit(pos, self.size, &area, 0);
        // Inside the area on every side, unlike `fit`, which only stops at edges.
        let x = x.clamp(area.left, (area.right - self.size.0).max(area.left));
        let y = y.clamp(area.top, (area.bottom - self.size.1).max(area.top));
        self.move_to(x, y);
    }

    fn move_to(&self, x: i32, y: i32) {
        unsafe { SetWindowPos(self.hwnd, null_mut(), x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE) };
    }

    /// After a drag: snaps to a near edge and returns the new place.
    pub fn dropped(&self) -> (i32, i32) {
        let mut r = RECT::default();
        unsafe { GetWindowRect(self.hwnd, &mut r) };
        let area = monitor_info(unsafe { MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST) }).rcWork;
        let (x, y) = fit((r.left, r.top), self.size, &area, px(12, win::dpi_of(self.hwnd)));
        self.move_to(x, y);
        (x, y)
    }

    /// Shows the window, or hides it behind a full-screen program.
    pub fn sync_visibility(&mut self, s: &Settings) {
        let hide = s.float_hide_fullscreen && s.float_topmost && self.behind_fullscreen();
        if hide != self.hidden {
            self.hidden = hide;
            unsafe { ShowWindow(self.hwnd, if hide { SW_HIDE } else { SW_SHOWNOACTIVATE }) };
        }
    }

    fn behind_fullscreen(&self) -> bool {
        unsafe {
            let front = GetForegroundWindow();
            // The desktop fills the screen too.
            if front.is_null() || front == GetShellWindow() || win::class_name(front) == "WorkerW" {
                return false;
            }
            let mine = MonitorFromWindow(self.hwnd, MONITOR_DEFAULTTONEAREST);
            let mut r = RECT::default();
            GetWindowRect(front, &mut r);
            mine == MonitorFromWindow(front, MONITOR_DEFAULTTONEAREST)
                && covers(&r, &monitor_info(mine).rcMonitor, GetWindowLongPtrW(front, GWL_STYLE) as u32)
        }
    }
}

impl Drop for Float {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.hwnd) };
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        // Dragging anywhere moves the window, unless it is locked.
        WM_NCHITTEST => (if LOCKED.load(Ordering::Relaxed) { HTCLIENT } else { HTCAPTION }) as LRESULT,
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_NCRBUTTONUP | WM_RBUTTONUP => {
            crate::menu::show_at_cursor();
            0
        }
        WM_NCLBUTTONDBLCLK | WM_LBUTTONDBLCLK => {
            win::open_task_manager();
            0
        }
        WM_EXITSIZEMOVE => {
            crate::app::with_app(|a| a.float_dropped());
            0
        }
        WM_DPICHANGED => {
            crate::app::with_app(|a| a.render());
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: RECT = RECT { left: 0, top: 0, right: 1600, bottom: 852 };

    #[test]
    fn edges() {
        let size = (120, 80);
        assert_eq!(fit((700, 300), size, &AREA, 12), (700, 300));
        assert_eq!(fit((8, 765), size, &AREA, 12), (0, 772)); // near left and bottom
        assert_eq!(fit((-50, -9), size, &AREA, 12), (0, 0)); // dragged half out
        assert_eq!(fit((1590, 300), size, &AREA, 12), (1480, 300));
        assert_eq!(fit((5, 5), (5000, 80), &AREA, 12).0, 0); // wider than the screen
    }

    #[test]
    fn full_screen() {
        let mon = RECT { left: 0, top: 0, right: 1600, bottom: 900 };
        assert!(covers(&mon, &mon, WS_POPUP));
        // Maximised over an auto-hidden taskbar: covers the screen, has a title bar.
        let max = RECT { left: -8, top: -8, right: 1608, bottom: 908 };
        assert!(!covers(&max, &mon, WS_CAPTION));
        assert!(!covers(&AREA, &mon, WS_POPUP));
    }
}
