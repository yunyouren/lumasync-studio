//! 2× supersampled antialiased 428×140 canvas powered by `tiny-skia` + `ttf-parser`.

use crate::protocol::{SCREEN_HEIGHT, SCREEN_WIDTH};
use crate::theme::{parse_hex_color, Rgba, ScreenTheme};
use image::imageops::FilterType;
use image::{ImageFormat, RgbaImage};
use std::collections::HashMap;
use std::io::Cursor;
use std::path::Path;
use std::sync::{Arc, Mutex};
use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, LinearGradient, Paint, PathBuilder, Pixmap, Point,
    SpreadMode, Stroke, Transform,
};
use ttf_parser::{Face, OutlineBuilder, Tag};

pub const SS: u32 = 2;
pub const CW: u32 = (SCREEN_WIDTH as u32) * SS; // 856
pub const CH: u32 = (SCREEN_HEIGHT as u32) * SS; // 280

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontRole {
    /// Clean geometric sans (Bahnschrift) with CJK fallback.
    Display,
    /// Monospace (Consolas) with CJK fallback.
    Mono,
    /// Bold UI/CJK (Microsoft YaHei Bold).
    Bold,
    /// Regular UI/CJK (Microsoft YaHei).
    Regular,
}

/// Zero-copy read-only font bytes (OS memory-mapped on Windows, 0 MB private heap).
enum FontData {
    #[cfg(windows)]
    Mapped {
        file: windows::Win32::Foundation::HANDLE,
        mapping: windows::Win32::Foundation::HANDLE,
        view: windows::Win32::System::Memory::MEMORY_MAPPED_VIEW_ADDRESS,
        len: usize,
    },
    Owned(Vec<u8>),
    Empty,
}

unsafe impl Send for FontData {}
unsafe impl Sync for FontData {}

impl FontData {
    fn as_slice(&self) -> &[u8] {
        match self {
            #[cfg(windows)]
            FontData::Mapped { view, len, .. } => unsafe {
                std::slice::from_raw_parts(view.Value as *const u8, *len)
            },
            FontData::Owned(v) => v.as_slice(),
            FontData::Empty => &[],
        }
    }

    fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    fn open(path: &Path) -> Option<Self> {
        let meta = std::fs::metadata(path).ok()?;
        let len = meta.len() as usize;
        if len == 0 {
            return None;
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows::core::PCWSTR;
            use windows::Win32::Foundation::CloseHandle;
            use windows::Win32::Storage::FileSystem::{
                CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_SHARE_DELETE,
                FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
            };
            use windows::Win32::System::Memory::{
                CreateFileMappingW, MapViewOfFile, FILE_MAP_READ, PAGE_READONLY,
            };
            let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
            unsafe {
                if let Ok(file) = CreateFileW(
                    PCWSTR(wide.as_ptr()),
                    FILE_GENERIC_READ.0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                    None,
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    None,
                ) {
                    if let Ok(mapping) =
                        CreateFileMappingW(file, None, PAGE_READONLY, 0, 0, PCWSTR::null())
                    {
                        let view = MapViewOfFile(mapping, FILE_MAP_READ, 0, 0, len);
                        if !view.Value.is_null() {
                            return Some(FontData::Mapped {
                                file,
                                mapping,
                                view,
                                len,
                            });
                        }
                        let _ = CloseHandle(mapping);
                    }
                    let _ = CloseHandle(file);
                }
            }
        }
        std::fs::read(path).ok().map(FontData::Owned)
    }
}

impl Drop for FontData {
    fn drop(&mut self) {
        #[cfg(windows)]
        if let FontData::Mapped {
            file,
            mapping,
            view,
            ..
        } = self
        {
            use windows::Win32::Foundation::CloseHandle;
            use windows::Win32::System::Memory::UnmapViewOfFile;
            unsafe {
                let _ = UnmapViewOfFile(*view);
                let _ = CloseHandle(*mapping);
                let _ = CloseHandle(*file);
            }
        }
    }
}

struct CachedGlyph {
    xmin: i32,
    ymin: i32,
    width: usize,
    height: usize,
    advance_width: f32,
    bitmap: Vec<u8>,
}

struct SkiaOutline(PathBuilder);

impl OutlineBuilder for SkiaOutline {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.move_to(x, y);
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.line_to(x, y);
    }
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.0.quad_to(x1, y1, x, y);
    }
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.0.cubic_to(x1, y1, x2, y2, x, y);
    }
    fn close(&mut self) {
        self.0.close();
    }
}

#[derive(Clone, Copy)]
struct Metric {
    font: u8,
    advance: u16,
    units: u16,
}

pub struct FontBank {
    metrics: Mutex<HashMap<(FontRole, char), Metric>>,
    display: FontData,
    mono: FontData,
    cn_bold: FontData,
    cn_reg: FontData,
    glyph_cache: Mutex<HashMap<(u8, u16, char), Arc<CachedGlyph>>>,
}

fn open_first_font(candidates: &[&str]) -> FontData {
    for p in candidates {
        let path = Path::new(p);
        if path.is_file() {
            if let Some(fd) = FontData::open(path) {
                return fd;
            }
        }
    }
    FontData::Empty
}

fn parse_face(data: &FontData, semibold: bool) -> Option<Face<'_>> {
    let bytes = data.as_slice();
    if bytes.is_empty() {
        return None;
    }
    let mut face = Face::parse(bytes, 0).ok()?;
    if semibold && face.is_variable() {
        face.set_variation(Tag::from_bytes(b"wght"), 600.0);
    }
    Some(face)
}

