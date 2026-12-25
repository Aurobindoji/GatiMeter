//! "Arrange items" window: tick which items to show and change their order.
//! Every change is saved and drawn at once.

use std::cell::Cell;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{COLOR_BTNFACE, DeleteObject, FillRect, HBRUSH, HDC, HFONT, SetTextColor};
use windows_sys::Win32::UI::Controls::{
    CDDS_ITEMPREPAINT, CDDS_PREPAINT, CDRF_DODEFAULT, CDRF_NOTIFYITEMDRAW, LVCF_TEXT, LVCF_WIDTH, LVCOLUMNW, LVIF_TEXT, LVIS_FOCUSED, LVIS_SELECTED, LVIS_STATEIMAGEMASK, LVITEMW,
    LVM_DELETEALLITEMS, LVM_ENSUREVISIBLE, LVM_GETHEADER, LVM_GETNEXTITEM, LVM_INSERTCOLUMNW, LVM_INSERTITEMW,
    LVM_SETBKCOLOR, LVM_SETCOLUMNWIDTH, LVM_SETEXTENDEDLISTVIEWSTYLE, LVM_SETITEMSTATE, LVM_SETITEMTEXTW,
    LVM_SETTEXTBKCOLOR, LVM_SETTEXTCOLOR, LVN_ITEMCHANGED, LVNI_SELECTED, LVS_EX_CHECKBOXES, LVS_EX_DOUBLEBUFFER,
    LVS_EX_FULLROWSELECT, LVS_REPORT, LVS_SHOWSELALWAYS, LVS_SINGLESEL, NM_CUSTOMDRAW, NMCUSTOMDRAW, NMHDR, NMLISTVIEW, WC_LISTVIEWW,
};
use windows_sys::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForSystem};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    BS_PUSHBUTTON, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, GetDlgItem,
    IDCANCEL, IsDialogMessageW, MSG, MoveWindow, PostMessageW, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER,
    SendMessageW, SetForegroundWindow, SetWindowPos, ShowWindow, WM_APP, WM_COMMAND, WM_CREATE, WM_CTLCOLORSTATIC,
    WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND, WM_NOTIFY, WM_SETFONT, WS_BORDER, WS_CAPTION, WS_CHILD,
    WS_EX_CONTROLPARENT, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};

use crate::app::with_app;
use crate::config::{ITEMS, Item, Settings};
use crate::theme;
use crate::win::{self, hinstance, px, wide};

const CLASS: &str = "GatiMeter.Arrange";
const HINT: i32 = 10;
const LIST: i32 = 11;
const UP: i32 = 12;
const DOWN: i32 = 13;
const RESET: i32 = 14;
const CLOSE: i32 = 15;
const BUTTONS: [i32; 4] = [UP, DOWN, RESET, CLOSE];
/// Posted to fill the list again after a tick (not allowed inside the notification).
const WM_APP_REFILL: u32 = WM_APP + 10;

/// Client area at 96 DPI.
const W: i32 = 520;
const H: i32 = 350;

thread_local! {
    static WIN: Cell<HWND> = const { Cell::new(null_mut()) };
    static FONT: Cell<HFONT> = const { Cell::new(null_mut()) };
    /// True while the list is being filled, so its notifications are ignored.
    static FILLING: Cell<bool> = const { Cell::new(false) };
}

pub fn register() {
    win::register_class(CLASS, Some(proc), 0, (COLOR_BTNFACE + 1) as usize as HBRUSH);
}

/// Opens the window, or brings it forward.
pub fn show() {
    unsafe {
        if WIN.get().is_null() {
            let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
            let dpi = GetDpiForSystem().max(96);
            let mut r = RECT { left: 0, top: 0, right: px(W, dpi), bottom: px(H, dpi) };
            AdjustWindowRectExForDpi(&mut r, style, 0, WS_EX_CONTROLPARENT, dpi);
            let title = format!("GatiMeter - {}", tr!("Arrange items", "क्रम बदलें"));
            CreateWindowExW(
                WS_EX_CONTROLPARENT,
                wide(CLASS).as_ptr(),
                wide(&title).as_ptr(),
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                r.right - r.left,
                r.bottom - r.top,
                null_mut(),
                null_mut(),
                hinstance(),
                null(),
            );
        }
        let hwnd = WIN.get();
        if !hwnd.is_null() {
            apply_theme(hwnd);
            fill(None);
            ShowWindow(hwnd, SW_SHOWNORMAL);
            SetForegroundWindow(hwnd);
        }
    }
}

