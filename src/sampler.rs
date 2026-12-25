//! Background thread that takes all readings once per interval and hands a
//! `Snapshot` to the window thread.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{FILETIME, HWND};
use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows_sys::Win32::System::Threading::GetSystemTimes;
use windows_sys::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::devices::{DeviceThread, MaxBy, Wants, pick_disk_temp};
use crate::net::{NetMeter, NetReading};
use crate::pdh::{Counter, Query};
use crate::writes::{Summary, WriteWatch};

/// Posted to the main window when a snapshot is ready.
pub const WM_APP_SNAPSHOT: u32 = WM_APP + 1;

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub net: NetReading,
    pub cpu: Option<f32>,
    pub mem: Option<f32>,
    pub mem_used: u64,
    pub mem_total: u64,
    pub gpu: Option<f32>,
    pub disk: Option<f32>,
    pub cpu_temp: Option<f32>,
    pub gpu_temp: Option<f32>,
    pub disk_temp: Option<f32>,
    /// Every disk that can report a temperature; `None` while it sleeps.
    pub disk_temps: Vec<(String, Option<f32>)>,
    /// Set at the end of each 10-second step of the SSD write watch.
    pub writes: Option<Summary>,
}

/// What to read. Costly readings are only taken when they are shown.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Config {
    pub interval_ms: u32,
    pub adapter: String,
    pub gpu: bool,
    pub disk: bool,
    pub cpu_temp: bool,
    pub gpu_temp: bool,
    pub disk_temp: bool,
    /// Disk whose temperature is shown; empty for the hottest.
    pub disk_temp_drive: String,
    pub write_watch: bool,
}

enum Ctl {
    Config(Config),
    Stop,
}

pub struct SamplerHandle {
    cfg: Config,
    ctl: Sender<Ctl>,
    rx: Receiver<Snapshot>,
    thread: Option<JoinHandle<()>>,
}

impl SamplerHandle {
    pub fn start(cfg: Config, notify: HWND) -> SamplerHandle {
        let (ctl, ctl_rx) = channel();
        let (tx, rx) = channel();
        let (hwnd, first) = (notify as usize, cfg.clone());
        let thread = std::thread::Builder::new()
            .name("sampler".into())
            .spawn(move || run(first, ctl_rx, tx, hwnd))
            .ok();
        SamplerHandle { cfg, ctl, rx, thread }
    }

    pub fn set(&mut self, cfg: Config) {
        if self.cfg != cfg {
            self.cfg = cfg.clone();
            let _ = self.ctl.send(Ctl::Config(cfg));
        }
    }

    pub fn drain(&self) -> Vec<Snapshot> {
        self.rx.try_iter().collect()
    }

