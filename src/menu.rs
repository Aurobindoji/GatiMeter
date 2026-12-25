//! The right-click menu and the commands behind it.
//!
//! Every entry carries its own `Cmd`; the number Windows gives back is only
//! its place in the list. Entries with a tick box (`Cmd::stays_open`) are
//! switched without closing the menu.

use std::cell::{Cell, RefCell};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{GetDC, GetDeviceCaps, InvalidateRect, LOGFONTW, LOGPIXELSY, ReleaseDC};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Controls::Dialogs::{
    CC_FULLOPEN, CC_RGBINIT, CF_INITTOLOGFONTSTRUCT, CF_LIMITSIZE, CF_NOVERTFONTS, CF_SCREENFONTS, CHOOSECOLORW,
    CHOOSEFONTW, ChooseColorW, ChooseFontW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_RETURN, VK_SPACE};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CallNextHookEx, CreatePopupMenu, DestroyMenu, EnumThreadWindows, GetCursorPos, GetMenuItemCount,
    GetMenuItemID, GetMenuState, HMENU, MENUITEMINFOW, MF_BYPOSITION, MF_CHECKED, MF_GRAYED, MF_HILITE, MF_POPUP,
    MF_SEPARATOR, MF_STRING, MIIM_STRING, MSG, MSGF_MENU, MenuItemFromPoint, PostMessageW, SetForegroundWindow,
    SetMenuItemInfoW, SetWindowsHookExW, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx,
    UnhookWindowsHookEx, WH_MSGFILTER, WM_CLOSE, WM_KEYDOWN, WM_LBUTTONUP, WM_NULL,
};

use crate::app::{App, with_app};
use crate::config::{Item, Settings};
use crate::fmt;
use crate::lang::{self, Language};
use crate::textwin::{self, Page};
use crate::win::{self, wide};

#[derive(Clone, Debug, PartialEq)]
enum Cmd {
    /// A greyed note.
    Nothing,
    ShowTaskbar,
    ShowFloat,
    ShowTray,
    Item(Item),
    Arrange,
    Adapter(String),
    TempDisk(String),
    Bits(bool),
    Labels,
    WarnColors,
    TaskbarLeft(bool),
    FloatTopmost,
    FloatClickThrough,
    FloatLock,
    FloatTransparent,
    FloatFullscreen,
    FloatOpacity(u8),
    FloatColor,
    Font,
    TextAuto,
    TextColor,
    Interval(u32),
    Language(Language),
    History,
    DataLimit(u32),
    WriteWatch,
    WriteLimit(u32),
    WriteIgnore(String),
    WriteReport,
    TaskManager,
    Autostart,
    DataFolder,
    About,
    Exit,
}

impl Cmd {
    fn stays_open(&self) -> bool {
        matches!(self, Cmd::Item(_) | Cmd::WriteIgnore(_))
    }
}

/// Daily limits offered, in MB.
const DATA_LIMITS: [u32; 6] = [1024, 1536, 2048, 2560, 3072, 5120];
const WRITE_LIMITS: [u32; 4] = [1, 2, 5, 10];
const INTERVALS: [(u32, &str); 4] = [(500, "0.5 s"), (1000, "1 s"), (2000, "2 s"), (5000, "5 s")];

// ------------------------------------------------------------- building it

#[derive(Default)]
struct Builder {
    cmds: Vec<Cmd>,
    /// Submenus with entries that stay open.
    sticky: Vec<HMENU>,
}

impl Builder {
    fn add(&mut self, m: HMENU, text: &str, cmd: Cmd, checked: bool, enabled: bool) {
        let mut flags = MF_STRING;
        if checked {
            flags |= MF_CHECKED;
        }
        if !enabled {
            flags |= MF_GRAYED;
        }
        self.cmds.push(cmd);
        // "&" would underline the next letter.
        let text = wide(&text.replace('&', "&&"));
        unsafe { AppendMenuW(m, flags, self.cmds.len(), text.as_ptr()) };
    }