impl FontBank {
    pub fn load() -> Arc<Self> {
        let cn_bold = open_first_font(&[
            r"C:\Windows\Fonts\msyhbd.ttc",
            r"C:\Windows\Fonts\simhei.ttf",
        ]);
        let cn_reg = open_first_font(&[
            r"C:\Windows\Fonts\msyh.ttc",
            r"C:\Windows\Fonts\simhei.ttf",
        ]);
        let display = open_first_font(&[
            r"C:\Windows\Fonts\bahnschrift.ttf",
            r"C:\Windows\Fonts\segoeuib.ttf",
            r"C:\Windows\Fonts\arialbd.ttf",
        ]);
        let mono = open_first_font(&[
            r"C:\Windows\Fonts\consolab.ttf",
            r"C:\Windows\Fonts\consola.ttf",
        ]);
        Arc::new(Self {
            display,
            mono,
            cn_bold,
            cn_reg,
            metrics: Mutex::new(HashMap::new()),
            glyph_cache: Mutex::new(HashMap::new()),
        })
    }

    fn font_by_id(&self, fid: u8) -> (&FontData, bool) {
        match fid {
            0 => (&self.display, true),
            1 => (&self.mono, false),
            2 => (&self.cn_bold, false),
            _ => (&self.cn_reg, false),
        }
    }

    fn pick_font_id(&self, role: FontRole, ch: char) -> u8 {
        let has = |fid: u8| {
            let (fd, semibold) = self.font_by_id(fid);
            !fd.is_empty() && parse_face(fd, semibold).and_then(|f| f.glyph_index(ch)).is_some()
        };
        let is_ascii = ch.is_ascii();
        match role {
            FontRole::Display => {
                if is_ascii && has(0) {
                    0
                } else if has(2) {
                    2
                } else if has(3) {
                    3
                } else {
                    0
                }
            }
            FontRole::Mono => {
                if is_ascii && has(1) {
                    1
                } else if has(2) {
                    2
                } else if has(3) {
                    3
                } else {
                    1
                }
            }
            FontRole::Bold => {
                if has(2) {
                    2
                } else if has(0) {
                    0
                } else {
                    3
                }
            }
            FontRole::Regular => {
                if has(3) {
                    3
                } else if has(2) {
                    2
                } else {
                    0
                }
            }
        }
    }

    fn metric(&self, role: FontRole, ch: char) -> Metric {
        let key = (role, ch);
        if let Some(hit) = self.metrics.lock().unwrap().get(&key) {
            return *hit;
        }
        let font = self.pick_font_id(role, ch);
        let (data, semibold) = self.font_by_id(font);
        let result = parse_face(data, semibold).and_then(|face| {
            let gid = face.glyph_index(ch)?;
            Some(Metric { font, advance: face.glyph_hor_advance(gid).unwrap_or(0), units: face.units_per_em() })
        }).unwrap_or(Metric { font, advance: 0, units: 0 });
        let mut cache = self.metrics.lock().unwrap();
        if cache.len() >= 4096 { cache.clear(); }
        cache.insert(key, result);
        result
    }

    fn rasterize(&self, role: FontRole, ch: char, px: f32) -> Arc<CachedGlyph> {
        let fid = self.metric(role, ch).font;
        let size_key = (px * 2.0).round() as u16;
        let key = (fid, size_key, ch);
        if let Ok(cache) = self.glyph_cache.lock() {
            if let Some(hit) = cache.get(&key) {
                return hit.clone();
            }
        }
        let (fd, semibold) = self.font_by_id(fid);
        let glyph = (|| -> Option<CachedGlyph> {
            let face = parse_face(fd, semibold)?;
            let gid = face.glyph_index(ch)?;
            let units = face.units_per_em() as f32;
            if units <= 0.0 {
                return None;
            }
            let scale = px / units;
            let advance_width = face.glyph_hor_advance(gid).unwrap_or(0) as f32 * scale;
            let mut ob = SkiaOutline(PathBuilder::new());
            let Some(bbox) = face.outline_glyph(gid, &mut ob) else {
                return Some(CachedGlyph {
                    xmin: 0,
                    ymin: 0,
                    width: 0,
                    height: 0,
                    advance_width,
                    bitmap: Vec::new(),
                });
            };
            let Some(path) = ob.0.finish() else {
                return Some(CachedGlyph {
                    xmin: 0,
                    ymin: 0,
                    width: 0,
                    height: 0,
                    advance_width,
                    bitmap: Vec::new(),
                });
            };
            let x0 = (bbox.x_min as f32 * scale).floor() as i32 - 1;
            let x1 = (bbox.x_max as f32 * scale).ceil() as i32 + 1;
            let y_bot = (bbox.y_min as f32 * scale).floor() as i32 - 1;
            let y_top = (bbox.y_max as f32 * scale).ceil() as i32 + 1;
            let gw = (x1 - x0).max(0) as u32;
            let gh = (y_top - y_bot).max(0) as u32;
            if gw == 0 || gh == 0 || gw > 512 || gh > 512 {
                return Some(CachedGlyph {
                    xmin: 0,
                    ymin: 0,
                    width: 0,
                    height: 0,
                    advance_width,
                    bitmap: Vec::new(),
                });
            }
            let mut pm = Pixmap::new(gw, gh)?;
            let mut paint = Paint::default();
            paint.set_color(Color::WHITE);
            paint.anti_alias = true;
            let tf = Transform::from_row(scale, 0.0, 0.0, -scale, -x0 as f32, y_top as f32);
            pm.fill_path(&path, &paint, FillRule::Winding, tf, None);
            let mut bitmap = Vec::with_capacity((gw * gh) as usize);
            for p in pm.data().chunks_exact(4) {
                bitmap.push(p[3]);
            }
            Some(CachedGlyph {
                xmin: x0,
                ymin: y_bot,
                width: gw as usize,
                height: gh as usize,
                advance_width,
                bitmap,
            })
        })()
        .unwrap_or(CachedGlyph {
            xmin: 0,
            ymin: 0,
            width: 0,
            height: 0,
            advance_width: px * 0.5,
            bitmap: Vec::new(),
        });

        let glyph = Arc::new(glyph);
        if let Ok(mut cache) = self.glyph_cache.lock() {
            if cache.len() > 800 {
                cache.clear();
            }
            cache.insert(key, glyph.clone());
        }
        glyph
    }

