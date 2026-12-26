//! Холстовая текстура «小p» (режим C3): рисуется поверх уже сведённого холста, поэтому
//! действует на все видимые слои, режимы смешивания, коррекции и пустые места одинаково.
//! Алгоритм — float-цепочка C3 без 8-битного округления: поворот вокруг центра холста,
//! трилинейная выборка (mip-пирамида, как canvasV1OverlayColor), кривая силы RGB + R/G/B,
//! затем линейный затемнитель (`LinearBurn`); альфа пикселей не меняется.
//!
//! SAI-режим бумаги слоя (`paper::Paper::color_mode == Sai`) сюда не относится и остаётся
//! прежним попиксельным алгоритмом по альфе.

use crate::paper::{curve_lut, curve_value, Paper, PaperColorMode, PaperCurveLuts, PaperTexture};
use crate::tile::{TILE, TILE_LEN};
use std::sync::{Arc, Mutex, OnceLock, Weak};

struct MipGray {
    w: usize,
    h: usize,
    data: Vec<f32>,
}

struct MipRgb {
    w: usize,
    h: usize,
    data: Vec<[f32; 3]>,
}

struct PaperMips {
    gray: Vec<MipGray>,
    rgb: Option<Vec<MipRgb>>,
}

fn push_gray(gray: &mut Vec<MipGray>, w: usize, h: usize, data: Vec<f32>) {
    gray.push(MipGray { w, h, data });
}

fn push_rgb(rgb: &mut Vec<MipRgb>, w: usize, h: usize, data: Vec<[f32; 3]>) {
    rgb.push(MipRgb { w, h, data });
}

fn build_mips(tex: &PaperTexture) -> PaperMips {
    let (w, h) = (tex.width as usize, tex.height as usize);
    let n = w.saturating_mul(h);
    let mut gray0 = vec![0.0f32; n];
    for (i, v) in gray0.iter_mut().enumerate() {
        let g = tex.gray.get(i).copied().unwrap_or(255);
        *v = g as f32 / 255.0;
    }
    let mut gray = Vec::new();
    push_gray(&mut gray, w, h, gray0);
    loop {
        let (pw, ph) = (gray.last().unwrap().w, gray.last().unwrap().h);
        if pw <= 1 && ph <= 1 {
            break;
        }
        let (nw, nh) = ((pw.max(1) + 1) / 2, (ph.max(1) + 1) / 2);
        let prev = &gray.last().unwrap().data;
        let mut next = vec![0.0f32; nw * nh];
        for y in 0..nh {
            let y0 = (y * 2) % ph;
            let y1 = (y * 2 + 1) % ph;
            for x in 0..nw {
                let x0 = (x * 2) % pw;
                let x1 = (x * 2 + 1) % pw;
                let s = prev[y0 * pw + x0] + prev[y0 * pw + x1] + prev[y1 * pw + x0] + prev[y1 * pw + x1];
                next[y * nw + x] = s * 0.25;
            }
        }
        push_gray(&mut gray, nw, nh, next);
    }

    let rgb = tex.rgb.as_ref().map(|src| {
        let mut rgb0 = vec![[0.0f32; 3]; n];
        for (i, v) in rgb0.iter_mut().enumerate() {
            let c = src.get(i).copied().unwrap_or([255, 255, 255]);
            *v = [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0];
        }
        let mut levels = Vec::new();
        push_rgb(&mut levels, w, h, rgb0);
        loop {
            let (pw, ph) = (levels.last().unwrap().w, levels.last().unwrap().h);
            if pw <= 1 && ph <= 1 {
                break;
            }
            let (nw, nh) = ((pw.max(1) + 1) / 2, (ph.max(1) + 1) / 2);
            let prev = &levels.last().unwrap().data;
            let mut next = vec![[0.0f32; 3]; nw * nh];
            for y in 0..nh {
                let y0 = (y * 2) % ph;
                let y1 = (y * 2 + 1) % ph;
                for x in 0..nw {
                    let x0 = (x * 2) % pw;
                    let x1 = (x * 2 + 1) % pw;
                    let a = prev[y0 * pw + x0];
                    let b = prev[y0 * pw + x1];
                    let c = prev[y1 * pw + x0];
                    let d = prev[y1 * pw + x1];
                    next[y * nw + x] = [
                        (a[0] + b[0] + c[0] + d[0]) * 0.25,
                        (a[1] + b[1] + c[1] + d[1]) * 0.25,
                        (a[2] + b[2] + c[2] + d[2]) * 0.25,
                    ];
                }
            }
            push_rgb(&mut levels, nw, nh, next);
        }
        levels
    });

    PaperMips { gray, rgb }
}