    fn check(&mut self, m: HMENU, text: &str, cmd: Cmd, checked: bool) {
        self.add(m, text, cmd, checked, true);
    }

    fn plain(&mut self, m: HMENU, text: &str, cmd: Cmd) {
        self.add(m, text, cmd, false, true);
    }

    fn note(&mut self, m: HMENU, text: &str) {
        self.add(m, text, Cmd::Nothing, false, false);
    }

    /// An entry with a tick box that is switched while the menu stays open.
    fn tick_box(&mut self, m: HMENU, text: &str, cmd: Cmd, on: bool) {
        self.add(m, &boxed(text, on), cmd, false, true);
        if !self.sticky.contains(&m) {
            self.sticky.push(m);
        }
    }
}

fn boxed(text: &str, on: bool) -> String {
    format!("{}  {text}", if on { '☑' } else { '☐' })
}

fn line(m: HMENU) {
    unsafe { AppendMenuW(m, MF_SEPARATOR, 0, null()) };
}

fn sub(m: HMENU, text: &str) -> HMENU {
    unsafe {
        let s = CreatePopupMenu();
        AppendMenuW(m, MF_POPUP, s as usize, wide(text).as_ptr());
        s
    }
}

fn build(a: &App) -> (HMENU, Builder) {
    let s = &a.settings;
    let mut b = Builder::default();
    let m = unsafe { CreatePopupMenu() };

    let forced = a.tray_forced();
    b.check(m, tr!("Show in taskbar", "Taskbar में दिखाएँ"), Cmd::ShowTaskbar, s.show_taskbar);
    b.check(m, tr!("Show floating window", "Floating window दिखाएँ"), Cmd::ShowFloat, s.show_floating);
    let tray = tr!("Show notification-area icon", "Notification area में icon दिखाएँ");
    b.add(m, tray, Cmd::ShowTray, s.show_tray_icon || forced, !forced);
    line(m);

    let items = sub(m, tr!("Items to show", "दिखाए जाने वाले items"));
    for &it in &s.order {
        b.tick_box(items, it.name(), Cmd::Item(it), s.has(it));
    }
    line(items);
    b.plain(items, tr!("Change order...", "क्रम बदलें..."), Cmd::Arrange);

    let net = sub(m, tr!("Network adapter", "Network adapter"));
    let auto = tr!("Automatic (all connected adapters)", "अपने आप (सभी जुड़े adapters)");
    b.check(net, auto, Cmd::Adapter(String::new()), s.adapter.is_empty());
    line(net);
    let mut names = a.snap.net.adapters.clone();
    if !s.adapter.is_empty() && !names.contains(&s.adapter) {
        names.push(s.adapter.clone()); // chosen earlier, not connected now
    }
    for n in names {
        b.check(net, &n, Cmd::Adapter(n.clone()), n == s.adapter);
    }

    let disks = sub(m, tr!("Disk temperature", "Disk तापमान"));
    let hottest = tr!("Hottest disk (automatic)", "सबसे गर्म disk (अपने आप)");
    b.check(disks, hottest, Cmd::TempDisk(String::new()), s.disk_temp_drive.is_empty());
    line(disks);
    let known = &a.snap.disk_temps;
    for (n, t) in known {
        let now = t.map_or(tr!("asleep", "सोई हुई").into(), |t| fmt::temp(Some(t)));
        b.check(disks, &format!("{n}    {now}"), Cmd::TempDisk(n.clone()), *n == s.disk_temp_drive);
    }
    if !s.disk_temp_drive.is_empty() && !known.iter().any(|(n, _)| *n == s.disk_temp_drive) {
        let n = &s.disk_temp_drive;
        let text = trf!("{n}    (not found now)", "{n}    (अभी नहीं मिली)");
        b.check(disks, &text, Cmd::TempDisk(n.clone()), true);
    } else if known.is_empty() {
        b.note(
            disks,
            if s.has(Item::DiskTemp) {
                tr!("No disk reports a temperature", "कोई disk तापमान नहीं बताती")
            } else {
                tr!("Show \"Disk temperature\" to list the disks", "Disks देखने के लिए \"Disk तापमान\" item चालू करें")
            },
        );
    }
    line(m);

    let look = sub(m, tr!("Appearance", "रूप"));
    b.plain(look, &trf!("Font... ({} {} pt)", "Font... ({} {} pt)", s.font_face, s.font_size10 as f32 / 10.0), Cmd::Font);
    let col = sub(look, tr!("Text colour", "अक्षरों का रंग"));
    b.check(col, tr!("Automatic", "अपने आप"), Cmd::TextAuto, s.text_color.is_none());
    b.check(col, tr!("Choose...", "चुनें..."), Cmd::TextColor, s.text_color.is_some());
    b.check(look, tr!("Amber and red for high values", "ज़्यादा होने पर पीला और लाल रंग"), Cmd::WarnColors, s.warn_colors);
    b.check(look, tr!("Show labels", "नाम दिखाएँ"), Cmd::Labels, s.labels);
    line(look);
    b.check(look, tr!("Speed in bytes (KB/s, MB/s)", "Speed bytes में (KB/s, MB/s)"), Cmd::Bits(false), !s.bits);
    b.check(look, tr!("Speed in bits (Kb/s, Mb/s)", "Speed bits में (Kb/s, Mb/s)"), Cmd::Bits(true), s.bits);

    let pos = sub(m, tr!("Taskbar position", "Taskbar में जगह"));
    b.check(pos, tr!("Next to the tray icons", "Tray icons के पास"), Cmd::TaskbarLeft(false), !s.taskbar_left);
    let left = tr!("Left end (if Start is in the middle)", "बाएँ छोर पर (जब Start बीच में हो)");
    b.check(pos, left, Cmd::TaskbarLeft(true), s.taskbar_left);

    let fl = sub(m, tr!("Floating window", "Floating window"));
    b.check(fl, tr!("Always on top", "हमेशा सबसे ऊपर"), Cmd::FloatTopmost, s.float_topmost);
    let full = tr!("Hide during full-screen programs", "Full-screen program के समय छिपाएँ");
    b.add(fl, full, Cmd::FloatFullscreen, s.float_hide_fullscreen, s.float_topmost);
    let click = tr!("Click-through (undo from the tray icon)", "Click आर-पार जाए (tray icon से वापस करें)");
    b.check(fl, click, Cmd::FloatClickThrough, s.float_clickthrough);
    b.check(fl, tr!("Lock position", "जगह lock करें"), Cmd::FloatLock, s.float_locked);
    b.check(fl, tr!("Transparent background", "पारदर्शी background"), Cmd::FloatTransparent, s.float_transparent);
    line(fl);
    let op = sub(fl, tr!("Opacity", "गाढ़ापन"));
    for p in (30..=100).rev().step_by(10) {
        b.check(op, &format!("{p}%"), Cmd::FloatOpacity(p), s.float_opacity == p);
    }
    let bg = tr!("Background colour...", "Background का रंग...");
    b.add(fl, bg, Cmd::FloatColor, false, !s.float_transparent);

    let iv = sub(m, tr!("Update interval", "कितनी देर में ताज़ा हो"));
    for (ms, text) in INTERVALS {
        b.check(iv, text, Cmd::Interval(ms), s.interval_ms == ms);
    }
    let la = sub(m, "Language / भाषा");
    b.check(la, tr!("Automatic (as Windows)", "अपने आप (Windows जैसी)"), Cmd::Language(Language::Auto), s.language == Language::Auto);
    b.check(la, "English", Cmd::Language(Language::English), s.language == Language::English);
    b.check(la, "हिंदी", Cmd::Language(Language::Hindi), s.language == Language::Hindi);
    line(m);

    b.plain(m, tr!("Traffic history...", "Data का इतिहास..."), Cmd::History);
    let dl = sub(m, tr!("Daily data limit", "रोज़ की data सीमा"));
    b.check(dl, tr!("No limit", "कोई सीमा नहीं"), Cmd::DataLimit(0), s.data_limit_mb == 0);
    let mut limits = DATA_LIMITS.to_vec();
    if s.data_limit_mb > 0 && !limits.contains(&s.data_limit_mb) {
        limits.push(s.data_limit_mb); // written into the file by hand
        limits.sort_unstable();
    }
    for mb in limits {
        let gb = f64::from(mb) / 1024.0;
        let text = trf!("Warn at 80% and 100% of {gb} GB", "{gb} GB के 80% और 100% पर बताएँ");
        b.check(dl, &text, Cmd::DataLimit(mb), s.data_limit_mb == mb);
    }

    let ww = sub(m, tr!("SSD write warning", "SSD लेखन चेतावनी"));
    let warn = tr!("Warn about heavy SSD writes", "SSD पर भारी लेखन की चेतावनी दें");
    b.check(ww, warn, Cmd::WriteWatch, s.write_watch);
    line(ww);
    for gb in WRITE_LIMITS {
        let text = trf!("Warn above {gb} GB per hour", "{gb} GB प्रति घंटा से ऊपर चेतावनी");
        b.add(ww, &text, Cmd::WriteLimit(gb), s.write_limit_gb == gb, s.write_watch);
    }
    line(ww);
    let ig = sub(ww, tr!("Ignored programs", "अनदेखे programs"));
    let choices = a.ignore_choices();
    if choices.is_empty() {
        b.note(ig, tr!("No writers seen yet", "अभी कोई लिखने वाला program नहीं दिखा"));
    }
    for n in choices {
        let on = s.write_ignore.contains(&n);
        b.tick_box(ig, &n, Cmd::WriteIgnore(n.clone()), on);
    }
    b.plain(ww, tr!("SSD write report...", "SSD लेखन report..."), Cmd::WriteReport);
    b.plain(m, tr!("Open Task Manager", "Task Manager खोलें"), Cmd::TaskManager);
    line(m);

    b.check(m, tr!("Start with Windows", "Windows के साथ शुरू हो"), Cmd::Autostart, win::autostart_enabled());
    b.plain(m, tr!("Open data folder", "Data folder खोलें"), Cmd::DataFolder);
    b.plain(m, tr!("About GatiMeter", "GatiMeter के बारे में"), Cmd::About);
    line(m);
    b.plain(m, tr!("Exit", "बंद करें"), Cmd::Exit);
    (m, b)
}

