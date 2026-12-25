//! Program state, the hidden main window and the message loop.
//!
//! All state lives in one `App` on the window thread. Window procedures reach
//! it through `with_app`, which gives `None` instead of failing when a message
//! arrives while the state is in use.

use std::cell::RefCell;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Controls::{ICC_WIN95_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, MSG, PBT_APMSUSPEND,
    PostQuitMessage, RegisterWindowMessageW, SetTimer, TranslateMessage, WM_CLOSE, WM_CONTEXTMENU, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_ENDSESSION, WM_POWERBROADCAST, WM_QUERYENDSESSION, WM_SETTINGCHANGE, WM_TIMER,
    WS_EX_TOOLWINDOW, WS_POPUP,
};

use crate::bar::Bar;
use crate::config::{self, Item, Settings};
use crate::draw::{Cell, Level};
use crate::float::Float;
use crate::fmt;
use crate::sampler::{self, SamplerHandle, Snapshot, WM_APP_SNAPSHOT};
use crate::tray::{
    NIN_BALLOONHIDE, NIN_BALLOONTIMEOUT, NIN_BALLOONUSERCLICK, NIN_KEYSELECT, NIN_SELECT, Tooltip, Tray, WM_APP_TRAY,
};
use crate::usage::{self, LimitWatch, Usage};
use crate::win::{self, Date, hinstance, wide};
use crate::writes::{self, Alarms, Summary};

const MAIN_CLASS: &str = "GatiMeter.Main";
const TIMER: usize = 1;
const SAVE_EVERY: Duration = Duration::from_secs(300);
const MB: u64 = 1 << 20;

static TASKBAR_CREATED: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Runs `f` on the app state, or gives `None` if it is in use or gone.
pub fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

/// What the last notification was about, for a click on it.
#[derive(Clone, Copy, PartialEq)]
enum Notice {
    Writes,
    Data,
}

pub struct App {
    pub main: HWND,
    pub dir: PathBuf,
    pub settings: Settings,
    pub snap: Snapshot,
    usage: Usage,
    limit: LimitWatch,
    today: Date,
    bar: Option<Bar>,
    float: Option<Float>,
    tray: Tray,
    tip: Tooltip,
    sampler: SamplerHandle,
    light_taskbar: bool,
    last_save: Instant,
    /// Latest SSD write summary (while the watch is on).
    writes: Option<Summary>,
    alarms: Alarms,
    /// The notification now shown; it keeps a hidden tray icon visible.
    notice: Option<Notice>,
}

fn sampler_config(s: &Settings) -> sampler::Config {
    sampler::Config {
        interval_ms: s.interval_ms,
        adapter: s.adapter.clone(),
        gpu: s.has(Item::Gpu),
        disk: s.has(Item::Disk),
        cpu_temp: s.has(Item::CpuTemp),
        gpu_temp: s.has(Item::GpuTemp),
        disk_temp: s.has(Item::DiskTemp),
        disk_temp_drive: s.disk_temp_drive.clone(),
        write_watch: s.write_watch,
    }
}

pub fn run(dir: PathBuf) {
    unsafe {
        let icc =
            INITCOMMONCONTROLSEX { dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_WIN95_CLASSES };
        InitCommonControlsEx(&icc);
        TASKBAR_CREATED.store(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()), Ordering::Relaxed);
    }
    win::register_class(MAIN_CLASS, Some(main_proc), 0, null_mut());
    crate::bar::register();
    crate::float::register();
    crate::textwin::register();
    crate::arrange::register();

    // Hidden, but top-level: owns the menu and the tray icon and hears the
    // "TaskbarCreated" broadcast after Explorer restarts.
    let main = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            wide(MAIN_CLASS).as_ptr(),
            wide("GatiMeter").as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinstance(),
            null(),
        )
    };
    if main.is_null() {
        return;
    }
    let settings = Settings::load(&dir.join(config::FILE));
    let app = App {
        main,
        usage: Usage::load(dir.join(usage::FILE)),
        dir,
        snap: Snapshot::default(),
        limit: LimitWatch::default(),
        today: Date::today(),
        bar: None,
        float: None,
        tray: Tray::new(main),
        tip: Tooltip::new(main),
        sampler: SamplerHandle::start(sampler_config(&settings), main),
        light_taskbar: win::light_taskbar(),
        last_save: Instant::now(),
        writes: None,
        alarms: Alarms::default(),
        notice: None,
        settings,
    };
    APP.set(Some(app));
    with_app(|a| a.apply());
    unsafe { SetTimer(main, TIMER, 500, None) };

    let mut msg: MSG = unsafe { std::mem::zeroed() };
    while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
        if crate::arrange::pre_translate(&msg) || crate::textwin::pre_translate(&msg) {
            continue;
        }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

impl App {
    // ---- the windows follow the settings

