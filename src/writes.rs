//! SSD write watch: finds a program that keeps writing a lot to the SSDs, the
//! way some display drivers have done with a log file rewritten over and over.
//!
//! Without admin rights Windows tells neither which file a program writes nor
//! how much of its writing reaches a disk, so two numbers are compared: every
//! process's write counter (`procs`; it also counts pipes and some network
//! traffic) and what the SSDs really wrote (PDH `Disk Write Bytes/sec`).
//!
//! The readings form 10-second steps; the last 90 (15 minutes) are kept. The
//! processes of one program are added up, so a program that works through many
//! or short-lived processes is seen as one writer (`svchost.exe` stays split:
//! its processes are unrelated services).
//!
//! The SSD bytes of each step are then shared out among the *steady* writers,
//! the most believable first: a counter that stays within the SSD total goes
//! before one that runs above it, a bigger writer before a smaller one. A
//! writer takes `min(its bytes, what is left)` from each step, but only if its
//! bytes fit what is left (at most twice that plus 1 MB) in three of four of
//! its steps. What it took is its estimated share of the SSD writes.
//!
//! Steady means: wrote something in at least two of every three minutes, with
//! no single minute holding more than half of its bytes. A service that
//! rewrites a log every half minute counts; one big file copy does not.

use std::cmp::Reverse;
use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::SystemInformation::GetSystemTimeAsFileTime;

use crate::fmt;
use crate::procs::{LAST_KERNEL_PID, Proc, ProcReader};
use crate::store;

const STEP: Duration = Duration::from_secs(10);
const WINDOW_STEPS: usize = 90;
const STEPS_PER_MINUTE: usize = 6;
/// A longer step means the PC slept: start over.
const MAX_STEP: Duration = Duration::from_secs(60);
/// Writers kept in a summary, busiest first.
const TOP: usize = 12;
pub const GB: u64 = 1 << 30;

pub const LOG_FILE: &str = "write_alerts.csv";
const LOG_HEADER: &str = "time,process,pid,process_bytes,ssd_share_bytes,ssd_bytes,seconds\r\n";

