//! Disks and GPU: temperatures and which disks are SSDs.
//!
//! * GPU: the performance data the display driver reports to Windows
//!   (`D3DKMTQueryAdapterInfo`, the source Task Manager uses).
//! * Disks: `IOCTL_STORAGE_QUERY_PROPERTY`; no admin rights needed.
//!
//! A drive may take seconds to answer (a USB disk spinning up, a sleeping
//! enclosure), so these questions are asked on a thread of their own: the
//! speed and CPU figures never wait for them. A disk that sleeps is left
//! alone instead of being woken up for its temperature.

use std::ffi::c_void;
use std::mem::{offset_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR, STORAGE_PROPERTY_ID,
    STORAGE_PROPERTY_QUERY, STORAGE_TEMPERATURE_DATA_DESCRIPTOR, STORAGE_TEMPERATURE_INFO, StorageDeviceProperty,
    StorageDeviceSeekPenaltyProperty, StorageDeviceTemperatureProperty,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW};
use windows_sys::Win32::System::Power::GetDevicePowerState;

use crate::win::wide;

pub const MAX_DRIVES: u32 = 16;

// -------------------------------------------------------------------- one disk

/// An open `\\.\PhysicalDriveN`.
struct Drive(HANDLE);

impl Drive {
    fn open(index: u32) -> Option<Drive> {
        // Access 0 is enough for property queries and needs no admin rights.
        let h = unsafe {
            CreateFileW(
                wide(&format!("\\\\.\\PhysicalDrive{index}")).as_ptr(),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                null(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        (h != INVALID_HANDLE_VALUE).then_some(Drive(h))
    }

    /// True when the disk is known to sleep. Asking does not wake it.
    fn asleep(&self) -> bool {
        let mut on = 1;
        unsafe { GetDevicePowerState(self.0, &mut on) != 0 && on == 0 }
    }

    /// Runs `IOCTL_STORAGE_QUERY_PROPERTY`; returns how many bytes came back.
    fn query(&self, prop: STORAGE_PROPERTY_ID, out: &mut [u64]) -> Option<usize> {
        let mut got = 0u32;
        let ok = unsafe {
            let mut q: STORAGE_PROPERTY_QUERY = zeroed();
            q.PropertyId = prop;
            q.QueryType = PropertyStandardQuery;
            DeviceIoControl(
                self.0,
                IOCTL_STORAGE_QUERY_PROPERTY,
                (&raw const q).cast(),
                size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                out.as_mut_ptr().cast(),
                size_of_val(out) as u32,
                &mut got,
                null_mut(),
            )
        };
        (ok != 0).then_some(got as usize)
    }

    /// Product name, e.g. "CT1000T500SSD8".
    fn model(&self) -> Option<String> {
        let mut buf = [0u64; 128];
        let got = self.query(StorageDeviceProperty, &mut buf)?;
        if got < size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
            return None;
        }
        let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), got) };
        let d = unsafe { &*buf.as_ptr().cast::<STORAGE_DEVICE_DESCRIPTOR>() };
        let text = |off: u32| {
            let b = bytes.get(off as usize..).filter(|_| off > 0).unwrap_or(&[]);
            let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
            String::from_utf8_lossy(&b[..end]).trim().to_string()
        };
        Some(join_model(&text(d.VendorIdOffset), &text(d.ProductIdOffset))).filter(|n| !n.is_empty())
    }

    /// True for a drive without seek penalty.
    fn ssd(&self) -> Option<bool> {
        // DEVICE_SEEK_PENALTY_DESCRIPTOR: Version (u32), Size (u32), IncursSeekPenalty (u8).
        let mut buf = [0u64; 4];
        let got = self.query(StorageDeviceSeekPenaltyProperty, &mut buf)?;
        (got >= 9).then_some(buf[1] & 0xFF == 0)
    }

    fn temp(&self) -> Option<f32> {
        let mut buf = [0u64; 128];
        let got = self.query(StorageDeviceTemperatureProperty, &mut buf)?;
        let first = offset_of!(STORAGE_TEMPERATURE_DATA_DESCRIPTOR, TemperatureInfo);
        if got < first + size_of::<STORAGE_TEMPERATURE_INFO>() {
            return None;
        }
        let d = unsafe { &*buf.as_ptr().cast::<STORAGE_TEMPERATURE_DATA_DESCRIPTOR>() };
        // Entry 0 is the device's overall temperature.
        (d.InfoCount > 0)
            .then(|| d.TemperatureInfo[0].Temperature)
            .filter(|t| (1..=125).contains(t))
            .map(f32::from)
    }
}

