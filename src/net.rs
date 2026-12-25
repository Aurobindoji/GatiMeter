//! Network speed from the interface byte counters (`GetIfTable2`).
//!
//! Every adapter is followed on its own, so an adapter that comes, goes or
//! restarts its counters never disturbs the figures of the others.

use std::collections::HashMap;
use std::ptr::null_mut;
use std::time::Instant;

use windows_sys::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};

use crate::usage::Traffic;
use crate::win::from_wide;

const IF_TYPE_SOFTWARE_LOOPBACK: u32 = 24;
const IF_OPER_STATUS_UP: i32 = 1;
// Bits of MIB_IF_ROW2.InterfaceAndOperStatusFlags.
const FLAG_HARDWARE: u8 = 0x01;
const FLAG_FILTER: u8 = 0x02;

/// One adapter's counters at one moment.
#[derive(Clone, Debug, Default)]
pub struct Row {
    pub id: u64,
    pub name: String,
    pub up: bool,
    pub hardware: bool,
    /// Bytes since the adapter started.
    pub count: Traffic,
}

#[derive(Clone, Debug, Default)]
pub struct NetReading {
    pub up_bps: f64,
    pub down_bps: f64,
    /// Bytes since the previous reading (for the daily totals).
    pub delta: Traffic,
    /// Adapters that can be picked from the menu, sorted.
    pub adapters: Vec<String>,
    /// Adapters added up for this reading.
    pub measured: Vec<String>,
}

fn read_rows() -> Option<Vec<Row>> {
    let mut out = Vec::new();
    unsafe {
        let mut table: *mut MIB_IF_TABLE2 = null_mut();
        if GetIfTable2(&mut table) != 0 || table.is_null() {
            return None;
        }
        let rows = std::slice::from_raw_parts((*table).Table.as_ptr(), (*table).NumEntries as usize);
        for r in rows {
            let flags = r.InterfaceAndOperStatusFlags._bitfield;
            if flags & FLAG_FILTER == 0 && r.Type != IF_TYPE_SOFTWARE_LOOPBACK {
                out.push(Row {
                    id: r.InterfaceLuid.Value,
                    name: from_wide(&r.Alias),
                    up: r.OperStatus == IF_OPER_STATUS_UP,
                    hardware: flags & FLAG_HARDWARE != 0,
                    count: Traffic { up: r.OutOctets, down: r.InOctets },
                });
            }
        }
        FreeMibTable(table.cast());
    }
    Some(out)
}

/// Growth of a counter. One that went back was restarted, so everything it
/// shows now is new.
fn grown(before: u64, now: u64) -> u64 {
    if now >= before { now - before } else { now }
}

#[derive(Default)]
pub struct NetMeter {
    prev: HashMap<u64, Traffic>,
    at: Option<Instant>,
}

impl NetMeter {
    /// `wanted` is an adapter name, or empty for every connected hardware adapter.
    pub fn sample(&mut self, wanted: &str) -> NetReading {
        match read_rows() {
            Some(rows) => self.step(&rows, wanted, Instant::now()),
            // Keep the old counters: the next reading then covers both intervals.
            None => NetReading::default(),
        }
    }

    fn step(&mut self, rows: &[Row], wanted: &str, now: Instant) -> NetReading {
        let mut out = NetReading::default();
        for r in rows {
            // Idle virtual adapters (Wi-Fi Direct and the like) never carried a byte.
            if r.up && r.count.total() > 0 && !r.name.is_empty() && !out.adapters.contains(&r.name) {
                out.adapters.push(r.name.clone());
            }
            let before = self.prev.insert(r.id, r.count);
            let take = if wanted.is_empty() { r.up && r.hardware } else { r.name == wanted };
            if !take {
                continue;
            }
            if !out.measured.contains(&r.name) {
                out.measured.push(r.name.clone());
            }
            // An adapter seen for the first time only sets its starting point.
            if let Some(b) = before {
                out.delta.up += grown(b.up, r.count.up);
                out.delta.down += grown(b.down, r.count.down);
            }
        }
        out.adapters.sort_by_key(|a| a.to_lowercase());
        let secs = self.at.replace(now).map_or(0.0, |t| now.duration_since(t).as_secs_f64());
        if secs > 0.0 {
            out.up_bps = out.delta.up as f64 / secs;
            out.down_bps = out.delta.down as f64 / secs;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn row(id: u64, name: &str, up: u64, down: u64) -> Row {
        Row { id, name: name.into(), up: true, hardware: true, count: Traffic { up, down } }
    }

    struct Bench(NetMeter, Instant);

    impl Bench {
        fn new() -> Bench {
            Bench(NetMeter::default(), Instant::now())
        }

        /// The next reading, two seconds later.
        fn next(&mut self, rows: &[Row], wanted: &str) -> NetReading {
            self.1 += Duration::from_secs(2);
            self.0.step(rows, wanted, self.1)
        }
    }

    #[test]
    fn adds_up_all_adapters() {
        let mut b = Bench::new();
        let r = b.next(&[row(1, "Wi-Fi", 1000, 5000), row(2, "Ethernet", 10, 10)], "");
        assert_eq!((r.delta, r.down_bps), (Traffic::default(), 0.0));
        let r = b.next(&[row(1, "Wi-Fi", 1100, 7000), row(2, "Ethernet", 20, 30)], "");
        assert_eq!(r.delta, Traffic { up: 110, down: 2020 });
        assert_eq!((r.up_bps, r.down_bps), (55.0, 1010.0));
        assert_eq!(r.adapters, ["Ethernet", "Wi-Fi"]);
        assert_eq!(r.measured, ["Wi-Fi", "Ethernet"]);
    }

    #[test]
    fn an_adapter_that_comes_or_goes_does_not_disturb_the_others() {
        let mut b = Bench::new();
        b.next(&[row(1, "Wi-Fi", 0, 1000)], "");
        // USB tethering appears with old counters: only Wi-Fi's traffic counts.
        let r = b.next(&[row(1, "Wi-Fi", 0, 1500), row(2, "USB", 0, 9_000_000)], "");
        assert_eq!(r.delta.down, 500);
        let r = b.next(&[row(1, "Wi-Fi", 0, 1700), row(2, "USB", 0, 9_000_100)], "");
        assert_eq!(r.delta.down, 300);
        let r = b.next(&[row(1, "Wi-Fi", 0, 1800)], "");
        assert_eq!(r.delta.down, 100);
    }

    #[test]
    fn a_restarted_counter_counts_from_zero() {
        let mut b = Bench::new();
        b.next(&[row(1, "Wi-Fi", 500, 8000), row(2, "Ethernet", 0, 100)], "");
        let r = b.next(&[row(1, "Wi-Fi", 10, 40), row(2, "Ethernet", 0, 160)], "");
        assert_eq!(r.delta, Traffic { up: 10, down: 100 });
    }

    #[test]
    fn one_chosen_adapter() {
        let mut b = Bench::new();
        let vpn = |n| Row { hardware: false, ..row(3, "VPN", n, n) };
        b.next(&[row(1, "Wi-Fi", 0, 0), vpn(0)], "");
        let r = b.next(&[row(1, "Wi-Fi", 50, 50), vpn(7)], "VPN"); // just switched: no gap
        assert_eq!(r.delta, Traffic { up: 7, down: 7 });
        assert_eq!(b.next(&[row(1, "Wi-Fi", 60, 60), vpn(9)], "").delta.up, 10);
        assert!(b.next(&[], "gone").measured.is_empty());
    }

    #[test]
    fn reads_this_pc() {
        assert!(!read_rows().expect("interface table").is_empty());
    }
}
