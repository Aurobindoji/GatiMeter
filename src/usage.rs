//! Traffic per day, kept as `date,upload_bytes,download_bytes` lines, and the
//! daily data limit.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

use crate::fmt;
use crate::store;
use crate::win::Date;

pub const FILE: &str = "history.csv";
const HEADER: &str = "date,upload_bytes,download_bytes\r\n";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Traffic {
    pub up: u64,
    pub down: u64,
}

impl Traffic {
    pub fn total(self) -> u64 {
        self.up.saturating_add(self.down)
    }

    fn add(&mut self, o: Traffic) {
        self.up = self.up.saturating_add(o.up);
        self.down = self.down.saturating_add(o.down);
    }
}

type Days = BTreeMap<Date, Traffic>;

pub struct Usage {
    path: PathBuf,
    days: Days,
    dirty: bool,
}

fn parse(text: &str) -> Days {
    let mut days = Days::new();
    for line in text.lines() {
        let f: Vec<&str> = line.split(',').map(str::trim).collect();
        let [d, u, w, ..] = f[..] else { continue };
        if let (Some(d), Ok(up), Ok(down)) = (Date::parse(d), u.parse(), w.parse()) {
            days.entry(d).or_default().add(Traffic { up, down });
        }
    }
    days
}

fn to_text(days: &Days) -> String {
    let mut s = String::from(HEADER);
    for (d, t) in days {
        let _ = write!(s, "{d},{},{}\r\n", t.up, t.down);
    }
    s
}

impl Usage {
    pub fn load(path: PathBuf) -> Usage {
        let sane = |t: &str| t.starts_with(HEADER.trim_end()) || !parse(t).is_empty();
        let days = store::load(&path, sane).map(|t| parse(&t)).unwrap_or_default();
        Usage { path, days, dirty: false }
    }

    pub fn save(&mut self) -> std::io::Result<()> {
        if self.dirty {
            store::save(&self.path, &to_text(&self.days))?;
            self.dirty = false;
        }
        Ok(())
    }

    pub fn add(&mut self, day: Date, t: Traffic) {
        if t.total() > 0 {
            self.days.entry(day).or_default().add(t);
            self.dirty = true;
        }
    }

    pub fn day(&self, d: Date) -> Traffic {
        self.days.get(&d).copied().unwrap_or_default()
    }

    pub fn month(&self, y: i32, m: u32) -> Traffic {
        let mut t = Traffic::default();
        let whole = Date { y, m, d: 1 }..=Date { y, m, d: 31 };
        self.days.range(whole).for_each(|(_, v)| t.add(*v));
        t
    }

    /// The history window's text; columns are separated by tabs.
    pub fn report(&self, today: Date, network: &str, limit: u64) -> String {
        let mut s = String::new();
        let line = |s: &mut String, name: &str, t: Traffic, bar: String| {
            let _ = writeln!(
                s,
                "{name}\t{}\t{}\t{}\t{bar}",
                fmt::bytes(t.up),
                fmt::bytes(t.down),
                fmt::bytes(t.total())
            );
        };
        let head = |s: &mut String, name: &str| {
            let _ = writeln!(s, "{name}\t{}\t{}\t{}", tr!("Upload", "भेजा"), tr!("Download", "आया"), tr!("Total", "कुल"));
        };
        let _ = writeln!(s, "{}: {network}", tr!("Network", "नेटवर्क"));
        if limit > 0 {
            let used = self.day(today).total();
            let _ = writeln!(
                s,
                "{}: {} / {} ({}%)",
                tr!("Daily data limit", "रोज़ की data सीमा"),
                fmt::bytes(used),
                fmt::bytes(limit),
                used.saturating_mul(100) / limit
            );
        }
        s.push('\n');
        head(&mut s, "");
        line(&mut s, tr!("Today", "आज"), self.day(today), String::new());
        line(&mut s, tr!("This month", "इस महीने"), self.month(today.y, today.m), String::new());

        let mut months: BTreeMap<(i32, u32), Traffic> = BTreeMap::new();
        for (d, t) in &self.days {
            months.entry((d.y, d.m)).or_default().add(*t);
        }
        let mut table = |title: &str, rows: Vec<(String, Traffic)>| {
            s.push('\n');
            head(&mut s, title);
            let top = rows.iter().map(|r| r.1.total()).max().unwrap_or(0);
            for (name, t) in rows {
                line(&mut s, &name, t, bar(t.total(), top));
            }
        };
        table(
            tr!("By month", "महीनेवार"),
            months.iter().rev().take(24).map(|((y, m), t)| (format!("{y:04}-{m:02}"), *t)).collect(),
        );
        table(
            tr!("By day", "दिनवार"),
            self.days.iter().rev().take(92).map(|(d, t)| (d.to_string(), *t)).collect(),
        );
        if self.days.is_empty() {
            let _ = writeln!(s, "{}", tr!("(nothing recorded yet)", "(अभी कुछ दर्ज नहीं हुआ)"));
        }
        s
    }
}