    pub fn measure(&self, text: &str, size_1x: f32, role: FontRole) -> f32 {
        let px = size_1x * SS as f32;
        let mut width = 0.0f32;
        for ch in text.chars() {
            let metric = self.metric(role, ch);
            width += if metric.units == 0 {
                px * 0.5
            } else {
                // Preserve the original operation order, including fractional sizes.
                metric.advance as f32 * (px / metric.units as f32)
            };
        }
        width / SS as f32
    }

    pub fn ellipsize(&self, text: &str, size_1x: f32, role: FontRole, max_w_1x: f32) -> String {
        let clean: String = text.replace(['\r', '\n'], " ").trim().to_string();
        if clean.is_empty() || self.measure(&clean, size_1x, role) <= max_w_1x {
            return clean;
        }
        let chars: Vec<char> = clean.chars().collect();
        let mut lo = 0usize;
        let mut hi = chars.len();
        while lo < hi {
            let mid = (lo + hi + 1) / 2;
            let mut candidate: String = chars[..mid].iter().collect();
            candidate.push('…');
            if self.measure(&candidate, size_1x, role) <= max_w_1x {
                lo = mid;
            } else {
                hi = mid - 1;
            }
        }
        let mut out: String = chars[..lo].iter().collect();
        out = out.trim_end().to_string();
        out.push('…');
        out
    }

    pub fn wrap(
        &self,
        text: &str,
        size_1x: f32,
        role: FontRole,
        max_w_1x: f32,
        max_lines: usize,
    ) -> Vec<String> {
        let clean = text.replace(['\r', '\n'], " ").trim().to_string();
        if clean.is_empty() || max_lines == 0 {
            return Vec::new();
        }
        let mut lines = Vec::new();
        let chars: Vec<char> = clean.chars().collect();
        let mut start = 0usize;
        for i in 0..max_lines {
            if start >= chars.len() {
                break;
            }
            let rest: String = chars[start..].iter().collect();
            if i == max_lines - 1 {
                lines.push(self.ellipsize(&rest, size_1x, role, max_w_1x));
                break;
            }
            if self.measure(&rest, size_1x, role) <= max_w_1x {
                lines.push(rest);
                break;
            }
            let mut lo = 1usize;
            let mut hi = chars.len() - start;
            let mut cut = 1usize;
            while lo <= hi {
                let mid = (lo + hi) / 2;
                let s: String = chars[start..start + mid].iter().collect();
                if self.measure(&s, size_1x, role) <= max_w_1x {
                    cut = mid;
                    lo = mid + 1;
                } else {
                    hi = mid - 1;
                }
            }
            let line: String = chars[start..start + cut].iter().collect();
            lines.push(line.trim_end().to_string());
            start += cut;
            while start < chars.len() && chars[start] == ' ' {
                start += 1;
            }
        }
        lines
    }
}

fn to_color(c: Rgba) -> Color {
    Color::from_rgba8(c.0, c.1, c.2, c.3)
}

fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w * 0.5).min(h * 0.5).max(0.0);
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let mut pb = PathBuilder::new();
    let k = 0.552_284_8_f32 * r;
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

pub struct Canvas2x {
    pub pixmap: Pixmap,
    pub fonts: Arc<FontBank>,
}

impl Canvas2x {
    pub fn new(fonts: Arc<FontBank>) -> Self {
        Self {
            pixmap: Pixmap::new(CW, CH).expect("allocate 2x pixmap"),
            fonts,
        }
    }

    pub fn fill_theme_bg(&mut self, theme: &ScreenTheme) {
        // Cache the fully composited wallpaper as well as the gradient. Reuse
        // the same file-change stamp as the frame planner.
        struct Background {
            colors: [Rgba; 3],
            wallpaper: Option<(String, u8, Option<crate::gallery::Version>)>,
            pixels: Pixmap,
        }
        thread_local! {
            static BACKGROUND: std::cell::RefCell<Option<Background>> = const { std::cell::RefCell::new(None) };
        }
        let colors = [theme.bg_tl, theme.bg_br, theme.bg_glow];
        let wallpaper = theme.wallpaper_path.as_ref()
            .map(|p| (p.clone(), theme.wallpaper_scrim, crate::gallery::version(Path::new(p))));
        let hit = BACKGROUND.with(|slot| {
            if let Some(bg) = slot.borrow().as_ref() {
                if bg.colors == colors && bg.wallpaper == wallpaper {
                    self.pixmap.data_mut().copy_from_slice(bg.pixels.data());
                    return true;
                }
            }
            false
        });
        if hit { return; }
        self.fill_linear_gradient(theme.bg_tl, theme.bg_br);
        self.fill_circle(408.0, 134.0, 135.0, theme.bg_glow);
        if let Some((wp, scrim, Some(_))) = &wallpaper {
            let Ok(img) = image::open(wp) else { return; };
            self.blit_rgba_cover(&img.into_rgba8(), 0.0, 0.0, 428.0, 140.0, 0.0);
            self.fill_rect(0.0, 0.0, 428.0, 140.0, Rgba(8, 10, 16, *scrim));
        }
        BACKGROUND.with(|slot| *slot.borrow_mut() = Some(Background {
            colors, wallpaper, pixels: self.pixmap.clone(),
        }));
    }