    /// Saves the settings and brings every window in line with them.
    pub fn changed(&mut self) {
        let _ = self.settings.save(&self.dir.join(config::FILE));
        self.apply();
    }

    fn apply(&mut self) {
        self.sampler.set(sampler_config(&self.settings));
        if !self.settings.write_watch {
            self.writes = None;
        }
        self.sync_bar();
        if !self.settings.show_floating {
            if let Some(f) = self.float.take() {
                self.tip.remove(f.hwnd);
            }
        } else if let Some(f) = &mut self.float {
            f.apply_style(&self.settings);
        } else if let Some(f) = Float::create(&self.settings) {
            self.tip.add(f.hwnd);
            self.float = Some(f);
        }
        self.sync_tray();
        self.render();
        if let Some(f) = &mut self.float {
            f.sync_visibility(&self.settings);
        }
    }

    /// Creates the taskbar readout when it is wanted and Explorer is ready.
    /// True when a new one was made.
    fn sync_bar(&mut self) -> bool {
        let want = self.settings.show_taskbar;
        if self.bar.as_ref().is_some_and(|b| !want || !b.alive())
            && let Some(b) = self.bar.take()
        {
            self.tip.remove(b.hwnd);
        }
        if want && self.bar.is_none() {
            self.bar = Bar::create();
            if let Some(b) = &self.bar {
                self.tip.add(b.hwnd);
                return true;
            }
        }
        false
    }

    /// True when no readout can be right-clicked, so the tray icon must stay.
    pub fn tray_forced(&self) -> bool {
        let floating = self.float.is_some() && !self.settings.float_clickthrough;
        self.bar.is_none() && !floating
    }

    fn sync_tray(&mut self) {
        let need = self.settings.show_tray_icon || self.tray_forced() || self.notice.is_some();
        self.tray.set_visible(need);
    }

    /// Rows per column of the main readout, for the "Arrange items" window.
    pub fn layout_rows(&self) -> usize {
        match &self.bar {
            Some(b) => b.rows,
            None if self.settings.show_floating => usize::MAX,
            None => 2,
        }
    }

    pub fn render(&mut self) {
        let cells = cells(&self.settings, &self.snap);
        if let Some(b) = &mut self.bar {
            b.update(&cells, &self.settings, self.light_taskbar);
        }
        if let Some(f) = &mut self.float {
            f.update(&cells, &self.settings);
        }
        self.tip.set_text(&self.tooltip_text());
        let (n, bits) = (&self.snap, self.settings.bits);
        self.tray.set_tip(format!(
            "GatiMeter\n↑ {}   ↓ {}\nCPU {}   RAM {}",
            fmt::speed(n.net.up_bps, bits),
            fmt::speed(n.net.down_bps, bits),
            fmt::percent(n.cpu),
            fmt::percent(n.mem)
        ));
    }

    // ---- events

    fn on_snapshots(&mut self) {
        let mut snaps = self.sampler.drain();
        let today = Date::today();
        if today != self.today {
            let _ = self.usage.save();
            self.today = today;
        }
        for s in &mut snaps {
            self.usage.add(today, s.net.delta);
            if let Some(w) = s.writes.take().filter(|_| self.settings.write_watch) {
                self.writes = Some(w);
                self.check_writes();
            }
        }
        let Some(last) = snaps.pop() else { return };
        self.snap = last;
        self.check_data_limit();
        if self.last_save.elapsed() >= SAVE_EVERY {
            self.last_save = Instant::now();
            let _ = self.usage.save();
        }
        self.render();
    }

    /// Twice a second: Explorer may have moved things, a full-screen program
    /// may have come or gone, and at sign-in the taskbar may not be ready yet.
    fn on_timer(&mut self) {
        if self.sync_bar() {
            self.render();
        }
        if let Some(b) = &mut self.bar {
            b.place(&self.settings);
        }
        if let Some(f) = &mut self.float {
            f.sync_visibility(&self.settings);
        }
        self.sync_tray();
    }

    fn check_writes(&mut self) {
        let Some(s) = &self.writes else { return };
        let cfg = &self.settings;
        let alerts = self.alarms.check(s, cfg.write_limit_gb, &cfg.write_ignore, Instant::now());
        if alerts.is_empty() {
            return;
        }
        let when = win::now_text();
        for a in &alerts {
            let _ = writes::log_alert(&self.dir, &when, &a.writer, s);
        }
        let (title, text) = writes::alert_text(&alerts, s);
        self.notify(Notice::Writes, &title, &text);
    }

