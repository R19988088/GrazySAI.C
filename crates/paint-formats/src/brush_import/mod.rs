//! Импорт чужих кистей в модель GrazySAI (портировано из PhotoCraft).
//! Круглый кончик для вычисляемых кистей, отпечатки — из картинок/ресурсов файла.

pub mod csp;
pub mod gimp;
pub mod gobrush;
pub mod krita;
pub mod medibang;
pub mod mypaint;
pub mod painter;
pub mod plist;
pub mod procreate;
pub mod sai2;
pub mod tpl;
pub mod zip;

use crate::brush_tip::{self, ImportedBrush as GrazyBrush};
use base64::Engine as _;
use paint_core::paper::PaperTexture;
use paint_core::Stamp;
use std::sync::Arc;

pub const MAX_TIP_EDGE: u32 = 1024;
pub const MAX_TEXTURE_EDGE: u32 = 512;

#[derive(Clone, Debug)]
pub struct GrayTile {
    pub width: u32,
    pub height: u32,
    pub data: Arc<[u16]>,
}

impl GrayTile {
    pub fn to_stamp(&self) -> Stamp {
        let mut alpha = Vec::with_capacity(self.data.len());
        for &v in self.data.iter() {
            alpha.push(((u32::from(v) + 128) / 257).min(255) as u8);
        }
        Stamp::new(self.width as usize, self.height as usize, alpha, None)
    }
    pub fn to_paper(&self) -> PaperTexture {
        let gray: Vec<u8> = self.data.iter().map(|&v| ((u32::from(v) + 128) / 257).min(255) as u8).collect();
        PaperTexture { width: self.width as usize, height: self.height as usize, gray, rgb: None }
    }
}

/// Режим маски второй кисти — тот же набор из 11 режимов, что у `DualMode` GrazySAI/PhotoCraft.
pub use paint_core::dual::DualMode as MaskMode;

#[derive(Clone, Debug)]
pub struct ImportedTexture {
    pub tile: GrayTile,
    pub depth: f32,
    pub scale: f32,
    pub invert: bool,
    pub brightness: f32,
    pub contrast: f32,
}

#[derive(Clone, Debug)]
pub struct ImportedDual {
    pub tip: Option<GrayTile>,
    pub size: f32,
    pub spacing: f32,
    pub opacity: f32,
    pub flow: f32,
    pub hardness: f32,
    pub roundness: f32,
    pub angle: f32,
    pub mode: MaskMode,
    pub scatter: f32,
    pub both_axes: bool,
    pub count: u32,
    pub flip: bool,
}

#[derive(Clone, Debug, Default)]
pub struct ImportedBrush {
    pub name: String,
    pub tip: Option<GrayTile>,
    pub size: f32,
    pub spacing: f32,
    pub opacity: f32,
    pub flow: f32,
    pub hardness: f32,
    pub angle: f32,
    pub roundness: f32,
    pub pressure_size: bool,
    pub min_size: f32,
    pub pressure_opacity: bool,
    pub min_opacity: f32,
    pub size_jitter: f32,
    pub angle_jitter: f32,
    pub roundness_jitter: f32,
    pub scatter: f32,
    pub scatter_count: u32,
    pub scatter_both_axes: bool,
    pub hue_jitter: f32,
    pub saturation_jitter: f32,
    pub brightness_jitter: f32,
    pub fg_bg_jitter: f32,
    pub wet_edges: f32,
    pub smudge: f32,
    pub smoothing: f32,
    pub eraser: bool,
    pub texture: Option<ImportedTexture>,
    pub dual: Option<ImportedDual>,
    pub taper: Option<(f32, f32)>,
}

impl ImportedBrush {
    pub fn new(name: &str, size: f32) -> Self {
        Self {
            name: name.to_string(),
            size,
            spacing: 0.25,
            opacity: 1.0,
            flow: 1.0,
            hardness: 1.0,
            roundness: 1.0,
            scatter_count: 1,
            ..Default::default()
        }
    }
}