    pub fn fill_linear_gradient(&mut self, c0: Rgba, c1: Rgba) {
        let stops = vec![
            tiny_skia::GradientStop::new(0.0, to_color(c0)),
            tiny_skia::GradientStop::new(1.0, to_color(c1)),
        ];
        if let Some(shader) = LinearGradient::new(
            Point::from_xy(0.0, 0.0),
            Point::from_xy(CW as f32, CH as f32),
            stops,
            SpreadMode::Pad,
            Transform::identity(),
        ) {
            let mut paint = Paint::default();
            paint.shader = shader;
            self.pixmap.fill_rect(
                tiny_skia::Rect::from_xywh(0.0, 0.0, CW as f32, CH as f32).unwrap(),
                &paint,
                Transform::identity(),
                None,
            );
        }
    }

    pub fn fill_rect(&mut self, x: f32, y: f32, w: f32, h: f32, color: Rgba) {
        let s = SS as f32;
        if let Some(rect) = tiny_skia::Rect::from_xywh(x * s, y * s, w * s, h * s) {
            let mut paint = Paint::default();
            paint.set_color(to_color(color));
            paint.anti_alias = true;
            self.pixmap.fill_rect(rect, &paint, Transform::identity(), None);
        }
    }

    pub fn fill_rounded_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: Rgba) {
        let s = SS as f32;
        if let Some(path) = rounded_rect_path(x * s, y * s, w * s, h * s, r * s) {
            let mut paint = Paint::default();
            paint.set_color(to_color(color));
            paint.anti_alias = true;
            self.pixmap
                .fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }

    pub fn stroke_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        stroke_w: f32,
        color: Rgba,
    ) {
        let s = SS as f32;
        if let Some(path) = rounded_rect_path(x * s, y * s, w * s, h * s, r * s) {
            let mut paint = Paint::default();
            paint.set_color(to_color(color));
            paint.anti_alias = true;
            let stroke = Stroke {
                width: stroke_w * s,
                ..Stroke::default()
            };
            self.pixmap
                .stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
    }

    pub fn draw_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, width: f32, color: Rgba) {
        let s = SS as f32;
        let mut pb = PathBuilder::new();
        pb.move_to(x0 * s, y0 * s);
        pb.line_to(x1 * s, y1 * s);
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color(to_color(color));
            paint.anti_alias = true;
            let stroke = Stroke {
                width: width * s,
                line_cap: LineCap::Round,
                ..Stroke::default()
            };
            self.pixmap
                .stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
    }

    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, color: Rgba) {
        let s = SS as f32;
        if let Some(path) = PathBuilder::from_circle(cx * s, cy * s, r * s) {
            let mut paint = Paint::default();
            paint.set_color(to_color(color));
            paint.anti_alias = true;
            self.pixmap
                .fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }

    pub fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, width: f32, color: Rgba) {
        let s = SS as f32;
        if let Some(path) = PathBuilder::from_circle(cx * s, cy * s, r * s) {
            let mut paint = Paint::default();
            paint.set_color(to_color(color));
            paint.anti_alias = true;
            let stroke = Stroke {
                width: width * s,
                ..Stroke::default()
            };
            self.pixmap
                .stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
    }

    pub fn draw_arc(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        start_deg: f32,
        sweep_deg: f32,
        width: f32,
        color: Rgba,
    ) {
        if sweep_deg.abs() < 0.5 {
            return;
        }
        let s = SS as f32;
        let steps = ((sweep_deg.abs() / 3.0).ceil() as usize).max(8);
        let mut pb = PathBuilder::new();
        for i in 0..=steps {
            let t = i as f32 / steps as f32;
            let ang = (start_deg + sweep_deg * t).to_radians();
            let px = (cx + r * ang.cos()) * s;
            let py = (cy + r * ang.sin()) * s;
            if i == 0 {
                pb.move_to(px, py);
            } else {
                pb.line_to(px, py);
            }
        }
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color(to_color(color));
            paint.anti_alias = true;
            let stroke = Stroke {
                width: width * s,
                line_cap: LineCap::Round,
                line_join: LineJoin::Round,
                ..Stroke::default()
            };
            self.pixmap
                .stroke_path(&path, &paint, &stroke, Transform::identity(), None);
        }
    }

    pub fn fill_triangle(
        &mut self,
        p0: (f32, f32),
        p1: (f32, f32),
        p2: (f32, f32),
        color: Rgba,
    ) {
        let s = SS as f32;
        let mut pb = PathBuilder::new();
        pb.move_to(p0.0 * s, p0.1 * s);
        pb.line_to(p1.0 * s, p1.1 * s);
        pb.line_to(p2.0 * s, p2.1 * s);
        pb.close();
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            paint.set_color(to_color(color));
            paint.anti_alias = true;
            self.pixmap
                .fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
        }
    }

    pub fn draw_progress_bar(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        fraction: f32,
        track: Rgba,
        fill: Rgba,
    ) {
        let r = h * 0.5;
        self.fill_rounded_rect(x, y, w, h, r, track);
        let f = fraction.clamp(0.0, 1.0);
        if f > 0.005 {
            let fw = (w * f).max(h);
            self.fill_rounded_rect(x, y, fw.min(w), h, r, fill);
        }
    }

    pub fn draw_badge(&mut self, x: f32, y: f32, text: &str, fill: Rgba, fg: Rgba) -> f32 {
        let tw = self.fonts.measure(text, 9.5, FontRole::Display);
        let bw = tw + 16.0;
        self.fill_rounded_rect(x, y, bw, 18.0, 4.5, fill);
        self.draw_text(x + 8.0, y + 12.6, text, 9.5, FontRole::Display, fg);
        bw
    }

    /// Draw UTF-8 text anchored at baseline `(x_1x, baseline_y_1x)`.
    pub fn draw_text(
        &mut self,
        x_1x: f32,
        baseline_y_1x: f32,
        text: &str,
        size_1x: f32,
        role: FontRole,
        color: Rgba,
    ) {
        let px = size_1x * SS as f32;
        let mut pen_x = x_1x * SS as f32;
        let base_y = baseline_y_1x * SS as f32;
        let dst = self.pixmap.data_mut();
        let w_buf = CW as i32;
        let h_buf = CH as i32;
        let sr = color.0 as f32;
        let sg = color.1 as f32;
        let sb = color.2 as f32;
        let sa = color.3 as f32 / 255.0;

        for ch in text.chars() {
            let g = self.fonts.rasterize(role, ch, px);
            let gx0 = (pen_x + g.xmin as f32).round() as i32;
            let gy0 = (base_y - g.height as f32 - g.ymin as f32).round() as i32;
            let gw = g.width as i32;
            let gh = g.height as i32;
            if gw > 0 && gh > 0 {
                for row in 0..gh {
                    let dy = gy0 + row;
                    if dy < 0 || dy >= h_buf {
                        continue;
                    }
                    let row_off = (dy * w_buf) as usize;
                    let src_off = (row * gw) as usize;
                    for col in 0..gw {
                        let dx = gx0 + col;
                        if dx < 0 || dx >= w_buf {
                            continue;
                        }
                        let alpha = (g.bitmap[src_off + col as usize] as f32 / 255.0) * sa;
                        if alpha <= 0.002 {
                            continue;
                        }
                        let inv = 1.0 - alpha;
                        let di = (row_off + dx as usize) * 4;
                        // tiny-skia stores premultiplied RGBA
                        dst[di] = (sr * alpha + dst[di] as f32 * inv).clamp(0.0, 255.0) as u8;
                        dst[di + 1] =
                            (sg * alpha + dst[di + 1] as f32 * inv).clamp(0.0, 255.0) as u8;
                        dst[di + 2] =
                            (sb * alpha + dst[di + 2] as f32 * inv).clamp(0.0, 255.0) as u8;
                        dst[di + 3] =
                            (255.0 * alpha + dst[di + 3] as f32 * inv).clamp(0.0, 255.0) as u8;
                    }
                }
            }
            pen_x += g.advance_width;
        }
    }

    pub fn draw_text_right(
        &mut self,
        right_x_1x: f32,
        baseline_y_1x: f32,
        text: &str,
        size_1x: f32,
        role: FontRole,
        color: Rgba,
    ) {
        let w = self.fonts.measure(text, size_1x, role);
        self.draw_text(right_x_1x - w, baseline_y_1x, text, size_1x, role, color);
    }

    pub fn draw_text_center(
        &mut self,
        center_x_1x: f32,
        baseline_y_1x: f32,
        text: &str,
        size_1x: f32,
        role: FontRole,
        color: Rgba,
    ) {
        let w = self.fonts.measure(text, size_1x, role);
        self.draw_text(center_x_1x - w * 0.5, baseline_y_1x, text, size_1x, role, color);
    }

    /// Blit an RGBA image into `(x, y, w, h)` using cover crop and rounded corners.
    pub fn blit_rgba_cover(&mut self, img: &RgbaImage, x: f32, y: f32, w: f32, h: f32, r: f32) {
        let dw = (w * SS as f32).round().max(1.0) as u32;
        let dh = (h * SS as f32).round().max(1.0) as u32;
        let (sw, sh) = img.dimensions();
        if sw == 0 || sh == 0 {
            return;
        }
        if (sw, sh) == (dw, dh) {
            self.blit_resized_rounded(img, x * SS as f32, y * SS as f32, r * SS as f32);
            return;
        }
        let resized = Self::cover_image(img, dw, dh);
        self.blit_resized_rounded(&resized, x * SS as f32, y * SS as f32, r * SS as f32);
    }

    pub fn cover_image(img: &RgbaImage, dw: u32, dh: u32) -> RgbaImage {
        let (sw, sh) = img.dimensions();
        let target_ratio = dw as f32 / dh as f32;
        let src_ratio = sw as f32 / sh as f32;
        let cropped = if src_ratio > target_ratio {
            let new_w = ((sh as f32 * target_ratio).round() as u32).max(1).min(sw);
            let off_x = (sw - new_w) / 2;
            image::imageops::crop_imm(img, off_x, 0, new_w, sh).to_image()
        } else {
            let new_h = ((sw as f32 / target_ratio).round() as u32).max(1).min(sh);
            let off_y = (sh - new_h) / 2;
            image::imageops::crop_imm(img, 0, off_y, sw, new_h).to_image()
        };
        image::imageops::resize(&cropped, dw, dh, FilterType::Triangle)
    }

    /// Blit an RGBA image fitted inside `(x, y, w, h)` (contain mode).
    pub fn blit_rgba_contain(&mut self, img: &RgbaImage, x: f32, y: f32, w: f32, h: f32, r: f32) {
        let dw = (w * SS as f32).round().max(1.0) as u32;
        let dh = (h * SS as f32).round().max(1.0) as u32;
        let (sw, sh) = img.dimensions();
        if sw == 0 || sh == 0 {
            return;
        }
        let scale = (dw as f32 / sw as f32).min(dh as f32 / sh as f32);
        let rw = ((sw as f32 * scale).round() as u32).max(1);
        let rh = ((sh as f32 * scale).round() as u32).max(1);
        let resized = image::imageops::resize(img, rw, rh, FilterType::Triangle);
        let ox = x * SS as f32 + (dw as f32 - rw as f32) * 0.5;
        let oy = y * SS as f32 + (dh as f32 - rh as f32) * 0.5;
        self.blit_resized_rounded(&resized, ox, oy, r * SS as f32);
    }

    fn blit_resized_rounded(&mut self, src: &RgbaImage, ox: f32, oy: f32, rad: f32) {
        let (rw, rh) = src.dimensions();
        let ox_i = ox.round() as i32;
        let oy_i = oy.round() as i32;
        let w_buf = CW as i32;
        let h_buf = CH as i32;
        let dst = self.pixmap.data_mut();
        let raw = src.as_raw();
        let rad = rad.min(rw as f32 * 0.5).min(rh as f32 * 0.5);

        for py in 0..rh as i32 {
            let dy = oy_i + py;
            if dy < 0 || dy >= h_buf {
                continue;
            }
            for px in 0..rw as i32 {
                let dx = ox_i + px;
                if dx < 0 || dx >= w_buf {
                    continue;
                }
                let mut mask = 1.0f32;
                if rad > 0.5 {
                    let fx = px as f32 + 0.5;
                    let fy = py as f32 + 0.5;
                    let cx = if fx < rad {
                        rad
                    } else if fx > rw as f32 - rad {
                        rw as f32 - rad
                    } else {
                        fx
                    };
                    let cy = if fy < rad {
                        rad
                    } else if fy > rh as f32 - rad {
                        rh as f32 - rad
                    } else {
                        fy
                    };
                    let dist = ((fx - cx).powi(2) + (fy - cy).powi(2)).sqrt();
                    mask = (rad + 0.5 - dist).clamp(0.0, 1.0);
                    if mask <= 0.002 {
                        continue;
                    }
                }
                let si = ((py as u32 * rw + px as u32) * 4) as usize;
                let di = ((dy * w_buf + dx) * 4) as usize;
                if raw[si + 3] == 255 && mask == 1.0 {
                    dst[di..di + 4].copy_from_slice(&raw[si..si + 4]);
                    continue;
                }
                let a = (raw[si + 3] as f32 / 255.0) * mask;
                if a <= 0.002 {
                    continue;
                }
                let inv = 1.0 - a;
                dst[di] = (raw[si] as f32 * a + dst[di] as f32 * inv).clamp(0.0, 255.0) as u8;
                dst[di + 1] =
                    (raw[si + 1] as f32 * a + dst[di + 1] as f32 * inv).clamp(0.0, 255.0) as u8;
                dst[di + 2] =
                    (raw[si + 2] as f32 * a + dst[di + 2] as f32 * inv).clamp(0.0, 255.0) as u8;
                dst[di + 3] = (255.0 * a + dst[di + 3] as f32 * inv).clamp(0.0, 255.0) as u8;
            }
        }
    }

    /// Crisp 2× vector weather icon centered at `(cx, cy)`.
    pub fn draw_weather_icon(&mut self, cx: f32, cy: f32, scale: f32, kind: &str, light: bool) {
        let sun = Rgba::rgb(255, 184, 65);
        let cloud = if light { Rgba::rgb(92, 86, 78) } else { Rgba::rgb(206, 222, 240) };
        let cloud_dark = if light { Rgba::rgb(68, 62, 54) } else { Rgba::rgb(142, 162, 188) };
        let draw_cloud = |c: &mut Canvas2x, x: f32, y: f32, s: f32, fill: Rgba| {
            c.fill_circle(x - 10.0 * s, y + 4.0 * s, 9.5 * s, fill);
            c.fill_circle(x + 1.0 * s, y - 3.0 * s, 11.5 * s, fill);
            c.fill_circle(x + 12.0 * s, y + 4.5 * s, 9.0 * s, fill);
            c.fill_rounded_rect(x - 14.0 * s, y + 3.0 * s, 29.0 * s, 10.5 * s, 4.0 * s, fill);
        };
        match kind {
            "sun" => {
                for i in 0..8 {
                    let a = (i as f32) * std::f32::consts::FRAC_PI_4;
                    self.draw_line(
                        cx + 12.5 * scale * a.cos(),
                        cy + 12.5 * scale * a.sin(),
                        cx + 17.5 * scale * a.cos(),
                        cy + 17.5 * scale * a.sin(),
                        2.5 * scale,
                        sun,
                    );
                }
                self.fill_circle(cx, cy, 9.0 * scale, sun);
            }
            "partly" => {
                self.fill_circle(cx - 8.0 * scale, cy - 6.0 * scale, 8.0 * scale, sun);
                draw_cloud(self, cx + 3.0 * scale, cy + 3.0 * scale, scale * 0.9, cloud);
            }
            "rain" => {
                draw_cloud(self, cx, cy - 3.0 * scale, scale, cloud);
                for dx in [-9.0f32, 0.0, 9.0] {
                    self.draw_line(
                        cx + dx * scale,
                        cy + 12.0 * scale,
                        cx + (dx - 3.5) * scale,
                        cy + 19.0 * scale,
                        2.2 * scale,
                        Rgba::rgb(78, 204, 255),
                    );
                }
            }
            "snow" => {
                draw_cloud(self, cx, cy - 3.0 * scale, scale, cloud);
                for dx in [-9.0f32, 0.0, 9.0] {
                    self.fill_circle(
                        cx + dx * scale,
                        cy + 15.0 * scale,
                        2.2 * scale,
                        if light { Rgba::rgb(68, 98, 120) } else { Rgba::rgb(228, 244, 255) },
                    );
                }
            }
            "thunder" => {
                draw_cloud(self, cx, cy - 3.0 * scale, scale, cloud_dark);
                self.fill_triangle(
                    (cx + 2.0 * scale, cy + 8.0 * scale),
                    (cx - 5.0 * scale, cy + 16.0 * scale),
                    (cx + 1.0 * scale, cy + 16.0 * scale),
                    Rgba::rgb(255, 214, 72),
                );
                self.fill_triangle(
                    (cx + 4.0 * scale, cy + 14.0 * scale),
                    (cx - 1.0 * scale, cy + 14.0 * scale),
                    (cx - 4.0 * scale, cy + 22.0 * scale),
                    Rgba::rgb(255, 214, 72),
                );
            }
            "fog" => {
                draw_cloud(self, cx, cy - 5.0 * scale, scale * 0.9, cloud_dark);
                for (i, hw) in [12.0f32, 16.0, 11.0].iter().enumerate() {
                    let y = cy + (10.0 + i as f32 * 4.5) * scale;
                    self.draw_line(cx - hw * scale, y, cx + hw * scale, y, 2.0 * scale, cloud_dark);
                }
            }
            _ => {
                draw_cloud(self, cx, cy, scale, cloud);
            }
        }
    }

    /// Downsample the 2× canvas (856×280) to 428×140 packed RGB888 using 2×2 box filter.
    pub fn to_rgb888(&self) -> Vec<u8> {
        let src = self.pixmap.data();
        let mut out = vec![0u8; SCREEN_WIDTH * SCREEN_HEIGHT * 3];
        let stride = CW as usize * 4;
        for y in 0..SCREEN_HEIGHT {
            let y0 = y * 2;
            let y1 = y0 + 1;
            for x in 0..SCREEN_WIDTH {
                let x0 = x * 2;
                let i00 = y0 * stride + x0 * 4;
                let i10 = i00 + 4;
                let i01 = y1 * stride + x0 * 4;
                let i11 = i01 + 4;
                let r = (src[i00] as u16 + src[i10] as u16 + src[i01] as u16 + src[i11] as u16 + 2)
                    / 4;
                let g = (src[i00 + 1] as u16
                    + src[i10 + 1] as u16
                    + src[i01 + 1] as u16
                    + src[i11 + 1] as u16
                    + 2)
                    / 4;
                let b = (src[i00 + 2] as u16
                    + src[i10 + 2] as u16
                    + src[i01 + 2] as u16
                    + src[i11 + 2] as u16
                    + 2)
                    / 4;
                let oi = (y * SCREEN_WIDTH + x) * 3;
                out[oi] = r as u8;
                out[oi + 1] = g as u8;
                out[oi + 2] = b as u8;
            }
        }
        out
    }

    /// Identical 2× box filter and rounding as to_rgb888 followed by RGB565.
    /// Fuse the two passes into the broadcast worker's reusable wire buffer.
    pub fn write_rgb565(&self, out: &mut [u8]) {
        debug_assert_eq!(out.len(), crate::protocol::RGB565_BYTES);
        let stride = CW as usize * 4;
        for (pair, line) in self.pixmap.data().chunks_exact(stride * 2)
            .zip(out.chunks_exact_mut(SCREEN_WIDTH * 2)) {
            let (top, bottom) = pair.split_at(stride);
            for ((a, b), dst) in top.chunks_exact(8).zip(bottom.chunks_exact(8))
                .zip(line.chunks_exact_mut(2)) {
                let sum = |i: usize| a[i] as u16 + a[i+4] as u16 + b[i] as u16 + b[i+4] as u16 + 2;
                // The first two shifted bits divide by four, the rest quantize to 5/6/5.
                let pixel = ((sum(0) >> 5) << 11) | ((sum(1) >> 4) << 5) | (sum(2) >> 5);
                dst.copy_from_slice(&pixel.to_be_bytes());
            }
        }
    }

    /// Encode the 2× canvas (856×280) directly as PNG bytes for crisp WebView2 preview.
    pub fn to_png_bytes(&self) -> Vec<u8> {
        let mut rgba = Vec::with_capacity((CW * CH * 4) as usize);
        for px in self.pixmap.data().chunks_exact(4) {
            rgba.push(px[0]);
            rgba.push(px[1]);
            rgba.push(px[2]);
            rgba.push(255);
        }
        let img = RgbaImage::from_raw(CW, CH, rgba).expect("valid pixmap size");
        let mut buf = Cursor::new(Vec::new());
        let _ = img.write_to(&mut buf, ImageFormat::Png);
        buf.into_inner()
    }

    /// Encode the 1× (428×140) RGB frame as PNG bytes (for thumbnails).
    pub fn to_png_1x(&self) -> Vec<u8> {
        let rgb = self.to_rgb888();
        let img = image::RgbImage::from_raw(SCREEN_WIDTH as u32, SCREEN_HEIGHT as u32, rgb)
            .expect("valid rgb size");
        let mut buf = Cursor::new(Vec::new());
        let _ = img.write_to(&mut buf, ImageFormat::Png);
        buf.into_inner()
    }
}