/// Now, in the unit of `Proc::started`.
pub fn filetime_now() -> i64 {
    let mut f = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    unsafe { GetSystemTimeAsFileTime(&mut f) };
    (i64::from(f.dwHighDateTime) << 32) | i64::from(f.dwLowDateTime)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Writer {
    pub name: String,
    /// The process that wrote most.
    pub pid: u32,
    /// How many processes were added up.
    pub processes: usize,
    /// Write I/O counted in the window.
    pub bytes: u64,
    /// Minutes of the window in which it wrote anything.
    pub minutes: usize,
    /// Estimated part of the SSD writes that came from it (0: not a steady
    /// writer, or its counter does not match the SSD writes).
    pub share: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub secs: f64,
    pub steps: usize,
    /// True once the window covers all 15 minutes.
    pub full: bool,
    /// Bytes the watched disks wrote in the window.
    pub disk: u64,
    /// The watched disks, as performance-counter names ("0 C:").
    pub disks: Vec<String>,
    pub top: Vec<Writer>,
}

// ----------------------------------------------------------------- the window

struct Step {
    secs: f64,
    disk: u64,
    /// (program key, pid, bytes) of every process that wrote in this step.
    wrote: Vec<(String, u32, u64)>,
}

/// Processes with one key are one writer.
fn program_key(p: &Proc) -> String {
    let name = p.name.to_lowercase();
    if name == "svchost.exe" || name.is_empty() { format!("{name}#{}", p.pid) } else { name }
}

struct Window {
    cap: usize,
    steps: VecDeque<Step>,
    /// Counters at the end of the newest step.
    prev: HashMap<(u32, i64), u64>,
    /// When the newest step ended.
    since: i64,
    /// Key -> name as Windows spells it.
    names: HashMap<String, String>,
}

impl Window {
    /// Starts with the counters as they are now.
    fn new(cap: usize, now: &[Proc], at: i64) -> Window {
        let mut w = Window { cap, steps: VecDeque::new(), prev: HashMap::new(), since: at, names: HashMap::new() };
        w.remember(now, at);
        w
    }

    fn remember(&mut self, now: &[Proc], at: i64) {
        self.prev = now.iter().map(|p| ((p.pid, p.started), p.written)).collect();
        self.since = at;
    }

    /// Adds a step `secs` long, ending at `at`, in which the disks wrote `disk`
    /// bytes. A process that started during the step counts with all it wrote;
    /// one that only now became visible counts from here on.
    fn push(&mut self, secs: f64, disk: u64, now: &[Proc], at: i64) {
        let mut wrote = Vec::new();
        for p in now {
            let bytes = match self.prev.get(&(p.pid, p.started)) {
                Some(before) => p.written.saturating_sub(*before),
                None if p.started >= self.since => p.written,
                None => 0,
            };
            if bytes > 0 {
                let key = program_key(p);
                self.names.entry(key.clone()).or_insert_with(|| p.name.clone());
                wrote.push((key, p.pid, bytes));
            }
        }
        self.remember(now, at);
        self.steps.push_back(Step { secs, disk, wrote });
        if self.steps.len() > self.cap {
            self.steps.pop_front();
        }
    }

    fn summary(&self) -> Summary {
        // Per program: bytes per step, and bytes per process.
        #[derive(Default)]
        struct Acc {
            steps: Vec<u64>,
            pids: HashMap<u32, u64>,
        }
        let n = self.steps.len();
        let mut per: HashMap<&str, Acc> = HashMap::new();
        for (i, s) in self.steps.iter().enumerate() {
            for (key, pid, bytes) in &s.wrote {
                let a = per.entry(key).or_default();
                a.steps.resize(n, 0);
                a.steps[i] += bytes;
                *a.pids.entry(*pid).or_default() += bytes;
            }
        }
        let mut all: Vec<(Writer, Vec<u64>)> = per
            .into_iter()
            .map(|(key, a)| {
                let w = Writer {
                    name: self.names.get(key).cloned().unwrap_or_default(),
                    pid: a.pids.iter().max_by_key(|(pid, b)| (**b, Reverse(**pid))).map_or(0, |(p, _)| *p),
                    processes: a.pids.len(),
                    bytes: a.steps.iter().sum(),
                    minutes: per_minute(&a.steps).iter().filter(|&&b| b > 0).count(),
                    share: 0,
                };
                (w, a.steps)
            })
            .collect();
        let disk: Vec<u64> = self.steps.iter().map(|s| s.disk).collect();
        share_out(&mut all, &disk);
        let mut top: Vec<Writer> = all.into_iter().map(|(w, _)| w).collect();
        top.sort_by(|a, b| (b.share, b.bytes, &a.name).cmp(&(a.share, a.bytes, &b.name)));
        top.truncate(TOP);
        Summary {
            secs: self.steps.iter().map(|s| s.secs).sum(),
            steps: n,
            full: n >= self.cap,
            disk: disk.iter().sum(),
            disks: Vec::new(),
            top,
        }
    }
}

fn per_minute(steps: &[u64]) -> Vec<u64> {
    steps.chunks(STEPS_PER_MINUTE).map(|m| m.iter().sum()).collect()
}

fn steady(steps: &[u64]) -> bool {
    let m = per_minute(steps);
    let active = m.iter().filter(|&&b| b > 0).count();
    let total: u64 = m.iter().sum();
    let biggest = m.iter().copied().max().unwrap_or(0);
    total > 0 && active * 3 >= m.len() * 2 && biggest.saturating_mul(2) <= total
}

/// Bytes written in one step can have reached the disk when they are at most
/// twice what is left plus 1 MB. The slack covers writes the cache flushed a
/// moment later and rewrites it absorbed; pipe traffic does not fit.
fn fits(bytes: u64, left: u64) -> bool {
    bytes <= left.saturating_mul(2).saturating_add(1 << 20)
}

/// Fills `share` of the steady writers; see the module notes.
fn share_out(all: &mut [(Writer, Vec<u64>)], disk: &[u64]) {
    let mut order: Vec<usize> =
        (0..all.len()).filter(|&k| all[k].0.pid > LAST_KERNEL_PID && steady(&all[k].1)).collect();
    order.sort_by_key(|&k| {
        let (w, steps) = &all[k];
        let overshoot: u64 = steps.iter().zip(disk).map(|(b, d)| b.saturating_sub(*d)).sum();
        (overshoot, Reverse(w.bytes), w.pid)
    });
    let mut left = disk.to_vec();
    for k in order {
        let (w, steps) = &mut all[k];
        let active = steps.iter().filter(|&&b| b > 0).count();
        let fit = steps.iter().zip(&left).filter(|(b, l)| **b > 0 && fits(**b, **l)).count();
        if fit * 4 < active * 3 {
            continue;
        }
        for (b, l) in steps.iter().zip(&mut left) {
            let take = (*b).min(*l);
            *l -= take;
            w.share += take;
        }
    }
}

/// `bytes` written in `secs` seconds, scaled to one hour.
pub fn per_hour(bytes: u64, secs: f64) -> u64 {
    if secs > 0.0 { (bytes as f64 * 3600.0 / secs) as u64 } else { 0 }
}

impl Summary {
    /// Writers whose estimated share over the full window reaches the limit.
    pub fn suspects(&self, limit_per_hour: u64) -> impl Iterator<Item = &Writer> {
        let need = ((limit_per_hour as f64 * self.secs / 3600.0) as u64).max(1);
        self.top.iter().filter(move |w| self.full && w.share >= need)
    }
}

// ------------------------------------------------------------ the live watch

/// The leading disk number of a `\PhysicalDisk` instance ("1 D: E:" -> 1).
fn disk_number(instance: &str) -> Option<u32> {
    instance.split_whitespace().next()?.parse().ok()
}

/// The disks to add up: the SSDs, or every disk when there is none.
/// `_Total` is never included.
fn watched<'a>(rates: &'a [(String, f64)], ssds: &[u32]) -> Vec<&'a (String, f64)> {
    rates.iter().filter(|(n, _)| disk_number(n).is_some_and(|n| ssds.is_empty() || ssds.contains(&n))).collect()
}