/// Follows a change made elsewhere, if the window is open.
pub fn refresh() {
    if !WIN.get().is_null() {
        fill(None);
    }
}

/// Closes the window (its texts are in the old language after a change).
pub fn close() {
    let hwnd = WIN.get();
    if !hwnd.is_null() {
        unsafe { DestroyWindow(hwnd) };
    }
}

/// Keyboard use of the window: Tab, Esc, Space on the tick boxes.
pub fn pre_translate(msg: &MSG) -> bool {
    let hwnd = WIN.get();
    !hwnd.is_null() && unsafe { IsDialogMessageW(hwnd, msg) } != 0
}

fn control(id: i32) -> HWND {
    unsafe { GetDlgItem(WIN.get(), id) }
}

fn create_controls(hwnd: HWND) {
    let child = |class: *const u16, text: &str, style: u32, id: i32| unsafe {
        let text = wide(text);
        CreateWindowExW(
            0,
            class,
            text.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            0,
            0,
            0,
            0,
            hwnd,
            id as usize as _,
            hinstance(),
            null(),
        )
    };
    let hint = tr!(
        "Tick an item to show it. Select an item and move it to change its place.\nThe taskbar fills column by column (top, then bottom); the floating window lists the items from top to bottom.",
        "दिखाने के लिए item पर निशान लगाएँ। जगह बदलने के लिए item चुनकर ऊपर या नीचे करें।\nTaskbar पर items column के हिसाब से भरते हैं (पहले ऊपर, फिर नीचे); floating window में ऊपर से नीचे।"
    );
    child(wide("STATIC").as_ptr(), hint, 0, HINT);
    let style = WS_TABSTOP | WS_BORDER | LVS_REPORT | LVS_SINGLESEL | LVS_SHOWSELALWAYS;
    let list = child(WC_LISTVIEWW, "", style, LIST);
    let ex = LVS_EX_CHECKBOXES | LVS_EX_FULLROWSELECT | LVS_EX_DOUBLEBUFFER;
    unsafe {
        SendMessageW(list, LVM_SETEXTENDEDLISTVIEWSTYLE, ex as usize, ex as isize);
        SetWindowSubclass(list, Some(list_proc), 1, 0);
    }
    for (i, title) in [tr!("Item", "Item"), tr!("Place", "जगह")].into_iter().enumerate() {
        let t = wide(title);
        let mut col: LVCOLUMNW = unsafe { std::mem::zeroed() };
        col.mask = LVCF_TEXT | LVCF_WIDTH;
        col.cx = 100;
        col.pszText = t.as_ptr().cast_mut();
        unsafe { SendMessageW(list, LVM_INSERTCOLUMNW, i, &raw const col as LPARAM) };
    }
    let button = wide("BUTTON");
    for (id, text) in [
        (UP, tr!("Move &up", "ऊपर (&U)")),
        (DOWN, tr!("Move &down", "नीचे (&D)")),
        (RESET, tr!("&Reset order", "मूल क्रम (&R)")),
        (CLOSE, tr!("Close", "बंद करें")),
    ] {
        child(button.as_ptr(), text, WS_TABSTOP | BS_PUSHBUTTON as u32, id);
    }
}

/// The dark style leaves the column titles black. They ask their parent, the
/// list, how to be drawn; this answers with the light text colour.
unsafe extern "system" fn list_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _: usize, _: usize) -> LRESULT {
    if msg == WM_NOTIFY && theme::dark() {
        let cd = unsafe { &*(lp as *const NMCUSTOMDRAW) };
        if cd.hdr.code == NM_CUSTOMDRAW {
            match cd.dwDrawStage {
                CDDS_PREPAINT => return CDRF_NOTIFYITEMDRAW as LRESULT,
                CDDS_ITEMPREPAINT => {
                    unsafe { SetTextColor(cd.hdc, theme::DARK_TEXT) };
                    return CDRF_DODEFAULT as LRESULT;
                }
                _ => {}
            }
        }
    }
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}