pub fn render_error_card(fonts: Arc<FontBank>, theme: &ScreenTheme, error: &str, title: &str) -> Canvas2x {
    let mut c = Canvas2x::new(fonts);
    c.fill_theme_bg(theme);
    c.fill_rect(0.0, 0.0, 5.0, 140.0, theme.accent_danger);
    c.draw_badge(16.0, 12.0, "STUDIO ERROR", theme.accent_danger, Rgba::rgb(16, 10, 12));
    let t = c.fonts.ellipsize(title, 20.0, FontRole::Bold, 392.0);
    c.draw_text(16.0, 56.0, &t, 20.0, FontRole::Bold, theme.text_primary);
    let lines = c.fonts.wrap(error, 11.5, FontRole::Regular, 392.0, 2);
    let mut y = 82.0;
    for line in lines {
        c.draw_text(16.0, y, &line, 11.5, FontRole::Regular, theme.text_secondary);
        y += 17.0;
    }
    c.draw_text(
        16.0,
        126.0,
        "请检查内容设置或插件输出；其余页面会继续运行。",
        10.0,
        FontRole::Regular,
        theme.text_muted,
    );
    c
}

pub fn render_notification_card(
    fonts: Arc<FontBank>,
    theme: &ScreenTheme,
    title: &str,
    body: &str,
    badge: &str,
    accent_hex: &str,
) -> Canvas2x {
    let mut c = Canvas2x::new(fonts);
    c.fill_theme_bg(theme);
    let accent = parse_hex_color(accent_hex, theme.accent_secondary);
    c.fill_rect(0.0, 0.0, 6.0, 140.0, accent);
    let luma = 0.299 * accent.0 as f32 + 0.587 * accent.1 as f32 + 0.114 * accent.2 as f32;
    let badge_fg = if luma > 140.0 {
        Rgba::rgb(12, 14, 18)
    } else {
        Rgba::rgb(248, 250, 254)
    };
    let badge_text = if badge.trim().is_empty() {
        "NOTIFY".to_string()
    } else {
        badge.trim().to_uppercase()
    };
    c.draw_badge(18.0, 13.0, &badge_text, accent, badge_fg);
    let ts = chrono::Local::now().format("%H:%M:%S").to_string();
    c.draw_text_right(412.0, 26.0, &ts, 11.0, FontRole::Mono, theme.text_muted);

    let title_str = c.fonts.ellipsize(title, 22.0, FontRole::Bold, 392.0);
    c.draw_text(18.0, 64.0, &title_str, 22.0, FontRole::Bold, theme.text_primary);
    if !body.trim().is_empty() {
        let lines = c.fonts.wrap(body, 13.5, FontRole::Regular, 392.0, 2);
        let mut y = 93.0;
        for line in lines {
            c.draw_text(18.0, y, &line, 13.5, FontRole::Regular, theme.text_secondary);
            y += 20.0;
        }
    }
    c
}
#[cfg(test)]
mod metric_tests {
    use super::*;
    #[test]
    fn prefit_art_matches_original_cover_pixels() {
        let fonts = FontBank::load();
        let src = RgbaImage::from_fn(251, 197, |x,y| image::Rgba([x as u8, (x+y) as u8, y as u8,
            if x % 3 == 0 { 255 } else { 122 }]));
        let mut a = Canvas2x::new(fonts.clone());
        let mut b = Canvas2x::new(fonts);
        let fit = Canvas2x::cover_image(&src, 224, 224);
        a.blit_rgba_cover(&src, 14., 14., 112., 112., 12.);
        b.blit_rgba_cover(&fit, 14., 14., 112., 112., 12.);
        assert!(a.pixmap.data() == b.pixmap.data());
    }

