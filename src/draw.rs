//! Drawing for the layered windows.
//!
//! GDI draws the text white on black into a mask; the grey level is how much
//! of each pixel the text covers. The mask is blended in the wanted colour onto
//! a premultiplied-alpha bitmap, which `UpdateLayeredWindow` puts on the
//! screen, so the text looks right on any taskbar colour. A picture equal to
//! the one already shown is not drawn again.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{HWND, POINT, SIZE};
use windows_sys::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, CreateFontIndirectW, DEFAULT_CHARSET, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, ExtTextOutW, GdiFlush, GetTextExtentPoint32W, GetTextMetricsW, HBITMAP, HDC, HFONT, HGDIOBJ,
    LOGFONTW, SelectObject, SetBkMode, SetTextColor, TEXTMETRICW, TRANSPARENT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{ULW_ALPHA, UpdateLayeredWindow};

use crate::win::put_wide;

// --------------------------------------------------------------------- bitmap

struct Surface {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u32,
    w: i32,
    h: i32,
}

impl Surface {
    fn new(w: i32, h: i32) -> Option<Surface> {
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            if dc.is_null() {
                return None;
            }
            let mut bi: BITMAPINFO = std::mem::zeroed();
            bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = w;
            bi.bmiHeader.biHeight = -h; // top-down rows
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            bi.bmiHeader.biCompression = BI_RGB;
            let mut bits = null_mut();
            let bmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bmp.is_null() || bits.is_null() {
                DeleteDC(dc);
                return None;
            }
            let old = SelectObject(dc, bmp);
            Some(Surface { dc, bmp, old, bits: bits.cast(), w, h })
        }
    }

    fn pixels(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize) }
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            DeleteObject(self.bmp);
            DeleteDC(self.dc);
        }
    }
}

// ----------------------------------------------------------------------- font

#[derive(Clone, Debug, PartialEq)]
pub struct FontSpec {
    pub face: String,
    /// Tenths of a point.
    pub size10: i32,
    pub bold: bool,
    pub dpi: u32,
}

struct Font {
    spec: FontSpec,
    h: HFONT,
    dc: HDC,
    line_h: i32,
}

impl Font {
    fn new(spec: FontSpec) -> Font {
        unsafe {
            let mut lf: LOGFONTW = std::mem::zeroed();
            lf.lfHeight = -((i64::from(spec.size10) * i64::from(spec.dpi) + 360) / 720) as i32;
            lf.lfWeight = if spec.bold { 700 } else { 400 };
            lf.lfCharSet = DEFAULT_CHARSET;
            lf.lfQuality = ANTIALIASED_QUALITY;
            put_wide(&mut lf.lfFaceName, &spec.face);
            let h = CreateFontIndirectW(&lf);
            let dc = CreateCompatibleDC(null_mut());
            SelectObject(dc, h);
            let mut tm: TEXTMETRICW = std::mem::zeroed();
            GetTextMetricsW(dc, &mut tm);
            Font { spec, h, dc, line_h: tm.tmHeight.max(1) }
        }
    }

    fn width(&self, s: &str) -> i32 {
        let u: Vec<u16> = s.encode_utf16().collect();
        let mut sz = SIZE { cx: 0, cy: 0 };
        unsafe { GetTextExtentPoint32W(self.dc, u.as_ptr(), u.len() as i32, &mut sz) };
        sz.cx
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        unsafe {
            DeleteDC(self.dc);
            DeleteObject(self.h);
        }
    }
}

// --------------------------------------------------------------------- layout

/// How worrying a value is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Level {
    #[default]
    Normal,
    Warm,
    Hot,
}

impl Level {
    pub fn of(v: Option<f32>, warm: f32, hot: f32) -> Level {
        match v {
            Some(v) if v >= hot => Level::Hot,
            Some(v) if v >= warm => Level::Warm,
            _ => Level::Normal,
        }
    }