fn mips_for(tex: &Arc<PaperTexture>) -> Option<Arc<PaperMips>> {
    static CACHE: OnceLock<Mutex<Vec<(Weak<PaperTexture>, Arc<PaperMips>)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(Vec::new()));
    let ptr = Arc::as_ptr(tex);
    {
        let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        for (weak, mips) in guard.iter() {
            if weak.as_ptr() == ptr && weak.strong_count() > 0 {
                return Some(mips.clone());
            }
        }
    }
    if tex.width == 0 || tex.height == 0 {
        return None;
    }
    let built = Arc::new(build_mips(tex));
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    for (weak, mips) in guard.iter() {
        if weak.as_ptr() == ptr && weak.strong_count() > 0 {
            return Some(mips.clone());
        }
    }
    guard.retain(|(weak, _)| weak.strong_count() > 0);
    if guard.len() >= 8 {
        guard.remove(0);
    }
    guard.push((Arc::downgrade(tex), built.clone()));
    Some(built)
}

/// Готовая к наложению холстовая текстура: пирамида mip, LUT кривых и параметры выборки.
/// Дёшево клонируется; потокобезопасна для параллельного счёта плиток.
#[derive(Clone)]
pub struct CanvasPaperFx {
    mips: Arc<PaperMips>,
    lut: Arc<PaperCurveLuts>,
    original: bool,
    inv_scale: f32,
    cos: f32,
    sin: f32,
    cx: f32,
    cy: f32,
    lod: f32,
}

impl CanvasPaperFx {
    /// Приготовить эффект для холста `w × h`; `None`, если текстуры нет или режим не «小p».
    pub fn new(paper: Option<&Paper>, w: u32, h: u32) -> Option<Self> {
        let paper = paper?;
        if paper.color_mode != PaperColorMode::XiaoP {
            return None;
        }
        let tex = paper.texture.as_ref()?;
        if tex.width == 0 || tex.height == 0 {
            return None;
        }
        let mips = mips_for(tex)?;
        let lut = curve_lut(&paper.curve);
        let scale = (paper.scale as f32 / 100.0).clamp(0.1, 5.0);
        let lod = if scale < 0.999 { (1.0 / scale).log2() - 0.5 } else { 0.0 }.max(0.0);
        let rad = paper.rotation.clamp(-180.0, 180.0).to_radians();
        Some(Self {
            mips,
            lut,
            original: paper.tex_color == crate::paper::TexColorMode::Original,
            inv_scale: 1.0 / scale,
            cos: rad.cos(),
            sin: rad.sin(),
            cx: w as f32 * 0.5,
            cy: h as f32 * 0.5,
            lod,
        })
    }

    #[inline]
    fn sample(&self, x: f32, y: f32) -> [f32; 3] {
        let dx = x - self.cx;
        let dy = y - self.cy;
        // R(-θ)·(p − c) + c: положительный угол вращает рисунок по часовой стрелке, как в SAI.
        let rx = dx * self.cos + dy * self.sin;
        let ry = -dx * self.sin + dy * self.cos;
        // Координата в текселях: центр текстуры совпадает с центром холста (C3
        // canvasV1OverlayColor: uv = rotated / scale / size, затем −0.5 при выборке).
        let sx = (rx + self.cx) * self.inv_scale - 0.5;
        let sy = (ry + self.cy) * self.inv_scale - 0.5;
        self.sample_lod(sx, sy)
    }

