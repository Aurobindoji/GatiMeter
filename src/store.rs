//! Files that must survive crashes, power cuts and other programs.
//!
//! * A save goes to a temporary file, is flushed to the disk and then takes the
//!   place of the old file in one step; the old one stays as `<name>.bak`.
//! * A file that cannot be read or makes no sense is never overwritten: it is
//!   put aside as `<name>.damaged-<time>` and the backup is used.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::ptr::null;
use std::time::Duration;

use windows_sys::Win32::Storage::FileSystem::{REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW};

use crate::win;

fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name: OsString = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// Reads a whole text file. A file another program holds for a moment (virus
/// scanner, backup) is tried again; odd bytes never make the whole file fail.
fn read(path: &Path) -> io::Result<String> {
    const SHARING_VIOLATION: i32 = 32;
    const LOCK_VIOLATION: i32 = 33;
    let mut tries = 0;
    loop {
        match fs::read(path) {
            Ok(b) => return Ok(String::from_utf8_lossy(b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&b)).into_owned()),
            Err(e) if matches!(e.raw_os_error(), Some(SHARING_VIOLATION | LOCK_VIOLATION)) && tries < 10 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(e),
        }
    }
}

/// The text of `path`, or `None` when there is no such file. `sane` says
/// whether a text looks like the expected file.
pub fn load(path: &Path, sane: impl Fn(&str) -> bool) -> Option<String> {
    match read(path) {
        Ok(t) if sane(&t) => return Some(t),
        Err(e) if e.kind() == ErrorKind::NotFound => return None,
        _ => {}
    }
    let stamp: String = win::now_text().chars().filter(|c| c.is_ascii_digit()).collect();
    let _ = fs::rename(path, beside(path, &format!(".damaged-{stamp}")));
    read(&beside(path, ".bak")).ok().filter(|t| sane(t))
}

pub fn save(path: &Path, text: &str) -> io::Result<()> {
    let tmp = beside(path, ".tmp");
    let mut f = File::create(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    drop(f);
    if path.exists() {
        let w = |p: &Path| win::wide(&p.to_string_lossy());
        let ok = unsafe {
            ReplaceFileW(
                w(path).as_ptr(),
                w(&tmp).as_ptr(),
                w(&beside(path, ".bak")).as_ptr(),
                REPLACEFILE_IGNORE_MERGE_ERRORS,
                null(),
                null(),
            )
        };
        if ok != 0 {
            return Ok(());
        }
    }
    // First save, or a file system without ReplaceFile.
    fs::rename(&tmp, path)
}

/// Adds `line` to a log, starting it with `header`. A log above `max` bytes
/// loses its older half first.
pub fn append(path: &Path, header: &str, line: &str, max: u64) -> io::Result<()> {
    let len = fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    if len > max {
        let old = read(path)?;
        let lines: Vec<&str> = old.lines().filter(|l| !l.is_empty() && *l != header.trim_end()).collect();
        let mut kept = header.to_string();
        for l in &lines[lines.len() / 2..] {
            kept.push_str(l);
            kept.push_str("\r\n");
        }
        save(path, &kept)?;
    }
    let mut f = OpenOptions::new().create(true).append(true).open(path)?;
    if len == 0 {
        f.write_all(header.as_bytes())?;
    }
    f.write_all(line.as_bytes())
}

pub fn read_log(path: &Path) -> String {
    read(path).unwrap_or_default()
}

/// A folder of its own for one test, removed afterwards.
#[cfg(test)]
pub struct TestDir(pub PathBuf);

#[cfg(test)]
impl TestDir {
    pub fn new(name: &str) -> TestDir {
        let d = std::env::temp_dir().join(format!("gatimeter-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        TestDir(d)
    }
}

#[cfg(test)]
impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sane(t: &str) -> bool {
        t.starts_with("ok")
    }

    #[test]
    fn save_keeps_the_previous_version() {
        let d = TestDir::new("store");
        let p = d.0.join("a.csv");
        assert_eq!(load(&p, sane), None);
        save(&p, "ok 1").unwrap();
        save(&p, "ok 2").unwrap();
        assert_eq!(load(&p, sane).as_deref(), Some("ok 2"));
        assert_eq!(fs::read_to_string(d.0.join("a.csv.bak")).unwrap(), "ok 1");
        assert!(!d.0.join("a.csv.tmp").exists());
    }

    #[test]
    fn a_damaged_file_is_put_aside_and_the_backup_used() {
        let d = TestDir::new("damaged");
        let p = d.0.join("a.csv");
        save(&p, "ok old").unwrap();
        save(&p, "ok new").unwrap();
        fs::write(&p, [0u8; 64]).unwrap(); // what a power cut can leave behind
        assert_eq!(load(&p, sane).as_deref(), Some("ok old"));
        let aside = fs::read_dir(&d.0)
            .unwrap()
            .any(|e| e.unwrap().file_name().to_string_lossy().starts_with("a.csv.damaged-"));
        assert!(aside);
        // The next save must not push the good backup out.
        save(&p, "ok again").unwrap();
        assert_eq!(fs::read_to_string(d.0.join("a.csv.bak")).unwrap(), "ok old");
    }

    #[test]
    fn a_deleted_file_starts_fresh() {
        let d = TestDir::new("deleted");
        let p = d.0.join("a.csv");
        save(&p, "ok 1").unwrap();
        save(&p, "ok 2").unwrap();
        fs::remove_file(&p).unwrap();
        assert_eq!(load(&p, sane), None);
    }

    #[test]
    fn odd_bytes_do_not_lose_the_file() {
        let d = TestDir::new("bytes");
        let p = d.0.join("a.csv");
        fs::write(&p, b"\xEF\xBB\xBFok caf\xE9\nline 2").unwrap();
        assert!(load(&p, sane).unwrap().contains("line 2"));
    }

    #[test]
    fn long_logs_are_cut() {
        let d = TestDir::new("log");
        let p = d.0.join("log.csv");
        for i in 0..100 {
            append(&p, "h\r\n", &format!("line {i}\r\n"), 400).unwrap();
        }
        let t = read_log(&p);
        assert!(t.starts_with("h\r\n") && t.ends_with("line 99\r\n"));
        assert!(t.len() < 500);
        assert_eq!(t.matches("h\r\n").count(), 1);
    }
}
