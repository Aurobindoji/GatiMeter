#![windows_subsystem = "windows"]

//! GatiMeter: network speed, system load and SSD-write warnings on the
//! Windows taskbar. Only user-mode Windows interfaces; no kernel driver.
//!
//! Layout of the program:
//!
//! * readings: `net`, `pdh`, `devices` (own thread: disks and GPU can be slow),
//!   `procs`, `writes`, collected by `sampler`;
//! * data: `config`, `usage`, both saved through `store`;
//! * windows: `bar` (taskbar), `float`, `tray`, `menu`, `arrange`, `textwin`,
//!   drawn with `draw` and `theme`;
//! * `app` holds the state and the message loop.

#[macro_use]
mod lang;

mod app;
mod arrange;
mod bar;
mod config;
mod devices;
mod draw;
mod float;
mod fmt;
mod menu;
mod net;
mod pdh;
mod procs;
mod sampler;
mod store;
mod textwin;
mod theme;
mod tray;
mod usage;
mod win;
mod writes;

use std::path::PathBuf;

/// What the command line asks for.
#[derive(Debug, Default, PartialEq)]
struct Args {
    probe: bool,
    /// `--data-dir <folder>`: keep settings and history there. Such a copy
    /// runs beside the normal one (portable use, testing).
    data_dir: Option<PathBuf>,
}

fn parse_args(list: impl IntoIterator<Item = String>) -> Args {
    let mut a = Args::default();
    let mut it = list.into_iter();
    while let Some(x) = it.next() {
        match x.as_str() {
            "--probe" => a.probe = true,
            "--data-dir" => a.data_dir = it.next().filter(|d| !d.is_empty()).map(PathBuf::from),
            _ => {}
        }
    }
    a
}

fn main() {
    let args = parse_args(std::env::args().skip(1));
    if args.probe {
        probe();
        return;
    }
    let dir = win::data_dir(args.data_dir.as_deref());
    log_panics(dir.clone());

    let language = config::Settings::load(&dir.join(config::FILE)).language;
    lang::set(language);
    let Some(_lock) = win::single_instance(args.data_dir.as_deref()) else {
        win::message_box(
            std::ptr::null_mut(),
            tr!(
                "GatiMeter is already running.\n\nRight-click its readout on the taskbar, or its icon in the notification area, for the menu.",
                "GatiMeter पहले से चल रहा है।\n\nMenu के लिए taskbar पर उसके readout या notification area में उसके icon पर right-click करें।"
            ),
            "GatiMeter",
        );
        return;
    };
    app::run(dir);
}

/// The program has no console, so a crash would vanish without a trace.
/// Each one is added to `crash.log` in the data folder.
fn log_panics(dir: PathBuf) {
    std::panic::set_hook(Box::new(move |info| {
        let line = format!("{}  v{}  {info}\r\n", win::now_text(), win::VERSION);
        let _ = store::append(&dir.join("crash.log"), "", &line, 64 * 1024);
    }));
}

/// `GatiMeter.exe --probe > probe.txt` prints three readings, for bug reports.
fn probe() {
    unsafe {
        windows_sys::Win32::System::Console::AttachConsole(u32::MAX);
    }
    for (i, s) in sampler::probe(3, std::time::Duration::from_secs(1)).iter().enumerate() {
        println!("--- reading {}", i + 1);
        println!("{s:#?}");
    }
    println!("--- disks");
    for d in devices::scan_drives() {
        println!("{d:?}");
    }
    println!("--- busiest writers since they started");
    print!("{}", writes::probe_text());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_line() {
        let p = |v: &[&str]| parse_args(v.iter().map(|s| s.to_string()));
        assert_eq!(p(&[]), Args::default());
        assert!(p(&["--probe"]).probe);
        assert_eq!(p(&["--data-dir", "D:\\gm"]).data_dir, Some(PathBuf::from("D:\\gm")));
        assert_eq!(p(&["--data-dir"]).data_dir, None);
    }
}
