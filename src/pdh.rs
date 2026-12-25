//! Thin wrapper over the Performance Data Helper (PDH) interface. Counters are
//! added by their English names, so they work on any Windows language.

use std::ptr::{null, null_mut};

use windows_sys::Win32::System::Performance::{
    PDH_CSTATUS_NEW_DATA, PDH_CSTATUS_VALID_DATA, PDH_FMT_COUNTERVALUE, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE,
    PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA, PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData,
    PdhGetFormattedCounterArrayW, PdhGetFormattedCounterValue, PdhOpenQueryW, PdhRemoveCounter,
};

use crate::win::{from_wide_ptr, wide};

/// Values above 100 are wanted (CPU utility passes 100 with turbo).
const PDH_FMT_NOCAP100: u32 = 0x0000_8000;
const FORMAT: u32 = PDH_FMT_DOUBLE | PDH_FMT_NOCAP100;

pub struct Query(PDH_HQUERY);
pub struct Counter(PDH_HCOUNTER);

fn valid(status: u32) -> bool {
    status == PDH_CSTATUS_VALID_DATA || status == PDH_CSTATUS_NEW_DATA
}

impl Query {
    pub fn new() -> Option<Query> {
        let mut q: PDH_HQUERY = null_mut();
        (unsafe { PdhOpenQueryW(null(), 0, &mut q) } == 0).then_some(Query(q))
    }

    pub fn add(&self, path: &str) -> Option<Counter> {
        let mut c: PDH_HCOUNTER = null_mut();
        (unsafe { PdhAddEnglishCounterW(self.0, wide(path).as_ptr(), 0, &mut c) } == 0).then_some(Counter(c))
    }

    /// Adds the counter when it is wanted, removes it when it is not.
    pub fn want(&self, slot: &mut Option<Counter>, on: bool, path: &str) {
        if on && slot.is_none() {
            *slot = self.add(path);
        } else if !on && let Some(c) = slot.take() {
            unsafe { PdhRemoveCounter(c.0) };
        }
    }

    /// False when there is no fresh data; old values must then not be shown.
    pub fn collect(&self) -> bool {
        unsafe { PdhCollectQueryData(self.0) == 0 }
    }
}

impl Drop for Query {
    fn drop(&mut self) {
        unsafe { PdhCloseQuery(self.0) };
    }
}

impl Counter {
    /// The value, or `None` until two readings have been collected.
    pub fn value(&self) -> Option<f64> {
        let mut v = PDH_FMT_COUNTERVALUE::default();
        let rc = unsafe { PdhGetFormattedCounterValue(self.0, FORMAT, null_mut(), &mut v) };
        if rc != 0 || !valid(v.CStatus) {
            return None;
        }
        Some(unsafe { v.Anonymous.doubleValue }).filter(|d| d.is_finite())
    }

    /// Every instance of a wildcard counter as (instance name, value).
    pub fn array(&self) -> Vec<(String, f64)> {
        let mut buf: Vec<u64> = Vec::new(); // u64 keeps the items aligned
        for _ in 0..4 {
            let mut size = (buf.len() * 8) as u32;
            let mut count = 0u32;
            let items: *mut PDH_FMT_COUNTERVALUE_ITEM_W =
                if buf.is_empty() { null_mut() } else { buf.as_mut_ptr().cast() };
            match unsafe { PdhGetFormattedCounterArrayW(self.0, FORMAT, &mut size, &mut count, items) } {
                // First call, or an instance appeared in between.
                PDH_MORE_DATA => buf.resize((size as usize).div_ceil(8) + 64, 0),
                0 if !items.is_null() => {
                    let items = unsafe { std::slice::from_raw_parts(items, count as usize) };
                    return items
                        .iter()
                        .filter(|it| valid(it.FmtValue.CStatus))
                        .map(|it| unsafe { (from_wide_ptr(it.szName), it.FmtValue.Anonymous.doubleValue) })
                        .filter(|(_, v)| v.is_finite())
                        .collect();
                }
                _ => break,
            }
        }
        Vec::new()
    }
}