    #[inline]
    fn gray_level(&self, level: &MipGray, tx: f32, ty: f32) -> f32 {
        let (w, h) = (level.w as i32, level.h as i32);
        let xf = tx.floor();
        let yf = ty.floor();
        let fx = tx - xf;
        let fy = ty - yf;
        let x0 = (xf as i32).rem_euclid(w);
        let x1 = (x0 + 1).rem_euclid(w);
        let y0 = (yf as i32).rem_euclid(h);
        let y1 = (y0 + 1).rem_euclid(h);
        let d = &level.data;
        let a = d[y0 as usize * w as usize + x0 as usize];
        let b = d[y0 as usize * w as usize + x1 as usize];
        let c = d[y1 as usize * w as usize + x0 as usize];
        let e = d[y1 as usize * w as usize + x1 as usize];
        let top = a + (b - a) * fx;
        let bot = c + (e - c) * fx;
        top + (bot - top) * fy
    }

    #[inline]
    fn rgb_level(&self, level: &MipRgb, tx: f32, ty: f32) -> [f32; 3] {
        let (w, h) = (level.w as i32, level.h as i32);
        let xf = tx.floor();
        let yf = ty.floor();
        let fx = tx - xf;
        let fy = ty - yf;
        let x0 = (xf as i32).rem_euclid(w);
        let x1 = (x0 + 1).rem_euclid(w);
        let y0 = (yf as i32).rem_euclid(h);
        let y1 = (y0 + 1).rem_euclid(h);
        let d = &level.data;
        let a = d[y0 as usize * w as usize + x0 as usize];
        let b = d[y0 as usize * w as usize + x1 as usize];
        let c = d[y1 as usize * w as usize + x0 as usize];
        let e = d[y1 as usize * w as usize + x1 as usize];
        let mix = |k: usize| {
            let top = a[k] + (b[k] - a[k]) * fx;
            let bot = c[k] + (e[k] - c[k]) * fx;
            top + (bot - top) * fy
        };
        [mix(0), mix(1), mix(2)]
    }

    #[inline]
    fn sample_lod(&self, tx: f32, ty: f32) -> [f32; 3] {
        let max_level = self.mips.gray.len().saturating_sub(1);
        let lod = self.lod.min(max_level as f32);
        let l0 = (lod.floor() as usize).min(max_level);
        let l1 = (l0 + 1).min(max_level);
        let f = lod - l0 as f32;
        if self.original {
            if let Some(levels) = self.mips.rgb.as_ref() {
                let c0 = self.rgb_level(&levels[l0], tx, ty);
                if l1 == l0 || f <= 0.0 {
                    return c0;
                }
                let c1 = self.rgb_level(&levels[l1], tx, ty);
                return [
                    c0[0] + (c1[0] - c0[0]) * f,
                    c0[1] + (c1[1] - c0[1]) * f,
                    c0[2] + (c1[2] - c0[2]) * f,
                ];
            }
        }
        let g0 = self.gray_level(&self.mips.gray[l0], tx, ty);
        let g = if l1 == l0 || f <= 0.0 {
            g0
        } else {
            let g1 = self.gray_level(&self.mips.gray[l1], tx, ty);
            g0 + (g1 - g0) * f
        };
        [g, g, g]
    }

    #[inline]
    fn overlay_px(&self, base: [f32; 3], mark: [f32; 3]) -> [f32; 3] {
        let mut out = [0.0f32; 3];
        for ch in 0..3 {
            let m = curve_value(&self.lut.channels[ch], mark[ch]);
            out[ch] = crate::blend::channel(crate::blend::BlendMode::LinearBurn, base[ch], m);
        }
        out
    }

