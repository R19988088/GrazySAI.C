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

/// Ключ неизменности параметров холстовой текстуры для видеокарты.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CanvasPaperGpuKey {
    pub mips: usize,
    pub lut: usize,
    pub inv_scale: u32,
    pub cos: u32,
    pub sin: u32,
    pub cx: u32,
    pub cy: u32,
    pub lod: u32,
    pub original: bool,
}

/// Данные холстовой текстуры для шейдера GPU-показа: шапка, таблица mip-уровней и
/// пирамида в виде RGB f32 (моно-текстура разворачивается в три одинаковых канала).
pub struct CanvasPaperGpuData {
    pub key: CanvasPaperGpuKey,
    pub meta: Vec<f32>,
    pub lut: Vec<f32>,
}

impl CanvasPaperFx {
    pub fn gpu_key(&self) -> CanvasPaperGpuKey {
        CanvasPaperGpuKey {
            mips: Arc::as_ptr(&self.mips) as usize,
            lut: Arc::as_ptr(&self.lut) as usize,
            inv_scale: self.inv_scale.to_bits(),
            cos: self.cos.to_bits(),
            sin: self.sin.to_bits(),
            cx: self.cx.to_bits(),
            cy: self.cy.to_bits(),
            lod: self.lod.to_bits(),
            original: self.original,
        }
    }

    pub fn gpu_pack(&self) -> CanvasPaperGpuData {
        use_rgb_levels(self)
    }
}

const GPU_TABLE_LEVELS: usize = 32;
const GPU_DATA_START: usize = 16 + GPU_TABLE_LEVELS * 4;

fn use_rgb_levels(fx: &CanvasPaperFx) -> CanvasPaperGpuData {
    let rgb = fx.original && fx.mips.rgb.is_some();
    let mut meta = vec![0.0f32; GPU_DATA_START];
    meta[0] = fx.inv_scale;
    meta[1] = fx.cos;
    meta[2] = fx.sin;
    meta[3] = fx.cx;
    meta[4] = fx.cy;
    meta[5] = fx.lod;
    meta[6] = if rgb { 1.0 } else { 0.0 };
    let max_level = fx.mips.gray.len().saturating_sub(1);
    let lod = fx.lod.min(max_level as f32);
    let l0 = (lod.floor() as usize).min(max_level);
    let l1 = (l0 + 1).min(max_level);
    let f = lod - l0 as f32;
    meta[7] = l0 as f32;
    meta[8] = l1 as f32;
    meta[9] = f;
    meta[10] = max_level as f32;
    let nlev = if rgb { fx.mips.rgb.as_ref().map(|v| v.len()).unwrap_or(0) } else { fx.mips.gray.len() };
    let nlev = nlev.min(GPU_TABLE_LEVELS);
    meta[11] = nlev as f32;
    let mut data: Vec<f32> = Vec::new();
    if rgb {
        let levels = fx.mips.rgb.as_ref().unwrap();
        for (li, level) in levels.iter().take(nlev).enumerate() {
            let base = 16 + li * 4;
            meta[base] = (GPU_DATA_START + data.len()) as f32;
            meta[base + 1] = level.w as f32;
            meta[base + 2] = level.h as f32;
            data.reserve(level.data.len() * 3);
            for c in &level.data {
                data.extend_from_slice(c);
            }
        }
    } else {
        for (li, level) in fx.mips.gray.iter().take(nlev).enumerate() {
            let base = 16 + li * 4;
            meta[base] = (GPU_DATA_START + data.len()) as f32;
            meta[base + 1] = level.w as f32;
            meta[base + 2] = level.h as f32;
            data.reserve(level.data.len() * 3);
            for &g in &level.data {
                data.extend_from_slice(&[g, g, g]);
            }
        }
    }
    meta.extend_from_slice(&data);
    let mut lut = Vec::with_capacity(3 * 256);
    for ch in &fx.lut.channels {
        lut.extend_from_slice(ch);
    }
    CanvasPaperGpuData { key: fx.gpu_key(), meta, lut }
}

