//! The readout inside the Windows taskbar: a layered child window of
//! `Shell_TrayWnd`, next to the notification area or at the left end.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::MapWindowPoints;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, FindWindowExW, FindWindowW, GW_CHILD,
    GetClientRect, GetWindow, GetWindowRect, HWND_TOP, IsWindow, MA_NOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, SetWindowPos, WM_LBUTTONDBLCLK, WM_MOUSEACTIVATE, WM_RBUTTONUP, WS_CHILD,
    WS_CLIPSIBLINGS, WS_EX_LAYERED,
};

use crate::config::Settings;
use crate::draw::{Background, Cell, FontSpec, Grid, Painter};
use crate::win::{self, hinstance, px, wide};

const CLASS: &str = "GatiMeter.Taskbar";

pub fn register() {
    win::register_class(CLASS, Some(proc), CS_DBLCLKS, null_mut());
}

/// Positions along the taskbar (x on a horizontal one, y on a vertical one).
#[derive(Clone, Copy, Debug)]
struct Space {
    /// Length of the taskbar.
    len: i32,
    /// Where the Start button begins, if Windows tells.
    start: Option<i32>,
    /// Where the notification area begins.
    tray: Option<i32>,
}

/// Where a readout of length `want` goes. The left end is only free while the
/// Start button stands in the middle; on a left-aligned taskbar the readout
/// would cover it, so it goes next to the tray instead.
fn position(s: Space, want: i32, margin: i32, left: bool) -> i32 {
    if left && s.start.is_none_or(|x| x >= want + 2 * margin) {
        margin
    } else {
        (s.tray.unwrap_or(s.len) - want - margin).max(0)
    }
}

pub struct Bar {
    pub hwnd: HWND,
    taskbar: HWND,
    painter: Painter,
    /// Size of the last picture.
    size: (i32, i32),
    /// Rows per column in the last layout (`usize::MAX` on a vertical taskbar).
    pub rows: usize,
    placed: Option<(i32, i32, i32, i32)>,
}

impl Bar {
    pub fn create() -> Option<Bar> {
        unsafe {
            let taskbar = FindWindowW(wide("Shell_TrayWnd").as_ptr(), null());
            if taskbar.is_null() {
                return None;
            }
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED,
                wide(CLASS).as_ptr(),
                wide("GatiMeter").as_ptr(),
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                taskbar,
                null_mut(),
                hinstance(),
                null(),
            );
            (!hwnd.is_null()).then(|| Bar {
                hwnd,
                taskbar,
                painter: Painter::default(),
                size: (0, 0),
                rows: 2,
                placed: None,
            })
        }
    }

    /// False once Explorer has restarted.
    pub fn alive(&self) -> bool {
        unsafe { IsWindow(self.hwnd) != 0 && IsWindow(self.taskbar) != 0 }
    }

    fn client(&self) -> (i32, i32) {
        let mut r = RECT::default();
        unsafe { GetClientRect(self.taskbar, &mut r) };
        (r.right, r.bottom)
    }

    /// A child of the taskbar, in the taskbar's own coordinates.
    fn child(&self, class: &str) -> Option<RECT> {
        unsafe {
            let h = FindWindowExW(self.taskbar, null_mut(), wide(class).as_ptr(), null());
            let mut r = RECT::default();
            if h.is_null() || GetWindowRect(h, &mut r) == 0 || r.right <= r.left || r.bottom <= r.top {
                return None;
            }
            MapWindowPoints(null_mut(), self.taskbar, (&raw mut r).cast::<POINT>(), 2);
            Some(r)
        }
    }

    pub fn update(&mut self, cells: &[Cell], s: &Settings, light: bool) {
        if !self.alive() {
            return;
        }
        let dpi = win::dpi_of(self.taskbar);
        let spec = FontSpec { face: s.font_face.clone(), size10: s.font_size10, bold: s.font_bold, dpi };
        let (w, h) = self.client();
        let p = |v| px(v, dpi);
        let grid = if w >= h {
            let two = h >= 2 * self.painter.line_height(&spec) + p(4);
            self.rows = if two { 2 } else { 1 };
            Grid { rows: self.rows, pad_x: p(4), pad_y: 0, col_gap: p(10), label_gap: p(4), min_w: 0, min_h: h }
        } else {
            self.rows = usize::MAX;
            Grid { rows: usize::MAX, pad_x: p(2), pad_y: p(4), col_gap: 0, label_gap: p(4), min_w: w, min_h: 0 }
        };
        let text = s.text_color.unwrap_or(if light { 0 } else { 0x00FF_FFFF });
        // Alpha 1 keeps the mouse on this window between the letters.
        let bg = Background { color: 0, alpha: 1, radius: 0 };
        let scene = self.painter.layout(&spec, cells, &grid, text, bg, 255);
        self.size = (scene.w, scene.h);
        self.place(s);
        self.painter.show(self.hwnd, scene);
    }

    /// Moves the window to its spot and keeps it above the taskbar's own content.
    pub fn place(&mut self, s: &Settings) {
        let (w, h) = self.size;
        if w == 0 || !self.alive() {
            return;
        }
        let (tw, th) = self.client();
        let margin = px(2, win::dpi_of(self.taskbar));
        let (start, tray) = (self.child("Start"), self.child("TrayNotifyWnd"));
        let (x, y) = if tw >= th {
            let sp = Space { len: tw, start: start.map(|r| r.left), tray: tray.map(|r| r.left) };
            (position(sp, w, margin, s.taskbar_left), 0)
        } else {
            let sp = Space { len: th, start: start.map(|r| r.top), tray: tray.map(|r| r.top) };
            (0, position(sp, h, margin, s.taskbar_left))
        };
        unsafe {
            if self.placed != Some((x, y, w, h)) {
                self.placed = Some((x, y, w, h));
                SetWindowPos(self.hwnd, HWND_TOP, x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            } else if GetWindow(self.taskbar, GW_CHILD) != self.hwnd {
                // Explorer reordered its children; come back on top.
                let keep = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW;
                SetWindowPos(self.hwnd, HWND_TOP, 0, 0, 0, 0, keep);
            }
        }
    }
}

impl Drop for Bar {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.hwnd) };
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => MA_NOACTIVATE as LRESULT,
        WM_RBUTTONUP => {
            crate::menu::show_at_cursor();
            0
        }
        WM_LBUTTONDBLCLK => {
            win::open_task_manager();
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn where_the_readout_goes() {
        // Measured on a Windows 11 taskbar, 1600 wide, icons in the middle.
        let centred = Space { len: 1600, start: Some(601), tray: Some(1374) };
        assert_eq!(position(centred, 294, 2, false), 1078);
        assert_eq!(position(centred, 294, 2, true), 2);
        // Left-aligned: 0.1.10 covered the Start button here.
        let left = Space { start: Some(0), ..centred };
        assert_eq!(position(left, 294, 2, true), 1078);
        // Centred, but too many items for the free space on the left.
        assert_eq!(position(centred, 600, 2, true), 772);
        assert_eq!(position(Space { len: 1600, start: None, tray: None }, 300, 2, false), 1298);
        assert_eq!(position(Space { len: 100, start: None, tray: None }, 300, 2, false), 0);
    }
}