impl ImportedBrush {
    fn normalised(mut self) -> Self {
        let finite = |v: f32, d: f32| if v.is_finite() { v } else { d };
        self.size = finite(self.size, 40.0).clamp(1.0, 5000.0);
        self.spacing = finite(self.spacing, 0.25).clamp(0.01, 10.0);
        self.opacity = finite(self.opacity, 1.0).clamp(0.01, 1.0);
        self.flow = finite(self.flow, 1.0).clamp(0.0, 1.0);
        self.hardness = finite(self.hardness, 1.0).clamp(0.0, 1.0);
        self.roundness = finite(self.roundness, 1.0).clamp(0.01, 1.0);
        self.min_size = finite(self.min_size, 0.0).clamp(0.0, 1.0);
        self.min_opacity = finite(self.min_opacity, 0.0).clamp(0.0, 1.0);
        self.size_jitter = finite(self.size_jitter, 0.0).clamp(0.0, 1.0);
        self.angle_jitter = finite(self.angle_jitter, 0.0).clamp(0.0, 1.0);
        self.roundness_jitter = finite(self.roundness_jitter, 0.0).clamp(0.0, 1.0);
        self.scatter = finite(self.scatter, 0.0).clamp(0.0, 10.0);
        self.scatter_count = self.scatter_count.clamp(1, 16);
        self.hue_jitter = finite(self.hue_jitter, 0.0).clamp(0.0, 1.0);
        self.saturation_jitter = finite(self.saturation_jitter, 0.0).clamp(0.0, 1.0);
        self.brightness_jitter = finite(self.brightness_jitter, 0.0).clamp(0.0, 1.0);
        self.fg_bg_jitter = finite(self.fg_bg_jitter, 0.0).clamp(0.0, 1.0);
        self.wet_edges = finite(self.wet_edges, 0.0).clamp(0.0, 1.0);
        self.smudge = finite(self.smudge, 0.0).clamp(0.0, 1.0);
        self.smoothing = finite(self.smoothing, 0.0).clamp(0.0, 1.0);
        self
    }

    fn into_grazy(self, name: String) -> GrazyBrush {
        let b = self.normalised();
        let mut out = GrazyBrush::new(&name, b.size);
        out.density = (b.opacity * b.flow).clamp(0.01, 1.0);
        out.hardness = b.hardness;
        out.spacing = Some(b.spacing);
        out.size_pressure = b.pressure_size.then_some(b.min_size);
        out.density_pressure = b.pressure_opacity.then_some(b.min_opacity);
        out.tip = b.tip.as_ref().map(|t| t.to_stamp());
        out.tip_angle = b.angle;
        out.tip_ratio = b.roundness;
        out.erase = b.eraser;
        out.wet_edges = b.wet_edges;
        if b.smudge > 0.0 {
            out.mix = Some((b.smudge, 0.12));
            out.smudge = b.smudge > 0.75;
        }
        if let Some(t) = b.texture {
            out.texture = Some(t.tile.to_paper());
            out.texture_density = t.depth.clamp(0.0, 1.0);
            out.texture_scale = ((t.scale.clamp(0.01, 10.0) * 100.0).round() as u16).clamp(10, 500);
        }
        if b.scatter > 0.0
            || b.scatter_count > 1
            || b.size_jitter > 0.0
            || b.angle_jitter > 0.0
            || b.roundness_jitter > 0.0
            || b.hue_jitter > 0.0
            || b.saturation_jitter > 0.0
            || b.brightness_jitter > 0.0
            || b.fg_bg_jitter > 0.0
        {
            let mut sc = paint_core::scatter::ScatterParams::default();
            sc.on = true;
            sc.scattering = b.scatter.min(2.0);
            sc.count = b.scatter_count.clamp(1, 20) as u8;
            sc.all_directions = b.scatter_both_axes;
            sc.size_jitter = b.size_jitter;
            sc.angle_jitter = b.angle_jitter;
            sc.ratio_jitter = b.roundness_jitter;
            sc.fg_bg_jitter = b.fg_bg_jitter;
            sc.hue_jitter = b.hue_jitter;
            sc.sat_jitter = b.saturation_jitter;
            sc.bri_jitter = b.brightness_jitter;
            sc.color_on = b.hue_jitter > 0.0 || b.saturation_jitter > 0.0 || b.brightness_jitter > 0.0 || b.fg_bg_jitter > 0.0;
            out.scatter = Some(sc);
        }
        if let Some(d) = b.dual {
            out.dual = Some(brush_tip::ImportedDualBrush {
                tip: d.tip.as_ref().map(|t| t.to_stamp()),
                size: d.size.clamp(1.0, 5000.0),
                spacing: d.spacing.clamp(0.01, 10.0),
                density: d.opacity.clamp(0.0, 1.0),
                flow: d.flow.clamp(0.0, 1.0),
                hardness: d.hardness.clamp(0.0, 1.0),
                roundness: d.roundness.clamp(0.01, 1.0),
                angle: d.angle,
                mode: d.mode,
                scatter: d.scatter.clamp(0.0, 2.0),
                count: d.count.clamp(1, 16) as u8,
                both_axes: d.both_axes,
                flip: d.flip,
            });
        }
        out
    }
}