    /// Amber or red that can be read where `text` can.
    fn color(self, text: u32) -> u32 {
        match (self, luma(text) > 128) {
            (Level::Normal, _) => text,
            (Level::Warm, true) => 0x004D_B7FF,
            (Level::Warm, false) => 0x0000_5AB4,
            (Level::Hot, true) => 0x0068_6EFF,
            (Level::Hot, false) => 0x0020_20C0,
        }
    }
}

pub struct Cell {
    pub label: &'static str,
    pub value: String,
    /// The widest expected value, so the column does not jump.
    pub template: &'static str,
    pub level: Level,
}

pub struct Grid {
    /// Rows per column.
    pub rows: usize,
    pub pad_x: i32,
    pub pad_y: i32,
    pub col_gap: i32,
    pub label_gap: i32,
    pub min_w: i32,
    pub min_h: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Ink {
    color: u32,
    alpha: u8,
}

#[derive(Clone, Debug, PartialEq)]
struct Text {
    s: String,
    x: i32,
    y: i32,
    ink: Ink,
}

/// Background fill. `alpha` 1 cannot be seen but still catches the mouse.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Background {
    pub color: u32,
    pub alpha: u8,
    pub radius: i32,
}

/// Everything that makes up one picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Scene {
    pub w: i32,
    pub h: i32,
    texts: Vec<Text>,
    bg: Background,
    opacity: u8,
    font: FontSpec,
}

#[derive(Default)]
pub struct Painter {
    font: Option<Font>,
    surf: Option<Surface>,
    mask: Option<Surface>,
    shown: Option<Scene>,
}

impl Painter {
    fn font(&mut self, spec: &FontSpec) -> &Font {
        if self.font.as_ref().is_none_or(|f| f.spec != *spec) {
            self.font = None;
        }
        self.font.get_or_insert_with(|| Font::new(spec.clone()))
    }

    pub fn line_height(&mut self, spec: &FontSpec) -> i32 {
        self.font(spec).line_h
    }

    /// Places the cells column by column, labels and values left-aligned. A
    /// column is as wide as its widest template, so it stays put.
    pub fn layout(
        &mut self,
        spec: &FontSpec,
        cells: &[Cell],
        g: &Grid,
        text: u32,
        bg: Background,
        opacity: u8,
    ) -> Scene {
        let font = self.font(spec);
        let rows = g.rows.max(1);
        let content_h = rows.min(cells.len().max(1)) as i32 * font.line_h;
        let mut texts = Vec::new();
        let mut x = 0;
        for (c, col) in cells.chunks(rows).enumerate() {
            if c > 0 {
                x += g.col_gap;
            }
            let label_w = col.iter().map(|c| font.width(c.label)).max().unwrap_or(0);
            let value_x = x + if label_w > 0 { label_w + g.label_gap } else { 0 };
            let value_w =
                col.iter().map(|c| font.width(&c.value).max(font.width(c.template))).max().unwrap_or(0);
            for (r, cell) in col.iter().enumerate() {
                let y = r as i32 * font.line_h;
                if !cell.label.is_empty() {
                    texts.push(Text { s: cell.label.into(), x, y, ink: Ink { color: text, alpha: 200 } });
                }
                let ink = Ink { color: cell.level.color(text), alpha: 255 };
                texts.push(Text { s: cell.value.clone(), x: value_x, y, ink });
            }
            x = value_x + value_w;
        }
        let w = (x + 2 * g.pad_x).max(g.min_w).max(1);
        let h = (content_h + 2 * g.pad_y).max(g.min_h).max(1);
        for t in &mut texts {
            t.x += (w - x) / 2;
            t.y += (h - content_h) / 2;
        }
        Scene { w, h, texts, bg, opacity, font: spec.clone() }
    }