fn apply_theme(hwnd: HWND) {
    theme::title_bar(hwnd);
    let list = control(LIST);
    theme::control(list, "DarkMode_Explorer");
    BUTTONS.iter().for_each(|&id| theme::control(control(id), "DarkMode_Explorer"));
    let (bg, fg) = if theme::dark() { (theme::DARK_BG, theme::DARK_TEXT) } else { (0x00FF_FFFF, 0) };
    unsafe {
        theme::control(SendMessageW(list, LVM_GETHEADER, 0, 0) as HWND, "DarkMode_ItemsView");
        SendMessageW(list, LVM_SETBKCOLOR, 0, bg as isize);
        SendMessageW(list, LVM_SETTEXTBKCOLOR, 0, bg as isize);
        SendMessageW(list, LVM_SETTEXTCOLOR, 0, fg as isize);
    }
}

/// Places the controls and sets their font for the window's current DPI.
fn layout(hwnd: HWND) {
    let dpi = win::dpi_of(hwnd);
    let p = |v| px(v, dpi);
    let list_w = 370;
    let (bx, bw) = (list_w + 24, W - list_w - 36);
    for (id, x, y, w, h) in [
        (HINT, 12, 10, W - 24, 56),
        (LIST, 12, 72, list_w, H - 84),
        (UP, bx, 72, bw, 28),
        (DOWN, bx, 106, bw, 28),
        (RESET, bx, 152, bw, 28),
        (CLOSE, bx, H - 40, bw, 28),
    ] {
        unsafe { MoveWindow(control(id), p(x), p(y), p(w), p(h), 1) };
    }
    let font = win::ui_font("Segoe UI", 9, dpi);
    unsafe {
        SendMessageW(control(LIST), LVM_SETCOLUMNWIDTH, 0, p(205) as isize);
        SendMessageW(control(LIST), LVM_SETCOLUMNWIDTH, 1, p(list_w - 205 - 24) as isize);
        for id in [HINT, LIST].into_iter().chain(BUTTONS) {
            SendMessageW(control(id), WM_SETFONT, font as usize, 1);
        }
        let old = FONT.replace(font);
        if !old.is_null() {
            DeleteObject(old);
        }
    }
}

fn selected_row() -> Option<usize> {
    let r = unsafe { SendMessageW(control(LIST), LVM_GETNEXTITEM, usize::MAX, LVNI_SELECTED as isize) };
    usize::try_from(r).ok()
}

fn set_state(list: HWND, row: usize, state: u32, mask: u32) {
    let mut it: LVITEMW = unsafe { std::mem::zeroed() };
    it.state = state;
    it.stateMask = mask;
    unsafe { SendMessageW(list, LVM_SETITEMSTATE, row, &raw const it as LPARAM) };
}

/// Fills the list from the settings; `select`, or else the current item, is
/// selected afterwards.
fn fill(select: Option<Item>) {
    let Some((s, rows)) = with_app(|a| (a.settings.clone(), a.layout_rows())) else { return };
    let list = control(LIST);
    let select = select.or_else(|| s.order.get(selected_row()?).copied());
    let send_text = |msg: u32, wp: usize, item: i32, sub: i32, text: &str| {
        let t = wide(text);
        let mut lv: LVITEMW = unsafe { std::mem::zeroed() };
        lv.mask = LVIF_TEXT;
        (lv.iItem, lv.iSubItem) = (item, sub);
        lv.pszText = t.as_ptr().cast_mut();
        unsafe { SendMessageW(list, msg, wp, &raw const lv as LPARAM) };
    };
    FILLING.set(true);
    unsafe { SendMessageW(list, LVM_DELETEALLITEMS, 0, 0) };
    for (row, it) in s.order.iter().enumerate() {
        let place = s.items.iter().position(|x| x == it);
        send_text(LVM_INSERTITEMW, 0, row as i32, 0, it.name());
        let text = place.map_or(tr!("hidden", "छिपा हुआ").into(), |i| Settings::place_text(i, rows));
        send_text(LVM_SETITEMTEXTW, row, row as i32, 1, &text);
        // State image 2 = ticked, 1 = empty box.
        set_state(list, row, if place.is_some() { 2 << 12 } else { 1 << 12 }, LVIS_STATEIMAGEMASK);
    }
    if let Some(row) = select.and_then(|it| s.order.iter().position(|x| *x == it)) {
        let on = LVIS_SELECTED | LVIS_FOCUSED;
        set_state(list, row, on, on);
        unsafe { SendMessageW(list, LVM_ENSUREVISIBLE, row, 0) };
    }
    FILLING.set(false);
    update_buttons();
}