    /// Наложить на плитку 64×64 предумноженного float RGBA (`x0,y0` — левый верхний угол).
    pub fn apply_f32_tile(&self, buf: &mut [[f32; 4]], x0: i32, y0: i32) {
        debug_assert!(buf.len() >= TILE_LEN);
        for row in 0..TILE {
            let y = (y0 + row as i32) as f32 + 0.5;
            let base_i = row as usize * TILE as usize;
            for col in 0..TILE {
                let px = &mut buf[base_i + col as usize];
                let a = px[3];
                if a <= 0.0 {
                    continue;
                }
                let x = (x0 + col as i32) as f32 + 0.5;
                let mark = self.sample(x, y);
                let inv = 1.0 / a;
                let base = [(px[0] * inv).clamp(0.0, 1.0), (px[1] * inv).clamp(0.0, 1.0), (px[2] * inv).clamp(0.0, 1.0)];
                let out = self.overlay_px(base, mark);
                px[0] = out[0] * a;
                px[1] = out[1] * a;
                px[2] = out[2] * a;
            }
        }
    }

    /// Наложить на плитку 64×64 RGBA8 (прямой цвет, альфа сохраняется).
    pub fn apply_rgba_tile(&self, rgba: &mut [u8], x0: i32, y0: i32) {
        debug_assert!(rgba.len() >= TILE_LEN * 4);
        for row in 0..TILE {
            let y = (y0 + row as i32) as f32 + 0.5;
            for col in 0..TILE {
                let i = (row as usize * TILE as usize + col as usize) * 4;
                if rgba[i + 3] == 0 {
                    continue;
                }
                let x = (x0 + col as i32) as f32 + 0.5;
                let mark = self.sample(x, y);
                let base = [rgba[i] as f32 / 255.0, rgba[i + 1] as f32 / 255.0, rgba[i + 2] as f32 / 255.0];
                let out = self.overlay_px(base, mark);
                rgba[i] = (out[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[i + 1] = (out[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[i + 2] = (out[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::curves::CurvePoint;
    use crate::paper::{default_curve, Paper, TexColorMode};

    fn tex(w: u32, h: u32, v: impl Fn(u32, u32) -> u8) -> Arc<PaperTexture> {
        let mut gray = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            for x in 0..w {
                gray.push(v(x, y));
            }
        }
        Arc::new(PaperTexture { width: w as usize, height: h as usize, gray, rgb: None })
    }

    fn paper(texture: Arc<PaperTexture>) -> Paper {
        let mut p = Paper::new("", 15, 100, 0);
        p.texture = Some(texture);
        p.color_mode = PaperColorMode::XiaoP;
        p.curve = default_curve();
        p.rotation = 0.0;
        p
    }

    #[test]
    fn canvas_paper_uniform_texture_linear_burn_everywhere() {
        // 50 %-я текстура с тождественной кривой: 0.75 + 0.5 − 1 = 0.25 на всех слоях/местах.
        let p = paper(tex(4, 4, |_, _| 128));
        let fx = CanvasPaperFx::new(Some(&p), 64, 64).unwrap();
        let mut buf = vec![[0.75f32, 0.75, 0.75, 1.0]; TILE_LEN];
        fx.apply_f32_tile(&mut buf, 0, 0);
        for px in buf {
            assert!((px[0] - 0.25).abs() < 0.01, "{px:?}");
        }
    }

    #[test]
    fn canvas_paper_preserves_alpha_and_skips_transparent() {
        let p = paper(tex(4, 4, |_, _| 128));
        let fx = CanvasPaperFx::new(Some(&p), 64, 64).unwrap();
        let mut buf = vec![[0.0f32; 4]; TILE_LEN];
        for (i, px) in buf.iter_mut().enumerate() {
            *px = if i == 0 { [0.0, 0.0, 0.0, 0.0] } else { [0.25, 0.25, 0.25, 0.5] };
        }
        fx.apply_f32_tile(&mut buf, 0, 0);
        assert_eq!(buf[0], [0.0, 0.0, 0.0, 0.0]);
        assert!((buf[1][3] - 0.5).abs() < 1e-6);
        // прямой цвет 0.5 + 128/255 − 1 ≈ 0.002 → с альфой 0.5 ≈ 0.001
        assert!(buf[1][0].abs() < 0.002);
    }

    #[test]
    fn canvas_paper_curve_master_then_channel_like_c3() {
        // Мастер: y = 1 − x; канал R: y = 0.5·x. C3: сначала мастер → 0.5, затем R →
        // 0.5·(1 − 0.5) = 0.25; старый порядок «канал → мастер» дал бы 0.75.
        let mut p = paper(tex(4, 4, |_, _| 128));
        p.curve.master = vec![CurvePoint::new(0.0, 1.0), CurvePoint::new(1.0, 0.0)];
        p.curve.per_channel[0] = vec![CurvePoint::new(0.0, 0.0), CurvePoint::new(1.0, 0.5)];
        let lut = curve_lut(&p.curve);
        let v = curve_value(&lut.channels[0], 0.5);
        assert!((v - 0.25).abs() < 0.02, "R={v}");
        let g = curve_value(&lut.channels[1], 0.5);
        assert!((g - 0.5).abs() < 0.02, "G={g}");
    }

    #[test]
    fn canvas_paper_scale_keeps_texture_contrast_without_subsample_noise() {
        // Мелкая шахматка 2×2 при 100 % масштабе должна давать разные значения в соседних
        // точках, а при 50 % — усредняться mip-пирамидой, а не рябью подвыборки.
        let checker = tex(2, 2, |x, y| if (x + y) % 2 == 0 { 0 } else { 255 });
        let mut p = paper(checker);
        let fx = CanvasPaperFx::new(Some(&p), 64, 64).unwrap();
        let mut buf = vec![[0.5f32, 0.5, 0.5, 1.0]; TILE_LEN];
        fx.apply_f32_tile(&mut buf, 0, 0);
        let first = buf[0][0];
        assert!(buf.iter().any(|px| (px[0] - first).abs() > 0.01), "шахматка различима");
        p.scale = 50;
        let fx = CanvasPaperFx::new(Some(&p), 64, 64).unwrap();
        let mut buf = vec![[0.5f32, 0.5, 0.5, 1.0]; TILE_LEN];
        fx.apply_f32_tile(&mut buf, 0, 0);
        let min = buf.iter().map(|p| p[0]).fold(f32::INFINITY, f32::min);
        let max = buf.iter().map(|p| p[0]).fold(0.0f32, f32::max);
        assert!(max - min < 0.08, "mip сглаживает: {min}..{max}");
    }

    #[test]
    fn canvas_paper_original_mode_uses_texture_colors() {
        let mut gray = Vec::new();
        let mut rgb = Vec::new();
        for _ in 0..16 {
            gray.push(200);
            rgb.push([255u8, 0, 0]);
        }
        let t = Arc::new(PaperTexture { width: 4, height: 4, gray, rgb: Some(rgb) });
        let mut p = paper(t);
        p.tex_color = TexColorMode::Original;
        let fx = CanvasPaperFx::new(Some(&p), 64, 64).unwrap();
        let mut buf = vec![[0.60f32, 0.60, 0.60, 1.0]; TILE_LEN];
        fx.apply_f32_tile(&mut buf, 0, 0);
        // mark = (1,0,0) → LinearBurn: R = 1.6−1 = 0.6, G/B = 0.6+0−1 → 0
        assert!((buf[0][0] - 0.6).abs() < 0.02, "{:?}", buf[0]);
        assert!(buf[0][1].abs() < 0.02, "{:?}", buf[0]);
    }
}