    /// Draws `scene` into the bitmap.
    fn render(&mut self, scene: &Scene) -> Option<()> {
        let hfont = self.font(&scene.font).h;
        if self.surf.as_ref().is_none_or(|s| (s.w, s.h) != (scene.w, scene.h)) {
            self.surf = Surface::new(scene.w, scene.h);
            self.mask = Surface::new(scene.w, scene.h);
        }
        let (surf, mask) = (self.surf.as_mut()?, self.mask.as_mut()?);
        fill(surf, scene.bg);
        let mut inks: Vec<Ink> = Vec::new();
        for t in &scene.texts {
            if !inks.contains(&t.ink) {
                inks.push(t.ink);
            }
        }
        for ink in inks {
            mask.pixels().fill(0);
            unsafe {
                let old = SelectObject(mask.dc, hfont);
                SetBkMode(mask.dc, TRANSPARENT as i32);
                SetTextColor(mask.dc, 0x00FF_FFFF);
                for t in scene.texts.iter().filter(|t| t.ink == ink) {
                    let u: Vec<u16> = t.s.encode_utf16().collect();
                    ExtTextOutW(mask.dc, t.x, t.y, 0, null(), u.as_ptr(), u.len() as u32, null());
                }
                SelectObject(mask.dc, old);
                GdiFlush();
            }
            blend(surf.pixels(), mask.pixels(), ink);
        }
        Some(())
    }

    /// Shows `scene` in `hwnd`, unless it is there already.
    pub fn show(&mut self, hwnd: HWND, scene: Scene) {
        if self.shown.as_ref() == Some(&scene) || self.render(&scene).is_none() {
            return;
        }
        let Some(surf) = &self.surf else { return };
        let size = SIZE { cx: scene.w, cy: scene.h };
        let src = POINT { x: 0, y: 0 };
        let mix = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: scene.opacity,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        let ok = unsafe {
            UpdateLayeredWindow(hwnd, null_mut(), null(), &size, surf.dc, &src, 0, &mix, ULW_ALPHA) != 0
        };
        self.shown = ok.then_some(scene);
    }
}

// --------------------------------------------------------------------- pixels

fn mul(a: u32, b: u32) -> u32 {
    (a * b + 127) / 255
}

fn rgb(c: u32) -> [u32; 3] {
    [c & 0xFF, (c >> 8) & 0xFF, (c >> 16) & 0xFF]
}

/// Brightness of a colour, 0 to 255.
pub fn luma(c: u32) -> u32 {
    let [r, g, b] = rgb(c);
    (299 * r + 587 * g + 114 * b) / 1000
}

/// Premultiplied BGRA pixel from a COLORREF and an alpha.
fn premul(color: u32, a: u32) -> u32 {
    let [r, g, b] = rgb(color);
    (a << 24) | (mul(r, a) << 16) | (mul(g, a) << 8) | mul(b, a)
}

fn fill(s: &mut Surface, bg: Background) {
    let (w, h) = (s.w, s.h);
    let r = bg.radius.min(w / 2).min(h / 2);
    let px = s.pixels();
    px.fill(premul(bg.color, bg.alpha.into()));
    // The four corners fade by how much of each pixel lies inside the arc.
    for y in 0..r {
        for x in 0..r {
            let (dx, dy) = (r as f32 - x as f32 - 0.5, r as f32 - y as f32 - 0.5);
            let cover = (r as f32 - dx.hypot(dy) + 0.5).clamp(0.0, 1.0);
            let p = premul(bg.color, (f32::from(bg.alpha) * cover).round() as u32);
            for (cx, cy) in [(x, y), (w - 1 - x, y), (x, h - 1 - y), (w - 1 - x, h - 1 - y)] {
                px[(cy * w + cx) as usize] = p;
            }
        }
    }
}