/// Lives on the sampler thread while the watch is on.
#[derive(Default)]
pub struct WriteWatch {
    reader: ProcReader,
    window: Option<Window>,
    /// Bytes the disks wrote since the step began.
    disk_bytes: f64,
    last: Option<Instant>,
    step_start: Option<Instant>,
}

impl WriteWatch {
    /// Call after every performance-counter collect with the per-disk
    /// `Disk Write Bytes/sec`. Gives a summary at the end of each step.
    pub fn sample(&mut self, rates: &[(String, f64)], ssds: &[u32]) -> Option<Summary> {
        let now = Instant::now();
        let watched = watched(rates, ssds);
        if let Some(last) = self.last.replace(now) {
            let rate: f64 = watched.iter().map(|(_, r)| r.max(0.0)).sum();
            self.disk_bytes += rate * now.duration_since(last).as_secs_f64();
        }
        let step = self.step_start.map_or(Duration::MAX, |t| now.duration_since(t));
        if step < STEP {
            return None;
        }
        let procs = self.reader.read()?;
        let disk = std::mem::take(&mut self.disk_bytes) as u64;
        self.step_start = Some(now);
        match &mut self.window {
            Some(w) if step <= MAX_STEP => {
                w.push(step.as_secs_f64(), disk, &procs, filetime_now());
                let mut s = w.summary();
                s.disks = watched.iter().map(|(n, _)| n.clone()).collect();
                Some(s)
            }
            _ => {
                self.window = Some(Window::new(WINDOW_STEPS, &procs, filetime_now()));
                None
            }
        }
    }
}

// ----------------------------------------------------------------- the warnings

/// The same program is not warned about again for this long.
const AGAIN: Duration = Duration::from_secs(3600);
/// A program warned about longer ago than this starts a new count.
const STREAK_GAP: Duration = Duration::from_secs(2 * 3600);

struct Streak {
    started: Instant,
    last: Instant,
    total: u64,
}

/// One program in a warning.
#[derive(Clone, Debug, PartialEq)]
pub struct Alert {
    pub writer: Writer,
    /// How long it has been writing heavily, and about how much in that time.
    pub minutes: u64,
    pub total: u64,
}

/// Remembers which programs were warned about, and since when they write.
#[derive(Default)]
pub struct Alarms(HashMap<String, Streak>);

impl Alarms {
    /// The programs to warn about now.
    pub fn check(&mut self, s: &Summary, limit_gb: u32, ignore: &[String], now: Instant) -> Vec<Alert> {
        let window = Duration::from_secs_f64(s.secs.max(0.0));
        let mut out = Vec::new();
        for w in s.suspects(u64::from(limit_gb) * GB) {
            let key = w.name.to_lowercase();
            if ignore.contains(&key) {
                continue;
            }
            let streak = match self.0.get(&key) {
                Some(old) if now.duration_since(old.last) < AGAIN => continue,
                // Still going: this window's rate over the time since the last warning.
                Some(old) if now.duration_since(old.last) < STREAK_GAP => {
                    let gap = now.duration_since(old.last).as_secs_f64();
                    let more = (w.share as f64 * gap / s.secs.max(1.0)) as u64;
                    Streak { started: old.started, last: now, total: old.total.saturating_add(more) }
                }
                _ => Streak { started: now.checked_sub(window).unwrap_or(now), last: now, total: w.share },
            };
            out.push(Alert {
                writer: w.clone(),
                minutes: now.duration_since(streak.started).as_secs() / 60,
                total: streak.total,
            });
            self.0.insert(key, streak);
        }
        out
    }
}