impl CanvasPaperFx {
    /// Приготовить эффект для холста `w × h`; `None`, если текстуры нет или режим не «小p».
    pub fn new(paper: Option<&Paper>, w: u32, h: u32) -> Option<Self> {
        let paper = paper?;
        if !paper.enabled {
            return None;
        }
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

    /// Уровни mip и доля смешивания — одинаковы на всю плитку (выбор один раз, не на точку).
    #[inline]
    fn lod_plan(&self) -> (usize, usize, f32, bool) {
        let max_level = self.mips.gray.len().saturating_sub(1);
        let lod = self.lod.min(max_level as f32);
        let l0 = (lod.floor() as usize).min(max_level);
        let l1 = (l0 + 1).min(max_level);
        let f = lod - l0 as f32;
        let rgb = self.original && self.mips.rgb.is_some();
        (l0, l1, f, rgb)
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
    ///
    /// Арифметика выборки побитово та же, что у построчного `sample` + `sample_lod`:
    /// координата текселя считается по точке, а заворот индексов ведётся приращением
    /// (деление с остатком на каждую точку и канал убрано — оно съедало почти всё время).
    pub fn apply_f32_tile(&self, buf: &mut [[f32; 4]], x0: i32, y0: i32) {
        debug_assert!(buf.len() >= TILE_LEN);
        let (l0, l1, f, rgb) = self.lod_plan();
        let blend = !(l1 == l0 || f <= 0.0);
        let mut st = ScanState::new(self, l0, l1, rgb);
        for row in 0..TILE {
            let y = (y0 + row as i32) as f32 + 0.5;
            let base_i = row as usize * TILE as usize;
            st.start_row();
            for col in 0..TILE {
                let px = &mut buf[base_i + col as usize];
                let a = px[3];
                if a <= 0.0 {
                    continue;
                }
                let x = (x0 + col as i32) as f32 + 0.5;
                let mark = st.sample(self, x, y, blend, f);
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
    /// На x86-64 с AVX2 считает вектором по 8 точек (арифметика та же, порядок операций
    /// тот же — результат побитово совпадает со скалярным путём); иначе — скалярный путь.
    pub fn apply_rgba_tile(&self, rgba: &mut [u8], x0: i32, y0: i32) {
        debug_assert!(rgba.len() >= TILE_LEN * 4);
        #[cfg(target_arch = "x86_64")]
        {
            if std::is_x86_feature_detected!("avx2") {
                unsafe { self.apply_rgba_tile_avx2(rgba, x0, y0) };
                return;
            }
        }
        self.apply_rgba_tile_scalar(rgba, x0, y0);
    }

    fn apply_rgba_tile_scalar(&self, rgba: &mut [u8], x0: i32, y0: i32) {
        let (l0, l1, f, rgb) = self.lod_plan();
        let blend = !(l1 == l0 || f <= 0.0);
        let mut st = ScanState::new(self, l0, l1, rgb);
        for row in 0..TILE {
            let y = (y0 + row as i32) as f32 + 0.5;
            let row_i = row as usize * TILE as usize;
            st.start_row();
            for col in 0..TILE {
                let i = (row_i + col as usize) * 4;
                if rgba[i + 3] == 0 {
                    continue;
                }
                let x = (x0 + col as i32) as f32 + 0.5;
                let mark = st.sample(self, x, y, blend, f);
                let base = [rgba[i] as f32 / 255.0, rgba[i + 1] as f32 / 255.0, rgba[i + 2] as f32 / 255.0];
                let out = self.overlay_px(base, mark);
                rgba[i] = (out[0].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[i + 1] = (out[1].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                rgba[i + 2] = (out[2].clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    unsafe fn apply_rgba_tile_avx2(&self, rgba: &mut [u8], x0: i32, y0: i32) {
        use std::arch::x86_64::*;
        let (l0, l1, f, rgb) = self.lod_plan();
        let blend = !(l1 == l0 || f <= 0.0);
        let nlev = if blend { 2usize } else { 1usize };
        let lv = [l0, l1];
        let zero = _mm256_setzero_ps();
        let one = _mm256_set1_ps(1.0);
        let half = _mm256_set1_ps(0.5);
        let c255 = _mm256_set1_ps(255.0);
        let cos = _mm256_set1_ps(self.cos);
        let sin = _mm256_set1_ps(self.sin);
        let inv_scale = _mm256_set1_ps(self.inv_scale);
        let cx = _mm256_set1_ps(self.cx);
        let cy = _mm256_set1_ps(self.cy);
        let fv = _mm256_set1_ps(f);
        let ione = _mm256_set1_epi32(1);
        let izero = _mm256_setzero_si256();
        let i254 = _mm256_set1_epi32(254);
        // Веса/размеры уровней и указатели на данные.
        let mut lw = [0i32; 2];
        let mut lh = [0i32; 2];
        let mut gptr: [*const f32; 2] = [std::ptr::null(); 2];
        let mut rptr: [*const f32; 2] = [std::ptr::null(); 2];
        for l in 0..nlev {
            let li = lv[l];
            if rgb {
                let lvls = self.mips.rgb.as_ref().unwrap();
                lw[l] = lvls[li].w as i32;
                lh[l] = lvls[li].h as i32;
                rptr[l] = lvls[li].data.as_ptr() as *const f32;
            } else {
                lw[l] = self.mips.gray[li].w as i32;
                lh[l] = self.mips.gray[li].h as i32;
                gptr[l] = self.mips.gray[li].data.as_ptr() as *const f32;
            }
        }
        let lut_ptr = [
            self.lut.channels[0].as_ptr(),
            self.lut.channels[1].as_ptr(),
            self.lut.channels[2].as_ptr(),
        ];
        let lane = _mm256_setr_epi32(0, 1, 2, 3, 4, 5, 6, 7);
        let mut prev_x = [_mm256_setzero_si256(); 2];
        let mut prev_y = [_mm256_setzero_si256(); 2];
        let mut idx_x = [_mm256_setzero_si256(); 2];
        let mut idx_y = [_mm256_setzero_si256(); 2];
        let mut xtmp = [0i32; 8];
        let mut ytmp = [0i32; 8];
        for row in 0..TILE {
            let yr = _mm256_set1_ps((y0 + row as i32) as f32 + 0.5);
            let dy = _mm256_sub_ps(yr, cy);
            let row_off = row as usize * TILE as usize * 4;
            let mut first = true;
            for block in 0..(TILE as usize / 8) {
                let col = block * 8;
                let xv = _mm256_add_ps(_mm256_cvtepi32_ps(_mm256_add_epi32(_mm256_set1_epi32(x0 + col as i32), lane)), half);
                let dx = _mm256_sub_ps(xv, cx);
                let rx = _mm256_add_ps(_mm256_mul_ps(dx, cos), _mm256_mul_ps(dy, sin));
                let ry = _mm256_add_ps(_mm256_mul_ps(_mm256_sub_ps(_mm256_setzero_ps(), dx), sin), _mm256_mul_ps(dy, cos));
                let tx = _mm256_sub_ps(_mm256_mul_ps(_mm256_add_ps(rx, cx), inv_scale), half);
                let ty = _mm256_sub_ps(_mm256_mul_ps(_mm256_add_ps(ry, cy), inv_scale), half);
                let xf = _mm256_floor_ps(tx);
                let yf = _mm256_floor_ps(ty);
                let fxw = _mm256_sub_ps(tx, xf);
                let fyw = _mm256_sub_ps(ty, yf);
                let xfi = _mm256_cvttps_epi32(xf);
                let yfi = _mm256_cvttps_epi32(yf);
                for l in 0..nlev {
                    if first {
                        _mm256_storeu_si256(xtmp.as_mut_ptr() as *mut __m256i, xfi);
                        _mm256_storeu_si256(ytmp.as_mut_ptr() as *mut __m256i, yfi);
                        let w = lw[l];
                        let h = lh[l];
                        for k in 0..8 {
                            xtmp[k] = xtmp[k].rem_euclid(w);
                            ytmp[k] = ytmp[k].rem_euclid(h);
                        }
                        idx_x[l] = _mm256_loadu_si256(xtmp.as_ptr() as *const __m256i);
                        idx_y[l] = _mm256_loadu_si256(ytmp.as_ptr() as *const __m256i);
                    } else {
                        let w = _mm256_set1_epi32(lw[l]);
                        let h = _mm256_set1_epi32(lh[l]);
                        let mut ix = _mm256_add_epi32(idx_x[l], _mm256_sub_epi32(xfi, prev_x[l]));
                        let mut iy = _mm256_add_epi32(idx_y[l], _mm256_sub_epi32(yfi, prev_y[l]));
                        loop {
                            let lt = _mm256_cmpgt_epi32(izero, ix);
                            let ge = _mm256_or_si256(_mm256_cmpgt_epi32(ix, _mm256_sub_epi32(w, ione)), _mm256_cmpeq_epi32(ix, w));
                            if _mm256_testz_si256(_mm256_or_si256(lt, ge), _mm256_or_si256(lt, ge)) != 0 {
                                break;
                            }
                            ix = _mm256_add_epi32(ix, _mm256_and_si256(lt, w));
                            ix = _mm256_sub_epi32(ix, _mm256_and_si256(ge, w));
                        }
                        loop {
                            let lt = _mm256_cmpgt_epi32(izero, iy);
                            let ge = _mm256_or_si256(_mm256_cmpgt_epi32(iy, _mm256_sub_epi32(h, ione)), _mm256_cmpeq_epi32(iy, h));
                            if _mm256_testz_si256(_mm256_or_si256(lt, ge), _mm256_or_si256(lt, ge)) != 0 {
                                break;
                            }
                            iy = _mm256_add_epi32(iy, _mm256_and_si256(lt, h));
                            iy = _mm256_sub_epi32(iy, _mm256_and_si256(ge, h));
                        }
                        idx_x[l] = ix;
                        idx_y[l] = iy;
                    }
                    prev_x[l] = xfi;
                    prev_y[l] = yfi;
                }
                first = false;
                let mut mark = [zero; 3];
                if rgb {
                    let mut c0 = [zero; 3];
                    let mut c1 = [zero; 3];
                    for l in 0..nlev {
                        let w = lw[l];
                        let ix = idx_x[l];
                        let iy = idx_y[l];
                        let ix1 = _mm256_andnot_si256(_mm256_cmpeq_epi32(ix, _mm256_set1_epi32(w - 1)), _mm256_add_epi32(ix, ione));
                        let iy1 = _mm256_andnot_si256(_mm256_cmpeq_epi32(iy, _mm256_set1_epi32(lh[l] - 1)), _mm256_add_epi32(iy, ione));
                        let rowa = _mm256_mullo_epi32(iy, _mm256_set1_epi32(w));
                        let rowb = _mm256_mullo_epi32(iy1, _mm256_set1_epi32(w));
                        let a_off = _mm256_mullo_epi32(_mm256_add_epi32(rowa, ix), _mm256_set1_epi32(3));
                        let b_off = _mm256_mullo_epi32(_mm256_add_epi32(rowa, ix1), _mm256_set1_epi32(3));
                        let c_off = _mm256_mullo_epi32(_mm256_add_epi32(rowb, ix), _mm256_set1_epi32(3));
                        let d_off = _mm256_mullo_epi32(_mm256_add_epi32(rowb, ix1), _mm256_set1_epi32(3));
                        for k in 0..3 {
                            let base = rptr[l].add(k);
                            let a = _mm256_i32gather_ps::<4>(base, a_off);
                            let b = _mm256_i32gather_ps::<4>(base, b_off);
                            let c = _mm256_i32gather_ps::<4>(base, c_off);
                            let d = _mm256_i32gather_ps::<4>(base, d_off);
                            let top = _mm256_add_ps(a, _mm256_mul_ps(_mm256_sub_ps(b, a), fxw));
                            let bot = _mm256_add_ps(c, _mm256_mul_ps(_mm256_sub_ps(d, c), fxw));
                            let v = _mm256_add_ps(top, _mm256_mul_ps(_mm256_sub_ps(bot, top), fyw));
                            if l == 0 {
                                c0[k] = v;
                            } else {
                                c1[k] = v;
                            }
                        }
                    }
                    if blend {
                        for k in 0..3 {
                            mark[k] = _mm256_add_ps(c0[k], _mm256_mul_ps(_mm256_sub_ps(c1[k], c0[k]), fv));
                        }
                    } else {
                        mark = c0;
                    }
                } else {
                    let mut g0v = zero;
                    let mut g1v = zero;
                    for l in 0..nlev {
                        let w = lw[l];
                        let ix = idx_x[l];
                        let iy = idx_y[l];
                        let ix1 = _mm256_andnot_si256(_mm256_cmpeq_epi32(ix, _mm256_set1_epi32(w - 1)), _mm256_add_epi32(ix, ione));
                        let iy1 = _mm256_andnot_si256(_mm256_cmpeq_epi32(iy, _mm256_set1_epi32(lh[l] - 1)), _mm256_add_epi32(iy, ione));
                        let rowb = _mm256_mullo_epi32(iy1, _mm256_set1_epi32(w));
                        let row0 = _mm256_mullo_epi32(iy, _mm256_set1_epi32(w));
                        let a_off = _mm256_add_epi32(row0, ix);
                        let b_off = _mm256_add_epi32(row0, ix1);
                        let c_off = _mm256_add_epi32(rowb, ix);
                        let d_off = _mm256_add_epi32(rowb, ix1);
                        let base = gptr[l];
                        let a = _mm256_i32gather_ps::<4>(base, a_off);
                        let b = _mm256_i32gather_ps::<4>(base, b_off);
                        let c = _mm256_i32gather_ps::<4>(base, c_off);
                        let d = _mm256_i32gather_ps::<4>(base, d_off);
                        let top = _mm256_add_ps(a, _mm256_mul_ps(_mm256_sub_ps(b, a), fxw));
                        let bot = _mm256_add_ps(c, _mm256_mul_ps(_mm256_sub_ps(d, c), fxw));
                        let v = _mm256_add_ps(top, _mm256_mul_ps(_mm256_sub_ps(bot, top), fyw));
                        if l == 0 {
                            g0v = v;
                        } else {
                            g1v = v;
                        }
                    }
                    let g = if blend { _mm256_add_ps(g0v, _mm256_mul_ps(_mm256_sub_ps(g1v, g0v), fv)) } else { g0v };
                    mark = [g, g, g];
                }
                // Кривые силы + линейный затемнитель по точкам.
                let p0 = rgba.as_ptr().add(row_off + col * 4) as *const __m256i;
                let orig = _mm256_loadu_si256(p0);
                let ai = _mm256_srli_epi32::<24>(orig);
                let ri = _mm256_and_si256(orig, _mm256_set1_epi32(0xff));
                let gi = _mm256_and_si256(_mm256_srli_epi32::<8>(orig), _mm256_set1_epi32(0xff));
                let bi = _mm256_and_si256(_mm256_srli_epi32::<16>(orig), _mm256_set1_epi32(0xff));
                let mut new_word = orig;
                let nonzero = _mm256_cmpgt_epi32(ai, izero);
                if _mm256_testz_si256(nonzero, nonzero) == 0 {
                    let mut out_rgb = [izero; 3];
                    let bases = [ri, gi, bi];
                    for k in 0..3 {
                        let tx = _mm256_mul_ps(_mm256_min_ps(_mm256_max_ps(mark[k], zero), one), c255);
                        let tf = _mm256_floor_ps(tx);
                        let ii = _mm256_min_epi32(_mm256_cvttps_epi32(tf), i254);
                        let ff = _mm256_sub_ps(tx, _mm256_cvtepi32_ps(ii));
                        let lptr = lut_ptr[k];
                        let l0v = _mm256_i32gather_ps::<4>(lptr, ii);
                        let l1v = _mm256_i32gather_ps::<4>(lptr, _mm256_add_epi32(ii, ione));
                        let m = _mm256_add_ps(l0v, _mm256_mul_ps(_mm256_sub_ps(l1v, l0v), ff));
                        let base = _mm256_div_ps(_mm256_cvtepi32_ps(bases[k]), c255);
                        let burned = _mm256_max_ps(_mm256_sub_ps(_mm256_add_ps(base, m), one), zero);
                        let cl = _mm256_min_ps(_mm256_max_ps(burned, zero), one);
                        let u = _mm256_cvttps_epi32(_mm256_add_ps(_mm256_mul_ps(cl, c255), half));
                        out_rgb[k] = u;
                    }
                    let word = _mm256_or_si256(
                        _mm256_or_si256(out_rgb[0], _mm256_slli_epi32::<8>(out_rgb[1])),
                        _mm256_or_si256(_mm256_slli_epi32::<16>(out_rgb[2]), _mm256_slli_epi32::<24>(ai)),
                    );
                    new_word = _mm256_blendv_epi8(orig, word, nonzero);
                }
                _mm256_storeu_si256(rgba.as_mut_ptr().add(row_off + col * 4) as *mut __m256i, new_word);
            }
        }
    }
}

/// Заворот индекса текселя по модулю размера уровня без деления на каждую точку:
/// пол индекса меняется от точки к точке на единицы, поэтому храним прошлый пол и
/// прошлый завернутый индекс, а к `rem_euclid` прибегаем только на границе.
#[inline]
fn wrap_step(prev_floor: i32, prev_idx: i32, cur_floor: i32, size: i32) -> i32 {
    let mut idx = prev_idx + (cur_floor - prev_floor);
    if (idx as u32) < size as u32 {
        return idx;
    }
    idx = idx.rem_euclid(size);
    idx
}

/// Состояние построчной выборки: завернутые индексы для уровней mip.
struct ScanState {
    l0: usize,
    l1: usize,
    rgb: bool,
    // x0, y0 завернутые индексы для уровня l0 и (если нужно) l1
    x0: [i32; 2],
    y0: [i32; 2],
    px: [i32; 2],
    py: [i32; 2],
    first: bool,
}

impl ScanState {
    #[inline]
    fn new(_fx: &CanvasPaperFx, l0: usize, l1: usize, rgb: bool) -> Self {
        Self { l0, l1, rgb, x0: [0; 2], y0: [0; 2], px: [0; 2], py: [0; 2], first: true }
    }

    #[inline]
    fn start_row(&mut self) {
        self.first = true;
    }

    #[inline]
    fn sample(&mut self, fx: &CanvasPaperFx, x: f32, y: f32, blend: bool, f: f32) -> [f32; 3] {
        let dx = x - fx.cx;
        let dy = y - fx.cy;
        let rx = dx * fx.cos + dy * fx.sin;
        let ry = -dx * fx.sin + dy * fx.cos;
        let tx = (rx + fx.cx) * fx.inv_scale - 0.5;
        let ty = (ry + fx.cy) * fx.inv_scale - 0.5;
        let xf = tx.floor();
        let yf = ty.floor();
        let fxw = tx - xf;
        let fyw = ty - yf;
        let xfi = xf as i32;
        let yfi = yf as i32;
        if self.rgb {
            let levels = fx.mips.rgb.as_ref().unwrap();
            let mut c0 = [0.0f32; 3];
            let mut c1 = [0.0f32; 3];
            for l in 0..=if blend { 1usize } else { 0usize } {
                let li = if l == 0 { self.l0 } else { self.l1 };
                let level = &levels[li];
                let (w, h) = (level.w as i32, level.h as i32);
                let ix;
                let iy;
                if self.first {
                    ix = xfi.rem_euclid(w);
                    iy = yfi.rem_euclid(h);
                    self.px[l] = xfi;
                    self.py[l] = yfi;
                    self.x0[l] = ix;
                    self.y0[l] = iy;
                } else {
                    ix = wrap_step(self.px[l], self.x0[l], xfi, w);
                    iy = wrap_step(self.py[l], self.y0[l], yfi, h);
                    self.px[l] = xfi;
                    self.py[l] = yfi;
                    self.x0[l] = ix;
                    self.y0[l] = iy;
                }
                let x1 = if ix + 1 == w { 0 } else { ix + 1 };
                let y1 = if iy + 1 == h { 0 } else { iy + 1 };
                let d = &level.data;
                let a = d[iy as usize * w as usize + ix as usize];
                let b = d[iy as usize * w as usize + x1 as usize];
                let c = d[y1 as usize * w as usize + ix as usize];
                let e = d[y1 as usize * w as usize + x1 as usize];
                if l == 0 {
                    for k in 0..3 {
                        let top = a[k] + (b[k] - a[k]) * fxw;
                        let bot = c[k] + (e[k] - c[k]) * fxw;
                        c0[k] = top + (bot - top) * fyw;
                    }
                } else {
                    for k in 0..3 {
                        let top = a[k] + (b[k] - a[k]) * fxw;
                        let bot = c[k] + (e[k] - c[k]) * fxw;
                        c1[k] = top + (bot - top) * fyw;
                    }
                }
            }
            self.first = false;
            if blend {
                return [
                    c0[0] + (c1[0] - c0[0]) * f,
                    c0[1] + (c1[1] - c0[1]) * f,
                    c0[2] + (c1[2] - c0[2]) * f,
                ];
            }
            return c0;
        }
        let mut g0 = 0.0f32;
        let mut g1 = 0.0f32;
        for l in 0..=if blend { 1usize } else { 0usize } {
            let li = if l == 0 { self.l0 } else { self.l1 };
            let level = &fx.mips.gray[li];
            let (w, h) = (level.w as i32, level.h as i32);
            let ix;
            let iy;
            if self.first {
                ix = xfi.rem_euclid(w);
                iy = yfi.rem_euclid(h);
                self.px[l] = xfi;
                self.py[l] = yfi;
                self.x0[l] = ix;
                self.y0[l] = iy;
            } else {
                ix = wrap_step(self.px[l], self.x0[l], xfi, w);
                iy = wrap_step(self.py[l], self.y0[l], yfi, h);
                self.px[l] = xfi;
                self.py[l] = yfi;
                self.x0[l] = ix;
                self.y0[l] = iy;
            }
            let x1 = if ix + 1 == w { 0 } else { ix + 1 };
            let y1 = if iy + 1 == h { 0 } else { iy + 1 };
            let d = &level.data;
            let (a, b, c, e) = (
                d[iy as usize * w as usize + ix as usize],
                d[iy as usize * w as usize + x1 as usize],
                d[y1 as usize * w as usize + ix as usize],
                d[y1 as usize * w as usize + x1 as usize],
            );
            let top = a + (b - a) * fxw;
            let bot = c + (e - c) * fxw;
            let g = top + (bot - top) * fyw;
            if l == 0 {
                g0 = g;
            } else {
                g1 = g;
            }
        }
        self.first = false;
        let g = if blend { g0 + (g1 - g0) * f } else { g0 };
        [g, g, g]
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

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn canvas_paper_avx2_matches_scalar_exactly() {
        if !std::is_x86_feature_detected!("avx2") {
            return;
        }
        let (w, h) = (37usize, 29usize);
        let mut gray = Vec::with_capacity(w * h);
        let mut rgb = Vec::with_capacity(w * h);
        let mut s: u32 = 0x1234_5678;
        let mut next = || {
            s = s.wrapping_mul(1664525).wrapping_add(1013904223);
            (s >> 24) as u8
        };
        for _ in 0..w * h {
            gray.push(next());
            rgb.push([next(), next(), next()]);
        }
        let t = Arc::new(PaperTexture { width: w, height: h, gray, rgb: Some(rgb) });
        for &(mode, scale, rot) in &[
            (TexColorMode::Original, 85u16, 0.0f32),
            (TexColorMode::Original, 85, 0.37),
            (TexColorMode::Original, 50, 0.21),
            (TexColorMode::Original, 143, -0.15),
            (TexColorMode::Mono, 85, 0.33),
            (TexColorMode::Mono, 50, 0.0),
            (TexColorMode::Mono, 33, -0.4),
        ] {
            let mut p = paper(t.clone());
            p.tex_color = mode;
            p.scale = scale;
            p.rotation = rot;
            let fx = CanvasPaperFx::new(Some(&p), 300, 220).unwrap();
            let mut base = vec![0u8; TILE_LEN * 4];
            for i in 0..TILE_LEN {
                let a = if i % 7 == 0 { 0 } else if i % 5 == 0 { 128 } else { 255 };
                base[i * 4] = next();
                base[i * 4 + 1] = next();
                base[i * 4 + 2] = next();
                base[i * 4 + 3] = a;
            }
            let mut a = base.clone();
            let mut b = base;
            fx.apply_rgba_tile_scalar(&mut a, 128, 64);
            unsafe { fx.apply_rgba_tile_avx2(&mut b, 128, 64) };
            assert_eq!(a, b, "mode={mode:?} scale={scale} rot={rot}");
        }
    }
}