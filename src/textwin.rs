//! A read-only text window for the traffic history and the SSD write report.
//! Columns are separated by tabs. F5 reads the figures again, Esc closes.

use std::cell::Cell;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{DeleteObject, HFONT};
use windows_sys::Win32::UI::Controls::{EM_SETMARGINS, EM_SETSEL, EM_SETTABSTOPS};
use windows_sys::Win32::UI::HiDpi::GetDpiForSystem;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{SetFocus, VK_ESCAPE, VK_F5};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, ES_AUTOVSCROLL, ES_MULTILINE, ES_READONLY,
    GetClientRect, IsChild, MSG, MoveWindow, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER, SendMessageW,
    SetForegroundWindow, SetWindowPos, SetWindowTextW, ShowWindow, WM_CREATE, WM_CTLCOLOREDIT, WM_CTLCOLORSTATIC,
    WM_DESTROY, WM_DPICHANGED, WM_KEYDOWN, WM_SETFONT, WM_SETFOCUS, WM_SIZE, WS_CHILD, WS_OVERLAPPEDWINDOW,
    WS_VISIBLE, WS_VSCROLL,
};

use crate::theme;
use crate::win::{self, hinstance, px, wide};

const CLASS: &str = "GatiMeter.Text";
// For EM_SETMARGINS.
const EC_LEFTMARGIN: usize = 1;
const EC_RIGHTMARGIN: usize = 2;

/// What the window shows: a title, the tab stops (in average characters) and
/// where the text comes from.
#[derive(Clone, Copy)]
pub struct Page {
    pub title: fn() -> &'static str,
    pub tabs: &'static [i32],
    pub text: fn() -> Option<String>,
}

thread_local! {
    static WIN: Cell<HWND> = const { Cell::new(null_mut()) };
    static EDIT: Cell<HWND> = const { Cell::new(null_mut()) };
    static FONT: Cell<HFONT> = const { Cell::new(null_mut()) };
    static PAGE: Cell<Option<Page>> = const { Cell::new(None) };
}

pub fn register() {
    win::register_class(CLASS, Some(proc), 0, null_mut());
}

/// Opens the window, or brings it forward, with `page`.
pub fn show(page: Page) {
    PAGE.set(Some(page));
    unsafe {
        if WIN.get().is_null() {
            let dpi = GetDpiForSystem().max(96);
            CreateWindowExW(
                0,
                wide(CLASS).as_ptr(),
                null(),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                px(860, dpi),
                px(640, dpi),
                null_mut(),
                null_mut(),
                hinstance(),
                null(),
            );
        }
        let hwnd = WIN.get();
        if hwnd.is_null() {
            return;
        }
        refresh();
        ShowWindow(hwnd, SW_SHOWNORMAL);
        SetForegroundWindow(hwnd);
    }
}

fn refresh() {
    let (hwnd, edit) = (WIN.get(), EDIT.get());
    let Some(page) = PAGE.get() else { return };
    let Some(text) = (page.text)() else { return };
    theme::title_bar(hwnd);
    theme::control(edit, "DarkMode_Explorer"); // the scroll bar
    // Tab stops are counted in quarters of the average character.
    let tabs: Vec<i32> = page.tabs.iter().map(|t| t * 4).collect();
    let title = format!("GatiMeter - {}   (F5: {})", (page.title)(), tr!("refresh", "ताज़ा करें"));
    unsafe {
        SetWindowTextW(hwnd, wide(&title).as_ptr());
        SendMessageW(edit, EM_SETTABSTOPS, tabs.len(), tabs.as_ptr() as LPARAM);
        SetWindowTextW(edit, wide(&text.replace('\n', "\r\n")).as_ptr());
        SendMessageW(edit, EM_SETSEL, 0, 0);
    }
}

/// F5 and Esc, wherever the focus is inside the window.
pub fn pre_translate(msg: &MSG) -> bool {
    let hwnd = WIN.get();
    if hwnd.is_null() || msg.message != WM_KEYDOWN {
        return false;
    }
    if msg.hwnd != hwnd && unsafe { IsChild(hwnd, msg.hwnd) } == 0 {
        return false;
    }
    match msg.wParam as u16 {
        VK_F5 => refresh(),
        VK_ESCAPE => unsafe {
            DestroyWindow(hwnd);
        },
        _ => return false,
    }
    true
}

fn set_font(hwnd: HWND) {
    let dpi = win::dpi_of(hwnd);
    let font = win::ui_font("Segoe UI", 10, dpi);
    let margins = px(10, dpi) as isize;
    unsafe {
        SendMessageW(EDIT.get(), WM_SETFONT, font as usize, 1);
        let both = EC_LEFTMARGIN | EC_RIGHTMARGIN;
        SendMessageW(EDIT.get(), EM_SETMARGINS, both, margins | margins << 16);
        let old = FONT.replace(font);
        if !old.is_null() {
            DeleteObject(old);
        }
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => {
            WIN.set(hwnd);
            let style = WS_CHILD | WS_VISIBLE | WS_VSCROLL | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32;
            // No sunken edge: it shows as a white frame in dark mode.
            let class = wide("EDIT");
            EDIT.set(unsafe {
                CreateWindowExW(
                    0,
                    class.as_ptr(),
                    null(),
                    style,
                    0,
                    0,
                    0,
                    0,
                    hwnd,
                    null_mut(),
                    hinstance(),
                    null(),
                )
            });
            set_font(hwnd);
            0
        }
        // A read-only text box asks with WM_CTLCOLORSTATIC.
        WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => match theme::ctl_color(wp as _) {
            Some(b) => b as LRESULT,
            None => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        },
        WM_SETFOCUS => {
            unsafe { SetFocus(EDIT.get()) };
            0
        }
        WM_SIZE => {
            let mut r = RECT::default();
            unsafe {
                GetClientRect(hwnd, &mut r);
                MoveWindow(EDIT.get(), 0, 0, r.right, r.bottom, 1);
            }
            0
        }
        WM_DPICHANGED => {
            let r = unsafe { &*(lp as *const RECT) };
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            unsafe { SetWindowPos(hwnd, null_mut(), r.left, r.top, w, h, SWP_NOZORDER | SWP_NOACTIVATE) };
            set_font(hwnd);
            0
        }
        WM_DESTROY => {
            WIN.set(null_mut());
            EDIT.set(null_mut());
            let f = FONT.replace(null_mut());
            unsafe { DeleteObject(f) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