#[derive(Clone, Debug, Default)]
pub struct ParsedFile {
    pub brushes: Vec<ImportedBrush>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct BrushImport {
    pub brushes: Vec<GrazyBrush>,
    pub warnings: Vec<String>,
    pub format: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Abr,
    Tpl,
    Gimp,
    MyPaint,
    Krita,
    Procreate,
    Sai2,
    Gobrush,
    MediBang,
    Painter,
    Sut,
    Unknown,
}

impl Format {
    pub fn label(self) -> &'static str {
        match self {
            Format::Abr => "Photoshop",
            Format::Tpl => "Photoshop tool presets",
            Format::Gimp => "GIMP",
            Format::MyPaint => "MyPaint",
            Format::Krita => "Krita",
            Format::Procreate => "Procreate",
            Format::Sai2 => "SAI2",
            Format::Gobrush => "天生会画",
            Format::MediBang => "MediBang",
            Format::Painter => "Corel Painter",
            Format::Sut => "CLIP STUDIO PAINT",
            Format::Unknown => "unknown",
        }
    }
}

pub fn read_any(bytes: &[u8], file_name: &str) -> Result<BrushImport, String> {
    let format = detect(bytes, file_name);
    if format == Format::Unknown {
        return Err(format!("{file_name}: неподдерживаемый формат кисти"));
    }
    let parsed = match format {
        Format::Tpl => tpl::parse(bytes, file_name).map_err(|e| format!("{file_name}: {e}"))?,
        Format::Gimp => gimp::parse(bytes, file_name).map_err(|e| format!("{file_name}: {e}"))?,
        Format::MyPaint => mypaint::parse(bytes, file_name).map_err(|e| format!("{file_name}: {e}"))?,
        Format::Krita => krita::parse(bytes, file_name).map_err(|e| format!("{file_name}: {e}"))?,
        Format::Procreate => procreate::parse(bytes).map_err(|e| format!("{file_name}: {e}"))?,
        Format::Sai2 => sai2::parse(bytes, file_name).map_err(|e| format!("{file_name}: {e}"))?,
        Format::Gobrush => gobrush::parse(bytes, file_name).map_err(|e| format!("{file_name}: {e}"))?,
        Format::MediBang => medibang::parse(bytes, file_name).map_err(|e| format!("{file_name}: {e}"))?,
        Format::Painter => painter::parse(bytes, file_name).map_err(|e| format!("{file_name}: {e}"))?,
        Format::Sut => csp::parse(bytes, file_name).map_err(|e| format!("{file_name}: {e}"))?,
        Format::Abr => return Err(format!("{file_name}: ABR обрабатывается отдельно")),
        Format::Unknown => return Err(format!("{file_name}: неподдерживаемый формат кисти")),
    };
    let mut warnings = parsed.warnings;
    let mut brushes = Vec::with_capacity(parsed.brushes.len());
    for (i, brush) in parsed.brushes.into_iter().enumerate() {
        let name = if brush.name.trim().is_empty() { format!("{} Brush {}", format.label(), i + 1) } else { brush.name.trim().to_string() };
        brushes.push(brush.into_grazy(name));
    }
    if brushes.is_empty() && warnings.is_empty() {
        warnings.push(format!("{file_name}: кисти не найдены"));
    }
    Ok(BrushImport { brushes, warnings, format: format.label() })
}