    fn check_data_limit(&mut self) {
        let limit = u64::from(self.settings.data_limit_mb) * MB;
        let used = self.usage.day(self.today).total();
        let Some(level) = self.limit.check(self.today, used, limit) else { return };
        let title = if level >= 100 {
            tr!("Daily data limit reached", "आज की data सीमा पूरी हुई")
        } else {
            tr!("Daily data limit is near", "आज की data सीमा पास है")
        };
        let (used, limit) = (fmt::bytes(used), fmt::bytes(limit));
        let text = trf!("Used today: {used} of {limit}.", "आज का उपयोग: {limit} में से {used}।");
        self.notify(Notice::Data, title, &text);
    }

    fn notify(&mut self, what: Notice, title: &str, text: &str) {
        self.notice = Some(what);
        self.sync_tray();
        self.tray.balloon(title, text);
    }

    /// The notification was clicked, closed or timed out.
    fn notice_done(&mut self) -> Option<Notice> {
        let n = self.notice.take();
        self.sync_tray();
        n
    }

    pub fn float_dropped(&mut self) {
        if let Some(f) = &self.float {
            self.settings.float_pos = Some(f.dropped());
            let _ = self.settings.save(&self.dir.join(config::FILE));
        }
    }

    fn theme_changed(&mut self) {
        self.light_taskbar = win::light_taskbar();
        self.render();
    }

    fn display_changed(&mut self) {
        self.tray.reload_icon();
        self.render();
        if let Some(f) = &self.float {
            f.restore(&self.settings);
        }
    }

    fn explorer_restarted(&mut self) {
        self.tray.forget();
        self.apply();
    }

    fn save_all(&mut self) {
        let _ = self.usage.save();
        let _ = self.settings.save(&self.dir.join(config::FILE));
    }

    fn shutdown(&mut self) {
        self.sampler.stop();
        for s in self.sampler.drain() {
            self.usage.add(self.today, s.net.delta);
        }
        self.save_all();
        // The windows and the icon go when `self` is dropped.
    }

    // ---- texts

    fn network(&self) -> String {
        let auto = tr!("Automatic", "अपने आप");
        match (&self.settings.adapter, &self.snap.net.measured) {
            (a, _) if !a.is_empty() => a.clone(),
            (_, m) if m.is_empty() => format!("{auto} ({})", tr!("no connected adapter", "कोई adapter जुड़ा नहीं है")),
            (_, m) => format!("{auto} ({})", m.join(", ")),
        }
    }

    pub fn history_report(&self) -> String {
        self.usage.report(self.today, &self.network(), u64::from(self.settings.data_limit_mb) * MB)
    }

    pub fn write_report(&self) -> String {
        let s = &self.settings;
        writes::report(self.writes.as_ref(), s.write_watch, s.write_limit_gb, &s.write_ignore, &self.dir)
    }

    pub fn ignore_choices(&self) -> Vec<String> {
        writes::ignore_choices(self.writes.as_ref(), &self.settings.write_ignore, &self.dir, 20)
    }

    fn tooltip_text(&self) -> String {
        let (n, bits) = (&self.snap, self.settings.bits);
        let mut t = vec![format!("{}: {}", tr!("Network", "नेटवर्क"), self.network())];
        t.push(format!("↑ {}    ↓ {}", fmt::speed(n.net.up_bps, bits), fmt::speed(n.net.down_bps, bits)));
        let day = self.usage.day(self.today);
        let month = self.usage.month(self.today.y, self.today.m);
        for (name, v) in [(tr!("Today", "आज"), day), (tr!("This month", "इस महीने"), month)] {
            t.push(format!("{name}: ↑ {}  ↓ {}", fmt::bytes(v.up), fmt::bytes(v.down)));
        }
        if self.settings.data_limit_mb > 0 {
            let limit = u64::from(self.settings.data_limit_mb) * MB;
            let (used, of) = (fmt::bytes(day.total()), fmt::bytes(limit));
            t.push(format!("{}: {used} / {of}", tr!("Daily data limit", "रोज़ की data सीमा")));
        }
        let with_temp = |c: Option<f32>, note: &str| {
            c.map_or(String::new(), |c| format!("    {}{note}", fmt::temp(Some(c))))
        };
        let approx = tr!(" (ACPI, approximate)", " (ACPI, लगभग)");
        t.push(format!("CPU: {}{}", fmt::percent(n.cpu), with_temp(n.cpu_temp, approx)));
        t.push(format!(
            "Memory: {} / {} ({})",
            fmt::bytes(n.mem_used),
            fmt::bytes(n.mem_total),
            fmt::percent(n.mem)
        ));
        if n.gpu.is_some() || n.gpu_temp.is_some() {
            t.push(format!("GPU: {}{}", fmt::percent(n.gpu), with_temp(n.gpu_temp, "")));
        }
        if n.disk.is_some() || n.disk_temp.is_some() {
            t.push(format!("Disk: {}{}", fmt::percent(n.disk), with_temp(n.disk_temp, "")));
        }
        for (name, c) in n.disk_temps.iter().filter(|_| n.disk_temps.len() > 1) {
            let mark = if *name == self.settings.disk_temp_drive { "  ✓" } else { "" };
            let now = c.map_or(tr!("asleep", "सोई हुई").into(), |c| fmt::temp(Some(c)));
            t.push(format!("    {name}: {now}{mark}"));
        }
        t.join("\r\n")
    }
}

