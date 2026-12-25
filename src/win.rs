//! Small Win32 helpers shared by the rest of the program.

use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND, GetLastError, HANDLE, HINSTANCE,
    HWND, SYSTEMTIME,
};
use windows_sys::Win32::Graphics::Gdi::{
    CLEARTYPE_QUALITY, CreateFontIndirectW, DEFAULT_CHARSET, HBRUSH, HFONT, LOGFONTW,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_BINARY, REG_SZ, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
    RegCloseKey, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;
use windows_sys::Win32::System::Threading::CreateMutexW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, IDC_ARROW, LoadCursorW, LoadIconW, MB_ICONINFORMATION, MB_OK, MB_SETFOREGROUND, MessageBoxW, RegisterClassExW,
    SW_SHOWNORMAL, WNDCLASSEXW, WNDPROC,
};

pub const APP_NAME: &str = "GatiMeter";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

// ------------------------------------------------------------------ strings

/// UTF-16, NUL-terminated.
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Reads a UTF-16 buffer up to the first NUL.
pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// # Safety
/// `p` must be null or point to a NUL-terminated UTF-16 string.
pub unsafe fn from_wide_ptr(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    unsafe {
        let len = (0..).take_while(|&i| *p.add(i) != 0).count();
        String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
    }
}

/// Copies `s` into a fixed UTF-16 field, cut to fit, always NUL-terminated.
pub fn put_wide(dst: &mut [u16], s: &str) {
    let Some(room) = dst.len().checked_sub(1) else { return };
    let mut n = 0;
    for c in s.chars() {
        let mut two = [0u16; 2];
        let units = c.encode_utf16(&mut two);
        if n + units.len() > room {
            break; // never half a character
        }
        dst[n..n + units.len()].copy_from_slice(units);
        n += units.len();
    }
    dst[n] = 0;
}

// ------------------------------------------------------- windows and dialogs

pub fn hinstance() -> HINSTANCE {
    unsafe { GetModuleHandleW(null()) }
}

pub fn register_class(name: &str, proc: WNDPROC, style: u32, background: HBRUSH) {
    let n = wide(name);
    unsafe {
        let mut wc: WNDCLASSEXW = std::mem::zeroed();
        wc.cbSize = size_of::<WNDCLASSEXW>() as u32;
        wc.style = style;
        wc.lpfnWndProc = proc;
        wc.hInstance = hinstance();
        wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
        wc.hIcon = LoadIconW(hinstance(), 1 as _);
        wc.hbrBackground = background;
        wc.lpszClassName = n.as_ptr();
        RegisterClassExW(&wc);
    }
}

pub fn class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    from_wide(&buf)
}

pub fn dpi_of(hwnd: HWND) -> u32 {
    match unsafe { GetDpiForWindow(hwnd) } {
        0 => 96,
        d => d,
    }
}

/// `v` pixels at 96 DPI, scaled.
pub fn px(v: i32, dpi: u32) -> i32 {
    v * dpi as i32 / 96
}

/// A font for the program's own dialogs.
pub fn ui_font(face: &str, points: i32, dpi: u32) -> HFONT {
    let mut lf: LOGFONTW = unsafe { std::mem::zeroed() };
    lf.lfHeight = -(points * dpi as i32 / 72);
    lf.lfWeight = 400;
    lf.lfCharSet = DEFAULT_CHARSET;
    lf.lfQuality = CLEARTYPE_QUALITY;
    put_wide(&mut lf.lfFaceName, face);
    unsafe { CreateFontIndirectW(&lf) }
}

pub fn message_box(owner: HWND, text: &str, title: &str) {
    unsafe {
        MessageBoxW(
            owner,
            wide(text).as_ptr(),
            wide(title).as_ptr(),
            MB_OK | MB_ICONINFORMATION | MB_SETFOREGROUND,
        );
    }
}

pub fn shell_open(target: &str) {
    unsafe {
        ShellExecuteW(null_mut(), wide("open").as_ptr(), wide(target).as_ptr(), null(), null(), SW_SHOWNORMAL);
    }
}

pub fn open_task_manager() {
    shell_open("taskmgr.exe");
}

