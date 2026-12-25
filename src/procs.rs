//! Every process's write counter, read with one
//! `NtQuerySystemInformation(SystemProcessInformation)` call.
//!
//! No process is opened, so services that run as SYSTEM are included without
//! admin rights. The counters are the ones `GetProcessIoCounters` and Task
//! Manager's "I/O write bytes" give; they also count pipes and some network
//! traffic.

use windows_sys::Wdk::System::SystemInformation::{NtQuerySystemInformation, SystemProcessInformation};

/// Idle (0) and System (4): listed, but never blamed for anything.
pub const LAST_KERNEL_PID: u32 = 4;

#[derive(Clone, Debug, PartialEq)]
pub struct Proc {
    pub pid: u32,
    /// Start time (100 ns since 1601): with `pid` it names one process for good.
    pub started: i64,
    pub name: String,
    /// Bytes written since the process started (all write I/O).
    pub written: u64,
}

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

/// `SYSTEM_PROCESS_INFORMATION`. `create_time` lies inside the documented
/// structure's `Reserved1`, `io` is its `Reserved7`: read, write and other
/// operation counts, then read, write and other byte counts.
#[repr(C)]
#[allow(dead_code)]
struct Info {
    next_entry_offset: u32,
    number_of_threads: u32,
    reserved1: [u8; 24],
    create_time: i64,
    user_time: i64,
    kernel_time: i64,
    image_name: UnicodeString,
    base_priority: i32,
    unique_process_id: usize,
    reserved2: usize,
    handle_count: u32,
    session_id: u32,
    reserved3: usize,
    peak_virtual_size: usize,
    virtual_size: usize,
    reserved4: u32,
    peak_working_set_size: usize,
    working_set_size: usize,
    reserved5: usize,
    quota_paged_pool_usage: usize,
    reserved6: usize,
    quota_non_paged_pool_usage: usize,
    pagefile_usage: usize,
    peak_pagefile_usage: usize,
    private_page_count: usize,
    io: [i64; 6],
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    use std::mem::offset_of;
    assert!(size_of::<Info>() == 0x100);
    assert!(offset_of!(Info, create_time) == 0x20);
    assert!(offset_of!(Info, image_name) == 0x38);
    assert!(offset_of!(Info, unique_process_id) == 0x50);
    assert!(offset_of!(Info, io) == 0xD0);
};

const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004_u32 as i32;
const IO_WRITE_BYTES: usize = 4;

/// Reads the list; the buffer is reused from call to call.
#[derive(Default)]
pub struct ProcReader {
    buf: Vec<u64>,
}

impl ProcReader {
    pub fn read(&mut self) -> Option<Vec<Proc>> {
        if self.buf.is_empty() {
            self.buf.resize(64 * 1024, 0); // 512 KB: a few hundred processes
        }
        for _ in 0..5 {
            let size = (self.buf.len() * 8) as u32;
            let mut need = 0u32;
            let status = unsafe {
                NtQuerySystemInformation(SystemProcessInformation, self.buf.as_mut_ptr().cast(), size, &mut need)
            };
            if status == STATUS_INFO_LENGTH_MISMATCH {
                let bytes = need.max(size) as usize + 128 * 1024; // room for newcomers
                self.buf.resize(bytes.div_ceil(8), 0);
            } else if status >= 0 {
                return Some(unsafe { parse(&self.buf) });
            } else {
                return None;
            }
        }
        None
    }
}

/// # Safety
/// `buf` must hold what `NtQuerySystemInformation(SystemProcessInformation)`
/// wrote into it at this address (names are pointers into the buffer).
unsafe fn parse(buf: &[u64]) -> Vec<Proc> {
    let base = buf.as_ptr().cast::<u8>();
    let len = size_of_val(buf);
    let inside = base as usize..base as usize + len;
    let mut out = Vec::new();
    let mut off = 0usize;
    while off + size_of::<Info>() <= len {
        let p = unsafe { &*base.add(off).cast::<Info>() };
        let (at, bytes) = (p.image_name.buffer as usize, p.image_name.length as usize);
        let name = if inside.contains(&at) && at + bytes <= inside.end {
            String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p.image_name.buffer, bytes / 2) })
        } else if p.unique_process_id == 0 {
            "Idle".into()
        } else {
            String::new()
        };
        out.push(Proc {
            pid: p.unique_process_id as u32,
            started: p.create_time,
            name,
            written: p.io[IO_WRITE_BYTES].max(0) as u64,
        });
        if p.next_entry_offset == 0 {
            break;
        }
        off += p.next_entry_offset as usize;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_this_pc() {
        let list = ProcReader::default().read().expect("process list");
        assert!(list.len() > 10);
        assert!(list.iter().any(|p| p.pid == 4 && p.name == "System"));
        let me = list.iter().find(|p| p.pid == std::process::id()).expect("own process");
        assert!(me.name.to_lowercase().ends_with(".exe"));
        // Started within the last hour, by the clock the steps are measured with.
        let age = crate::writes::filetime_now() - me.started;
        assert!((0..36_000_000_000).contains(&age), "{age}");
    }
}