fn update_buttons() {
    let row = selected_row();
    unsafe {
        EnableWindow(control(UP), row.is_some_and(|r| r > 0).into());
        EnableWindow(control(DOWN), row.is_some_and(|r| r + 1 < ITEMS.len()).into());
    }
}

/// Changes the settings with `f`, given the selected item, and shows the result.
fn change(f: impl FnOnce(&mut Settings, Item)) {
    let row = selected_row().unwrap_or(0);
    let it = with_app(|a| {
        let it = a.settings.order[row.min(ITEMS.len() - 1)];
        f(&mut a.settings, it);
        a.changed();
        it
    });
    fill(it);
    unsafe { SetFocus(control(LIST)) };
}

fn on_list_changed(nm: &NMLISTVIEW) {
    if FILLING.get() || nm.iItem < 0 {
        return;
    }
    let changed = nm.uNewState ^ nm.uOldState;
    if changed & LVIS_STATEIMAGEMASK != 0 && nm.uOldState & LVIS_STATEIMAGEMASK != 0 {
        let on = (nm.uNewState & LVIS_STATEIMAGEMASK) >> 12 == 2;
        with_app(|a| {
            if let Some(&it) = a.settings.order.get(nm.iItem as usize) {
                a.settings.set_item(it, on);
                a.changed();
            }
        });
        unsafe { PostMessageW(WIN.get(), WM_APP_REFILL, 0, 0) };
    }
    if changed & LVIS_SELECTED != 0 {
        update_buttons();
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_CREATE => {
            WIN.set(hwnd);
            create_controls(hwnd);
            layout(hwnd);
            fill(Some(ITEMS[0]));
            0
        }
        WM_COMMAND => {
            match (wp & 0xFFFF) as i32 {
                UP => change(|s, it| {
                    s.move_item(it, true);
                }),
                DOWN => change(|s, it| {
                    s.move_item(it, false);
                }),
                RESET => change(|s, _| s.reset_order()),
                CLOSE | IDCANCEL => close(),
                _ => {}
            }
            0
        }
        WM_NOTIFY => {
            let hdr = unsafe { &*(lp as *const NMHDR) };
            if hdr.idFrom == LIST as usize && hdr.code == LVN_ITEMCHANGED {
                on_list_changed(unsafe { &*(lp as *const NMLISTVIEW) });
            }
            0
        }
        WM_APP_REFILL => {
            fill(None);
            0
        }
        WM_ERASEBKGND if theme::dark() => {
            let mut r = RECT::default();
            unsafe {
                GetClientRect(hwnd, &mut r);
                FillRect(wp as HDC, &r, theme::dark_brush());
            }
            1
        }
        WM_CTLCOLORSTATIC => match theme::ctl_color(wp as HDC) {
            Some(b) => b as LRESULT,
            None => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
        },
        WM_DPICHANGED => {
            let r = unsafe { &*(lp as *const RECT) };
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            unsafe { SetWindowPos(hwnd, null_mut(), r.left, r.top, w, h, SWP_NOZORDER | SWP_NOACTIVATE) };
            layout(hwnd);
            0
        }
        WM_DESTROY => {
            WIN.set(null_mut());
            let f = FONT.replace(null_mut());
            unsafe { DeleteObject(f) };
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}