pub fn detect(bytes: &[u8], file_name: &str) -> Format {
    if zip::is_zip(bytes) {
        let names = zip::names(bytes);
        if names.is_empty() {
            return Format::Unknown;
        }
        let has = |needle: &str| names.iter().any(|n| n.to_ascii_lowercase().contains(needle));
        return if has("brush.archive") {
            Format::Procreate
        } else if has(".kpp") {
            Format::Krita
        } else if has(".gobrush") {
            Format::Gobrush
        } else if has("brush_bitmap") || has("brush2.ini") {
            Format::MediBang
        } else if has("toolnrm") || has("bristle") || has("blotmap") || has("scatter/") {
            Format::Sai2
        } else if has("painter") || has("brush") || names.iter().any(|n| n.to_ascii_lowercase().ends_with(".xml")) {
            Format::Painter
        } else {
            Format::Unknown
        };
    }
    if bytes.starts_with(b"8BTP") {
        return Format::Tpl;
    }
    if bytes.starts_with(b"SQLite format 3\0") {
        return Format::Sut;
    }
    if gimp::is_gbr(bytes) {
        return Format::Gimp;
    }
    if gimp::is_gih(bytes) {
        return Format::Gimp;
    }
    if krita::is_kpp(bytes) {
        return Format::Krita;
    }
    if mypaint::is_myb(bytes) {
        return Format::MyPaint;
    }
    if gobrush::is_gobrush(bytes) {
        return Format::Gobrush;
    }
    if medibang::is_mdp(bytes) {
        return Format::MediBang;
    }
    if sai2::is_pack(bytes) {
        return Format::Sai2;
    }
    if painter::is_library(bytes) {
        return Format::Painter;
    }
    if mypaint::is_myb_text(&String::from_utf8_lossy(&bytes[..bytes.len().min(4096)])) {
        return Format::MyPaint;
    }
    if medibang::is_ini(bytes) {
        return Format::MediBang;
    }
    if sai2::is_ini(bytes) {
        return Format::Sai2;
    }
    match ext(file_name).as_str() {
        "abr" => Format::Abr,
        "tpl" => Format::Tpl,
        "gbr" | "gih" => Format::Gimp,
        "myb" => Format::MyPaint,
        "kpp" => Format::Krita,
        "bundle" => Format::Krita,
        "brush" | "brushset" => Format::Procreate,
        "sut" => Format::Sut,
        "mdp" | "ini" => Format::MediBang,
        "gobrush" | "gobrushes" => Format::Gobrush,
        _ => Format::Unknown,
    }
}

pub fn ext(name: &str) -> String {
    std::path::Path::new(name).extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default()
}

pub(crate) fn stem_of(name: &str) -> String {
    std::path::Path::new(name).file_stem().map(|s| s.to_string_lossy().trim().to_string()).unwrap_or_default()
}

pub(crate) fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

pub(crate) fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let clean: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    base64::engine::general_purpose::STANDARD.decode(clean.as_bytes()).ok()
}

pub(crate) fn b64_encode(d: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(d)
}

pub(crate) fn tile_from_u8(w: u32, h: u32, px: &[u8]) -> GrayTile {
    let data: Vec<u16> = px.iter().take((w as usize * h as usize).min(px.len())).map(|&v| u16::from(v) * 257).collect();
    fit_tile(GrayTile { width: w, height: h, data: data.into() }, MAX_TIP_EDGE)
}

pub(crate) fn fit_tile(t: GrayTile, max: u32) -> GrayTile {
    if t.width <= max && t.height <= max {
        return t;
    }
    let k = (t.width.max(t.height) as f32 / max as f32).max(1.0);
    let nw = ((t.width as f32 / k).round() as u32).clamp(1, max);
    let nh = ((t.height as f32 / k).round() as u32).clamp(1, max);
    let mut out = vec![0u16; nw as usize * nh as usize];
    for y in 0..nh {
        let y0 = (y as u64 * t.height as u64 / nh as u64) as usize;
        let y1 = (((y as u64 + 1) * t.height as u64 / nh as u64) as usize).max(y0 + 1).min(t.height as usize);
        for x in 0..nw {
            let x0 = (x as u64 * t.width as u64 / nw as u64) as usize;
            let x1 = (((x as u64 + 1) * t.width as u64 / nw as u64) as usize).max(x0 + 1).min(t.width as usize);
            let mut sum = 0u64;
            let mut n = 0u64;
            for yy in y0..y1 {
                for xx in x0..x1 {
                    if let Some(v) = t.data.get(yy * t.width as usize + xx) {
                        sum += u64::from(*v);
                        n += 1;
                    }
                }
            }
            out[y as usize * nw as usize + x as usize] = if n > 0 { (sum / n) as u16 } else { 0 };
        }
    }
    GrayTile { width: nw, height: nh, data: out.into() }
}