/// Browsers are the one kind of program whose heavy writes (cache, history,
/// many tabs) are known to be usually harmless. Any other program, however
/// well known, can go wrong, so it is never called normal.
fn is_browser(name: &str) -> bool {
    const BROWSERS: [&str; 10] = [
        "brave", "chrome", "msedge", "firefox", "opera", "vivaldi", "librewolf", "waterfox", "chromium", "thorium",
    ];
    name.to_lowercase().strip_suffix(".exe").is_some_and(|n| BROWSERS.contains(&n))
}

fn likely(name: &str, heavy: bool) -> &'static str {
    if is_browser(name) {
        tr!("browser - usually normal", "browser - आमतौर पर सामान्य")
    } else if heavy {
        tr!("worth checking", "जाँचने लायक")
    } else {
        "-"
    }
}

fn hint(list: &[Alert]) -> String {
    match list.iter().find(|a| !is_browser(&a.writer.name)) {
        None => tr!(
            "A web browser (cache, history, tabs): usually normal.",
            "यह web browser है (cache, history, tabs): आमतौर पर सामान्य।"
        )
        .into(),
        Some(_) if list.len() == 1 => {
            tr!("Not a web browser: worth checking.", "यह web browser नहीं है: जाँचने लायक।").into()
        }
        Some(a) => {
            trf!("{}: not a web browser, worth checking.", "{}: browser नहीं है, जाँचने लायक।", a.writer.name)
        }
    }
}

/// Title and text of the notification. Windows shows 255 characters at most:
/// the SSD total goes first, then the later programs, until the text fits.
pub fn alert_text(list: &[Alert], s: &Summary) -> (String, String) {
    let list = &list[..list.len().min(3)];
    let build = |shown: &[Alert], with_total: bool| {
        let mut t = String::new();
        for a in shown {
            let rate = fmt::bytes(per_hour(a.writer.share, s.secs));
            let (total, time) = (fmt::bytes(a.total), fmt::minutes(a.minutes));
            t += &trf!(
                "{}: {rate}/h, about {total} in {time}\n",
                "{}: {rate}/घंटा, {time} में लगभग {total}\n",
                a.writer.name
            );
        }
        t += &hint(shown);
        t.push('\n');
        if with_total {
            let all = fmt::bytes(per_hour(s.disk, s.secs));
            t += &trf!("The SSDs wrote {all} per hour. ", "SSD पर कुल {all} प्रति घंटा। ");
        }
        t + tr!("Click for details.", "विवरण के लिए click करें।")
    };
    let tries = (1..=list.len()).rev().flat_map(|n| [(n, true), (n, false)]);
    let mut body = String::new();
    for (n, with_total) in tries {
        body = build(&list[..n], with_total);
        if body.encode_utf16().count() <= 255 {
            break;
        }
    }
    let title = if list.iter().any(|a| a.minutes > 20) {
        tr!("Still heavy SSD writes", "SSD पर अब भी भारी लेखन")
    } else {
        tr!("Heavy SSD writes", "SSD पर भारी लेखन")
    };
    (title.into(), body)
}

// ------------------------------------------------------------ log and report

/// Adds one line per warning to `write_alerts.csv`.
pub fn log_alert(dir: &Path, when: &str, w: &Writer, s: &Summary) -> std::io::Result<()> {
    let line = format!(
        "{when},{},{},{},{},{},{:.0}\r\n",
        w.name.replace(',', " "),
        w.pid,
        w.bytes,
        w.share,
        s.disk,
        s.secs
    );
    store::append(&dir.join(LOG_FILE), LOG_HEADER, &line, 256 * 1024)
}

struct Logged {
    when: String,
    name: String,
    share: u64,
    disk: u64,
    secs: f64,
}

/// The warnings in the log, newest first.
fn logged(dir: &Path) -> Vec<Logged> {
    let parse = |line: &str| {
        let f: Vec<&str> = line.trim().split(',').collect();
        let [when, name, _, _, share, disk, secs] = f[..] else { return None };
        Some(Logged {
            when: when.into(),
            name: name.trim().into(),
            share: share.parse().ok()?,
            disk: disk.parse().ok()?,
            secs: secs.parse().ok()?,
        })
    };
    store::read_log(&dir.join(LOG_FILE)).lines().rev().filter_map(parse).collect()
}

