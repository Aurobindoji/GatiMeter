//! User settings: plain `key=value` lines in `settings.ini`.
//!
//! Missing keys take their default, out-of-range values are clamped, and keys
//! this version does not know are kept, so going back to an older or newer
//! version loses nothing.

use std::path::Path;

use crate::lang::Language;
use crate::store;

pub const FILE: &str = "settings.ini";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item {
    Up,
    Down,
    Cpu,
    Mem,
    Gpu,
    Disk,
    CpuTemp,
    GpuTemp,
    DiskTemp,
}

pub const ITEMS: [Item; 9] = [
    Item::Up,
    Item::Down,
    Item::Cpu,
    Item::Mem,
    Item::Gpu,
    Item::Disk,
    Item::CpuTemp,
    Item::GpuTemp,
    Item::DiskTemp,
];

impl Item {
    pub fn key(self) -> &'static str {
        match self {
            Item::Up => "up",
            Item::Down => "down",
            Item::Cpu => "cpu",
            Item::Mem => "mem",
            Item::Gpu => "gpu",
            Item::Disk => "disk",
            Item::CpuTemp => "cpu_temp",
            Item::GpuTemp => "gpu_temp",
            Item::DiskTemp => "disk_temp",
        }
    }

    pub fn from_key(k: &str) -> Option<Item> {
        ITEMS.into_iter().find(|i| i.key() == k.trim())
    }

    /// Short label in front of the value.
    pub fn label(self) -> &'static str {
        match self {
            Item::Up => "↑",
            Item::Down => "↓",
            Item::Cpu => "CPU",
            Item::Mem => "RAM",
            Item::Gpu => "GPU",
            Item::Disk => "Disk",
            Item::CpuTemp => "CPU°",
            Item::GpuTemp => "GPU°",
            Item::DiskTemp => "Disk°",
        }
    }

    /// The arrows stay even with labels off, or up and down look the same.
    pub fn always_labelled(self) -> bool {
        matches!(self, Item::Up | Item::Down)
    }

    pub fn name(self) -> &'static str {
        match self {
            Item::Up => tr!("Upload speed", "Upload speed (भेजना)"),
            Item::Down => tr!("Download speed", "Download speed (आना)"),
            Item::Cpu => tr!("CPU usage", "CPU उपयोग"),
            Item::Mem => tr!("Memory usage", "Memory उपयोग"),
            Item::Gpu => tr!("GPU usage", "GPU उपयोग"),
            Item::Disk => tr!("Disk activity", "Disk की व्यस्तता"),
            Item::CpuTemp => tr!("CPU temperature (approximate)", "CPU तापमान (लगभग)"),
            Item::GpuTemp => tr!("GPU temperature", "GPU तापमान"),
            Item::DiskTemp => tr!("Disk temperature", "Disk तापमान"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub language: Language,
    pub show_taskbar: bool,
    pub show_floating: bool,
    pub show_tray_icon: bool,
    /// Every item once, in the user's order.
    pub order: Vec<Item>,
    /// The shown items, always in `order` sequence.
    pub items: Vec<Item>,
    /// Adapter name, or empty for automatic.
    pub adapter: String,
    /// Disk whose temperature is shown, or empty for the hottest.
    pub disk_temp_drive: String,
    pub bits: bool,
    pub labels: bool,
    /// Amber and red values when something runs hot or full.
    pub warn_colors: bool,
    pub taskbar_left: bool,
    pub float_pos: Option<(i32, i32)>,
    pub float_topmost: bool,
    pub float_clickthrough: bool,
    pub float_locked: bool,
    pub float_transparent: bool,
    /// Hide the floating window while a full-screen program is in front of it.
    pub float_hide_fullscreen: bool,
    /// Whole-window opacity in percent (20..=100).
    pub float_opacity: u8,
    /// COLORREF (0x00BBGGRR).
    pub float_bg: u32,
    pub font_face: String,
    /// Font size in tenths of a point.
    pub font_size10: i32,
    pub font_bold: bool,
    /// COLORREF, or `None` to follow the Windows theme or the background.
    pub text_color: Option<u32>,
    pub interval_ms: u32,
    /// Tell when today's traffic reaches this many MB; 0 = off.
    pub data_limit_mb: u32,
    pub write_watch: bool,
    /// Warn above this many GB per hour (1..=100).
    pub write_limit_gb: u32,
    /// Program names (lower case) never warned about.
    pub write_ignore: Vec<String>,
    /// Lines this version does not know, kept as they are.
    unknown: Vec<(String, String)>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            language: Language::Auto,
            show_taskbar: true,
            show_floating: false,
            show_tray_icon: true,
            order: ITEMS.to_vec(),
            items: vec![Item::Up, Item::Down, Item::Cpu, Item::Mem],
            adapter: String::new(),
            disk_temp_drive: String::new(),
            bits: false,
            labels: true,
            warn_colors: true,
            taskbar_left: false,
            float_pos: None,
            float_topmost: true,
            float_clickthrough: false,
            float_locked: false,
            float_transparent: false,
            float_hide_fullscreen: true,
            float_opacity: 90,
            float_bg: 0x0020_2020,
            font_face: "Segoe UI".into(),
            font_size10: 90,
            font_bold: false,
            text_color: None,
            interval_ms: 1000,
            data_limit_mb: 0,
            write_watch: true,
            write_limit_gb: 2,
            write_ignore: Vec::new(),
            unknown: Vec::new(),
        }
    }
}

