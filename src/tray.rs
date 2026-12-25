//! Notification-area icon with its messages, and the hover tooltip of the
//! readout windows.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM};
use windows_sys::Win32::UI::Controls::{
    TOOLTIPS_CLASSW, TTDT_AUTOPOP, TTF_IDISHWND, TTF_SUBCLASS, TTM_ADDTOOLW, TTM_DELTOOLW, TTM_SETDELAYTIME,
    TTM_SETMAXTIPWIDTH, TTM_UPDATETIPTEXTW, TTS_ALWAYSTIP, TTS_NOPREFIX, TTTOOLINFOW,
};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_RESPECT_QUIET_TIME, NIIF_WARNING, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NIM_SETVERSION, NOTIFYICON_VERSION_4, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CW_USEDEFAULT, CreateWindowExW, DestroyIcon, DestroyWindow, GetSystemMetrics, HICON, IMAGE_ICON,
    LR_DEFAULTCOLOR, LoadImageW, SM_CXSMICON, SM_CYSMICON, SendMessageW, WM_APP, WS_EX_TOPMOST, WS_POPUP,
};

use crate::win::{hinstance, put_wide, wide};

pub const WM_APP_TRAY: u32 = WM_APP + 2;
// Notification codes (version 4), in the low word of lParam.
pub const NIN_SELECT: u32 = 0x400;
pub const NIN_KEYSELECT: u32 = 0x401;
pub const NIN_BALLOONHIDE: u32 = 0x403;
pub const NIN_BALLOONTIMEOUT: u32 = 0x404;
pub const NIN_BALLOONUSERCLICK: u32 = 0x405;

pub struct Tray {
    hwnd: HWND,
    icon: HICON,
    shown: bool,
    tip: String,
}

fn load_icon() -> HICON {
    unsafe {
        let (w, h) = (GetSystemMetrics(SM_CXSMICON), GetSystemMetrics(SM_CYSMICON));
        LoadImageW(hinstance(), 1 as _, IMAGE_ICON, w, h, LR_DEFAULTCOLOR)
    }
}

impl Tray {
    pub fn new(hwnd: HWND) -> Tray {
        Tray { hwnd, icon: load_icon(), shown: false, tip: "GatiMeter".into() }
    }

    fn data(&self) -> NOTIFYICONDATAW {
        let mut d: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        d.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        d.hWnd = self.hwnd;
        d.uID = 1;
        d.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        d.uCallbackMessage = WM_APP_TRAY;
        d.hIcon = self.icon;
        put_wide(&mut d.szTip, &self.tip);
        d.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        d
    }

    /// Call it again when it could not be shown: at sign-in the taskbar may
    /// not be ready for icons yet.
    pub fn set_visible(&mut self, on: bool) {
        if on == self.shown {
            return;
        }
        let d = self.data();
        unsafe {
            if on {
                // An icon left over from a moment ago would make the add fail.
                Shell_NotifyIconW(NIM_DELETE, &d);
                if Shell_NotifyIconW(NIM_ADD, &d) != 0 {
                    Shell_NotifyIconW(NIM_SETVERSION, &d);
                    self.shown = true;
                }
            } else {
                Shell_NotifyIconW(NIM_DELETE, &d);
                self.shown = false;
            }
        }
    }

    /// Shows a warning from the icon (which must be shown).
    pub fn balloon(&self, title: &str, text: &str) {
        let mut d = self.data();
        d.uFlags |= NIF_INFO;
        put_wide(&mut d.szInfoTitle, title);
        put_wide(&mut d.szInfo, text);
        d.dwInfoFlags = NIIF_WARNING | NIIF_RESPECT_QUIET_TIME;
        unsafe { Shell_NotifyIconW(NIM_MODIFY, &d) };
    }

    /// Explorer restarted: its icons are gone.
    pub fn forget(&mut self) {
        self.shown = false;
    }

    /// The screen scaling may have changed: load the icon in the new size.
    pub fn reload_icon(&mut self) {
        let old = std::mem::replace(&mut self.icon, load_icon());
        if self.shown {
            unsafe { Shell_NotifyIconW(NIM_MODIFY, &self.data()) };
        }
        if !old.is_null() {
            unsafe { DestroyIcon(old) };
        }
    }

    pub fn set_tip(&mut self, tip: String) {
        if self.tip != tip {
            self.tip = tip;
            if self.shown {
                unsafe { Shell_NotifyIconW(NIM_MODIFY, &self.data()) };
            }
        }
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.set_visible(false);
        if !self.icon.is_null() {
            unsafe { DestroyIcon(self.icon) };
        }
    }
}

/// One tooltip control shared by the taskbar and floating windows.
pub struct Tooltip {
    tip: HWND,
    text: Vec<u16>,
    tools: Vec<HWND>,
}

impl Tooltip {
    pub fn new(owner: HWND) -> Tooltip {
        let any = CW_USEDEFAULT;
        let style = WS_POPUP | TTS_NOPREFIX | TTS_ALWAYSTIP;
        let tip = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST,
                TOOLTIPS_CLASSW,
                null(),
                style,
                any,
                any,
                any,
                any,
                owner,
                null_mut(),
                hinstance(),
                null(),
            )
        };
        unsafe {
            SendMessageW(tip, TTM_SETMAXTIPWIDTH, 0, 600);
            SendMessageW(tip, TTM_SETDELAYTIME, TTDT_AUTOPOP as usize, 30_000);
        }
        Tooltip { tip, text: wide("GatiMeter"), tools: Vec::new() }
    }

    fn send(&self, msg: u32, hwnd: HWND) {
        let mut ti: TTTOOLINFOW = unsafe { std::mem::zeroed() };
        ti.cbSize = size_of::<TTTOOLINFOW>() as u32;
        ti.uFlags = TTF_IDISHWND | TTF_SUBCLASS;
        ti.hwnd = hwnd;
        ti.uId = hwnd as usize;
        ti.lpszText = self.text.as_ptr().cast_mut();
        unsafe { SendMessageW(self.tip, msg, 0, &raw const ti as LPARAM) };
    }

    pub fn add(&mut self, hwnd: HWND) {
        if !self.tools.contains(&hwnd) {
            self.send(TTM_ADDTOOLW, hwnd);
            self.tools.push(hwnd);
        }
    }

    pub fn remove(&mut self, hwnd: HWND) {
        if self.tools.contains(&hwnd) {
            self.send(TTM_DELTOOLW, hwnd);
            self.tools.retain(|&h| h != hwnd);
        }
    }

    pub fn set_text(&mut self, text: &str) {
        let w = wide(text);
        if w != self.text {
            self.text = w;
            self.tools.iter().for_each(|&h| self.send(TTM_UPDATETIPTEXTW, h));
        }
    }
}

impl Drop for Tooltip {
    fn drop(&mut self) {
        unsafe { DestroyWindow(self.tip) };
    }
}