// ------------------------------------------------------------- the data folder

/// `custom`, or `%APPDATA%\GatiMeter`; created if missing.
pub fn data_dir(custom: Option<&Path>) -> PathBuf {
    let dir = match custom {
        Some(d) => d.to_path_buf(),
        None => std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join(APP_NAME),
    };
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Holds the single-instance mutex for the life of the process.
pub struct InstanceLock(HANDLE);

impl Drop for InstanceLock {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

fn lock_name(custom: Option<&Path>) -> String {
    match custom {
        None => "Local\\GatiMeter.SingleInstance".to_string(),
        // One lock per data folder; a mutex name may not hold backslashes.
        Some(d) => {
            let full = std::fs::canonicalize(d).unwrap_or_else(|_| d.to_path_buf());
            let safe: String = full.to_string_lossy().to_lowercase().replace('\\', "/");
            let tail: Vec<char> = safe.chars().rev().take(180).collect();
            format!("Local\\GatiMeter.SingleInstance.{}", tail.into_iter().rev().collect::<String>())
        }
    }
}

/// `None` when another GatiMeter already uses this data folder. A mutex that
/// cannot be created for some other reason does not stop the program.
pub fn single_instance(custom: Option<&Path>) -> Option<InstanceLock> {
    let name = wide(&lock_name(custom));
    unsafe {
        let h = CreateMutexW(null(), 0, name.as_ptr());
        let err = GetLastError();
        if h.is_null() {
            // Access denied: a copy started as administrator holds it.
            return (err != ERROR_ACCESS_DENIED).then_some(InstanceLock(null_mut()));
        }
        if err == ERROR_ALREADY_EXISTS {
            CloseHandle(h);
            return None;
        }
        Some(InstanceLock(h))
    }
}

// --------------------------------------------------------------- date and time

fn local_time() -> SYSTEMTIME {
    let mut st: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut st) };
    st
}

/// Local date and time as "2026-11-19 21:30".
pub fn now_text() -> String {
    let t = local_time();
    format!("{:04}-{:02}-{:02} {:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Date {
    pub y: i32,
    pub m: u32,
    pub d: u32,
}

impl Date {
    pub fn today() -> Date {
        let t = local_time();
        Date { y: t.wYear as i32, m: t.wMonth as u32, d: t.wDay as u32 }
    }

    /// "2026-11-19". Days that do not exist (2026-02-31) are refused.
    pub fn parse(s: &str) -> Option<Date> {
        let mut it = s.trim().splitn(3, '-');
        let (y, m, d) = (it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.parse().ok()?);
        ((1..=12).contains(&m) && (1..=days_in_month(y, m)).contains(&d)).then_some(Date { y, m, d })
    }
}

fn days_in_month(y: i32, m: u32) -> u32 {
    match m {
        4 | 6 | 9 | 11 => 30,
        2 if y % 4 == 0 && (y % 100 != 0 || y % 400 == 0) => 29,
        2 => 28,
        _ => 31,
    }
}

impl std::fmt::Display for Date {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.y, self.m, self.d)
    }
}

// ------------------------------------------------------------------- registry

fn reg_read(sub: &str, name: &str, kind: u32, buf: &mut [u8]) -> Option<usize> {
    let mut size = buf.len() as u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(sub).as_ptr(),
            wide(name).as_ptr(),
            kind,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut size,
        )
    };
    (rc == 0).then_some(size as usize)
}

fn reg_dword(sub: &str, name: &str) -> Option<u32> {
    let mut b = [0u8; 4];
    reg_read(sub, name, RRF_RT_REG_DWORD, &mut b).map(|_| u32::from_le_bytes(b))
}

fn reg_string(sub: &str, name: &str) -> Option<String> {
    let mut b = vec![0u8; 4096];
    let n = reg_read(sub, name, RRF_RT_REG_SZ, &mut b)?;
    let units: Vec<u16> = b[..n].as_chunks().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    Some(from_wide(&units))
}