impl Drop for Drive {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

fn join_model(vendor: &str, product: &str) -> String {
    if vendor.is_empty() || product.starts_with(vendor) {
        product.into()
    } else {
        format!("{vendor} {product}").trim().into()
    }
}

/// What is known about one disk.
#[derive(Clone, Debug, PartialEq)]
pub struct DriveInfo {
    pub index: u32,
    /// Told apart from every other disk.
    pub name: String,
    pub ssd: bool,
    /// Answers the temperature question.
    pub has_temp: bool,
}

/// Two disks of one model (or one without a name) get "(Disk N)" added.
fn unique_names(models: &[(u32, String)]) -> Vec<String> {
    let twins = |m: &str| models.iter().filter(|(_, o)| o == m).count() > 1;
    models
        .iter()
        .map(|(i, m)| match m.as_str() {
            "" => format!("Disk {i}"),
            m if twins(m) => format!("{m} (Disk {i})"),
            m => m.to_string(),
        })
        .collect()
}

pub fn scan_drives() -> Vec<DriveInfo> {
    let found: Vec<(u32, Drive)> = (0..MAX_DRIVES).filter_map(|i| Drive::open(i).map(|d| (i, d))).collect();
    let models: Vec<(u32, String)> = found.iter().map(|(i, d)| (*i, d.model().unwrap_or_default())).collect();
    found
        .iter()
        .zip(unique_names(&models))
        .map(|((index, d), name)| DriveInfo {
            index: *index,
            name,
            ssd: d.ssd() == Some(true),
            // A sleeping disk is asked once it is awake.
            has_temp: d.asleep() || d.temp().is_some(),
        })
        .collect()
}

// ------------------------------------------------------------------------- GPU

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AdapterInfo {
    adapter: u32,
    luid_low: u32,
    luid_high: i32,
    sources: u32,
    precise_present_regions: i32,
}

#[repr(C)]
struct EnumAdapters2 {
    count: u32,
    list: *mut AdapterInfo,
}

#[repr(C)]
struct QueryAdapterInfo {
    adapter: u32,
    kind: u32,
    data: *mut c_void,
    size: u32,
}

/// D3DKMT_ADAPTER_PERFDATA
#[repr(C)]
#[derive(Default)]
struct PerfData {
    physical_adapter: u32,
    memory_frequency: u64,
    max_memory_frequency: u64,
    max_memory_frequency_oc: u64,
    memory_bandwidth: u64,
    pcie_bandwidth: u64,
    fan_rpm: u32,
    power: u32,
    /// Tenths of a degree Celsius.
    temperature: u32,
    power_state_override: u8,
}

/// KMTQAITYPE_ADAPTERPERFDATA
const ADAPTER_PERF_DATA: u32 = 62;

type EnumFn = unsafe extern "system" fn(*mut EnumAdapters2) -> i32;
type QueryFn = unsafe extern "system" fn(*const QueryAdapterInfo) -> i32;
type CloseFn = unsafe extern "system" fn(*const u32) -> i32;

struct Gpu {
    enumerate: EnumFn,
    query: QueryFn,
    close: CloseFn,
}

impl Gpu {
    fn load() -> Option<Gpu> {
        type Raw = unsafe extern "system" fn() -> isize;
        unsafe {
            let lib = LoadLibraryExW(wide("gdi32.dll").as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            if lib.is_null() {
                return None;
            }
            let get = |n: &std::ffi::CStr| GetProcAddress(lib, n.as_ptr().cast());
            Some(Gpu {
                enumerate: std::mem::transmute::<Raw, EnumFn>(get(c"D3DKMTEnumAdapters2")?),
                query: std::mem::transmute::<Raw, QueryFn>(get(c"D3DKMTQueryAdapterInfo")?),
                close: std::mem::transmute::<Raw, CloseFn>(get(c"D3DKMTCloseAdapter")?),
            })
        }
    }

    /// The hottest GPU in °C, if a display driver reports a temperature.
    fn temp(&self) -> Option<f32> {
        unsafe {
            let mut e = EnumAdapters2 { count: 0, list: null_mut() };
            if (self.enumerate)(&mut e) != 0 || e.count == 0 {
                return None;
            }
            let mut list = vec![AdapterInfo::default(); e.count as usize];
            e.list = list.as_mut_ptr();
            if (self.enumerate)(&mut e) != 0 {
                return None;
            }
            let mut best: Option<f32> = None;
            for a in list.iter().take(e.count as usize) {
                let mut perf = PerfData::default();
                let q = QueryAdapterInfo {
                    adapter: a.adapter,
                    kind: ADAPTER_PERF_DATA,
                    data: (&raw mut perf).cast(),
                    size: size_of::<PerfData>() as u32,
                };
                let t = perf_temp((self.query)(&q), &perf);
                best = best.max_by(t);
                (self.close)(&a.adapter);
            }
            best
        }
    }
}

fn perf_temp(status: i32, perf: &PerfData) -> Option<f32> {
    let t = perf.temperature as f32 / 10.0;
    (status == 0 && (1.0..=150.0).contains(&t)).then_some(t)
}

/// The larger of two values that may be missing.
pub trait MaxBy {
    fn max_by(self, other: Self) -> Self;
}

impl MaxBy for Option<f32> {
    fn max_by(self, other: Self) -> Self {
        match (self, other) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }
}

// ------------------------------------------------------------------ the thread

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Wants {
    pub gpu_temp: bool,
    pub disk_temp: bool,
    /// The SSD numbers, for the write watch.
    pub ssd_list: bool,
}

impl Wants {
    fn any(self) -> bool {
        self.gpu_temp || self.disk_temp || self.ssd_list
    }
}

#[derive(Clone, Debug, Default)]
pub struct Readings {
    pub gpu_temp: Option<f32>,
    /// (name, °C) in drive order; `None` while the disk sleeps.
    pub disk_temps: Vec<(String, Option<f32>)>,
    /// `\\.\PhysicalDriveN` numbers of the SSDs; `None` until they are known.
    pub ssds: Option<Vec<u32>>,
}

/// The temperature to show: the named disk, or the hottest when `choice` is empty.
pub fn pick_disk_temp(all: &[(String, Option<f32>)], choice: &str) -> Option<f32> {
    all.iter().filter(|(n, _)| choice.is_empty() || n == choice).fold(None, |m, (_, t)| m.max_by(*t))
}

pub struct DeviceThread {
    shared: Arc<Mutex<Readings>>,
    ctl: Sender<Wants>,
    wants: Wants,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

const GPU_EVERY: Duration = Duration::from_secs(2);
const DISK_EVERY: Duration = Duration::from_secs(5);
/// Look for new disks now and then (a USB SSD may be plugged in).
const SCAN_EVERY: Duration = Duration::from_secs(120);

impl DeviceThread {
    /// The thread ends by itself when this is dropped. Nobody waits for it: it
    /// may be stuck in a drive that does not answer.
    pub fn start() -> DeviceThread {
        let shared = Arc::new(Mutex::new(Readings::default()));
        let (ctl, rx) = channel::<Wants>();
        let out = Arc::clone(&shared);
        let _ = std::thread::Builder::new().name("devices".into()).spawn(move || {
            let gpu = Gpu::load();
            let mut wants = Wants::default();
            let mut drives: Vec<DriveInfo> = Vec::new();
            let (mut scanned, mut read_disks): (Option<Instant>, Option<Instant>) = (None, None);
            loop {
                let wait = if wants.any() { GPU_EVERY } else { Duration::from_secs(3600) };
                match rx.recv_timeout(wait) {
                    Ok(w) => wants = rx.try_iter().last().unwrap_or(w),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                let due = |t: Option<Instant>, every| t.is_none_or(|t: Instant| t.elapsed() >= every);
                if (wants.disk_temp || wants.ssd_list) && due(scanned, SCAN_EVERY) {
                    drives = scan_drives();
                    scanned = Some(Instant::now());
                    lock(&out).ssds = Some(drives.iter().filter(|d| d.ssd).map(|d| d.index).collect());
                }
                if !wants.disk_temp {
                    read_disks = None;
                } else if due(read_disks, DISK_EVERY) {
                    let temps = drives.iter().filter(|d| d.has_temp).map(|d| {
                        let t = Drive::open(d.index).filter(|h| !h.asleep()).and_then(|h| h.temp());
                        (d.name.clone(), t)
                    });
                    let temps = temps.collect();
                    lock(&out).disk_temps = temps;
                    read_disks = Some(Instant::now());
                }
                if wants.gpu_temp {
                    let t = gpu.as_ref().and_then(Gpu::temp);
                    lock(&out).gpu_temp = t;
                }
            }
        });
        DeviceThread { shared, ctl, wants: Wants::default() }
    }

    pub fn want(&mut self, w: Wants) {
        if w != self.wants {
            self.wants = w;
            let _ = self.ctl.send(w);
        }
    }

    /// The latest answers, whatever the devices are doing right now.
    pub fn latest(&self) -> Readings {
        lock(&self.shared).clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disk_names() {
        let models = [(0, "T500".into()), (1, "ORICO".into()), (2, "ORICO".into()), (3, String::new())];
        assert_eq!(unique_names(&models), ["T500", "ORICO (Disk 1)", "ORICO (Disk 2)", "Disk 3"]);
        assert_eq!(join_model("ATA", "Samsung SSD"), "ATA Samsung SSD");
        assert_eq!(join_model("Samsung", "Samsung SSD"), "Samsung SSD");
        assert_eq!(join_model("", "X"), "X");
        assert_eq!(join_model("V", ""), "V");
    }

    #[test]
    fn which_disk_temperature() {
        let all = [("T500".to_string(), Some(39.0)), ("HDD".to_string(), None), ("ORICO".to_string(), Some(45.0))];
        assert_eq!(pick_disk_temp(&all, ""), Some(45.0));
        assert_eq!(pick_disk_temp(&all, "T500"), Some(39.0));
        assert_eq!(pick_disk_temp(&all, "HDD"), None); // asleep
        assert_eq!(pick_disk_temp(&all, "gone"), None);
        assert_eq!(pick_disk_temp(&[], ""), None);
    }

    #[test]
    fn gpu_temperature_must_be_plausible() {
        let p = |temperature| PerfData { temperature, ..PerfData::default() };
        assert_eq!(perf_temp(0, &p(455)), Some(45.5));
        assert_eq!(perf_temp(0, &p(0)), None);
        assert_eq!(perf_temp(0, &p(60_000)), None);
        assert_eq!(perf_temp(-1, &p(455)), None);
    }

    #[test]
    fn answers_without_waiting() {
        let mut t = DeviceThread::start();
        let start = Instant::now();
        t.want(Wants { gpu_temp: true, disk_temp: true, ssd_list: true });
        let _ = t.latest();
        assert!(start.elapsed() < Duration::from_millis(100));
    }
}