pub(crate) fn tip_from_image(bytes: &[u8], invert_luma: bool) -> Result<GrayTile, String> {
    tip_from_image_with(bytes, invert_luma, false)
}

pub(crate) fn tip_from_image_max(bytes: &[u8], invert_luma: bool) -> Result<GrayTile, String> {
    tip_from_image_with(bytes, invert_luma, true)
}

fn tip_from_image_with(bytes: &[u8], invert_luma: bool, max_channel: bool) -> Result<GrayTile, String> {
    let (w, h, rgba) = paint_core::io::decode_image(bytes).map_err(|e| e.to_string())?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > (1 << 28) {
        return Err(format!("{w}×{h} is not a usable tip size"));
    }
    let mut luma = vec![0u8; (w * h) as usize];
    for i in 0..(w * h) as usize {
        let r = rgba[i * 4] as f32 / 255.0;
        let g = rgba[i * 4 + 1] as f32 / 255.0;
        let b = rgba[i * 4 + 2] as f32 / 255.0;
        let a = rgba[i * 4 + 3] as f32 / 255.0;
        let mut v = if max_channel { r.max(g).max(b) } else { 0.299 * r + 0.587 * g + 0.114 * b }.clamp(0.0, 1.0);
        if invert_luma {
            v = 1.0 - v;
        }
        luma[i] = (v * a * 255.0 + 0.5) as u8;
    }
    let (w, h, luma) = downsampled_luma(w, h, &luma);
    Ok(cropped_tile(w, h, &luma))
}

fn downsampled_luma(w: u32, h: u32, luma: &[u8]) -> (u32, u32, Vec<u8>) {
    let factor = (w.max(h)).div_ceil(MAX_TIP_EDGE).max(1);
    if factor <= 1 {
        return (w, h, luma.to_vec());
    }
    let (dw, dh) = ((w / factor).max(1), (h / factor).max(1));
    let mut out = vec![0u8; (dw * dh) as usize];
    for y in 0..dh {
        for x in 0..dw {
            let mut sum = 0u32;
            let mut n = 0u32;
            for dy in 0..factor {
                for dx in 0..factor {
                    let (sx, sy) = (x * factor + dx, y * factor + dy);
                    if sx < w && sy < h {
                        sum += u32::from(luma[(sy * w + sx) as usize]);
                        n += 1;
                    }
                }
            }
            out[(y * dw + x) as usize] = (sum / n.max(1)) as u8;
        }
    }
    (dw, dh, out)
}

pub(crate) fn tip_from_rgba_alpha(w: u32, h: u32, rgba: &[u8]) -> GrayTile {
    if w == 0 || h == 0 || rgba.len() < (w as usize * h as usize * 4) {
        return GrayTile { width: 1, height: 1, data: vec![0u16].into() };
    }
    let mut a = vec![0u8; (w * h) as usize];
    for (i, out) in a.iter_mut().enumerate() {
        *out = rgba[i * 4 + 3];
    }
    let (w, h, a) = downsampled_luma(w, h, &a);
    cropped_tile(w, h, &a)
}

pub(crate) fn cropped_tile(w: u32, h: u32, luma: &[u8]) -> GrayTile {
    let mut bounds: Option<(u32, u32, u32, u32)> = None;
    for y in 0..h {
        for x in 0..w {
            if luma.get((y * w + x) as usize).copied().unwrap_or(0) > 2 {
                bounds = Some(match bounds {
                    None => (x, y, x + 1, y + 1),
                    Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1)),
                });
            }
        }
    }
    let Some((x0, y0, x1, y1)) = bounds else {
        return GrayTile { width: 1, height: 1, data: vec![0u16].into() };
    };
    let (tw, th) = (x1 - x0, y1 - y0);
    let mut out = vec![0u8; (tw * th) as usize];
    for y in 0..th {
        for x in 0..tw {
            out[(y * tw + x) as usize] = luma[((y + y0) * w + (x + x0)) as usize];
        }
    }
    tile_from_u8(tw, th, &out)
}

pub(crate) fn decoded_rgba(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    paint_core::io::decode_image(bytes).map_err(|e| e.to_string())
}