/// The readout's cells for the shown items.
fn cells(s: &Settings, n: &Snapshot) -> Vec<Cell> {
    let speed = |v| (fmt::speed(v, s.bits), fmt::speed_template(s.bits), Level::Normal);
    let load = |v| (fmt::percent(v), "100%", Level::of(v, 90.0, 101.0));
    let temp = |v, warm, hot| (fmt::temp(v), "100°C", Level::of(v, warm, hot));
    let one = |&it: &Item| {
        let (value, template, level) = match it {
            Item::Up => speed(n.net.up_bps),
            Item::Down => speed(n.net.down_bps),
            Item::Cpu => load(n.cpu),
            Item::Mem => load(n.mem),
            Item::Gpu => load(n.gpu),
            Item::Disk => load(n.disk),
            Item::CpuTemp => temp(n.cpu_temp, 85.0, 95.0),
            Item::GpuTemp => temp(n.gpu_temp, 80.0, 90.0),
            Item::DiskTemp => temp(n.disk_temp, 60.0, 70.0),
        };
        let label = if s.labels || it.always_labelled() { it.label() } else { "" };
        Cell { label, value, template, level: if s.warn_colors { level } else { Level::Normal } }
    };
    s.items.iter().map(one).collect()
}

unsafe extern "system" fn main_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_APP_SNAPSHOT => {
            with_app(|a| a.on_snapshots());
        }
        WM_APP_TRAY => match lp as u32 & 0xFFFF {
            WM_CONTEXTMENU | NIN_SELECT | NIN_KEYSELECT => crate::menu::show_at_cursor(),
            NIN_BALLOONUSERCLICK => match with_app(|a| a.notice_done()).flatten() {
                Some(Notice::Data) => crate::menu::open_history(),
                Some(Notice::Writes) => crate::menu::open_write_report(),
                None => {}
            },
            NIN_BALLOONTIMEOUT | NIN_BALLOONHIDE => {
                with_app(|a| a.notice_done());
            }
            _ => {}
        },
        WM_TIMER if wp == TIMER => {
            with_app(|a| a.on_timer());
        }
        WM_SETTINGCHANGE => {
            with_app(|a| a.theme_changed());
        }
        WM_DISPLAYCHANGE => {
            with_app(|a| a.display_changed());
        }
        WM_QUERYENDSESSION => return 1,
        WM_ENDSESSION if wp != 0 => {
            with_app(|a| a.save_all());
        }
        WM_POWERBROADCAST => {
            if wp as u32 == PBT_APMSUSPEND {
                with_app(|a| a.save_all());
            }
            return 1;
        }
        WM_CLOSE => unsafe {
            DestroyWindow(hwnd);
        },
        WM_DESTROY => {
            // Taken out first: dropping the windows sends messages here again.
            let app = APP.with(|c| c.try_borrow_mut().ok().and_then(|mut a| a.take()));
            if let Some(mut a) = app {
                a.shutdown();
            }
            unsafe { PostQuitMessage(0) };
        }
        m if m != 0 && m == TASKBAR_CREATED.load(Ordering::Relaxed) => {
            with_app(|a| a.explorer_restarted());
        }
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_follow_the_settings() {
        let mut s = Settings::default();
        s.set_item(Item::DiskTemp, true);
        s.set_item(Item::Up, false);
        let n = Snapshot { cpu: Some(97.0), mem: Some(50.0), disk_temp: Some(72.0), ..Snapshot::default() };
        let c = cells(&s, &n);
        let texts: Vec<(&str, &str)> = c.iter().map(|c| (c.label, c.value.as_str())).collect();
        assert_eq!(texts, [("↓", "0 B/s"), ("CPU", "97%"), ("RAM", "50%"), ("Disk°", "72°C")]);
        assert_eq!(c.iter().map(|c| c.level).collect::<Vec<_>>(), [
            Level::Normal,
            Level::Warm,
            Level::Normal,
            Level::Hot
        ]);
        s.labels = false;
        s.warn_colors = false;
        let c = cells(&s, &n);
        assert_eq!((c[0].label, c[1].label), ("↓", ""));
        assert!(c.iter().all(|c| c.level == Level::Normal));
    }

    #[test]
    fn only_shown_items_are_read() {
        let mut s = Settings::default();
        assert!(!sampler_config(&s).gpu_temp && !sampler_config(&s).disk);
        s.set_item(Item::GpuTemp, true);
        assert!(sampler_config(&s).gpu_temp);
    }
}