/// A bar of up to 20 blocks; anything above zero shows at least one.
fn bar(v: u64, top: u64) -> String {
    if v == 0 || top == 0 {
        return String::new();
    }
    let n = (v as f64 / top as f64 * 20.0).round().clamp(1.0, 20.0);
    "█".repeat(n as usize)
}

/// Says once a day, at 80 % and again at 100 %, that the limit is near.
#[derive(Default)]
pub struct LimitWatch {
    day: Option<Date>,
    told: u8,
}

impl LimitWatch {
    /// The percentage to announce now, if any.
    pub fn check(&mut self, today: Date, used: u64, limit: u64) -> Option<u8> {
        if self.day != Some(today) {
            *self = LimitWatch { day: Some(today), told: 0 };
        }
        if limit == 0 {
            self.told = 0;
            return None;
        }
        let level = if used >= limit { 100 } else if used >= limit / 5 * 4 { 80 } else { 0 };
        let news = level > self.told;
        // Follows the level down too, so a raised limit is announced again later.
        self.told = level;
        news.then_some(level)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::TestDir;

    const DAY: Date = Date { y: 2026, m: 11, d: 2 };

    fn t(up: u64, down: u64) -> Traffic {
        Traffic { up, down }
    }

    #[test]
    fn parses_and_sums() {
        let days = parse("date,upload_bytes,download_bytes\n2026-11-01,10,20\n2026-11-02,1,2\nbad\n2026-10-31,5,5\n2026-11-02,1,0\n");
        let u = Usage { path: PathBuf::new(), days, dirty: false };
        assert_eq!(u.days.len(), 3);
        assert_eq!(u.month(2026, 11), t(12, 22));
        assert_eq!(u.day(DAY), t(2, 2));
        assert_eq!(parse(&to_text(&u.days)), u.days);
    }

    #[test]
    fn survives_a_power_cut() {
        let d = TestDir::new("usage");
        let p = d.0.join(FILE);
        let mut u = Usage::load(p.clone());
        u.add(DAY, t(100, 200));
        u.save().unwrap();
        u.add(DAY, t(1, 1));
        u.save().unwrap();
        std::fs::write(&p, vec![0u8; 100]).unwrap();
        // 0.1.10 started from zero here and then overwrote the history.
        assert_eq!(Usage::load(p).day(DAY), t(100, 200));
    }

    #[test]
    fn saves_only_when_needed() {
        let d = TestDir::new("usage-clean");
        let p = d.0.join(FILE);
        let mut u = Usage::load(p.clone());
        u.add(DAY, t(0, 0));
        u.save().unwrap();
        assert!(!p.exists());
        u.add(DAY, t(3, 4));
        u.save().unwrap();
        assert_eq!(Usage::load(p).day(DAY), t(3, 4));
    }

    #[test]
    fn report_has_every_part() {
        let mut u = Usage { path: PathBuf::new(), days: Days::new(), dirty: false };
        assert!(u.report(DAY, "Wi-Fi", 0).contains("nothing recorded"));
        u.add(DAY, t(1024, 1024));
        u.add(Date { d: 1, ..DAY }, t(0, 1));
        let r = u.report(DAY, "Wi-Fi", 4096);
        assert!(r.contains("Network: Wi-Fi"));
        assert!(r.contains("2.00 KB / 4.00 KB (50%)"));
        assert!(r.contains("2026-11-02\t1.00 KB\t1.00 KB\t2.00 KB\t████████████████████"));
        assert!(r.contains("2026-11-01\t0 B\t1 B\t1 B\t█\n"));
    }

    #[test]
    fn the_limit_is_announced_twice_a_day() {
        let mut w = LimitWatch::default();
        assert_eq!(w.check(DAY, 70, 100), None);
        assert_eq!(w.check(DAY, 81, 100), Some(80));
        assert_eq!(w.check(DAY, 90, 100), None);
        assert_eq!(w.check(DAY, 100, 100), Some(100));
        assert_eq!(w.check(DAY, 500, 100), None);
        let next = Date { d: 3, ..DAY };
        assert_eq!(w.check(next, 10, 100), None);
        assert_eq!(w.check(next, 200, 100), Some(100));
        assert_eq!(w.check(next, 200, 1000), None); // raised
        assert_eq!(w.check(next, 900, 1000), Some(80));
        assert_eq!(w.check(next, 900, 0), None); // off
    }
}