/// "Steam.exe, ,qbittorrent.exe" -> ["steam.exe", "qbittorrent.exe"]
fn name_list(v: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in v.split(',').map(|n| n.trim().to_lowercase()) {
        if !n.is_empty() && !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

fn color_text(c: u32) -> String {
    format!("#{:02X}{:02X}{:02X}", c & 0xFF, (c >> 8) & 0xFF, (c >> 16) & 0xFF)
}

fn parse_color(s: &str) -> Option<u32> {
    let h = s.strip_prefix('#').filter(|h| h.len() == 6)?;
    let v = u32::from_str_radix(h, 16).ok()?;
    Some((v >> 16) & 0xFF | v & 0xFF00 | (v & 0xFF) << 16)
}

fn parse_clamped<T: std::str::FromStr + Ord>(slot: &mut T, v: &str, lo: T, hi: T) {
    if let Ok(n) = v.parse::<T>() {
        *slot = n.clamp(lo, hi);
    }
}

fn keys(items: &[Item]) -> String {
    items.iter().map(|i| i.key()).collect::<Vec<_>>().join(",")
}

impl Settings {
    // ---- items and their order

    pub fn has(&self, it: Item) -> bool {
        self.items.contains(&it)
    }

    pub fn set_item(&mut self, it: Item, on: bool) {
        self.items.retain(|&x| x != it);
        if on {
            self.items.push(it);
        }
        self.sort_items();
    }

    fn sort_items(&mut self) {
        let order = &self.order;
        self.items.sort_by_key(|x| order.iter().position(|y| y == x));
    }

    /// Moves `it` one place earlier (`up`) or later. False at the end of the list.
    pub fn move_item(&mut self, it: Item, up: bool) -> bool {
        let Some(i) = self.order.iter().position(|&x| x == it) else { return false };
        let j = if up { i.wrapping_sub(1) } else { i + 1 };
        if j >= self.order.len() {
            return false;
        }
        self.order.swap(i, j);
        self.sort_items();
        true
    }

    pub fn reset_order(&mut self) {
        self.order = ITEMS.to_vec();
        self.sort_items();
    }

    /// Where shown item number `index` sits when a column has `rows` rows.
    pub fn place_text(index: usize, rows: usize) -> String {
        match rows {
            0 | 1 => trf!("Position {}", "स्थान {}", index + 1),
            2 if index.is_multiple_of(2) => trf!("Column {}, top", "Column {}, ऊपर", index / 2 + 1),
            2 => trf!("Column {}, bottom", "Column {}, नीचे", index / 2 + 1),
            _ => trf!("Row {}", "पंक्ति {}", index + 1),
        }
    }

    // ---- the file

    pub fn load(path: &Path) -> Settings {
        let sane = |t: &str| t.lines().any(|l| !l.contains('\0') && l.contains('='));
        store::load(path, sane).map(|t| Settings::parse(&t)).unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        store::save(path, &self.to_text())
    }

    pub fn to_text(&self) -> String {
        let b = |v: bool| if v { "1" } else { "0" }.to_string();
        let opt = |v: Option<i32>| v.map(|v| v.to_string()).unwrap_or_default();
        let known: [(&str, String); 31] = [
            ("language", self.language.key().into()),
            ("show_taskbar", b(self.show_taskbar)),
            ("show_floating", b(self.show_floating)),
            ("show_tray_icon", b(self.show_tray_icon)),
            ("order", keys(&self.order)),
            ("items", keys(&self.items)),
            ("adapter", self.adapter.clone()),
            ("disk_temp_drive", self.disk_temp_drive.clone()),
            ("bits", b(self.bits)),
            ("labels", b(self.labels)),
            ("warn_colors", b(self.warn_colors)),
            ("taskbar_left", b(self.taskbar_left)),
            ("float_x", opt(self.float_pos.map(|p| p.0))),
            ("float_y", opt(self.float_pos.map(|p| p.1))),
            ("float_topmost", b(self.float_topmost)),
            ("float_clickthrough", b(self.float_clickthrough)),
            ("float_locked", b(self.float_locked)),
            ("float_transparent", b(self.float_transparent)),
            ("float_hide_fullscreen", b(self.float_hide_fullscreen)),
            ("float_opacity", self.float_opacity.to_string()),
            ("float_bg", color_text(self.float_bg)),
            ("font_face", self.font_face.clone()),
            ("font_size10", self.font_size10.to_string()),
            ("font_bold", b(self.font_bold)),
            ("text_color", self.text_color.map_or("auto".into(), color_text)),
            ("interval_ms", self.interval_ms.to_string()),
            ("data_limit_mb", self.data_limit_mb.to_string()),
            ("write_watch", b(self.write_watch)),
            ("write_limit_gb", self.write_limit_gb.to_string()),
            ("write_ignore", self.write_ignore.join(",")),
            ("version", crate::win::VERSION.into()),
        ];
        let mut t = String::from("# GatiMeter settings\r\n");
        let extra = self.unknown.iter().map(|(k, v)| (k.as_str(), v.clone()));
        for (k, v) in known.into_iter().chain(extra) {
            // A line break inside a value would start a new setting.
            t.push_str(&format!("{k}={}\r\n", v.replace(['\r', '\n'], " ")));
        }
        t
    }

    pub fn parse(text: &str) -> Settings {
        let mut s = Settings::default();
        let (mut x, mut y) = (None, None);
        for line in text.lines().map(str::trim).filter(|l| !l.starts_with('#')) {
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            let on = v == "1" || v.eq_ignore_ascii_case("true");
            match k {
                "language" => s.language = Language::from_key(v),
                "show_taskbar" => s.show_taskbar = on,
                "show_floating" => s.show_floating = on,
                "show_tray_icon" => s.show_tray_icon = on,
                "order" => {
                    // The known keys as given, then every item the file left out.
                    s.order.clear();
                    for it in v.split(',').filter_map(Item::from_key).chain(ITEMS) {
                        if !s.order.contains(&it) {
                            s.order.push(it);
                        }
                    }
                }
                "items" => {
                    s.items.clear();
                    for it in v.split(',').filter_map(Item::from_key) {
                        s.set_item(it, true);
                    }
                }
                "adapter" => s.adapter = v.into(),
                "disk_temp_drive" => s.disk_temp_drive = v.into(),
                "bits" => s.bits = on,
                "labels" => s.labels = on,
                "warn_colors" => s.warn_colors = on,
                "taskbar_left" => s.taskbar_left = on,
                "float_x" => x = v.parse().ok(),
                "float_y" => y = v.parse().ok(),
                "float_topmost" => s.float_topmost = on,
                "float_clickthrough" => s.float_clickthrough = on,
                "float_locked" => s.float_locked = on,
                "float_transparent" => s.float_transparent = on,
                "float_hide_fullscreen" => s.float_hide_fullscreen = on,
                "float_opacity" => parse_clamped(&mut s.float_opacity, v, 20, 100),
                "float_bg" => s.float_bg = parse_color(v).unwrap_or(s.float_bg),
                "font_face" if !v.is_empty() => s.font_face = v.chars().take(31).collect(),
                "font_face" => {}
                "font_size10" => parse_clamped(&mut s.font_size10, v, 60, 360),
                "font_bold" => s.font_bold = on,
                "text_color" => s.text_color = parse_color(v),
                "interval_ms" => parse_clamped(&mut s.interval_ms, v, 250, 10_000),
                "data_limit_mb" => parse_clamped(&mut s.data_limit_mb, v, 0, 10_000_000),
                "write_watch" => s.write_watch = on,
                "write_limit_gb" => parse_clamped(&mut s.write_limit_gb, v, 1, 100),
                "write_ignore" => s.write_ignore = name_list(v),
                "version" => {}
                _ => s.unknown.push((k.into(), v.into())),
            }
        }
        s.float_pos = x.zip(y);
        s.sort_items(); // "items" may stand before "order"
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_round_trips() {
        let mut s = Settings { language: Language::Hindi, ..Settings::default() };
        s.set_item(Item::GpuTemp, true);
        s.set_item(Item::Mem, false);
        s.adapter = "Wi-Fi".into();
        s.disk_temp_drive = "CT1000T500SSD8".into();
        s.float_pos = Some((-120, 40));
        s.text_color = Some(0x0012_3456);
        s.float_bg = 0x00AB_CDEF;
        s.write_limit_gb = 5;
        s.data_limit_mb = 1536;
        s.write_ignore = vec!["steam.exe".into(), "qbittorrent.exe".into()];
        let back = Settings::parse(&s.to_text());
        assert_eq!(back, s);
        assert_eq!(back.items, [Item::Up, Item::Down, Item::Cpu, Item::GpuTemp]);
    }

    /// The file 0.1.10 wrote on a real PC must still mean the same.
    #[test]
    fn reads_the_old_file() {
        let old = "# GatiMeter settings\r\nshow_taskbar=1\r\nshow_floating=0\r\nshow_tray_icon=1\r\n\
            order=down,up,cpu,mem,gpu,disk,cpu_temp,gpu_temp,disk_temp\r\nitems=down,up,cpu,mem,disk_temp\r\n\
            adapter=\r\ndisk_temp_drive=\r\nbits=0\r\nlabels=1\r\ntaskbar_left=0\r\nfloat_x=\r\nfloat_y=\r\n\
            float_topmost=1\r\nfloat_opacity=90\r\nfloat_bg=#202020\r\nfont_face=Segoe UI\r\nfont_size10=90\r\n\
            text_color=auto\r\ninterval_ms=1000\r\nwrite_watch=0\r\nwrite_limit_gb=2\r\nwrite_ignore=brave.exe\r\n";
        let s = Settings::parse(old);
        assert_eq!(s.items, [Item::Down, Item::Up, Item::Cpu, Item::Mem, Item::DiskTemp]);
        assert!(!s.write_watch, "a saved choice wins over the default");
        assert_eq!(s.write_ignore, ["brave.exe"]);
        assert_eq!((s.float_pos, s.text_color, s.language), (None, None, Language::Auto));
        assert!(s.unknown.is_empty());
    }

    #[test]
    fn bad_values_fall_back() {
        let s = Settings::parse(
            "float_opacity=5\nfont_size10=9999\nitems=cpu,nonsense,up\ntext_color=auto\nwrite_limit_gb=0\nfloat_x=5\nno equals sign\n",
        );
        assert_eq!((s.float_opacity, s.font_size10, s.write_limit_gb), (20, 360, 1));
        assert_eq!(s.items, [Item::Up, Item::Cpu]);
        assert_eq!(s.float_pos, None, "half a position is no position");
        assert_eq!(Settings::parse("write_ignore= Steam.exe, ,steam.exe,Q.exe \n").write_ignore, ["steam.exe", "q.exe"]);
    }

    #[test]
    fn unknown_keys_are_kept() {
        let s = Settings::parse("bits=1\nfrom_the_future=42\n");
        assert!(s.to_text().contains("from_the_future=42\r\n"));
        assert_eq!(Settings::parse(&s.to_text()), s);
    }

    #[test]
    fn a_value_cannot_smuggle_in_a_setting() {
        let s = Settings { adapter: "x\r\nwrite_watch=0".into(), ..Settings::default() };
        assert!(Settings::parse(&s.to_text()).write_watch);
    }

    #[test]
    fn ordering() {
        let mut s = Settings::default();
        assert!(!s.move_item(Item::Up, true));
        assert!(s.move_item(Item::Up, false));
        assert_eq!(s.items, [Item::Down, Item::Up, Item::Cpu, Item::Mem]);
        assert!(!s.move_item(Item::DiskTemp, false));
        s.set_item(Item::CpuTemp, true);
        for _ in 0..3 {
            assert!(s.move_item(Item::CpuTemp, true)); // past two hidden items, then RAM
        }
        assert_eq!(s.items, [Item::Down, Item::Up, Item::Cpu, Item::CpuTemp, Item::Mem]);
        assert_eq!(Settings::parse(&s.to_text()), s);
        s.reset_order();
        assert_eq!(s.items, [Item::Up, Item::Down, Item::Cpu, Item::Mem, Item::CpuTemp]);
        // "items" before "order", an unknown key, a duplicate and missing items.
        let s = Settings::parse("items=up,cpu,mem\norder=mem,bogus,cpu,mem\n");
        assert_eq!(s.order.len(), ITEMS.len());
        assert_eq!(s.items, [Item::Mem, Item::Cpu, Item::Up]);
    }

    #[test]
    fn small_things() {
        assert_eq!(parse_color("#FF8000"), Some(0x0000_80FF));
        assert_eq!(color_text(0x0000_80FF), "#FF8000");
        assert_eq!(parse_color("FF0000"), None);
        assert_eq!(Settings::place_text(0, 2), "Column 1, top");
        assert_eq!(Settings::place_text(3, 2), "Column 2, bottom");
        assert_eq!(Settings::place_text(2, 1), "Position 3");
        assert_eq!(Settings::place_text(4, 9), "Row 5");
    }
}