fn reg_write(sub: &str, name: &str, value: Option<(u32, &[u8])>) -> bool {
    unsafe {
        let mut key: HKEY = null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, wide(sub).as_ptr(), 0, KEY_SET_VALUE, &mut key) != 0 {
            return false;
        }
        let name = wide(name);
        let rc = match value {
            Some((kind, data)) => RegSetValueExW(key, name.as_ptr(), 0, kind, data.as_ptr(), data.len() as u32),
            None => match RegDeleteValueW(key, name.as_ptr()) {
                ERROR_FILE_NOT_FOUND => 0,
                rc => rc,
            },
        };
        RegCloseKey(key);
        rc == 0
    }
}

const PERSONALIZE: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";

/// True when Windows uses the light theme for the taskbar and Start.
pub fn light_taskbar() -> bool {
    reg_dword(PERSONALIZE, "SystemUsesLightTheme") == Some(1)
}

/// True when Windows apps use the light theme.
pub fn light_apps() -> bool {
    reg_dword(PERSONALIZE, "AppsUseLightTheme") != Some(0)
}

const RUN: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
/// Where Task Manager's "Startup apps" page notes what the user switched off.
const APPROVED: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\StartupApproved\\Run";

fn exe_command() -> String {
    format!("\"{}\"", std::env::current_exe().unwrap_or_default().display())
}

/// The first byte is even for "enabled" and odd for "disabled".
fn approved(flag: Option<u8>) -> bool {
    flag.is_none_or(|b| b & 1 == 0)
}

/// True when Windows will really start this exe at sign-in: the Run entry
/// points here and Task Manager has not switched it off.
pub fn autostart_enabled() -> bool {
    let mut b = [0u8; 64];
    let flag = reg_read(APPROVED, APP_NAME, RRF_RT_REG_BINARY, &mut b).filter(|&n| n > 0).map(|_| b[0]);
    reg_string(RUN, APP_NAME).is_some_and(|v| v.eq_ignore_ascii_case(&exe_command())) && approved(flag)
}

pub fn set_autostart(on: bool) -> bool {
    if !on {
        return reg_write(RUN, APP_NAME, None);
    }
    let data: Vec<u8> = wide(&exe_command()).iter().flat_map(|u| u.to_le_bytes()).collect();
    // Undo an earlier "Disable" in Task Manager, or Windows would ignore the entry.
    if !autostart_enabled() {
        let mut enabled = [0u8; 12];
        enabled[0] = 2;
        let _ = reg_write(APPROVED, APP_NAME, Some((REG_BINARY, &enabled)));
    }
    reg_write(RUN, APP_NAME, Some((REG_SZ, &data)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(Date::parse("2026-11-19"), Some(Date { y: 2026, m: 11, d: 19 }));
        assert_eq!(Date::parse(" 2028-02-29 "), Some(Date { y: 2028, m: 2, d: 29 }));
        for bad in ["2026-02-29", "2026-13-01", "2026-00-10", "2026-01-00", "2026-01", "x-y-z", "2026-01-01-1"] {
            assert_eq!(Date::parse(bad), None, "{bad}");
        }
        assert_eq!(Date { y: 2026, m: 1, d: 5 }.to_string(), "2026-01-05");
    }

    #[test]
    fn fixed_fields_are_cut_cleanly() {
        let mut b = [9u16; 4];
        put_wide(&mut b, "abcdef");
        assert_eq!(from_wide(&b), "abc");
        put_wide(&mut b, "ab😀"); // the emoji needs two units, only one is free
        assert_eq!(from_wide(&b), "ab");
        put_wide(&mut [], "x");
    }

    #[test]
    fn startup_switched_off_in_task_manager() {
        assert!(approved(None) && approved(Some(2)) && approved(Some(6)));
        assert!(!approved(Some(3)) && !approved(Some(7)));
    }

    #[test]
    fn one_lock_per_data_folder() {
        assert_eq!(lock_name(None), "Local\\GatiMeter.SingleInstance");
        let a = lock_name(Some(Path::new("C:\\no\\such\\folder-a")));
        assert_ne!(a, lock_name(Some(Path::new("C:\\no\\such\\folder-b"))));
        assert_eq!(a.matches('\\').count(), 1);
    }
}