    pub fn stop(&mut self) {
        let _ = self.ctl.send(Ctl::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Two readings closer together than this give wild percentages and speeds.
const MIN_GAP: Duration = Duration::from_millis(400);

/// When to read next: on a fixed beat, so the reading time does not add up,
/// but never in a hurry after a delay.
fn next_beat(due: Instant, now: Instant, interval: Duration) -> Instant {
    let next = due + interval;
    if next < now + MIN_GAP { now + interval } else { next }
}

fn run(mut cfg: Config, ctl: Receiver<Ctl>, tx: Sender<Snapshot>, hwnd: usize) {
    let mut s = Sampler::new();
    let mut due = Instant::now();
    loop {
        let snap = s.sample(&cfg);
        if tx.send(snap).is_err() {
            return;
        }
        unsafe { PostMessageW(hwnd as HWND, WM_APP_SNAPSHOT, 0, 0) };
        let read_at = Instant::now();
        due = next_beat(due, read_at, cfg.interval());
        loop {
            match ctl.recv_timeout(due.saturating_duration_since(Instant::now())) {
                Err(RecvTimeoutError::Timeout) => break,
                Ok(Ctl::Stop) | Err(RecvTimeoutError::Disconnected) => return,
                Ok(Ctl::Config(c)) => {
                    // A new counter needs two readings: start it now, and show
                    // the change soon, but not after a uselessly short interval.
                    cfg = c;
                    s.sync(&cfg);
                    due = due.min(Instant::now().max(read_at) + MIN_GAP);
                }
            }
        }
    }
}

impl Config {
    fn interval(&self) -> Duration {
        Duration::from_millis(self.interval_ms.clamp(250, 10_000).into())
    }
}

struct Sampler {
    net: NetMeter,
    query: Option<Query>,
    cpu: Option<Counter>,
    gpu: Option<Counter>,
    disk: Option<Counter>,
    /// ACPI thermal zones in tenths of a kelvin, or in kelvin.
    thermal10: Option<Counter>,
    thermal: Option<Counter>,
    disk_write: Option<Counter>,
    times: Option<(u64, u64)>,
    devices: DeviceThread,
    watch: Option<WriteWatch>,
}

impl Sampler {
    fn new() -> Sampler {
        let query = Query::new();
        Sampler {
            net: NetMeter::default(),
            cpu: query.as_ref().and_then(|q| q.add("\\Processor Information(_Total)\\% Processor Utility")),
            query,
            gpu: None,
            disk: None,
            thermal10: None,
            thermal: None,
            disk_write: None,
            times: None,
            devices: DeviceThread::start(),
            watch: None,
        }
    }

    /// Starts what became wanted and stops what is no longer shown.
    fn sync(&mut self, cfg: &Config) {
        self.devices.want(Wants { gpu_temp: cfg.gpu_temp, disk_temp: cfg.disk_temp, ssd_list: cfg.write_watch });
        if !cfg.write_watch {
            self.watch = None;
        }
        let Some(q) = &self.query else { return };
        q.want(&mut self.gpu, cfg.gpu, "\\GPU Engine(*)\\Utilization Percentage");
        q.want(&mut self.disk, cfg.disk, "\\PhysicalDisk(*)\\% Idle Time");
        q.want(&mut self.disk_write, cfg.write_watch, "\\PhysicalDisk(*)\\Disk Write Bytes/sec");
        q.want(&mut self.thermal10, cfg.cpu_temp, "\\Thermal Zone Information(*)\\High Precision Temperature");
        let plain = cfg.cpu_temp && self.thermal10.is_none();
        q.want(&mut self.thermal, plain, "\\Thermal Zone Information(*)\\Temperature");
    }

    /// The classic idle-time ratio, for when the performance counter fails.
    fn cpu_from_times(&mut self) -> Option<f32> {
        let ft = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
        let (mut idle, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default());
        if unsafe { GetSystemTimes(&mut idle, &mut kernel, &mut user) } == 0 {
            return None;
        }
        let now = (ft(idle), ft(kernel) + ft(user)); // kernel time includes idle time
        let before = self.times.replace(now)?;
        let (di, dt) = (now.0.checked_sub(before.0)?, now.1.checked_sub(before.1)?);
        (dt > 0).then(|| (100.0 * dt.saturating_sub(di) as f64 / dt as f64) as f32)
    }

    fn sample(&mut self, cfg: &Config) -> Snapshot {
        self.sync(cfg);
        let fresh = self.query.as_ref().is_some_and(Query::collect);
        let list = |c: &Option<Counter>| c.as_ref().filter(|_| fresh).map(Counter::array).unwrap_or_default();
        let dev = self.devices.latest();
        let mut s = Snapshot { net: self.net.sample(&cfg.adapter), ..Snapshot::default() };

        // What Task Manager shows, else the classic ratio.
        let utility = self.cpu.as_ref().filter(|_| fresh).and_then(Counter::value);
        let gpu = list(&self.gpu);
        s.gpu = (self.gpu.is_some() && fresh).then(|| busiest_engine(&gpu));
        s.disk = busiest_disk(&list(&self.disk));
        s.cpu_temp = hottest_zone(&list(&self.thermal10), 10.0).max_by(hottest_zone(&list(&self.thermal), 1.0));
        let rates = list(&self.disk_write);
        let classic = self.cpu_from_times();
        s.cpu = utility.map(|v| v.clamp(0.0, 100.0) as f32).or(classic);

        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        if unsafe { GlobalMemoryStatusEx(&mut m) } != 0 && m.ullTotalPhys > 0 {
            s.mem_total = m.ullTotalPhys;
            s.mem_used = m.ullTotalPhys.saturating_sub(m.ullAvailPhys);
            s.mem = Some((s.mem_used as f64 * 100.0 / s.mem_total as f64) as f32);
        }
        if cfg.gpu_temp {
            s.gpu_temp = dev.gpu_temp;
        }
        if cfg.disk_temp {
            s.disk_temp = pick_disk_temp(&dev.disk_temps, &cfg.disk_temp_drive);
            s.disk_temps = dev.disk_temps;
        }
        // Until the SSDs are known, hard disks would be counted too.
        if let Some(ssds) = dev.ssds.filter(|_| cfg.write_watch) {
            s.writes = self.watch.get_or_insert_default().sample(&rates, &ssds);
        }
        s
    }
}

/// Reads everything `rounds` times on the calling thread (for `--probe`).
pub fn probe(rounds: u32, gap: Duration) -> Vec<Snapshot> {
    let cfg = Config {
        interval_ms: 1000,
        gpu: true,
        disk: true,
        cpu_temp: true,
        gpu_temp: true,
        disk_temp: true,
        ..Config::default()
    };
    let mut s = Sampler::new();
    s.sync(&cfg);
    (0..rounds)
        .map(|_| {
            std::thread::sleep(gap);
            s.sample(&cfg)
        })
        .collect()
}

/// GPU load as Task Manager shows it: every process added up per engine, then
/// the busiest engine. Instances look like
/// `pid_1234_luid_0x0_0xD1A3_phys_0_eng_0_engtype_3D`.
fn busiest_engine(items: &[(String, f64)]) -> f32 {
    let mut per: HashMap<&str, f64> = HashMap::new();
    for (name, v) in items {
        let engine = name.find("luid_").map_or(name.as_str(), |i| &name[i..]);
        *per.entry(engine).or_default() += v;
    }
    per.into_values().fold(0.0, f64::max).clamp(0.0, 100.0) as f32
}

fn busiest_disk(idle: &[(String, f64)]) -> Option<f32> {
    idle.iter()
        .filter(|(name, _)| name != "_Total")
        .map(|(_, v)| Some((100.0 - v).clamp(0.0, 100.0) as f32))
        .fold(None, MaxBy::max_by)
}

/// The hottest thermal zone in °C; `scale` units make one kelvin.
fn hottest_zone(zones: &[(String, f64)], scale: f64) -> Option<f32> {
    zones
        .iter()
        .map(|(_, v)| v / scale - 273.15)
        .filter(|c| (1.0..=125.0).contains(c))
        .map(|c| Some(c as f32))
        .fold(None, MaxBy::max_by)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(v: &[(&str, f64)]) -> Vec<(String, f64)> {
        v.iter().map(|(n, v)| (n.to_string(), *v)).collect()
    }

    #[test]
    fn busiest_and_hottest() {
        let gpu = list(&[
            ("pid_1_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 10.0),
            ("pid_2_luid_0x0_0x1_phys_0_eng_0_engtype_3D", 15.0),
            ("pid_2_luid_0x0_0x1_phys_0_eng_3_engtype_VideoDecode", 20.0),
        ]);
        assert_eq!((busiest_engine(&gpu), busiest_engine(&[])), (25.0, 0.0));
        assert_eq!(busiest_disk(&list(&[("0 C:", 90.0), ("1 D:", 40.0), ("_Total", 1.0)])), Some(60.0));
        assert_eq!(busiest_disk(&[]), None);
        let t = hottest_zone(&list(&[("a", 3182.0), ("b", 0.0), ("c", 3001.0)]), 10.0).unwrap();
        assert!((t - 45.05).abs() < 0.01);
        assert_eq!(hottest_zone(&list(&[("a", 0.0)]), 1.0), None);
    }

    #[test]
    fn the_beat_does_not_drift_or_hurry() {
        let t = Instant::now();
        let ms = |n| t + Duration::from_millis(n);
        let every = Duration::from_millis(1000);
        // Reading took 80 ms: the next one is still due one second after the last.
        assert_eq!(next_beat(t, ms(80), every), ms(1000));
        // The PC slept: no burst of readings to catch up.
        assert_eq!(next_beat(t, ms(60_000), every), ms(61_000));
    }

    #[test]
    fn reads_this_pc() {
        let s = probe(2, Duration::from_millis(500)).pop().unwrap();
        assert!(s.cpu.is_some() && s.mem.is_some_and(|m| m > 1.0));
        assert!(s.mem_total > 1 << 30);
    }
}
