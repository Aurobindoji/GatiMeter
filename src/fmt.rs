//! Numbers as text: speeds, byte counts, percentages, temperatures, durations.

/// Bytes per second as "12.3 KB/s" (base 1024), or as "98.4 Kb/s" (bits, base 1000).
pub fn speed(bytes_per_sec: f64, bits: bool) -> String {
    let (mut v, base, units) = if bits {
        (bytes_per_sec * 8.0, 1000.0, ["b/s", "Kb/s", "Mb/s", "Gb/s", "Tb/s"])
    } else {
        (bytes_per_sec, 1024.0, ["B/s", "KB/s", "MB/s", "GB/s", "TB/s"])
    };
    if !v.is_finite() || v < 0.0 {
        v = 0.0;
    }
    if v < 999.5 {
        return format!("{v:.0} {}", units[0]);
    }
    // The next unit takes over before the text would grow to "1000.0".
    let mut i = 0;
    while i == 0 || (v >= 999.95 && i + 1 < units.len()) {
        v /= base;
        i += 1;
    }
    format!("{v:.1} {}", units[i])
}

/// The widest text `speed` gives: keeps the column from jumping.
pub fn speed_template(bits: bool) -> &'static str {
    if bits { "888.8 Mb/s" } else { "888.8 MB/s" }
}

/// Totals such as "1.23 GB" (base 1024), always three digits.
pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 7] = ["B", "KB", "MB", "GB", "TB", "PB", "EB"];
    if n < 1024 {
        return format!("{n} B");
    }
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i + 1 < UNITS.len() {
        v /= 1024.0;
        i += 1;
    }
    let digits = if v >= 99.95 { 0 } else if v >= 9.995 { 1 } else { 2 };
    format!("{v:.digits$} {}", UNITS[i])
}

pub fn percent(p: Option<f32>) -> String {
    p.map_or("--".into(), |p| format!("{:.0}%", p.clamp(0.0, 100.0)))
}

pub fn temp(c: Option<f32>) -> String {
    c.map_or("--".into(), |c| format!("{c:.0}°C"))
}

pub fn minutes(m: u64) -> String {
    match (m / 60, m % 60) {
        (0, m) => trf!("{m} min", "{m} मिनट"),
        (h, m) => trf!("{h} h {m} min", "{h} घंटे {m} मिनट"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speeds() {
        let k = 1024.0;
        for (v, want) in [
            (0.0, "0 B/s"),
            (999.4, "999 B/s"),
            (999.6, "1.0 KB/s"),
            (12.3 * k, "12.3 KB/s"),
            (999.96 * k, "1.0 MB/s"),
            (5.5 * k * k, "5.5 MB/s"),
            (-3.0, "0 B/s"),
            (f64::NAN, "0 B/s"),
        ] {
            assert_eq!(speed(v, false), want);
        }
        assert_eq!(speed(125.0, true), "1.0 Kb/s");
        assert_eq!(speed(12_500_000.0, true), "100.0 Mb/s");
    }

    #[test]
    fn totals() {
        for (v, want) in [
            (0, "0 B"),
            (1023, "1023 B"),
            (1536, "1.50 KB"),
            (15 << 20, "15.0 MB"),
            (300 << 30, "300 GB"),
            (10_485_000, "10.0 MB"),
        ] {
            assert_eq!(bytes(v), want);
        }
    }

    #[test]
    fn others() {
        assert_eq!(percent(Some(130.0)), "100%");
        assert_eq!(percent(None), "--");
        assert_eq!(temp(Some(45.6)), "46°C");
        assert_eq!(minutes(59), "59 min");
        assert_eq!(minutes(75), "1 h 15 min");
    }
}