/// Programs for the "Ignored programs" menu, lower case: the ignored ones
/// first (so they can be un-ignored), then the last 5 warned ones, then the
/// busiest writers.
pub fn ignore_choices(s: Option<&Summary>, ignored: &[String], dir: &Path, max: usize) -> Vec<String> {
    let mut warned: Vec<String> = Vec::new();
    for l in logged(dir) {
        let n = l.name.to_lowercase();
        if !warned.contains(&n) {
            warned.push(n);
        }
    }
    warned.truncate(5);
    let busy =
        s.into_iter().flat_map(|s| &s.top).filter(|w| w.pid > LAST_KERNEL_PID).map(|w| w.name.to_lowercase());
    let mut out: Vec<String> = Vec::new();
    for n in ignored.iter().cloned().chain(warned).chain(busy) {
        if out.len() < max && !n.is_empty() && !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

/// Text of the "SSD write report" window; columns are separated by tabs.
pub fn report(s: Option<&Summary>, on: bool, limit_gb: u32, ignore: &[String], dir: &Path) -> String {
    let mut t = String::new();
    if !on {
        t += tr!(
            "Status: off. Turn it on in the menu: SSD write warning > Warn about heavy SSD writes.\n",
            "स्थिति: बंद। Menu में चालू करें: SSD लेखन चेतावनी > SSD पर भारी लेखन की चेतावनी दें।\n"
        );
    } else {
        t += &trf!(
            "Status: on. Warns when one program's estimated share of the SSD writes stays at {limit_gb} GB per hour or more for 15 minutes.\n\n",
            "स्थिति: चालू। जब कोई एक program 15 मिनट तक SSD पर लगभग {limit_gb} GB प्रति घंटा या ज़्यादा लिखता रहे, तो चेतावनी मिलती है।\n\n"
        );
        match s {
            None => t += tr!("Collecting the first readings (10 seconds)...\n", "पहली readings ली जा रही हैं (10 सेकंड)...\n"),
            Some(s) => summary_text(&mut t, s, limit_gb),
        }
    }
    t.push('\n');
    let names = if ignore.is_empty() { tr!("none", "कोई नहीं").to_string() } else { ignore.join(", ") };
    t += &trf!("Ignored programs: {names}\n", "अनदेखे programs: {names}\n");
    t += tr!(
        "To ignore a program (or watch it again), tick it in the menu: SSD write warning > Ignored programs.\n\n",
        "किसी program को अनदेखा करने (या फिर से देखने) के लिए menu में उस पर निशान लगाएँ: SSD लेखन चेतावनी > अनदेखे programs।\n\n"
    );
    t += &trf!("Recent warnings, newest first ({LOG_FILE}):\n", "हाल की चेतावनियाँ, नई पहले ({LOG_FILE}):\n");
    let recent = logged(dir);
    if recent.is_empty() {
        let _ = writeln!(t, "{}", tr!("none", "कोई नहीं"));
    }
    for l in recent.iter().take(10) {
        let (share, all) = (fmt::bytes(per_hour(l.share, l.secs)), fmt::bytes(per_hour(l.disk, l.secs)));
        t += &trf!(
            "{}  {}  about {share} per hour (all SSD writes {all} per hour)\n",
            "{}  {}  लगभग {share} प्रति घंटा (SSD पर कुल {all} प्रति घंटा)\n",
            l.when,
            l.name
        );
    }
    t
}

fn summary_text(t: &mut String, s: &Summary, limit_gb: u32) {
    let disks = if s.disks.is_empty() { tr!("none found", "कोई नहीं मिली").into() } else { s.disks.join(", ") };
    *t += &trf!("Watched disks: {disks}\n", "देखी जा रही disks: {disks}\n");
    let mins = s.secs / 60.0;
    *t += &if s.full {
        trf!("Last {mins:.0} minutes: ", "पिछले {mins:.0} मिनट: ")
    } else {
        trf!(
            "Last {mins:.1} minutes (warnings start after 15 minutes): ",
            "पिछले {mins:.1} मिनट (चेतावनी 15 मिनट के बाद शुरू होती है): "
        )
    };
    let (disk, hour) = (fmt::bytes(s.disk), fmt::bytes(per_hour(s.disk, s.secs)));
    *t += &trf!("the SSDs wrote {disk} = {hour} per hour\n\n", "SSD पर {disk} लिखा गया = {hour} प्रति घंटा\n\n");
    *t += tr!(
        "\"Write I/O\" is the program's own counter; it also counts pipes and network traffic. \"To SSD\" is the estimated part of the SSD writes that came from it (only for steady writers).\n\n",
        "\"Write I/O\" program का अपना counter है; इसमें pipe और network traffic भी गिना जाता है। \"SSD पर\" उसका अनुमानित हिस्सा है (सिर्फ़ लगातार लिखने वालों का)।\n\n"
    );
    let _ = writeln!(
        t,
        "{}\tWrite I/O\t{}\t{}\t{}",
        tr!("Program (process)", "Program (process)"),
        tr!("To SSD /hour", "SSD पर /घंटा"),
        tr!("Active minutes", "सक्रिय मिनट"),
        tr!("Likely", "अनुमान")
    );
    let total = s.steps.div_ceil(STEPS_PER_MINUTE);
    for w in &s.top {
        let rate = per_hour(w.share, s.secs);
        let who = if w.processes > 1 {
            trf!("{} ({} processes)", "{} ({} processes)", w.name, w.processes)
        } else {
            format!("{} ({})", w.name, w.pid)
        };
        let _ = writeln!(
            t,
            "{who}\t{}\t{}\t{}/{total}\t{}",
            fmt::bytes(w.bytes),
            if w.share == 0 { "-".into() } else { fmt::bytes(rate) },
            w.minutes,
            likely(&w.name, rate >= u64::from(limit_gb) * GB)
        );
    }
    if s.top.is_empty() {
        let _ = writeln!(t, "{}", tr!("(no writes yet)", "(अभी कुछ नहीं लिखा गया)"));
    }
}

/// Lines for `--probe`: the busiest writers since they started.
pub fn probe_text() -> String {
    let Some(mut p) = ProcReader::default().read() else { return "not available\n".into() };
    p.sort_by_key(|c| Reverse(c.written));
    let mut t = format!("({} processes)\n", p.len());
    for c in p.iter().take(10) {
        let _ = writeln!(t, "  {:<36} {:>7} {:>10}", c.name, c.pid, fmt::bytes(c.written));
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::TestDir;

    const MB: u64 = 1 << 20;
    /// Ten seconds in `Proc::started` units.
    const TICK: i64 = 100_000_000;

    fn pc(pid: u32, name: &str, written: u64) -> Proc {
        Proc { pid, started: 1, name: name.into(), written }
    }

    /// Runs `steps` steps of 10 s; `f(step)` gives (disk bytes, counters).
    fn run(steps: usize, f: impl Fn(u64) -> (u64, Vec<Proc>)) -> Summary {
        let mut w = Window::new(WINDOW_STEPS, &f(0).1, 1000);
        for i in 1..=steps as u64 {
            let (disk, now) = f(i);
            w.push(10.0, disk, &now, 1000 + i as i64 * TICK);
        }
        w.summary()
    }

    fn suspects(s: &Summary, limit: u64) -> Vec<&str> {
        s.suspects(limit).map(|w| w.name.as_str()).collect()
    }

    #[test]
    fn a_steady_writer_is_a_suspect() {
        // A writes 10 MB every step, B 50 MB once; the SSDs 12 MB a step.
        let s = run(90, |i| {
            (12 * MB, vec![pc(100, "a.exe", i * 10 * MB), pc(200, "b.exe", if i >= 40 { 50 * MB } else { 0 })])
        });
        assert!(s.full);
        assert_eq!((s.steps, s.disk), (90, 90 * 12 * MB));
        let a = &s.top[0];
        assert_eq!((a.pid, a.processes, a.bytes, a.minutes, a.share), (100, 1, 900 * MB, 15, 900 * MB));
        assert_eq!((s.top[1].minutes, s.top[1].share), (1, 0));
        assert_eq!(suspects(&s, 2 * GB), ["a.exe"]); // 3.5 GB per hour
        assert!(suspects(&s, 5 * GB).is_empty());
    }

    #[test]
    fn a_log_rewritten_every_half_minute_is_caught() {
        // The reported display-driver case: 19 MB in one go every third step.
        let s = run(90, |i| {
            (if i % 3 == 0 { 20 * MB } else { MB }, vec![pc(10, "NVDisplay.Container.exe", i / 3 * 19 * MB)])
        });
        assert_eq!((s.top[0].minutes, s.top[0].share), (15, 30 * 19 * MB));
        assert_eq!(suspects(&s, 2 * GB), ["NVDisplay.Container.exe"]);
    }

    #[test]
    fn short_lived_processes_of_one_program_are_added_up() {
        // Every step a fresh process writes 10 MB and is gone by the next one.
        let s = run(90, |i| {
            let p = Proc { pid: 1000 + i as u32, started: 1000 + (i as i64 - 1) * TICK + 5, name: "tool.exe".into(), written: 10 * MB };
            (11 * MB, vec![p])
        });
        assert_eq!(suspects(&s, 2 * GB), ["tool.exe"]);
        assert_eq!((s.top[0].processes, s.top[0].bytes), (90, 900 * MB));
        // Many processes at once, each far below the limit.
        let s = run(90, |i| (12 * MB, (1..=10).map(|k| pc(100 + k, "many.exe", i * MB)).collect()));
        assert_eq!(suspects(&s, 2 * GB), ["many.exe"]);
    }

    #[test]
    fn service_hosts_stay_apart() {
        let s = run(90, |i| (12 * MB, (1..=10).map(|k| pc(100 + k, "svchost.exe", i * MB)).collect()));
        assert_eq!(s.top.len(), 10);
        assert!(suspects(&s, 2 * GB).is_empty());
    }

    #[test]
    fn bursts_are_not_steady() {
        // 4 GB spread over the first 4 minutes, then nothing.
        let s = run(90, |i| (if i <= 24 { 170 * MB } else { 0 }, vec![pc(10, "copy.exe", i.min(24) * 170 * MB)]));
        assert_eq!((s.top[0].minutes, suspects(&s, GB).len()), (4, 0));
        // A trickle every minute plus one 2 GB burst.
        let s = run(90, |i| {
            let burst = |on: bool| if on { 2 * GB } else { 0 };
            (MB + burst(i == 50), vec![pc(10, "mixed.exe", i * MB + burst(i >= 50))])
        });
        assert_eq!((s.top[0].minutes, s.top[0].share), (15, 0));
        // One big copy.
        let s = run(90, |i| (if i == 45 { 4 * GB } else { 0 }, vec![pc(9, "copy.exe", if i >= 45 { 4 * GB } else { 0 })]));
        assert!(suspects(&s, GB).is_empty());
    }

    #[test]
    fn pipes_are_not_blamed_for_another_writer() {
        // From a live test: a real writer (6 MB a step) and a browser whose
        // counter (8 or 14 MB, mostly pipes) runs above all the SSDs wrote.
        let s = run(90, |i| {
            let brave: u64 = (1..=i).map(|k| if k % 2 == 1 { 14 * MB } else { 8 * MB }).sum();
            let other = if i % 2 == 1 { 5 * MB } else { 3 * MB };
            (6 * MB + other, vec![pc(10, "writer.exe", i * 6 * MB), pc(20, "brave.exe", brave)])
        });
        assert_eq!(suspects(&s, GB), ["writer.exe"]);
        assert_eq!(s.top[0].share, 540 * MB);
        assert_eq!(s.top.iter().find(|w| w.name == "brave.exe").unwrap().share, 0);
        // High counter, quiet SSDs.
        let s = run(90, |i| (MB, vec![pc(100, "chat.exe", i * 100 * MB)]));
        assert!(suspects(&s, GB).is_empty());
        // A small pipe user gets only the rest.
        let s = run(90, |i| (15 * MB, vec![pc(10, "nv.exe", i * 14 * MB), pc(20, "app.exe", i * 3 * MB)]));
        assert_eq!(suspects(&s, GB), ["nv.exe"]);
        assert_eq!(s.top.iter().find(|w| w.name == "app.exe").unwrap().share, 90 * MB);
    }

    #[test]
    fn rewrites_absorbed_by_the_cache_still_count() {
        let s = run(90, |i| (15 * MB, vec![pc(10, "nv.exe", i * 20 * MB)]));
        assert_eq!(suspects(&s, 5 * GB), ["nv.exe"]);
        assert_eq!(s.top[0].share, 90 * 15 * MB);
    }

    #[test]
    fn no_warning_too_early_or_for_the_kernel() {
        let s = run(30, |i| (100 * MB, vec![pc(100, "a.exe", i * 100 * MB)]));
        assert!(!s.full && suspects(&s, GB).is_empty());
        let s = run(90, |i| (100 * MB, vec![pc(4, "System", i * 100 * MB)]));
        assert_eq!(s.top[0].pid, 4);
        assert!(suspects(&s, GB).is_empty());
    }

    #[test]
    fn reused_and_long_running_process_ids() {
        let old = [pc(1, "old.exe", 10 * MB)];
        let mut w = Window::new(5, &old, 1000);
        // pid 1 now belongs to a program started in this step; pid 2 has run for
        // long (started before the window) and was only not seen before.
        let new = |n| Proc { started: 1500, ..pc(1, "new.exe", n) };
        w.push(10.0, 0, &[new(5 * MB), pc(2, "late.exe", 70 * MB)], 2000);
        w.push(10.0, 0, &[new(6 * MB), pc(2, "late.exe", 70 * MB)], 3000);
        let s = w.summary();
        assert_eq!(s.top.len(), 1);
        assert_eq!((s.top[0].name.as_str(), s.top[0].bytes), ("new.exe", 6 * MB));
    }

    #[test]
    fn old_steps_drop_out() {
        let mut w = Window::new(3, &[pc(1, "a.exe", 0)], 0);
        for i in 1..=5u64 {
            w.push(10.0, i, &[pc(1, "a.exe", i * MB)], i as i64);
        }
        let s = w.summary();
        assert_eq!((s.steps, s.disk, s.top[0].bytes, s.full), (3, 12, 3 * MB, true));
    }

    #[test]
    fn disks_to_watch() {
        let rates = [("0 C:".to_string(), 1.0), ("1 D: E:".to_string(), 2.0), ("_Total".to_string(), 3.0)];
        let names = |ssds: &[u32]| watched(&rates, ssds).iter().map(|(n, _)| n.clone()).collect::<Vec<_>>();
        assert_eq!(names(&[1]), ["1 D: E:"]);
        assert_eq!(names(&[]), ["0 C:", "1 D: E:"]);
        assert_eq!((per_hour(GB, 900.0), per_hour(GB, 0.0)), (4 * GB, 0));
    }

    #[test]
    fn repeats_every_hour_and_adds_up() {
        let s = run(90, |i| (12 * MB, vec![pc(100, "a.exe", i * 10 * MB)]));
        let mut al = Alarms::default();
        let t0 = Instant::now() + Duration::from_secs(10_000);
        let min = |m: u64| t0 + Duration::from_secs(m * 60);
        assert!(al.check(&s, 2, &["a.exe".into()], t0).is_empty(), "ignored");
        let first = al.check(&s, 2, &[], t0);
        assert_eq!((first[0].minutes, first[0].total), (15, 900 * MB));
        assert!(al.check(&s, 2, &[], min(59)).is_empty());
        let later = al.check(&s, 2, &[], min(60));
        assert_eq!((later[0].minutes, later[0].total), (75, 900 * MB + 4 * 900 * MB));
        let (title, body) = alert_text(&later, &s);
        assert_eq!(title, "Still heavy SSD writes");
        assert!(body.contains("about 4.39 GB in 1 h 15 min"), "{body}");
        // Quiet for more than two hours: a new count.
        assert_eq!(al.check(&s, 2, &[], min(200))[0].minutes, 15);
    }

    #[test]
    fn warning_text_fits_a_notification() {
        let s = run(90, |i| (12 * MB, vec![pc(100, "a.exe", i * 10 * MB)]));
        let a = |name: &str| Alert {
            writer: Writer { name: name.into(), ..s.top[0].clone() },
            minutes: 15,
            total: 900 * MB,
        };
        let (title, body) = alert_text(&[a("a.exe")], &s);
        assert_eq!(title, "Heavy SSD writes");
        assert!(body.starts_with("a.exe: 3.52 GB/h, about 900 MB in 15 min\nNot a web browser: worth checking.\n"));
        assert!(body.contains("The SSDs wrote 4.22 GB per hour."));
        assert!(alert_text(&[a("brave.exe")], &s).1.contains("usually normal"));
        assert!(alert_text(&[a("chrome.exe"), a("steam.exe")], &s).1.contains("steam.exe: not a web browser"));
        for long in ["NVDisplay.Container.exe", &"x".repeat(60)] {
            let (_, body) = alert_text(&[a(long), a(long), a(long)], &s);
            assert!(body.encode_utf16().count() <= 255, "{}", body.len());
            assert!(body.ends_with("Click for details."));
        }
    }

    #[test]
    fn log_report_and_ignore_list() {
        let d = TestDir::new("writes");
        let s = run(90, |i| {
            (20 * MB, vec![pc(4, "System", i * MB), pc(10, "qBittorrent.exe", i * 6 * MB), pc(11, "brave.exe", i * MB)])
        });
        let w = |name: &str| Writer { name: name.into(), ..s.top[0].clone() };
        for n in ["A.exe", "nv, x.exe", "a.exe"] {
            log_alert(&d.0, "2026-11-20 10:00", &w(n), &s).unwrap();
        }
        // Ignored first, then warned, then busy ones; no duplicates, no System.
        let c = ignore_choices(Some(&s), &["steam.exe".into()], &d.0, 20);
        assert_eq!(c, ["steam.exe", "a.exe", "nv  x.exe", "qbittorrent.exe", "brave.exe"]);
        assert_eq!(ignore_choices(Some(&s), &[], &d.0, 2).len(), 2);

        let r = report(Some(&s), true, 2, &["steam.exe".into()], &d.0);
        assert!(r.contains("Last 15 minutes: the SSDs wrote 1.76 GB"), "{r}");
        assert!(r.contains("qBittorrent.exe (10)\t540 MB\t2.11 GB\t15/15\tworth checking"), "{r}");
        assert!(r.contains("Ignored programs: steam.exe"));
        assert!(r.contains("2026-11-20 10:00  A.exe  about 2.11 GB per hour (all SSD writes 7.03 GB per hour)"), "{r}");
        assert!(report(None, false, 2, &[], &d.0).starts_with("Status: off"));
    }
}