    #[test]
    fn direct_rgb565_matches_reference_for_mixed_channels() {
        let mut c = Canvas2x::new(FontBank::load());
        let mut seed = 677u32;
        for ch in c.pixmap.data_mut() {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *ch = (seed >> 24) as u8;
        }
        let mut actual = vec![0; crate::protocol::RGB565_BYTES];
        c.write_rgb565(&mut actual);
        assert!(actual == crate::protocol::encode_rgb_to_rgb565(&c.to_rgb888()));
    }

    #[test]
    fn cached_and_uncached_widths_are_bit_identical() {
        let fonts = FontBank::load();
        let text = "WiFi 时钟 09:12:38 · -1.5°C\u{10ffff}";
        for role in [FontRole::Display, FontRole::Bold, FontRole::Mono, FontRole::Regular] {
            for size in [9.5, 12., 67.5, 91.] {
                let px = size * SS as f32;
                let mut expected = 0.;
                for ch in text.chars() {
                    let (fd, weight) = fonts.font_by_id(fonts.pick_font_id(role, ch));
                    expected += parse_face(fd, weight).and_then(|face| {
                        let gid = face.glyph_index(ch)?;
                        let units = face.units_per_em() as f32;
                        Some(face.glyph_hor_advance(gid).unwrap_or(0) as f32 * (px / units))
                    }).unwrap_or(px * 0.5);
                }
                assert_eq!(fonts.measure(text, size, role), expected / SS as f32);
            }
        }
        let count = fonts.metrics.lock().unwrap().len();
        for _ in 0..10 { fonts.measure(text, 14., FontRole::Regular); }
        assert_eq!(count, fonts.metrics.lock().unwrap().len());
    }
}