/// Puts `ink` over `dst`, as strongly as the mask says.
fn blend(dst: &mut [u32], mask: &[u32], ink: Ink) {
    for (d, m) in dst.iter_mut().zip(mask) {
        let cover = (m >> 8) & 0xFF;
        if cover > 0 {
            let a = mul(cover, ink.alpha.into());
            let src = premul(ink.color, a);
            let mut out = 0;
            for shift in [0, 8, 16, 24] {
                let v = ((src >> shift) & 0xFF) + mul((*d >> shift) & 0xFF, 255 - a);
                out |= v.min(255) << shift;
            }
            *d = out;
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    #[test]
    fn pixels() {
        assert_eq!(premul(0x00FF_FFFF, 255), 0xFFFF_FFFF);
        assert_eq!(premul(0x0000_00FF, 128), 0x8080_0000);
        assert_eq!(premul(0, 1), 0x0100_0000);
        let mut dst = [0x0100_0000u32, 0x0100_0000];
        blend(&mut dst, &[0x00FF_FFFF, 0], Ink { color: 0x00FF_FFFF, alpha: 255 });
        assert_eq!(dst, [0xFFFF_FFFF, 0x0100_0000]);
        assert!(luma(0x00FF_FFFF) == 255 && luma(0) == 0);
    }

    #[test]
    fn levels() {
        assert_eq!(Level::of(Some(95.0), 80.0, 90.0), Level::Hot);
        assert_eq!(Level::of(Some(80.0), 80.0, 90.0), Level::Warm);
        assert_eq!(Level::of(None, 80.0, 90.0), Level::Normal);
        assert_eq!(Level::Normal.color(0x0012_3456), 0x0012_3456);
        assert_ne!(Level::Hot.color(0), Level::Hot.color(0x00FF_FFFF));
    }

    pub fn spec(dpi: u32) -> FontSpec {
        FontSpec { face: "Segoe UI".into(), size10: 90, bold: false, dpi }
    }

    pub fn sample_cells() -> Vec<Cell> {
        let c = |label, value: &str, template, level| Cell { label, value: value.into(), template, level };
        vec![
            c("↑", "12.3 KB/s", "888.8 MB/s", Level::Normal),
            c("↓", "4.7 MB/s", "888.8 MB/s", Level::Normal),
            c("CPU", "93%", "100%", Level::Warm),
            c("RAM", "61%", "100%", Level::Normal),
            c("GPU°", "91°C", "100°C", Level::Hot),
        ]
    }

    #[test]
    fn layout_is_steady_and_drawn() {
        let mut p = Painter::default();
        let g = Grid { rows: 2, pad_x: 4, pad_y: 0, col_gap: 10, label_gap: 4, min_w: 0, min_h: 48 };
        let bg = Background { color: 0x0020_2020, alpha: 255, radius: 6 };
        let a = p.layout(&spec(96), &sample_cells(), &g, 0x00FF_FFFF, bg, 255);
        let mut cells = sample_cells();
        cells[0].value = "0 B/s".into();
        let b = p.layout(&spec(96), &cells, &g, 0x00FF_FFFF, bg, 255);
        assert_eq!((a.w, a.h), (b.w, b.h), "the width must not follow the numbers");
        assert_ne!(a, b);
        assert_eq!(a.texts.len(), 10);
        assert!(p.layout(&spec(192), &cells, &g, 0, bg, 255).w > a.w * 3 / 2);
        p.render(&a).expect("drawing");
        let px = p.surf.as_mut().unwrap().pixels();
        assert!(px.iter().any(|&c| c != premul(bg.color, 255) && c >> 24 == 255));
    }

    /// `cargo test preview -- --ignored` writes a picture of the readout to
    /// `%TEMP%\gatimeter-preview.bmp`.
    #[test]
    #[ignore]
    fn preview() {
        let mut p = Painter::default();
        let g = Grid { rows: 2, pad_x: 8, pad_y: 0, col_gap: 20, label_gap: 8, min_w: 0, min_h: 96 };
        let bg = Background { color: 0x0020_2020, alpha: 255, radius: 0 };
        let s = p.layout(&spec(192), &sample_cells(), &g, 0x00FF_FFFF, bg, 255);
        p.render(&s).unwrap();
        let px = p.surf.as_mut().unwrap().pixels();
        let mut f: Vec<u8> = b"BM".to_vec();
        for v in [54 + px.len() as u32 * 4, 0, 54, 40, s.w as u32, (-s.h) as u32, 0x0020_0001, 0, 0, 0, 0, 0, 0] {
            f.extend(v.to_le_bytes());
        }
        px.iter().for_each(|c| f.extend(c.to_le_bytes()));
        std::fs::write(std::env::temp_dir().join("gatimeter-preview.bmp"), f).unwrap();
    }
}