// -------------------------------------------------------------- showing it

thread_local! {
    /// The menu now open; empty when there is none.
    static OPEN: RefCell<Builder> = RefCell::default();
    /// A menu or one of its dialogs is open: a second one is not opened.
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

pub fn show_at_cursor() {
    if BUSY.replace(true) {
        return;
    }
    show();
    BUSY.set(false);
}

fn show() {
    let Some((menu, b, main)) = with_app(|a| {
        let (menu, b) = build(a);
        (menu, b, a.main)
    }) else {
        return;
    };
    OPEN.with_borrow_mut(|o| *o = b);
    crate::theme::sync_menus();
    let id = unsafe {
        let mut pt = POINT::default();
        GetCursorPos(&mut pt);
        SetForegroundWindow(main); // or the menu would not close on a click elsewhere
        let hook = SetWindowsHookExW(WH_MSGFILTER, Some(filter), null_mut(), GetCurrentThreadId());
        let id = TrackPopupMenuEx(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY, pt.x, pt.y, main, null());
        if !hook.is_null() {
            UnhookWindowsHookEx(hook);
        }
        PostMessageW(main, WM_NULL, 0, 0);
        DestroyMenu(menu); // and its submenus
        id
    };
    let b = OPEN.take();
    if let Some(cmd) = usize::try_from(id - 1).ok().and_then(|i| b.cmds.get(i)) {
        run(cmd.clone(), main);
    }
}

/// Runs inside the menu's own message loop. A click, Space or Enter on a tick
/// box switches it and is swallowed, so the menu stays open for the next one.
unsafe extern "system" fn filter(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == MSGF_MENU as i32 && lp != 0 {
        let msg = unsafe { &*(lp as *const MSG) };
        let key = msg.message == WM_KEYDOWN && [VK_SPACE as usize, VK_RETURN as usize].contains(&msg.wParam);
        if msg.message == WM_LBUTTONUP || key {
            let menus = OPEN.with_borrow(|o| o.sticky.clone());
            for m in menus {
                let pos = if key { highlighted(m) } else { unsafe { MenuItemFromPoint(null_mut(), m, msg.pt) } };
                if pos >= 0 && switch(m, pos) {
                    return 1;
                }
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, wp, lp) }
}

/// Place of the highlighted entry, or -1.
fn highlighted(menu: HMENU) -> i32 {
    let lit = |i: &i32| unsafe { GetMenuState(menu, *i as u32, MF_BYPOSITION) } & MF_HILITE != 0;
    (0..unsafe { GetMenuItemCount(menu) }).find(lit).unwrap_or(-1)
}

/// Switches the tick box at `pos`. False if there is none.
fn switch(menu: HMENU, pos: i32) -> bool {
    let id = unsafe { GetMenuItemID(menu, pos) };
    let cmd = OPEN.with_borrow(|o| o.cmds.get((id as usize).wrapping_sub(1)).cloned());
    let Some(cmd) = cmd.filter(Cmd::stays_open) else { return false };
    let text = with_app(|a| {
        apply(&mut a.settings, &cmd);
        a.changed();
        match &cmd {
            Cmd::Item(it) => boxed(it.name(), a.settings.has(*it)),
            Cmd::WriteIgnore(n) => boxed(n, a.settings.write_ignore.contains(n)),
            _ => String::new(),
        }
    });
    crate::arrange::refresh();
    if let Some(text) = text {
        let text = wide(&text);
        unsafe {
            let mut mii: MENUITEMINFOW = std::mem::zeroed();
            mii.cbSize = size_of::<MENUITEMINFOW>() as u32;
            mii.fMask = MIIM_STRING;
            mii.dwTypeData = text.as_ptr().cast_mut();
            SetMenuItemInfoW(menu, id, 0, &mii);
            EnumThreadWindows(GetCurrentThreadId(), Some(repaint_menu), 0);
        }
    }
    true
}

/// Redraws the open menu windows so the new tick shows.
unsafe extern "system" fn repaint_menu(hwnd: HWND, _: LPARAM) -> windows_sys::core::BOOL {
    if win::class_name(hwnd) == "#32768" {
        unsafe { InvalidateRect(hwnd, null(), 1) };
    }
    1
}

// ------------------------------------------------------------- running it

const HISTORY: Page = Page {
    title: || tr!("Traffic history", "Data का इतिहास"),
    tabs: &[26, 42, 58, 74],
    text: || with_app(|a| a.history_report()),
};

const WRITES: Page = Page {
    title: || tr!("SSD write report", "SSD लेखन report"),
    tabs: &[42, 57, 73, 88],
    text: || with_app(|a| a.write_report()),
};

pub fn open_history() {
    textwin::show(HISTORY);
}

pub fn open_write_report() {
    textwin::show(WRITES);
}

/// Changes a setting. False for a command that is not a setting.
fn apply(s: &mut Settings, cmd: &Cmd) -> bool {
    fn flip(b: &mut bool) {
        *b = !*b;
    }
    match cmd {
        Cmd::ShowTaskbar => flip(&mut s.show_taskbar),
        Cmd::ShowFloat => flip(&mut s.show_floating),
        Cmd::ShowTray => flip(&mut s.show_tray_icon),
        Cmd::Item(it) => s.set_item(*it, !s.has(*it)),
        Cmd::Adapter(n) => s.adapter = n.clone(),
        Cmd::TempDisk(n) => s.disk_temp_drive = n.clone(),
        Cmd::Bits(on) => s.bits = *on,
        Cmd::Labels => flip(&mut s.labels),
        Cmd::WarnColors => flip(&mut s.warn_colors),
        Cmd::TaskbarLeft(on) => s.taskbar_left = *on,
        Cmd::FloatTopmost => flip(&mut s.float_topmost),
        Cmd::FloatClickThrough => flip(&mut s.float_clickthrough),
        Cmd::FloatLock => flip(&mut s.float_locked),
        Cmd::FloatTransparent => flip(&mut s.float_transparent),
        Cmd::FloatFullscreen => flip(&mut s.float_hide_fullscreen),
        Cmd::FloatOpacity(p) => s.float_opacity = *p,
        Cmd::TextAuto => s.text_color = None,
        Cmd::Interval(ms) => s.interval_ms = *ms,
        Cmd::Language(l) => s.language = *l,
        Cmd::DataLimit(mb) => s.data_limit_mb = *mb,
        Cmd::WriteWatch => flip(&mut s.write_watch),
        Cmd::WriteLimit(gb) => s.write_limit_gb = *gb,
        Cmd::WriteIgnore(n) => match s.write_ignore.iter().position(|x| x == n) {
            Some(i) => {
                s.write_ignore.remove(i);
            }
            None => s.write_ignore.push(n.clone()),
        },
        _ => return false,
    }
    true
}

/// Changes the settings outside any dialog; dialogs pump messages that need
/// the app state, so it must not be in use while they are open.
fn change(f: impl FnOnce(&mut Settings)) {
    with_app(|a| {
        f(&mut a.settings);
        a.changed();
    });
}

fn run(cmd: Cmd, main: HWND) {
    let Some(s) = with_app(|a| a.settings.clone()) else { return };
    match cmd {
        Cmd::Font => {
            if let Some((face, size10, bold)) = choose_font(main, &s) {
                change(|s| (s.font_face, s.font_size10, s.font_bold) = (face, size10, bold));
            }
        }
        Cmd::TextColor => {
            if let Some(c) = choose_color(main, s.text_color.unwrap_or(0x00FF_FFFF)) {
                change(|s| s.text_color = Some(c));
            }
        }
        Cmd::FloatColor => {
            if let Some(c) = choose_color(main, s.float_bg) {
                change(|s| s.float_bg = c);
            }
        }
        Cmd::Arrange => crate::arrange::show(),
        Cmd::History => open_history(),
        Cmd::WriteReport => open_write_report(),
        Cmd::TaskManager => win::open_task_manager(),
        Cmd::Autostart => {
            if !win::set_autostart(!win::autostart_enabled()) {
                let text = tr!("Could not change the Windows start-up entry.", "Windows की start-up सूची नहीं बदली जा सकी।");
                win::message_box(main, text, "GatiMeter");
            }
        }
        Cmd::DataFolder => {
            if let Some(d) = with_app(|a| a.dir.to_string_lossy().into_owned()) {
                win::shell_open(&d);
            }
        }
        Cmd::About => {
            let dir = with_app(|a| a.dir.display().to_string()).unwrap_or_default();
            win::message_box(main, &about_text(&dir), tr!("About GatiMeter", "GatiMeter के बारे में"));
        }
        Cmd::Exit => unsafe {
            PostMessageW(main, WM_CLOSE, 0, 0);
        },
        cmd => {
            change(|s| {
                apply(s, &cmd);
            });
            if let Cmd::Language(l) = cmd {
                lang::set(l);
                crate::arrange::close();
                with_app(|a| a.render());
            }
            crate::arrange::refresh();
        }
    }
}

fn about_text(dir: &str) -> String {
    let v = win::VERSION;
    trf!(
        "GatiMeter {v}\n\nNetwork speed and system load on the Windows taskbar.\n\nNo kernel driver: every value comes from user-mode Windows interfaces (network and performance counters, the display driver's own GPU data and the storage temperature query).\n\nCPU temperature comes from the ACPI thermal zone. Many PCs report a fixed value there, so treat it as approximate.\n\nThe SSD write warning compares each program's write counter with what the SSDs really wrote. It only reads and warns; it never stops a program or deletes anything.\n\nLicence: GPL-3.0-or-later.\nData folder: {dir}",
        "GatiMeter {v}\n\nWindows taskbar पर network speed और system का load।\n\nकोई kernel driver नहीं: हर मान Windows के अपने user-mode interfaces से आता है (network और performance counters, display driver का GPU data और storage का तापमान)।\n\nCPU तापमान ACPI thermal zone से आता है। कई PC वहाँ एक ही तय मान देते हैं, इसलिए इसे लगभग मानें।\n\nSSD लेखन चेतावनी हर program के write counter की तुलना SSD पर असल में लिखे गए data से करती है। यह सिर्फ़ पढ़ती और बताती है; न किसी program को रोकती है, न कुछ मिटाती है।\n\nLicence: GPL-3.0-or-later.\nData folder: {dir}"
    )
}

fn choose_font(owner: HWND, s: &Settings) -> Option<(String, i32, bool)> {
    unsafe {
        let dc = GetDC(null_mut());
        let dpi = GetDeviceCaps(dc, LOGPIXELSY as _).max(96);
        ReleaseDC(null_mut(), dc);
        let mut lf: LOGFONTW = std::mem::zeroed();
        lf.lfHeight = -((s.font_size10 * dpi + 360) / 720);
        lf.lfWeight = if s.font_bold { 700 } else { 400 };
        win::put_wide(&mut lf.lfFaceName, &s.font_face);
        let mut cf: CHOOSEFONTW = std::mem::zeroed();
        cf.lStructSize = size_of::<CHOOSEFONTW>() as u32;
        cf.hwndOwner = owner;
        cf.lpLogFont = &mut lf;
        cf.Flags = CF_SCREENFONTS | CF_INITTOLOGFONTSTRUCT | CF_NOVERTFONTS | CF_LIMITSIZE;
        (cf.nSizeMin, cf.nSizeMax) = (6, 36);
        if ChooseFontW(&mut cf) == 0 {
            return None;
        }
        let face = win::from_wide(&lf.lfFaceName);
        (!face.is_empty()).then(|| (face, cf.iPointSize.clamp(60, 360), lf.lfWeight >= 600))
    }
}

fn choose_color(owner: HWND, initial: u32) -> Option<u32> {
    let mut custom = [0x00FF_FFFFu32; 16];
    unsafe {
        let mut cc: CHOOSECOLORW = std::mem::zeroed();
        cc.lStructSize = size_of::<CHOOSECOLORW>() as u32;
        cc.hwndOwner = owner;
        cc.rgbResult = initial;
        cc.lpCustColors = custom.as_mut_ptr();
        cc.Flags = CC_RGBINIT | CC_FULLOPEN;
        (ChooseColorW(&mut cc) != 0).then_some(cc.rgbResult)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_change_the_right_setting() {
        let mut s = Settings::default();
        for (cmd, check) in [
            (Cmd::Item(Item::Gpu), (|s| s.has(Item::Gpu)) as fn(&Settings) -> bool),
            (Cmd::Item(Item::Gpu), |s| !s.has(Item::Gpu)),
            (Cmd::Adapter("Wi-Fi".into()), |s| s.adapter == "Wi-Fi"),
            (Cmd::DataLimit(1536), |s| s.data_limit_mb == 1536),
            (Cmd::WriteIgnore("a.exe".into()), |s| s.write_ignore == ["a.exe"]),
            (Cmd::WriteIgnore("a.exe".into()), |s| s.write_ignore.is_empty()),
            (Cmd::FloatOpacity(70), |s| s.float_opacity == 70),
        ] {
            assert!(apply(&mut s, &cmd));
            assert!(check(&s), "{cmd:?}");
        }
        let before = s.clone();
        assert!(!apply(&mut s, &Cmd::Exit) && !apply(&mut s, &Cmd::Nothing));
        assert_eq!(s, before);
    }

    #[test]
    fn only_tick_boxes_stay_open() {
        assert!(Cmd::Item(Item::Up).stays_open() && Cmd::WriteIgnore(String::new()).stays_open());
        assert!(!Cmd::Exit.stays_open() && !Cmd::ShowFloat.stays_open());
    }
}
