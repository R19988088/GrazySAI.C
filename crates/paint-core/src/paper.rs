//! Бумага слоя (`ptex` в `.sai2`): серая текстура, по которой краска слоя где-то густеет и
//! темнеет, а где-то светлеет. Как в SAI 2: текстура повторяется по холсту с масштабом
//! 10–500 %, светлее середины — краска светлеет, темнее — густеет; сила 0–100 % задаёт, насколько
//! далеко пиксель уходит к этим двум крайним значениям (не больше чем на половину пути).
//!
//! Сами текстуры — картинки из папки `papertex` программы SAI (BMP, PNG, JPEG, TGA, TIFF,
//! WebP, QOI); в проект они не входят. Где искать: `GRAZYSAI_PAPERTEX` (папка), иначе
//! `papertex` рядом с программой.

use crate::curves::{CurvePoint, Curves};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

/// Режим цвета текстуры холста: серый (как у SAI) или исходные цвета файла (C3 / «小p»).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TexColorMode {
    #[default]
    Mono,
    Original,
}

/// Режим цвета бумаги: прежний SAI (по альфе, `apply`) или «小p» (линейный затемнитель +
/// кривая силы, как в C3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaperColorMode {
    #[default]
    Sai,
    XiaoP,
}

/// Бумага слоя: имя текстуры и параметры, как в файле.
#[derive(Clone, Debug)]
pub struct Paper {
    pub name: String,
    /// Общий выключатель «Холст» в настройках холста: при false текстура не применяется.
    pub enabled: bool,
    /// Сила, 0–100 % (режим SAI).
    pub strength: u16,
    /// Масштаб, 10–500 %.
    pub scale: u16,
    /// Третий параметр файла (0 или 1); на вывод не влияет, хранится для записи.
    pub flag: u16,
    /// Текстура, если файл найден.
    pub texture: Option<Arc<PaperTexture>>,
    /// Поворот текстуры вокруг центра холста, градусы −180…180.
    pub rotation: f32,
    /// Серый или исходные цвета текстуры.
    pub tex_color: TexColorMode,
    /// Алгоритм цвета: SAI (по альфе) или «小p» (линейный затемнитель по кривой).
    pub color_mode: PaperColorMode,
    /// Кривая силы для режима «小p»: вход — значение текстуры, выход — доля затемнения.
    /// Как у слоя коррекции «Кривые»: общая (RGB) и отдельные кривые R, G, B.
    pub curve: Curves,
}

/// Число узлов кривой силы: ровно 4 (два конца и два промежуточных), как в макете.
pub const CURVE_POINTS: usize = 4;

/// Тождественная кривая силы: диагональ с двумя промежуточными узлами (шаг 1/3).
pub fn default_curve_points() -> Vec<CurvePoint> {
    vec![
        CurvePoint::new(0.0, 0.0),
        CurvePoint::new(1.0 / 3.0, 1.0 / 3.0),
        CurvePoint::new(2.0 / 3.0, 2.0 / 3.0),
        CurvePoint::new(1.0, 1.0),
    ]
}

/// Тождественные кривые силы во всех четырёх каналах (RGB + R, G, B).
pub fn default_curve() -> Curves {
    Curves {
        master: default_curve_points(),
        per_channel: [default_curve_points(), default_curve_points(), default_curve_points()],
    }
}

/// Кривая силы лежит на диагонали (тождественна): концы в (0,0) и (1,1), все узлы y≈x.
pub fn is_identity_curve(points: &[CurvePoint]) -> bool {
    let pts = crate::curves::sanitize(points);
    let Some(first) = pts.first() else { return true };
    let Some(last) = pts.last() else { return true };
    if first.input > 1e-4 || (first.output - first.input).abs() > 1e-4 {
        return false;
    }
    if (last.input - 1.0).abs() > 1e-4 || (last.output - last.input).abs() > 1e-4 {
        return false;
    }
    pts.iter().all(|p| (p.output - p.input).abs() <= 1e-4)
}

/// Все четыре кривые тождественны.
pub fn is_identity_curves(c: &Curves) -> bool {
    is_identity_curve(&c.master) && c.per_channel.iter().all(|p| is_identity_curve(p))
}

/// Привести узлы кривой силы к редактору: 0…1, по возрастанию входа, ровно 4 узла.
/// У готовой кривой из 4 узлов сохраняются их позиции (концы по краям шкалы);
/// старые кривые с другим числом узлов пересчитываются в 4 равномерные точки.
pub fn sanitize_curve(points: &[CurvePoint]) -> Vec<CurvePoint> {
    let mut pts = crate::curves::sanitize(points);
    if pts.len() == CURVE_POINTS {
        let last = pts.len() - 1;
        let gap = 1.0 / 255.0;
        pts[0].input = 0.0;
        pts[last].input = 1.0;
        pts[1].input = pts[1].input.clamp(gap, 1.0 - 3.0 * gap);
        pts[2].input = pts[2].input.clamp(pts[1].input + gap, 1.0 - gap);
        return pts;
    }
    // Как у слоя «Кривые»: натуральный сплайн по старым узлам, снятый в 4 точках шкалы.
    let mut out = [0.0f32; CURVE_POINTS];
    crate::curves::curve_samples(&pts, &mut out);
    out.iter()
        .enumerate()
        .map(|(i, &y)| CurvePoint::new(i as f32 / (CURVE_POINTS - 1) as f32, y))
        .collect()
}

/// То же для набора кривых: общая и три канальные.
pub fn sanitize_curves(c: &Curves) -> Curves {
    Curves {
        master: sanitize_curve(&c.master),
        per_channel: [
            sanitize_curve(&c.per_channel[0]),
            sanitize_curve(&c.per_channel[1]),
            sanitize_curve(&c.per_channel[2]),
        ],
    }
}

fn push_curve_text(key: &str, points: &[CurvePoint], out: &mut String) {
    let pts: Vec<String> = sanitize_curve(points).iter().map(|p| format!("{:.5}:{:.5}", p.input, p.output)).collect();
    out.push_str(key);
    out.push('=');
    out.push_str(&pts.join(";"));
    out.push('\n');
}

fn parse_curve_text(value: &str) -> Option<Vec<CurvePoint>> {
    let mut pts = Vec::new();
    for pair in value.trim().split(';') {
        let Some((x, y)) = pair.split_once(':') else { continue };
        let (Ok(x), Ok(y)) = (x.trim().parse::<f32>(), y.trim().parse::<f32>()) else { continue };
        if x.is_finite() && y.is_finite() {
            pts.push(CurvePoint::new(x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)));
        }
    }
    if pts.len() >= 2 {
        Some(sanitize_curve(&pts))
    } else {
        None
    }
}

impl Paper {
    pub fn new(name: &str, strength: u16, scale: u16, flag: u16) -> Self {
        Self {
            name: name.to_string(),
            enabled: true,
            strength: strength.min(100),
            scale: scale.clamp(10, 500),
            flag: u16::from(flag != 0),
            texture: texture(name),
            rotation: 0.0,
            tex_color: TexColorMode::Mono,
            color_mode: PaperColorMode::Sai,
            curve: default_curve(),
        }
    }

    /// Дополнительные параметры бумаги, которых нет в `ptex` SAI (свой блок `gspa`).
    /// Пусто, если всё по умолчанию.
    pub fn extras_text(&self) -> String {
        let mut s = String::new();
        if self.rotation.abs() > 0.0005 {
            s.push_str(&format!("rot={:.3}\n", self.rotation.clamp(-180.0, 180.0)));
        }
        if self.tex_color == TexColorMode::Original {
            s.push_str("tex=1\n");
        }
        if self.color_mode == PaperColorMode::XiaoP {
            s.push_str("mode=1\n");
        }
        if !is_identity_curve(&self.curve.master) {
            push_curve_text("curve", &self.curve.master, &mut s);
        }
        for (key, pts) in [("curve_r", &self.curve.per_channel[0]), ("curve_g", &self.curve.per_channel[1]), ("curve_b", &self.curve.per_channel[2])] {
            if !is_identity_curve(pts) {
                push_curve_text(key, pts, &mut s);
            }
        }
        s
    }

    /// Полный текст холстовой текстуры «小p» для своего блока `.sai2` (`gscp`): имя текстуры,
    /// масштаб, сила/флаг (для совместимости с `ptex`) и `extras_text` (поворот, режим
    /// текстуры, кривые). Глобальная текстура холста всегда работает в режиме «小p».
    pub fn canvas_block_text(&self) -> String {
        let mut s = format!(
            "name={}\nstrength={}\nscale={}\nflag={}\n",
            self.name, self.strength, self.scale, self.flag
        );
        s.push_str(&self.extras_text());
        if self.color_mode != PaperColorMode::XiaoP {
            s.push_str("mode=1\n");
        }
        // Текстура внутри блока: так холстовая текстура из C3 (встроенная в `.sssp`) не теряется
        // при сохранении в `.sai2`, даже если её файла нет в папке `papertex`.
        // Берём исходные закодированные байты (PNG/JPEG из файла или из C3), а не заново
        // кодируем полноразмерную RGBA-картинку: сохранение не должно строить её в памяти.
        if let Some(tex) = &self.texture {
            let encoded = source_bytes(tex).or_else(|| {
                let rgba = tex.to_rgba();
                crate::io::encode_png(tex.width as u32, tex.height as u32, &rgba).ok()
            });
            if let Some(bytes) = encoded {
                // Ключ оставлен `tex_png` для совместимости со старыми `.sai2`; внутри —
                // исходные байты картинки (PNG/JPEG/…), которые разбирает `decode_image`.
                s.push_str("tex_png=");
                s.push_str(&B64.encode(&bytes));
                s.push('\n');
            }
        }
        s
    }

    /// Прочитать блок `gscp` (см. [`Self::canvas_block_text`]).
    pub fn from_canvas_block(text: &str) -> Option<Paper> {
        let mut name = String::new();
        let mut strength = 15u16;
        let mut scale = 100u16;
        let mut flag = 0u16;
        let mut tex_img: Option<String> = None;
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            match key.trim() {
                "name" => name = value.trim_end_matches(['\r', '\n']).to_string(),
                "strength" => strength = value.trim().parse::<u16>().unwrap_or(15).min(100),
                "scale" => scale = value.trim().parse::<u16>().unwrap_or(100).clamp(10, 500),
                "flag" => flag = u16::from(value.trim().parse::<u16>().unwrap_or(0) != 0),
                "tex_png" | "tex_img" => tex_img = Some(value.trim().to_string()),
                _ => {}
            }
        }
        if name.is_empty() {
            return None;
        }
        let mut p = Paper::new(&name, strength, scale, flag);
        p.apply_extras_text(text);
        if let Some(b64) = tex_img {
            if let Ok(img) = B64.decode(b64.as_bytes()) {
                if let Ok((w, h, rgba)) = crate::io::decode_image(&img) {
                    if let Some(tex) = PaperTexture::from_rgba(w as usize, h as usize, &rgba) {
                        let tex = Arc::new(tex);
                        remember_source_bytes(&tex, img);
                        p.texture = Some(tex);
                    }
                }
            }
        }
        p.color_mode = PaperColorMode::XiaoP;
        Some(p)
    }

    /// Прочитать блок `gspa` (см. [`Self::extras_text`]); испорченные строки пропускаются.
    pub fn apply_extras_text(&mut self, text: &str) {
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            match key.trim() {
                "rot" => {
                    if let Ok(v) = value.trim().parse::<f32>() {
                        self.rotation = if v.is_finite() { v.clamp(-180.0, 180.0) } else { 0.0 };
                    }
                }
                "tex" => self.tex_color = if value.trim() == "1" { TexColorMode::Original } else { TexColorMode::Mono },
                "mode" => self.color_mode = if value.trim() == "1" { PaperColorMode::XiaoP } else { PaperColorMode::Sai },
                "curve" => {
                    if let Some(pts) = parse_curve_text(value) {
                        self.curve.master = pts;
                    }
                }
                "curve_r" => {
                    if let Some(pts) = parse_curve_text(value) {
                        self.curve.per_channel[0] = pts;
                    }
                }
                "curve_g" => {
                    if let Some(pts) = parse_curve_text(value) {
                        self.curve.per_channel[1] = pts;
                    }
                }
                "curve_b" => {
                    if let Some(pts) = parse_curve_text(value) {
                        self.curve.per_channel[2] = pts;
                    }
                }
                _ => {}
            }
        }
    }
}

/// Серая текстура (8 бит на точку); у цветных BMP — ещё и исходные цвета точек.
#[derive(Clone)]
pub struct PaperTexture {
    pub width: usize,
    pub height: usize,
    pub gray: Vec<u8>,
    /// Исходный цвет каждой точки (RGB) для режима «原色»; `None` — текстура серая.
    pub rgb: Option<Vec<[u8; 3]>>,
}

impl std::fmt::Debug for PaperTexture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PaperTexture({}×{})", self.width, self.height)
    }
}

fn le16(b: &[u8], o: usize) -> Option<u32> {
    Some(u16::from_le_bytes(b.get(o..o + 2)?.try_into().ok()?) as u32)
}

fn le32(b: &[u8], o: usize) -> Option<i32> {
    Some(i32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}

impl PaperTexture {
    /// BMP без сжатия: 8 бит (берётся номер цвета), 24 или 32 бита (переводится в серый).
    pub fn from_bmp(b: &[u8]) -> Option<Self> {
        if b.get(0..2)? != b"BM" || le32(b, 30)? != 0 && le32(b, 30)? != 3 {
            return None;
        }
        let off = le32(b, 10)? as usize;
        let width = le32(b, 18)?;
        let h = le32(b, 22)?;
        let bits = le16(b, 28)?;
        let height = h.unsigned_abs() as usize;
        if width <= 0 || height == 0 || width > 8192 || height > 8192 {
            return None;
        }
        let width = width as usize;
        let row = (width * bits as usize).div_ceil(32) * 4;
        // У 8-битных текстур SAI номер цвета — это значение, палитра не смотрится (серый
        // остаётся прежним). Но если палитра цветная, исходные цвета точек сохраняем для
        // режима «原色».
        let mut palette: Option<Vec<[u8; 3]>> = None;
        if bits == 8 {
            let hdr = le32(b, 14)? as usize;
            let pal_off = 14 + hdr;
            let used = le32(b, 46)? as usize;
            let count = if used == 0 || used > 256 { 256 } else { used };
            if pal_off + count * 4 <= b.len() {
                let mut colored = false;
                let mut pal = Vec::with_capacity(256);
                for i in 0..256 {
                    let e = pal_off + i * 4;
                    let [bl, g, r] = if e + 3 <= b.len() { [b[e], b[e + 1], b[e + 2]] } else { [0, 0, 0] };
                    if r.abs_diff(g) > 4 || g.abs_diff(bl) > 4 {
                        colored = true;
                    }
                    pal.push([r, g, bl]);
                }
                if colored {
                    palette = Some(pal);
                }
            }
        }
        let color_bmp = matches!(bits, 24 | 32) || palette.is_some();
        let mut gray = vec![0u8; width * height];
        let mut rgb = color_bmp.then(|| vec![[0u8; 3]; width * height]);
        let lum = |r: u8, g: u8, bl: u8| ((r as u32 * 77 + g as u32 * 150 + bl as u32 * 29 + 128) >> 8) as u8;
        for y in 0..height {
            // строки снизу вверх, если высота положительная
            let src = if h > 0 { height - 1 - y } else { y };
            let line = b.get(off + src * row..off + src * row + row)?;
            for x in 0..width {
                let i = y * width + x;
                match bits {
                    // как в SAI: номер цвета и есть значение, палитра не смотрится
                    8 => {
                        let v = line[x];
                        gray[i] = v;
                        if let (Some(rgb), Some(pal)) = (rgb.as_mut(), palette.as_ref()) {
                            rgb[i] = pal[v as usize];
                        }
                    }
                    24 => {
                        let (r, g, bl) = (line[x * 3 + 2], line[x * 3 + 1], line[x * 3]);
                        gray[i] = lum(r, g, bl);
                        if let Some(rgb) = rgb.as_mut() {
                            rgb[i] = [r, g, bl];
                        }
                    }
                    32 => {
                        let (r, g, bl) = (line[x * 4 + 2], line[x * 4 + 1], line[x * 4]);
                        gray[i] = lum(r, g, bl);
                        if let Some(rgb) = rgb.as_mut() {
                            rgb[i] = [r, g, bl];
                        }
                    }
                    _ => return None,
                }
            }
        }
        Some(Self { width, height, gray, rgb })
    }

    /// Текстура из произвольной картинки RGBA (PNG, JPEG, TGA, TIFF, WebP, QOI): яркость
    /// считается той же формулой 77/150/29, что и у цветных BMP; если в картинке есть цвет,
    /// сохраняются исходные цвета для режима «原色». Полупрозрачные точки подмешиваются к
    /// белому — прозрачный фон означает белую бумагу и ничего не затемняет.
    pub fn from_rgba(width: usize, height: usize, rgba: &[u8]) -> Option<Self> {
        if width == 0 || height == 0 || width > 8192 || height > 8192 || rgba.len() < width * height * 4 {
            return None;
        }
        let n = width * height;
        let mut gray = vec![0u8; n];
        let mut rgb: Vec<[u8; 3]> = vec![[0u8; 3]; n];
        let mut colored = false;
        let lum = |r: u32, g: u32, bl: u32| ((r * 77 + g * 150 + bl * 29 + 128) >> 8) as u8;
        for i in 0..n {
            let p = &rgba[i * 4..i * 4 + 4];
            let a = p[3] as u32;
            let over_white = |c: u8| -> u8 {
                if a == 255 {
                    c
                } else {
                    ((c as u32 * a + 255 * (255 - a) + 127) / 255) as u8
                }
            };
            let (r, g, b) = (over_white(p[0]), over_white(p[1]), over_white(p[2]));
            if r.abs_diff(g) > 4 || g.abs_diff(b) > 4 {
                colored = true;
            }
            gray[i] = lum(r as u32, g as u32, b as u32);
            rgb[i] = [r, g, b];
        }
        Some(Self { width, height, gray, rgb: colored.then_some(rgb) })
    }

    /// RGBA8 (непрозрачный) для сохранения текстуры в контейнеры (в т.ч. C3 `v1Texture`).
    pub fn to_rgba(&self) -> Vec<u8> {
        let n = self.width * self.height;
        let mut out = Vec::with_capacity(n * 4);
        for i in 0..n {
            let [r, g, b] = match &self.rgb {
                Some(rgb) if rgb.len() >= n => rgb[i],
                _ => {
                    let v = self.gray.get(i).copied().unwrap_or(0);
                    [v, v, v]
                }
            };
            out.extend_from_slice(&[r, g, b, 255]);
        }
        out
    }

    /// BMP 8 бит с серой палитрой — так, как его читает [`Self::from_bmp`] (номер цвета — значение).
    pub fn to_bmp(&self) -> Vec<u8> {
        let row = self.width.div_ceil(4) * 4;
        let off = 14 + 40 + 256 * 4;
        let size = off + row * self.height;
        let mut b = Vec::with_capacity(size);
        b.extend_from_slice(b"BM");
        for v in [size as u32, 0, off as u32, 40, self.width as u32, self.height as u32] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&8u16.to_le_bytes());
        for v in [0u32, (row * self.height) as u32, 2835, 2835, 256, 256] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        for i in 0..=255u8 {
            b.extend_from_slice(&[i, i, i, 0]);
        }
        // строки снизу вверх
        for y in (0..self.height).rev() {
            b.extend_from_slice(&self.gray[y * self.width..(y + 1) * self.width]);
            b.resize(b.len() + row - self.width, 0);
        }
        b
    }

    /// Двулинейно, веса по 14 бит с отбрасыванием дробной части; координаты в 1/65536 точки.
    /// Координаты неотрицательны (так их дают `sample` и `sample_rot`), поэтому `rem_euclid` — `%`.
    fn bilinear(&self, u: i64, v: i64) -> u32 {
        let (w, h) = (self.width, self.height);
        if w == 0 || h == 0 || self.gray.len() < w * h {
            return 0;
        }
        let (fx, fy) = ((u & 0xffff) as u32 >> 2, (v & 0xffff) as u32 >> 2);
        let (x, y) = ((u >> 16) as u64, (v >> 16) as u64);
        let x0 = (x % w as u64) as usize;
        let y0 = (y % h as u64) as usize;
        let x1 = if x0 + 1 == w { 0 } else { x0 + 1 };
        let y1 = if y0 + 1 == h { 0 } else { y0 + 1 };
        let g = &self.gray;
        let (r0, r1) = (&g[y0 * w..y0 * w + w], &g[y1 * w..y1 * w + w]);
        let top = (r0[x0] as u32 * (0x4000 - fx) + r0[x1] as u32 * fx) >> 14;
        let bot = (r1[x0] as u32 * (0x4000 - fx) + r1[x1] as u32 * fx) >> 14;
        (top * (0x4000 - fy) + bot * fy) >> 14
    }
}

/// Значения текстуры (0–255) для области холста `x0..x0+w`, `y0..y0+h` при масштабе `scale` %.
/// Текстура привязана к началу холста; шаг считается от начала каждого блока 32 точки, как в SAI.
/// Арифметика целая и повторяет прежний построчный `area`/`bilinear` бит в бит (деления на
/// точку убраны: строка текстуры и её веса считаются раз на строку вывода, индексы текселей
/// заворачиваются приращением).
pub fn sample(tex: &PaperTexture, scale: u16, x0: i32, y0: i32, w: usize, h: usize) -> Vec<u8> {
    let s = scale.clamp(10, 500) as f64 / 100.0;
    let axis = |size: usize| {
        let scaled = ((size as f64 * s) as i64).max(1);
        let ratio = size as f64 / scaled as f64;
        (scaled, ratio, ratio.max(1.0))
    };
    let (sw, rx, bx) = axis(tex.width);
    let (sh, ry, by) = axis(tex.height);
    let up = (tex.width as i64) < sw;
    let up_y = (tex.height as i64) < sh;
    // начало блока в 1/256 точки текстуры и шаг на точку
    let start = |p: i32, ratio: f64, boxw: f64, size: usize| {
        let block = p.div_euclid(32) * 32;
        let u = (((block as f64 + 0.5) * ratio - boxw * 0.5) * 256.0) as i64;
        (block, u.rem_euclid(size as i64 * 256))
    };
    let mut out = vec![0u8; w * h];
    let (tw, th) = (tex.width, tex.height);
    let gray = &tex.gray;
    if tw == 0 || th == 0 || gray.len() < tw * th {
        return out;
    }
    let step_u = (rx * 256.0) as i64;
    let step_up = (rx * 65536.0) as i64;
    let step_v = (ry * 256.0) as i64;
    let step_vup = (ry * 65536.0) as i64;
    if up || up_y {
        // при увеличении: двулинейно, шаг в 1/65536; строка `v` постоянна на всю строку вывода
        for row in 0..h {
            let y = y0 + row as i32;
            let (by0, v0) = start(y, ry, by, tex.height);
            let sv = v0 * 256 + (y - by0) as i64 * step_vup;
            let fy = ((sv & 0xffff) as u32) >> 2;
            let y_i = ((sv >> 16) as u64 % th as u64) as usize;
            let y1 = if y_i + 1 == th { 0 } else { y_i + 1 };
            let (r0, r1) = (y_i * tw, y1 * tw);
            let mut col = 0usize;
            while col < w {
                let x = x0 + col as i32;
                let (bx0, u0) = start(x, rx, bx, tex.width);
                let n = ((bx0 + 32 - x) as usize).min(w - col);
                let mut su = u0 * 256 + (x - bx0) as i64 * step_up;
                let mut xcur = su >> 16;
                let mut xi = (xcur as u64 % tw as u64) as usize;
                for k in 0..n {
                    let fx = ((su & 0xffff) as u32) >> 2;
                    let x1 = if xi + 1 == tw { 0 } else { xi + 1 };
                    let top = (gray[r0 + xi] as u32 * (0x4000 - fx) + gray[r0 + x1] as u32 * fx) >> 14;
                    let bot = (gray[r1 + xi] as u32 * (0x4000 - fx) + gray[r1 + x1] as u32 * fx) >> 14;
                    out[row * w + col + k] = ((top * (0x4000 - fy) + bot * fy) >> 14) as u8;
                    su += step_up;
                    let nx = su >> 16;
                    if nx != xcur {
                        xi += (nx - xcur) as usize;
                        xcur = nx;
                        if xi >= tw {
                            xi %= tw;
                        }
                    }
                }
                col += n;
            }
        }
        return out;
    }
    // уменьшение/100 %: среднее по площади прямоугольника; веса строк — раз на строку вывода
    let bw = (bx * 256.0) as i64;
    let bh = (by * 256.0) as i64;
    let one_to_one = bw == 256 && bh == 256;
    let mut rows: Vec<(usize, u64)> = Vec::new();
    for row in 0..h {
        let y = y0 + row as i32;
        let (by0, v0) = start(y, ry, by, tex.height);
        let v = v0 + (y - by0) as i64 * step_v;
        let v1 = v + bh;
        rows.clear();
        let mut j = v >> 8;
        let j_end = (v1 + 255) >> 8;
        let mut yj = (j as u64 % th as u64) as usize;
        let mut sum_wy = 0u64;
        while j < j_end {
            let wy = (v1.min((j + 1) << 8) - v.max(j << 8)).max(0) as u64;
            if wy != 0 {
                rows.push((yj * tw, wy));
                sum_wy += wy;
            }
            j += 1;
            yj += 1;
            if yj == th {
                yj = 0;
            }
        }
        // 100 % и ровное попадание в тексель: один столбец и одна строка с весом 256 —
        // среднее равно самому значению текселя.
        let single = one_to_one && rows.len() == 1 && rows[0].1 == 256;
        let mut col = 0usize;
        while col < w {
            let x = x0 + col as i32;
            let (bx0, u0) = start(x, rx, bx, tex.width);
            let n = ((bx0 + 32 - x) as usize).min(w - col);
            let mut u = u0 + (x - bx0) as i64 * step_u;
            let mut i = u >> 8;
            let mut xi = (i as u64 % tw as u64) as usize;
            for k in 0..n {
                if single && (u & 255) == 0 {
                    out[row * w + col + k] = gray[rows[0].0 + xi];
                } else {
                    let u1 = u + bw;
                    let mut i2 = i;
                    let i_end = (u1 + 255) >> 8;
                    let mut xi2 = xi;
                    let (mut sum, mut total) = (0u64, 0u64);
                    while i2 < i_end {
                        let wx = (u1.min((i2 + 1) << 8) - u.max(i2 << 8)).max(0) as u64;
                        if wx != 0 {
                            for &(roff, wy) in rows.iter() {
                                sum += gray[roff + xi2] as u64 * wx * wy;
                            }
                            total += wx * sum_wy;
                        }
                        i2 += 1;
                        xi2 += 1;
                        if xi2 == tw {
                            xi2 = 0;
                        }
                    }
                    out[row * w + col + k] = sum.checked_div(total).unwrap_or(0) as u8;
                }
                if k + 1 < n {
                    u += step_u;
                    let ni = u >> 8;
                    if ni != i {
                        xi += (ni - i) as usize;
                        i = ni;
                        if xi >= tw {
                            xi %= tw;
                        }
                    }
                }
            }
            col += n;
        }
    }
    out
}

/// Значения текстуры с поворотом на `angle` градусов вокруг начала холста (SAI: «Поворот»).
/// Координаты точки поворачиваются обратно, поэтому рисунок текстуры вращается вместе с холстом.
pub fn sample_rot(tex: &PaperTexture, scale: u16, angle: f32, x0: i32, y0: i32, w: usize, h: usize) -> Vec<u8> {
    let s = scale.clamp(10, 500) as f64 / 100.0;
    let (sin, cos) = (angle as f64).to_radians().sin_cos();
    let mut out = vec![0u8; w * h];
    for row in 0..h {
        let y = (y0 + row as i32) as f64;
        for col in 0..w {
            let x = (x0 + col as i32) as f64;
            // SAI 2: положительный угол поворачивает текстуру против часовой стрелки.
            let rx = x * cos - y * sin;
            let ry = x * sin + y * cos;
            let u = ((rx * s).rem_euclid(tex.width as f64) * 65536.0) as i64;
            let v = ((ry * s).rem_euclid(tex.height as f64) * 65536.0) as i64;
            out[row * w + col] = tex.bilinear(u, v) as u8;
        }
    }
    out
}

/// То же, что [`sample`], но с поворотом на `rotation` градусов вокруг точки `center` (центр
/// холста), как в C3: положительный угол поворачивает рисунок текстуры по часовой стрелке.
/// Масштаб — как у `sample` (100 % — точка в точку). Нужен прежнему алгоритму SAI, когда
/// поворот не нулевой; при нуле зовётся `sample` бит в бит.
pub fn sample_rot_center(tex: &PaperTexture, scale: u16, rotation: f32, center: (f32, f32), x0: i32, y0: i32, w: usize, h: usize) -> Vec<u8> {
    let s = scale.clamp(10, 500) as f32 / 100.0;
    let (sin, cos) = rotation.to_radians().sin_cos();
    let mut out = vec![0u8; w * h];
    if tex.width == 0 || tex.height == 0 || tex.gray.len() < tex.width * tex.height {
        return out;
    }
    for row in 0..h {
        let y = (y0 + row as i32) as f32;
        for col in 0..w {
            let x = (x0 + col as i32) as f32;
            let dx = x - center.0;
            let dy = y - center.1;
            let fx = (dx * cos + dy * sin + center.0) / s;
            let fy = (-dx * sin + dy * cos + center.1) / s;
            out[row * w + col] = bilinear_gray_f(tex, fx, fy).round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}

/// Двулинейное значение серой текстуры (0…255, дробное), тексели заворачиваются.
fn bilinear_gray_f(tex: &PaperTexture, fx: f32, fy: f32) -> f32 {
    let (w, h) = (tex.width, tex.height);
    let xf = fx.floor();
    let yf = fy.floor();
    let tx = fx - xf;
    let ty = fy - yf;
    let x0 = (xf as i64).rem_euclid(w as i64) as usize;
    let y0 = (yf as i64).rem_euclid(h as i64) as usize;
    let x1 = if x0 + 1 == w { 0 } else { x0 + 1 };
    let y1 = if y0 + 1 == h { 0 } else { y0 + 1 };
    let g = &tex.gray;
    let top = g[y0 * w + x0] as f32 * (1.0 - tx) + g[y0 * w + x1] as f32 * tx;
    let bot = g[y1 * w + x0] as f32 * (1.0 - tx) + g[y1 * w + x1] as f32 * tx;
    top * (1.0 - ty) + bot * ty
}

/// Двулинейный цвет текстуры в долях 1 (0…1): серое значение или исходный цвет точки.
fn bilinear_color_f(tex: &PaperTexture, fx: f32, fy: f32, original: bool) -> [f32; 3] {
    let (w, h) = (tex.width, tex.height);
    let xf = fx.floor();
    let yf = fy.floor();
    let tx = fx - xf;
    let ty = fy - yf;
    let x0 = (xf as i64).rem_euclid(w as i64) as usize;
    let y0 = (yf as i64).rem_euclid(h as i64) as usize;
    let x1 = if x0 + 1 == w { 0 } else { x0 + 1 };
    let y1 = if y0 + 1 == h { 0 } else { y0 + 1 };
    let get = |x: usize, y: usize| -> [f32; 3] {
        let i = y * w + x;
        if original {
            if let Some(rgb) = &tex.rgb {
                if let Some(c) = rgb.get(i) {
                    return [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0];
                }
            }
        }
        let v = tex.gray[i] as f32 / 255.0;
        [v, v, v]
    };
    let (c00, c10, c01, c11) = (get(x0, y0), get(x1, y0), get(x0, y1), get(x1, y1));
    let mut out = [0.0f32; 3];
    for (ch, o) in out.iter_mut().enumerate() {
        let top = c00[ch] + (c10[ch] - c00[ch]) * tx;
        let bot = c01[ch] + (c11[ch] - c01[ch]) * tx;
        *o = top + (bot - top) * ty;
    }
    out
}

/// Цвет текстуры в плавающей точке (0…1) для режима «小p»: без 8-битного округления между
/// выборкой, кривой и линейным затемнителем (как в C3). При масштабе меньше 100 % берётся
/// среднее четырёх подсэмплов, чтобы уменьшенная текстура не рябила.
pub fn sample_color_f(
    tex: &PaperTexture,
    scale: u16,
    rotation: f32,
    center: (f32, f32),
    tex_color: TexColorMode,
    x0: i32,
    y0: i32,
    w: usize,
    h: usize,
) -> Vec<[f32; 3]> {
    let s = scale.clamp(10, 500) as f32 / 100.0;
    let (sin, cos) = rotation.to_radians().sin_cos();
    let original = tex_color == TexColorMode::Original;
    let mut out = vec![[0.0f32; 3]; w * h];
    if tex.width == 0 || tex.height == 0 || tex.gray.len() < tex.width * tex.height {
        return out;
    }
    let sample_at = |px: f32, py: f32| -> [f32; 3] {
        let dx = px - center.0;
        let dy = py - center.1;
        // Точка поворачивается обратно: R(-θ)·(p − c) + c, как canvasV1OverlayColor в C3.
        let rx = dx * cos + dy * sin + center.0;
        let ry = -dx * sin + dy * cos + center.1;
        bilinear_color_f(tex, rx / s, ry / s, original)
    };
    let sub = s < 0.999;
    for row in 0..h {
        let y = (y0 + row as i32) as f32;
        for col in 0..w {
            let x = (x0 + col as i32) as f32;
            out[row * w + col] = if sub {
                let mut acc = [0.0f32; 3];
                for (ox, oy) in [(-0.25f32, -0.25f32), (0.25, -0.25), (-0.25, 0.25), (0.25, 0.25)] {
                    let c = sample_at(x + ox, y + oy);
                    acc[0] += c[0];
                    acc[1] += c[1];
                    acc[2] += c[2];
                }
                [acc[0] * 0.25, acc[1] * 0.25, acc[2] * 0.25]
            } else {
                sample_at(x, y)
            };
        }
    }
    out
}

/// Таблицы кривой силы на 256 отсчётов для каждого канала (R, G, B): вход 0…1 через равные
/// шаги, значения f32 0…1. Как в C3 (`CanvasV1GPUResources`): сначала общая (RGB) кривая,
/// затем кривая своего канала (R/G/B); всё в float, без промежуточного 8-битного округления.
#[derive(Clone, Debug)]
pub struct PaperCurveLuts {
    pub channels: [[f32; 256]; 3],
}

pub fn curve_lut(curves: &Curves) -> Arc<PaperCurveLuts> {
    let curves = sanitize_curves(curves);
    static CACHE: OnceLock<Mutex<Vec<(Curves, Arc<PaperCurveLuts>)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(Vec::new()));
    if let Some((_, hit)) = cache.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(k, _)| *k == curves) {
        return hit.clone();
    }
    let master = crate::curves::CurveFn::new(&curves.master);
    let mut out = PaperCurveLuts { channels: [[0.0f32; 256]; 3] };
    for ch in 0..3 {
        let pts = &curves.per_channel[ch];
        let chan = if is_identity_curve(pts) { None } else { Some(crate::curves::CurveFn::new(pts)) };
        for (i, dst) in out.channels[ch].iter_mut().enumerate() {
            let m = master.at(i as f32 / 255.0);
            *dst = match &chan {
                Some(f) => f.at(m),
                None => m,
            };
        }
    }
    let out = Arc::new(out);
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, hit)) = guard.iter().find(|(k, _)| *k == curves) {
        return hit.clone();
    }
    if guard.len() >= 8 {
        guard.remove(0);
    }
    guard.push((curves, out.clone()));
    out
}

/// Значение кривой силы в точке `x` (0…1): линейная интерполяция между отсчётами таблицы.
#[inline]
pub fn curve_value(lut: &[f32; 256], x: f32) -> f32 {
    let t = x.clamp(0.0, 1.0) * 255.0;
    let i = (t.floor() as usize).min(254);
    let f = t - i as f32;
    lut[i] + (lut[i + 1] - lut[i]) * f
}

/// Режим «小p»: линейный затемнитель (`base + mark − 1`, как `LinearBurn` из C3) по
/// текстуре, пропущенной через кривые силы своего канала. Цвет — прямой (распаковывается из
/// предумноженного на альфу), альфа не меняется: прозрачные точки не трогаются.
pub fn apply_linear_burn(buf: &mut [[f32; 4]], vals: &[[f32; 3]], curve: &PaperCurveLuts) {
    for (px, v) in buf.iter_mut().zip(vals) {
        let a = px[3];
        if a <= 0.0 {
            continue;
        }
        let inv = 1.0 / a;
        for ch in 0..3 {
            let base = (px[ch] * inv).clamp(0.0, 1.0);
            let mark = curve_value(&curve.channels[ch], v[ch]);
            let burned = crate::blend::channel(crate::blend::BlendMode::LinearBurn, base, mark);
            px[ch] = burned.clamp(0.0, 1.0) * a;
        }
    }
}

/// Накладывает бумагу на пиксель: предумноженный RGBA в долях 1/16384 (`0x4000` — единица).
/// `g` — значение текстуры, `strength` — сила 0–100.
pub fn apply_q14(p: [i32; 4], g: u8, strength: u16) -> [i32; 4] {
    apply_q14_fx(p, g, strength, 0)
}

/// «Цвет эффектов слоя» холста (Layer Effect Color в SAI) по метке из файла: 0 — обычный,
/// 1 — яркий, 2 — глубокий, 3 — умножение, 4 — как в версии 1.
pub fn fx_of(tag: &[u8; 4]) -> u8 {
    match tag {
        b"vivd" => 1,
        b"deep" => 2,
        b"mult" => 3,
        b"ver1" => 4,
        _ => 0,
    }
}

/// Метка в файле по номеру цвета эффектов.
pub fn fx_tag(fx: u8) -> [u8; 4] {
    *[b"norm", b"vivd", b"deep", b"mult", b"ver1"][fx.min(4) as usize]
}

/// Бумага с учётом цвета эффектов (по коду SAI, пять своих функций).
pub fn apply_q14_fx(p: [i32; 4], g: u8, strength: u16, fx: u8) -> [i32; 4] {
    if p.iter().all(|&c| c <= 0) {
        return p;
    }
    let one = 0x4000i32;
    let s = (strength.min(100) as i32) * one / 100;
    let t = (g as i32 * 257) >> 1;
    let k = (((t - one) * s) >> 16) * 2;
    let w = k.abs();
    match fx {
        // глубокий: в тёмную сторону — на (2a − c)·k, в светлую — на a·k; не больше a
        2 => {
            let a = p[3];
            let mut out = p;
            for c in 0..3 {
                let d = if k < 0 { 2 * a - p[c] } else { a };
                out[c] = (p[c] + (((d * k) >> 16) << 1)).clamp(0, a);
            }
            out
        }
        // умножение: тёмная цель — цвет на белом, умноженный сам на себя; к ней вдвое сильнее
        3 => {
            let (target, w) = if k < 0 { (mult_q14(p), (2 * w).min(0x7fff)) } else { (light_q14(p), w) };
            toward_q14(p, target, w)
        }
        // как в версии 1: своя тёмная цель, шаг с отбрасыванием младших разрядов
        4 => {
            let w = ((t - one).abs() * 2 * s) >> 16;
            let target = if t < one { ver1_q14(p) } else { light_q14(p) };
            let mut out = p;
            for c in 0..4 {
                let d = target[c].min(one) - p[c];
                out[c] = (p[c] + (((d * w) >> 16) << 2)).max(0);
            }
            out
        }
        _ => {
            let target = if k < 0 { dense_q14_fx(p, fx == 0) } else { light_q14(p) };
            toward_q14(p, target, w)
        }
    }
}

/// «Густая» цель (её же использует кайма): цвет сводится к серому на 1/8 разброса каналов
/// (`gray`; у «яркого» цвета эффектов этого шага нет), затем удваивается с поправкой у ярких
/// каналов; непрозрачность растёт примерно в полтора раза, избыток сверх единицы вычитается из всех
/// каналов. Без ограничения 0..единица.
pub(crate) fn dense_q14_fx(p: [i32; 4], gray: bool) -> [i32; 4] {
    let one = 0x4000;
    let [c0, c1, c2, a] = p;
    let mn = c0.min(c1).min(c2);
    let mx = c0.max(c1).max(c2);
    let d = if gray { (mx - mn) >> 3 } else { 0 };
    let cp = [c0, c1, c2].map(|c| (c - d).max(0));
    let col = cp.map(|c| 2 * c - (a >> 1).min((2 * (mx - c)).min(0x7fff)));
    let alpha = a + ((a.min(mx) + a) >> 1);
    let e = (alpha - one).max(0);
    [col[0] - e, col[1] - e, col[2] - e, alpha - e]
}

/// Цель «умножения»: цвет на белом, умноженный сам на себя, обратно в предумноженный вид:
/// `(c + 1 − a)² − (1 − a)²`; непрозрачность — `1 − (1 − a)²`.
pub(crate) fn mult_q14(p: [i32; 4]) -> [i32; 4] {
    let t = 0x4000 - p[3];
    let sq = |v: i32| ((2 * v) * (2 * v)) >> 16;
    p.map(|c| (sq(c + t) - sq(t)).max(0))
}

/// Цель «как в версии 1»: цвет `max(3c − 2a, 0)` минус четверть суммы недостач `max(2a − 3c, 0)`
/// по трём каналам; непрозрачность — `2a`.
pub(crate) fn ver1_q14(p: [i32; 4]) -> [i32; 4] {
    let a = p[3];
    let short: i32 = (0..3).map(|c| (2 * a - 3 * p[c]).max(0)).sum();
    let col = |c: i32| ((3 * c - 2 * a).max(0) - (short >> 2)).max(0);
    [col(p[0]), col(p[1]), col(p[2]), 2 * a]
}

/// «Светлая» цель: каждый канал сдвигается к непрозрачности (к белому), непрозрачность прежняя.
fn light_q14(p: [i32; 4]) -> [i32; 4] {
    let [c0, c1, c2, a] = p;
    let l = |c: i32| ((((3 * c + a) & 0xffff) >> 2) + c).min(a);
    [l(c0), l(c1), l(c2), a]
}

/// Пиксель на долю `w` (единица — 16384) к цели `target`, с ограничением цели 0..единица.
pub(crate) fn toward_q14(p: [i32; 4], target: [i32; 4], w: i32) -> [i32; 4] {
    let mut out = p;
    for i in 0..4 {
        let diff = target[i].clamp(0, 0x4000) - p[i];
        out[i] = p[i] + ((diff * w) >> 14);
    }
    out
}

/// Бумага на плитку предумноженных пикселей в долях единицы. `vals` — значения текстуры.
pub fn apply(buf: &mut [[f32; 4]], vals: &[u8], strength: u16, fx: u8) {
    for (px, &g) in buf.iter_mut().zip(vals) {
        if px[3] <= 0.0 {
            continue;
        }
        let q = px.map(|v| (v * 16384.0).round() as i32);
        let r = apply_q14_fx(q, g, strength, fx);
        *px = r.map(|v| v as f32 / 16384.0);
    }
}

static FOLDER: Mutex<Option<PathBuf>> = Mutex::new(None);
static USER: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Своя папка программы (рядом с настройками): там лежат текстуры, взятые из кистей CSP.
pub fn set_user_dir(dir: Option<PathBuf>) {
    *USER.lock().unwrap() = dir;
}

/// Папка вида `kind` в своей папке программы, если она задана.
pub fn user_dir(kind: &str) -> Option<PathBuf> {
    USER.lock().unwrap().as_ref().map(|d| d.join(kind))
}

/// Папка готовых форм отпечатка: `presets/tip_shapes` рядом с исполняемым файлом.
/// Если её нет — создаётся; если в ней нет ни одной PNG — пишутся тестовые формы.
pub fn tip_shapes_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?.join("presets").join("tip_shapes");
    if std::fs::create_dir_all(&dir).is_err() {
        return None;
    }
    Some(dir)
}

/// Имена готовых форм отпечатка из `tip_shapes` (по алфавиту). При первом обращении
/// в пустую папку записываются тестовые формы: круг, квадрат, звезда, лепесток,
/// ромб, клякса и кольцо.
pub fn tip_shapes() -> Vec<String> {
    let Some(dir) = tip_shapes_dir() else { return Vec::new() };
    ensure_default_tip_shapes(&dir);
    list_tip_shapes(&dir)
}

fn list_tip_shapes(dir: &Path) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    for e in rd.flatten() {
        let p = e.path();
        if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("png")) {
            if let Some(n) = p.file_stem().and_then(|n| n.to_str()).filter(|n| !n.is_empty()) {
                if !out.iter().any(|o| o == n) {
                    out.push(n.to_string());
                }
            }
        }
    }
    out.sort_by_key(|n| n.to_lowercase());
    out
}

fn ensure_default_tip_shapes(dir: &Path) {
    if !list_tip_shapes(dir).is_empty() {
        return;
    }
    let _ = write_default_tip_shapes(dir);
}

fn sd_polygon(px: f32, py: f32, v: &[(f32, f32)]) -> f32 {
    let mut inside = false;
    let mut best = f32::MAX;
    let n = v.len();
    for i in 0..n {
        let a = v[i];
        let b = v[(i + 1) % n];
        if (a.1 > py) != (b.1 > py) && px < (b.0 - a.0) * (py - a.1) / (b.1 - a.1) + a.0 {
            inside = !inside;
        }
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let t = (((px - a.0) * dx + (py - a.1) * dy) / (dx * dx + dy * dy).max(1e-12)).clamp(0.0, 1.0);
        let d = ((px - a.0 - dx * t).powi(2) + (py - a.1 - dy * t).powi(2)).sqrt();
        best = best.min(d);
    }
    if inside { -best } else { best }
}

fn write_tip_shape_png(dir: &Path, name: &str, sd: impl Fn(f32, f32) -> f32) -> bool {
    const N: u32 = 128;
    let mut px = vec![0u8; (N * N * 4) as usize];
    for y in 0..N {
        for x in 0..N {
            // координаты в [-1, 1]; один пиксель = 2/N — по нему и сглаживаем край
            let fx = (x as f32 + 0.5) / N as f32 * 2.0 - 1.0;
            let fy = (y as f32 + 0.5) / N as f32 * 2.0 - 1.0;
            let d = sd(fx, fy);
            let a = (0.5 - d * (N as f32 * 0.5)).clamp(0.0, 1.0);
            let i = ((y * N + x) * 4) as usize;
            px[i] = 0;
            px[i + 1] = 0;
            px[i + 2] = 0;
            px[i + 3] = (a * 255.0 + 0.5) as u8;
        }
    }
    let Ok(png) = crate::io::encode_png(N, N, &px) else { return false };
    std::fs::write(dir.join(format!("{name}.png")), png).is_ok()
}

fn write_default_tip_shapes(dir: &Path) -> usize {
    let mut n = 0usize;
    n += write_tip_shape_png(dir, "圆点", |x, y| (x * x + y * y).sqrt() - 0.78) as usize;
    n += write_tip_shape_png(dir, "方印", |x, y| {
        let (bx, by, r) = (0.68_f32, 0.68_f32, 0.14_f32);
        let qx = x.abs() - bx + r;
        let qy = y.abs() - by + r;
        (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r
    }) as usize;
    n += write_tip_shape_png(dir, "星芒", |x, y| {
        let mut v = Vec::with_capacity(10);
        for i in 0..10 {
            let a = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.0;
            let r = if i % 2 == 0 { 0.86 } else { 0.37 };
            v.push((a.cos() * r, a.sin() * r));
        }
        sd_polygon(x, y, &v)
    }) as usize;
    n += write_tip_shape_png(dir, "花瓣", |x, y| {
        let cx = 0.34_f32;
        let d1 = ((x - cx).powi(2) + y * y).sqrt() - 0.82;
        let d2 = ((x + cx).powi(2) + y * y).sqrt() - 0.82;
        d1.max(d2)
    }) as usize;
    n += write_tip_shape_png(dir, "菱形", |x, y| (x.abs() + y.abs()) * 0.70710677 - 0.62) as usize;
    n += write_tip_shape_png(dir, "墨滴", |x, y| {
        let mut d = ((x).powi(2) + (y - 0.08).powi(2)).sqrt() - 0.42;
        for &(cx, cy, r) in &[(0.38_f32, 0.32_f32, 0.19_f32), (-0.34, 0.30, 0.16), (0.10, -0.45, 0.14), (-0.25, -0.32, 0.10), (0.50, -0.15, 0.08)] {
            d = d.min(((x - cx).powi(2) + (y - cy).powi(2)).sqrt() - r);
        }
        d
    }) as usize;
    n += write_tip_shape_png(dir, "圆环", |x, y| ((x * x + y * y).sqrt() - 0.58).abs() - 0.20) as usize;
    n
}

/// Папка с текстурами, выбранная в программе (ищется первой).
pub fn set_folder(dir: Option<PathBuf>) {
    *FOLDER.lock().unwrap() = dir;
}

/// Папки, где искать текстуры вида `kind` (`papertex`, `brushtex`, `blotmap`). Выбранная в
/// программе папка может быть самой `papertex` или папкой SAI — соседние папки ищутся рядом.
fn dirs(kind: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Some(d) = FOLDER.lock().unwrap().clone() {
        if kind == "papertex" {
            out.push(d.clone());
        }
        out.push(d.join(kind));
        if let Some(parent) = d.parent() {
            out.push(parent.join(kind));
        }
        // SAI 2 2020+: формы и щетина — в `settings/brushfom/…`
        if matches!(kind, "blotmap" | "bristle") {
            out.push(d.join("brushfom").join(kind));
            if let Some(parent) = d.parent() {
                out.push(parent.join("brushfom").join(kind));
            }
        }
    }
    // прежнее имя переменной (до 0.8.42) тоже понимается
    if let Some(d) = std::env::var_os("GRAZYSAI_PAPERTEX").or_else(|| std::env::var_os(concat!("SO", "SAI_PAPERTEX"))) {
        let d = PathBuf::from(d);
        if kind == "papertex" {
            out.push(d.clone());
        }
        if let Some(parent) = d.parent() {
            out.push(parent.join(kind));
        }
    }
    if let Some(exe) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        out.push(exe.join(kind));
        if kind == "tips" {
            out.push(exe.join("presets").join("tip_shapes"));
        }
    }
    // Текстуры берутся только из корневой папки программы (рядом с .exe); AppData не примешиваем.
    // Исключение — отпечатки кисти (`tips`) и узоры «渗化» (`blotmap`): их пользователь добавляет
    // сам, поэтому они сохраняются в его папке настроек и оттуда же читаются.
    if kind == "tips" || kind == "blotmap" {
        if let Some(d) = user_dir(kind) {
            out.push(d);
        }
    }
    out
}

/// Имена узоров «渗化» (`blotmap/*.bmp`): из корневой папки программы и своей папки настроек,
/// без повторов, по алфавиту. Старый общий узор «渗化和杂色» не показывается («杂色» отключён).
pub fn blot_names() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for d in dirs("blotmap") {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("bmp")) {
                if let Some(n) = p.file_stem().and_then(|n| n.to_str()) {
                    if n != "渗化和杂色" && !out.iter().any(|o| o == n) {
                        out.push(n.to_string());
                    }
                }
            }
        }
    }
    out.sort_by_key(|n| n.to_lowercase());
    out
}

/// Имена текстур бумаги в первой найденной папке, по алфавиту.
pub fn names() -> Vec<String> {
    names_of("papertex")
}

/// Имена текстур вида `kind`: из первой найденной папки (корень программы рядом с .exe).
/// Для `papertex` понимаются все форматы картинок, которые открывает программа
/// (`io::IMAGE_EXTS`: PNG, JPEG, BMP, TGA, TIFF, WebP, QOI); прочие виды — только BMP.
pub fn names_of(kind: &str) -> Vec<String> {
    let any_format = kind == "papertex";
    let list = |d: &Path| -> Vec<String> {
        let Ok(rd) = std::fs::read_dir(d) else { return Vec::new() };
        let mut out: Vec<String> = Vec::new();
        for e in rd.flatten() {
            let p = e.path();
            let ext = p.extension().and_then(|x| x.to_str());
            let ok = if any_format {
                ext.is_some_and(|x| crate::io::IMAGE_EXTS.iter().any(|e| e.eq_ignore_ascii_case(x)))
            } else {
                ext.is_some_and(|x| x.eq_ignore_ascii_case("bmp"))
            };
            if !ok {
                continue;
            }
            if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
                if !out.iter().any(|o| o == stem) {
                    out.push(stem.to_string());
                }
            }
        }
        out
    };
    let mut out = dirs(kind).iter().map(|d| list(d)).find(|v| !v.is_empty()).unwrap_or_default();
    out.sort_by_key(|n| n.to_lowercase());
    out
}

/// Найти файл текстуры `name` в папке `d` среди поддерживаемых форматов. BMP важнее прочих
/// (его читаем прежним путём, побитово как SAI); из остальных берётся первый по порядку
/// [`crate::io::IMAGE_EXTS`].
fn find_texture_file(d: &Path, name: &str) -> Option<PathBuf> {
    let Ok(rd) = std::fs::read_dir(d) else { return None };
    let mut best: Option<(usize, PathBuf)> = None;
    for e in rd.flatten() {
        let p = e.path();
        if p.file_stem().and_then(|s| s.to_str()) != Some(name) {
            continue;
        }
        let Some(ext) = p.extension().and_then(|s| s.to_str()) else { continue };
        if ext.eq_ignore_ascii_case("bmp") {
            return Some(p);
        }
        if let Some(pos) = crate::io::IMAGE_EXTS.iter().position(|x| x.eq_ignore_ascii_case(ext)) {
            if best.as_ref().map_or(true, |(b, _)| pos < *b) {
                best = Some((pos, p));
            }
        }
    }
    best.map(|(_, p)| p)
}

/// Исходные закодированные байты текстуры (PNG/JPEG/и т.п.), если она прочитана из файла
/// или пришла встроенной из C3. Нужны для сохранения в контейнеры без перекодирования
/// полноразмерной картинки. Привязка по адресу `Arc` с проверкой живости слабой ссылки.
static SOURCE_BYTES: OnceLock<Mutex<Vec<(Weak<PaperTexture>, Vec<u8>)>>> = OnceLock::new();

/// Запомнить исходные байты текстуры (например, содержимое файла `papertex`).
pub fn remember_source_bytes(tex: &Arc<PaperTexture>, bytes: Vec<u8>) {
    let cache = SOURCE_BYTES.get_or_init(Default::default);
    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    let ptr = Arc::as_ptr(tex);
    guard.retain(|(weak, _)| weak.strong_count() > 0);
    if let Some((_, data)) = guard.iter_mut().find(|(weak, _)| weak.as_ptr() == ptr) {
        *data = bytes;
        return;
    }
    if guard.len() >= 32 {
        guard.remove(0);
    }
    guard.push((Arc::downgrade(tex), bytes));
}

/// Исходные закодированные байты текстуры, если они известны.
pub fn source_bytes(tex: &Arc<PaperTexture>) -> Option<Vec<u8>> {
    let cache = SOURCE_BYTES.get_or_init(Default::default);
    let guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    let ptr = Arc::as_ptr(tex);
    guard
        .iter()
        .find(|(weak, _)| weak.as_ptr() == ptr && weak.strong_count() > 0)
        .map(|(_, data)| data.clone())
}

/// Текстура бумаги по имени (имя файла без расширения).
pub fn texture(name: &str) -> Option<Arc<PaperTexture>> {
    texture_of("papertex", name)
}

/// Текстура вида `kind` по имени; прочитанные держатся в памяти, ненайденные ищутся снова в
/// следующий раз (папку могли указать позже). BMP читается прежним [`PaperTexture::from_bmp`],
/// остальные форматы (PNG, JPEG, TGA, TIFF, WebP, QOI) — через `io::load_image`.
pub fn texture_of(kind: &str, name: &str) -> Option<Arc<PaperTexture>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<PaperTexture>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let key = format!("{kind}/{name}");
    if let Some(t) = cache.lock().unwrap().get(&key) {
        return Some(t.clone());
    }
    let found = dirs(kind).into_iter().find_map(|d| {
        let path = find_texture_file(&d, name)?;
        let is_bmp = path.extension().is_some_and(|x| x.eq_ignore_ascii_case("bmp"));
        let tex = if is_bmp {
            std::fs::read(&path).ok().and_then(|b| PaperTexture::from_bmp(&b)).map(Arc::new)
        } else {
            let (w, h, rgba) = crate::io::load_image(&path).ok()?;
            PaperTexture::from_rgba(w as usize, h as usize, &rgba).map(Arc::new)
        }?;
        if let Ok(bytes) = std::fs::read(&path) {
            remember_source_bytes(&tex, bytes);
        }
        Some(tex)
    });
    if let Some(t) = &found {
        cache.lock().unwrap().insert(key, t.clone());
    }
    found
}

/// «杂色»: поле белого шума 256×256 для универсального параметра кисти. Детерминированное
/// (одно и то же на всех машинах и запусках), значения 0–255 равномерно; сэмплируется тем же
/// [`sample`], что и текстуры, поэтому «比例» задаёт зерно шума так же, как масштаб `blotmap`.
pub fn noise_texture() -> Arc<PaperTexture> {
    static NOISE: OnceLock<Arc<PaperTexture>> = OnceLock::new();
    NOISE
        .get_or_init(|| {
            const N: usize = 256;
            let mut gray = vec![0u8; N * N];
            // xorshift64* с фиксированным зерном: белый шум без корреляций
            let mut s: u64 = 0x9E37_79B9_7F4A_7C15;
            for v in gray.iter_mut() {
                s ^= s >> 12;
                s ^= s << 25;
                s ^= s >> 27;
                *v = (s.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 56) as u8;
            }
            Arc::new(PaperTexture { width: N, height: N, gray, rgb: None })
        })
        .clone()
}

type TipStamps = HashMap<String, Arc<crate::stroke::Stamp>>;
type TipSets = HashMap<String, Vec<Arc<crate::stroke::Stamp>>>;
static TIP_CACHE: OnceLock<Mutex<TipStamps>> = OnceLock::new();
static TIP_SETS: OnceLock<Mutex<TipSets>> = OnceLock::new();

/// Отпечаток-картинка по имени: `tips/<имя>.png` в своей папке программы (или рядом с SAI).
pub fn stamp_of(name: &str) -> Option<Arc<crate::stroke::Stamp>> {
    let cache = TIP_CACHE.get_or_init(Default::default);
    if let Some(s) = cache.lock().unwrap().get(name) {
        return Some(s.clone());
    }
    let found = dirs("tips").into_iter().find_map(|d| {
        let (w, h, rgba) = crate::io::decode_png(&std::fs::read(d.join(format!("{name}.png"))).ok()?).ok()?;
        // цветной (ARGB) — только с меткой рядом: `<имя набора>.argb`
        let set = name.rsplit_once('.').filter(|(_, k)| k.parse::<u32>().is_ok()).map_or(name, |(b, _)| b);
        Some(Arc::new(if d.join(format!("{set}.argb")).exists() {
            crate::stroke::Stamp::from_rgba_color(w as usize, h as usize, &rgba)
        } else {
            crate::stroke::Stamp::from_rgba(w as usize, h as usize, &rgba)
        }))
    });
    if let Some(s) = &found {
        cache.lock().unwrap().insert(name.to_string(), s.clone());
    }
    found
}

/// Все картинки отпечатка: `<имя>.png`, затем `<имя>.2.png`, `<имя>.3.png`… (набор, меняется по
/// ходу мазка).
pub fn stamps_of(name: &str) -> Vec<Arc<crate::stroke::Stamp>> {
    let cache = TIP_SETS.get_or_init(Default::default);
    if let Some(v) = cache.lock().unwrap().get(name) {
        return v.clone();
    }
    let mut out: Vec<Arc<crate::stroke::Stamp>> = stamp_of(name).into_iter().collect();
    if !out.is_empty() {
        for i in 2.. {
            match stamp_of(&format!("{name}.{i}")) {
                Some(s) => out.push(s),
                None => break,
            }
        }
        cache.lock().unwrap().insert(name.to_string(), out.clone());
    }
    out
}

/// Слепок папок `tips`: имена, размеры и время картинок. Пока не изменился, прочитанные
/// отпечатки можно держать в памяти.
pub fn tips_stamp() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for d in dirs("tips") {
        d.hash(&mut h);
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        let mut list: Vec<(String, u64, Option<std::time::SystemTime>)> = rd
            .flatten()
            .filter_map(|e| {
                let p = e.path();
                if !p.extension().is_some_and(|x| x.eq_ignore_ascii_case("png")) {
                    return None;
                }
                let m = e.metadata().ok()?;
                Some((p.file_name()?.to_str()?.to_string(), m.len(), m.modified().ok()))
            })
            .collect();
        list.sort();
        list.hash(&mut h);
    }
    h.finish()
}

/// Забыть прочитанные отпечатки: файлы в `tips` заменили или убрали.
pub fn forget_tips() {
    if let Some(c) = TIP_CACHE.get() {
        c.lock().unwrap().clear();
    }
    if let Some(c) = TIP_SETS.get() {
        c.lock().unwrap().clear();
    }
}

/// Имена отпечатков-картинок (`tips/*.png`), по алфавиту.
pub fn tip_names() -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for d in dirs("tips") {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("png")) {
                if let Some(n) = p.file_stem().and_then(|n| n.to_str()) {
                    // «имя.2», «имя.3» — следующие картинки набора, не отдельные отпечатки
                    let cell = n.rsplit_once('.').is_some_and(|(_, k)| !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()));
                    if !cell && !out.iter().any(|o| o == n) {
                        out.push(n.to_string());
                    }
                }
            }
        }
    }
    out.sort_by_key(|n| n.to_lowercase());
    out
}

/// Содержимое набора отпечатков: размеры и точные пиксели всех кадров. Ничего не масштабируется
/// и не пересжимается с потерей — одинаковые картинки получают одну и ту же строку-ключ.
fn tip_hash_eat(a: &mut u64, b: &mut u64, bytes: &[u8], salt: u64) {
    for &v in bytes {
        *a ^= u64::from(v);
        *a = a.wrapping_mul(0x0000_0100_0000_01b3);
        *b ^= u64::from(v) ^ salt;
        *b = b.wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(13);
    }
}

fn tip_hash_frame(a: &mut u64, b: &mut u64, width: usize, height: usize, alpha: &[u8], i: u64) {
    tip_hash_eat(a, b, &(width as u64).to_le_bytes(), i);
    tip_hash_eat(a, b, &(height as u64).to_le_bytes(), i ^ 0x55aa);
    tip_hash_eat(a, b, alpha, i);
}

fn tip_content_key(cells: &[crate::stroke::Stamp]) -> u128 {
    let frames: Vec<(usize, usize, &[u8])> = cells.iter().map(|s| (s.width, s.height, s.alpha.as_slice())).collect();
    tip_frames_key(&frames)
}

fn tip_frames_key(frames: &[(usize, usize, &[u8])]) -> u128 {
    let (mut a, mut b) = (0xcbf2_9ce4_8422_2325u64, 0x8422_2325_cbf2_9ce4u64);
    for (i, &(width, height, alpha)) in frames.iter().enumerate() {
        tip_hash_frame(&mut a, &mut b, width, height, alpha, i as u64);
    }
    (u128::from(a) << 64) | u128::from(b)
}

fn single_tip_key(width: usize, height: usize, alpha: &[u8]) -> u128 {
    let (mut a, mut b) = (0xcbf2_9ce4_8422_2325u64, 0x8422_2325_cbf2_9ce4u64);
    tip_hash_frame(&mut a, &mut b, width, height, alpha, 0);
    (u128::from(a) << 64) | u128::from(b)
}

fn tip_index() -> &'static Mutex<HashMap<u128, String>> {
    static INDEX: OnceLock<Mutex<HashMap<u128, String>>> = OnceLock::new();
    INDEX.get_or_init(|| {
        let mut map = HashMap::new();
        if let Some(dir) = user_dir("tips") {
            if let Ok(text) = std::fs::read_to_string(dir.join(".dedup")) {
                for line in text.lines() {
                    if let Some((key, name)) = line.split_once('\t') {
                        if let Ok(k) = u128::from_str_radix(key.trim(), 16) {
                            map.insert(k, name.trim().to_string());
                        }
                    }
                }
            }
        }
        Mutex::new(map)
    })
}

fn remember_tip(key: u128, name: &str) {
    if let Some(dir) = user_dir("tips") {
        use std::io::Write as _;
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(".dedup")) {
            let _ = writeln!(f, "{key:032x}\t{name}");
        }
    }
}

/// Запомнить уже лежащий на диске одиночный отпечаток (`<name>.png`) в индексе дедупликации,
/// чтобы последующий импорт того же содержимого (даже под другим именем) переиспользовал файл.
pub fn register_tip_rgba(name: &str, width: usize, height: usize, rgba: &[u8]) -> bool {
    if width == 0 || height == 0 || rgba.len() != width * height * 4 {
        return false;
    }
    let alpha: Vec<u8> = rgba.chunks_exact(4).map(|p| p[3]).collect();
    let key = single_tip_key(width, height, &alpha);
    tip_index().lock().unwrap().insert(key, name.to_string());
    remember_tip(key, name);
    true
}

/// Свести уже лежащие в `tips/` файлы с одинаковым точным содержимым к одному файлу и
/// переписать индекс. Возвращает карту «удалённое имя → оставшееся имя»; имена, на которые
/// есть ссылки (`preferred`), по возможности сохраняются как канонические.
pub fn dedupe_tip_files(preferred: &std::collections::HashSet<String>) -> std::collections::HashMap<String, String> {
    let mut mapping = std::collections::HashMap::new();
    let Some(dir) = user_dir("tips") else { return mapping };
    let png_files = || -> Vec<String> {
        std::fs::read_dir(&dir)
            .map(|rd| {
                rd.flatten()
                    .filter(|e| e.path().is_file() && e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("png")))
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default()
    };
    let files = png_files();
    if files.is_empty() {
        return mapping;
    }
    let marker = format!("#v2\t{}", files.len());
    if std::fs::read_to_string(dir.join(".dedup")).ok().and_then(|t| t.lines().next().map(str::to_string)).as_deref() == Some(marker.as_str()) {
        return mapping;
    }
    let _guard = TIP_SAVE_LOCK.lock().unwrap();
    // Базовые имена: `name.png` — первый кадр, `name.N.png` — дополнительные кадры набора.
    let mut bases: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for file in &files {
        let stem = file[..file.len() - 4].to_string();
        let base = match stem.rsplit_once('.') {
            Some((head, tail))
                if !head.is_empty()
                    && !tail.is_empty()
                    && tail.bytes().all(|b| b.is_ascii_digit())
                    && dir.join(format!("{head}.png")).is_file() =>
            {
                head.to_string()
            }
            _ => stem,
        };
        if dir.join(format!("{base}.png")).is_file() {
            bases.insert(base);
        }
    }
    // key → список имён с файлами этой группы
    let mut raw_groups: HashMap<u128, Vec<(String, Vec<String>)>> = HashMap::new();
    for base in bases {
        let mut paths = Vec::new();
        let mut loaded: Vec<(usize, usize, Vec<u8>)> = Vec::new();
        for i in 0.. {
            let fname = tip_frame_name(&base, i);
            let Ok(raw) = std::fs::read(dir.join(&fname)) else { break };
            let Ok((w, h, px)) = crate::io::decode_png(&raw) else { break };
            let alpha: Vec<u8> = px.chunks_exact(4).map(|p| p[3]).collect();
            loaded.push((w as usize, h as usize, alpha));
            paths.push(fname);
        }
        if loaded.is_empty() {
            continue;
        }
        let refs: Vec<(usize, usize, &[u8])> = loaded.iter().map(|(w, h, a)| (*w, *h, a.as_slice())).collect();
        let key = tip_frames_key(&refs);
        raw_groups.entry(key).or_default().push((base, paths));
    }
    let mut groups: HashMap<u128, (String, Vec<String>)> = HashMap::new();
    for (key, list) in raw_groups {
        let canon = list
            .iter()
            .map(|(n, _)| n)
            .min_by(|a, b| (!preferred.contains(*a), a.len(), a.as_str()).cmp(&(!preferred.contains(*b), b.len(), b.as_str())))
            .cloned()
            .unwrap_or_default();
        for (name, _) in &list {
            if name != &canon {
                mapping.insert(name.clone(), canon.clone());
            }
        }
        let all: Vec<String> = list.into_iter().flat_map(|(_, files)| files).collect();
        groups.insert(key, (canon, all));
    }
    if mapping.is_empty() {
        // Всё уникально — просто обновляем маркер, чтобы не пересканировать на каждом запуске.
        let mut text = String::new();
        text.push_str(&format!("#v2\t{}\n", files.len()));
        for (key, (name, _)) in &groups {
            text.push_str(&format!("{key:032x}\t{name}\n"));
        }
        let tmp = dir.join(".dedup.tmp");
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, dir.join(".dedup"));
        }
        let mut idx = tip_index().lock().unwrap();
        idx.clear();
        for (key, (name, _)) in &groups {
            idx.insert(*key, name.clone());
        }
        return mapping;
    }
    // Удаляем все файлы, кроме канонического имени каждой группы.
    for (canon, all_files) in groups.values() {
        let keep_prefix = format!("{canon}.");
        for f in all_files {
            if f == &format!("{canon}.png") || (f.starts_with(&keep_prefix) && f[keep_prefix.len()..f.len() - 4].bytes().all(|b| b.is_ascii_digit())) {
                continue;
            }
            let _ = std::fs::remove_file(dir.join(f));
        }
    }
    let remaining = png_files();
    let mut text = format!("#v2\t{}\n", remaining.len());
    for (key, (name, _)) in &groups {
        text.push_str(&format!("{key:032x}\t{name}\n"));
    }
    let tmp = dir.join(".dedup.tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, dir.join(".dedup"));
    }
    let mut idx = tip_index().lock().unwrap();
    idx.clear();
    for (key, (name, _)) in &groups {
        idx.insert(*key, name.clone());
    }
    // Индекс уже указывает на канонические имена.
    mapping
}

/// Сериализует решение «индекс → имя → запись», чтобы параллельный импорт не создавал
/// одинаковые файлы, пока первый ещё не успел дописать PNG.
static TIP_SAVE_LOCK: Mutex<()> = Mutex::new(());

fn tip_clean_name(name: &str) -> String {
    let clean: String = name.chars().map(|c| if c.is_alphanumeric() || " -_().".contains(c) { c } else { '_' }).collect();
    if clean.trim().is_empty() { "tip".to_string() } else { clean.trim().to_string() }
}

fn tip_frame_name(base: &str, index: usize) -> String {
    if index == 0 { format!("{base}.png") } else { format!("{base}.{}.png", index + 1) }
}

/// Проверяет, что на диске лежит ровно такой же набор кадров (точные размеры и alpha).
fn tip_set_matches(dir: &std::path::Path, name: &str, cells: &[crate::stroke::Stamp]) -> bool {
    cells.iter().enumerate().all(|(i, s)| {
        std::fs::read(dir.join(tip_frame_name(name, i)))
            .ok()
            .and_then(|d| crate::io::decode_png(&d).ok())
            .is_some_and(|(w, h, px)| {
                (w as usize, h as usize) == (s.width, s.height)
                    && px.len() == s.alpha.len() * 4
                    && px.chunks_exact(4).zip(s.alpha.iter()).all(|(p, &a)| p[0] == 0 && p[1] == 0 && p[2] == 0 && p[3] == a)
            })
    })
}

fn tip_set_exists(dir: &std::path::Path, name: &str, frames: usize) -> bool {
    (0..frames.max(1)).all(|i| dir.join(tip_frame_name(name, i)).exists())
}

/// Сохранить набор картинок отпечатка. Одинаковые по точному содержимому отпечатки
/// переиспользуют один файл (без изменения размера и пикселей).
pub fn save_tips(name: &str, cells: &[crate::stroke::Stamp]) -> Result<String, Box<dyn std::error::Error>> {
    let first = cells.first().ok_or("нет картинок")?;
    let dir = user_dir("tips").ok_or("нет папки настроек")?;
    std::fs::create_dir_all(&dir)?;
    if cells.len() == 1 {
        return save_tip(name, first);
    }
    let key = tip_content_key(cells);
    let clean = tip_clean_name(name);
    let _guard = TIP_SAVE_LOCK.lock().unwrap();
    if let Some(old) = tip_index().lock().unwrap().get(&key).cloned() {
        if tip_set_exists(&dir, &old, cells.len()) {
            return Ok(old);
        }
    }
    let mut n = clean.clone();
    let mut i = 2;
    loop {
        if !dir.join(tip_frame_name(&n, 0)).exists() {
            break;
        }
        if tip_set_matches(&dir, &n, cells) {
            let mut index = tip_index().lock().unwrap();
            index.insert(key, n.clone());
            drop(index);
            remember_tip(key, &n);
            return Ok(n);
        }
        n = format!("{clean} {i}");
        i += 1;
    }
    tip_index().lock().unwrap().insert(key, n.clone());
    let mut written = Vec::new();
    for (frame, s) in cells.iter().enumerate() {
        let ga: Vec<u8> = s.alpha.iter().flat_map(|&a| [0u8, a]).collect();
        let path = dir.join(tip_frame_name(&n, frame));
        if let Err(e) = crate::io::save_gray_alpha_png_fast(&path, s.width as u32, s.height as u32, &ga) {
            for p in written {
                let _ = std::fs::remove_file(p);
            }
            tip_index().lock().unwrap().remove(&key);
            return Err(e.into());
        }
        written.push(path);
    }
    remember_tip(key, &n);
    Ok(n)
}

/// Сохранить отпечаток в свою папку программы под человекочитаемым именем. Точные дубликаты
/// (в том числе между основной и второй кистью) переиспользуют уже сохранённый файл.
pub fn save_tip(name: &str, s: &crate::stroke::Stamp) -> Result<String, Box<dyn std::error::Error>> {
    let dir = user_dir("tips").ok_or("нет папки настроек")?;
    std::fs::create_dir_all(&dir)?;
    let key = tip_content_key(std::slice::from_ref(s));
    let clean = tip_clean_name(name);
    let _guard = TIP_SAVE_LOCK.lock().unwrap();
    if let Some(old) = tip_index().lock().unwrap().get(&key).cloned() {
        if dir.join(tip_frame_name(&old, 0)).exists() {
            return Ok(old);
        }
    }
    let cells = std::slice::from_ref(s);
    let mut n = clean.clone();
    let mut i = 2;
    loop {
        let path = dir.join(tip_frame_name(&n, 0));
        if !path.exists() {
            break;
        }
        // тот же отпечаток уже есть (например, папка перенесена без индекса) — берём его
        if tip_set_matches(&dir, &n, cells) {
            tip_index().lock().unwrap().insert(key, n.clone());
            remember_tip(key, &n);
            return Ok(n);
        }
        n = format!("{clean} {i}");
        i += 1;
    }
    tip_index().lock().unwrap().insert(key, n.clone());
    let ga: Vec<u8> = s.alpha.iter().flat_map(|&a| [0u8, a]).collect();
    if let Err(e) = crate::io::save_gray_alpha_png_fast(&dir.join(tip_frame_name(&n, 0)), s.width as u32, s.height as u32, &ga) {
        tip_index().lock().unwrap().remove(&key);
        return Err(e.into());
    }
    remember_tip(key, &n);
    Ok(n)
}

/// Серое поле узора «渗化» 256×256 из картинки RGBA: яркость; прозрачное — как белое
/// (не режет покрытие). Картинка другого размера приводится к 256×256 билинейно, как образцы
/// `blotmap` SAI 2, чтобы «比例» 100 % значила одну и ту же крупность для всех узоров.
pub fn blot_texture_from_rgba(w: usize, h: usize, rgba: &[u8]) -> Option<PaperTexture> {
    if w == 0 || h == 0 || rgba.len() < w * h * 4 {
        return None;
    }
    const N: usize = 256;
    let mut src = vec![0u8; w * h];
    for i in 0..w * h {
        let p = &rgba[i * 4..i * 4 + 4];
        let lum = (p[0] as u32 * 77 + p[1] as u32 * 150 + p[2] as u32 * 29 + 128) >> 8;
        let a = p[3] as u32;
        src[i] = ((lum * a + 255 * (255 - a) + 127) / 255) as u8;
    }
    if w == N && h == N {
        return Some(PaperTexture { width: N, height: N, gray: src, rgb: None });
    }
    let mut gray = vec![0u8; N * N];
    for y in 0..N {
        let fy = ((y as f32 + 0.5) * h as f32 / N as f32 - 0.5).clamp(0.0, (h - 1) as f32);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(h - 1);
        let wy = fy - y0 as f32;
        for x in 0..N {
            let fx = ((x as f32 + 0.5) * w as f32 / N as f32 - 0.5).clamp(0.0, (w - 1) as f32);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(w - 1);
            let wx = fx - x0 as f32;
            let top = src[y0 * w + x0] as f32 * (1.0 - wx) + src[y0 * w + x1] as f32 * wx;
            let bot = src[y1 * w + x0] as f32 * (1.0 - wx) + src[y1 * w + x1] as f32 * wx;
            gray[y * N + x] = (top * (1.0 - wy) + bot * wy).round().clamp(0.0, 255.0) as u8;
        }
    }
    Some(PaperTexture { width: N, height: N, gray, rgb: None })
}

/// Сохранить узор «渗化» в свою папку программы (`blotmap/<имя>.bmp`, 8 бит) под свободным
/// именем; тот же узор повторно не плодится, занятое имя (в т.ч. встроенное) не перекрывается.
/// Возвращает имя без `.bmp`.
pub fn save_blot(name: &str, tex: &PaperTexture) -> Result<String, Box<dyn std::error::Error>> {
    let dir = user_dir("blotmap").ok_or("нет папки настроек")?;
    std::fs::create_dir_all(&dir)?;
    let clean: String = name.chars().map(|c| if c.is_alphanumeric() || " -_().".contains(c) { c } else { '_' }).collect();
    let clean = if clean.trim().is_empty() { "blot".to_string() } else { clean.trim().to_string() };
    let mut n = clean.clone();
    let mut i = 2;
    while dirs("blotmap").iter().any(|d| d.join(format!("{n}.bmp")).exists()) {
        // тот же узор уже есть (повторный импорт) — он и берётся
        let same = std::fs::read(dir.join(format!("{n}.bmp")))
            .ok()
            .and_then(|d| PaperTexture::from_bmp(&d))
            .is_some_and(|t| t.width == tex.width && t.height == tex.height && t.gray == tex.gray);
        if same {
            return Ok(n);
        }
        n = format!("{clean} {i}");
        i += 1;
    }
    crate::io::write_atomic(&dir.join(format!("{n}.bmp")), &tex.to_bmp())?;
    Ok(n)
}

/// Картинка (PNG, JPEG, BMP…) как новый узор «渗化»: серое 256×256 и запись в `blotmap`.
pub fn save_blot_rgba(name: &str, w: usize, h: usize, rgba: &[u8]) -> Result<String, Box<dyn std::error::Error>> {
    let tex = blot_texture_from_rgba(w, h, rgba).ok_or("пустая картинка")?;
    save_blot(name, &tex)
}

/// Волоски щетины из папки `bristle` (BMP 63×63, 24 или 32 бита, как проверяет SAI 2017):
/// каждый чёрный пиксель — волосок, не больше 63. Координаты — (x − 31, y − 31) / 31, y вниз.
pub fn bristle_of(name: &str) -> Option<Arc<Vec<(f32, f32)>>> {
    type Hairs = Arc<Vec<(f32, f32)>>;
    static CACHE: OnceLock<Mutex<HashMap<String, Hairs>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(h) = cache.lock().unwrap().get(name) {
        return Some(h.clone());
    }
    let found = dirs("bristle").into_iter().find_map(|d| hairs_from_bmp(&std::fs::read(d.join(format!("{name}.bmp"))).ok()?)).map(Arc::new);
    if let Some(h) = &found {
        cache.lock().unwrap().insert(name.to_string(), h.clone());
    }
    found
}

/// Чёрные пиксели BMP 24/32 бита (63×63) как волоски.
pub fn hairs_from_bmp(d: &[u8]) -> Option<Vec<(f32, f32)>> {
    let u16_at = |o: usize| d.get(o..o + 2).map(|b| u16::from_le_bytes([b[0], b[1]]));
    let i32_at = |o: usize| d.get(o..o + 4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if d.get(..2) != Some(b"BM") {
        return None;
    }
    let off = i32_at(10)? as usize;
    let (w, h) = (i32_at(18)?, i32_at(22)?);
    let bpp = u16_at(28)? as usize;
    if w != 63 || h.abs() != 63 || !matches!(bpp, 24 | 32) {
        return None;
    }
    let px = bpp / 8;
    let row = (63 * px).div_ceil(4) * 4;
    let mut out = Vec::new();
    for y in 0..63usize {
        // строки BMP снизу вверх (высота > 0) или сверху вниз
        let src = if h > 0 { 62 - y } else { y };
        for x in 0..63usize {
            let o = off + src * row + x * px;
            let c = d.get(o..o + 3)?;
            if c.iter().all(|&v| v < 128) && out.len() < 63 {
                out.push(((x as f32 - 31.0) / 31.0, (y as f32 - 31.0) / 31.0));
            }
        }
    }
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
mod tests {
    #[test]
    fn gray_bmp_round_trip() {
        let t = super::PaperTexture { width: 3, height: 2, gray: vec![0, 10, 20, 200, 254, 255], rgb: None };
        let back = super::PaperTexture::from_bmp(&t.to_bmp()).unwrap();
        assert_eq!((back.width, back.height, back.gray), (3, 2, t.gray));
    }

    use super::*;

    /// Папка настроек (`set_user_dir`) — одна на процесс: тесты, меняющие её, идут по очереди.
    static USER_LOCK: Mutex<()> = Mutex::new(());

    fn bmp8(w: usize, h: usize, px: &[u8]) -> Vec<u8> {
        let row = w.div_ceil(4) * 4;
        let off = 14 + 40 + 1024;
        let mut b = vec![0u8; off + row * h];
        b[0..2].copy_from_slice(b"BM");
        b[10..14].copy_from_slice(&(off as u32).to_le_bytes());
        b[14..18].copy_from_slice(&40u32.to_le_bytes());
        b[18..22].copy_from_slice(&(w as i32).to_le_bytes());
        b[22..26].copy_from_slice(&(h as i32).to_le_bytes());
        b[28..30].copy_from_slice(&8u16.to_le_bytes());
        // палитра не серая — значение всё равно номер цвета
        for i in 0..256 {
            b[54 + i * 4] = 255 - i as u8;
        }
        for y in 0..h {
            for x in 0..w {
                b[off + (h - 1 - y) * row + x] = px[y * w + x];
            }
        }
        b
    }

    #[test]
    fn bmp_takes_color_index_and_flips_rows() {
        let t = PaperTexture::from_bmp(&bmp8(3, 2, &[1, 2, 3, 4, 5, 6])).unwrap();
        assert_eq!((t.width, t.height, t.gray), (3, 2, vec![1, 2, 3, 4, 5, 6]));
    }

    #[test]
    fn full_scale_repeats_texture_exactly() {
        let t = PaperTexture { width: 4, height: 2, gray: (0..8).collect(), rgb: None };
        let v = sample(&t, 100, -2, 0, 8, 3);
        assert_eq!(&v[0..8], &[2, 3, 0, 1, 2, 3, 0, 1]);
        assert_eq!(&v[8..16], &[6, 7, 4, 5, 6, 7, 4, 5]);
        assert_eq!(&v[16..24], &v[0..8]);
        // вдвое крупнее: соседние точки — между значениями текстуры
        let t = PaperTexture { width: 2, height: 1, gray: vec![0, 200], rgb: None };
        let v = sample(&t, 200, 0, 0, 4, 1);
        assert!(v.iter().any(|&g| g > 0 && g < 200), "{v:?}");
    }

    #[test]
    fn rotated_texture_turns_the_axis() {
        // полосы вдоль X: при повороте на 90° они идут вдоль Y — в строке значения равны
        let t = PaperTexture { width: 4, height: 4, gray: (0..16).map(|i| (i % 4) as u8 * 40).collect(), rgb: None };
        let flat = sample(&t, 100, 0, 0, 4, 4);
        assert!(flat.chunks(4).all(|r| r.windows(2).any(|w| w[0] != w[1])));
        let turned = sample_rot(&t, 100, 90.0, 0, 0, 4, 4);
        for row in turned.chunks(4) {
            assert!(row.iter().all(|&v| (v as i32 - row[0] as i32).abs() <= 1), "{row:?}");
        }
    }

    #[test]
    fn sample_matches_reference_for_all_scales() {
        // Эталон — прежняя построчная `area`/`bilinear` (целая арифметика 1/256 и 1/65536).
        fn at(tex: &PaperTexture, x: i64, y: i64) -> u32 {
            let x = x.rem_euclid(tex.width as i64) as usize;
            let y = y.rem_euclid(tex.height as i64) as usize;
            tex.gray[y * tex.width + x] as u32
        }
        fn area(tex: &PaperTexture, u0: i64, v0: i64, u1: i64, v1: i64) -> u32 {
            let (mut sum, mut total) = (0u64, 0u64);
            for j in v0.div_euclid(256)..(v1 + 255).div_euclid(256) {
                let wy = (v1.min((j + 1) * 256) - v0.max(j * 256)).max(0) as u64;
                for i in u0.div_euclid(256)..(u1 + 255).div_euclid(256) {
                    let wx = (u1.min((i + 1) * 256) - u0.max(i * 256)).max(0) as u64;
                    sum += at(tex, i, j) as u64 * wx * wy;
                    total += wx * wy;
                }
            }
            sum.checked_div(total).unwrap_or(0) as u32
        }
        fn bilinear(tex: &PaperTexture, u: i64, v: i64) -> u32 {
            let (x, y) = (u >> 16, v >> 16);
            let (fx, fy) = ((u & 0xffff) as u32 >> 2, (v & 0xffff) as u32 >> 2);
            let row = |y| (at(tex, x, y) * (0x4000 - fx) + at(tex, x + 1, y) * fx) >> 14;
            (row(y) * (0x4000 - fy) + row(y + 1) * fy) >> 14
        }
        fn reference(tex: &PaperTexture, scale: u16, x0: i32, y0: i32, w: usize, h: usize) -> Vec<u8> {
            let s = scale.clamp(10, 500) as f64 / 100.0;
            let axis = |size: usize| {
                let scaled = ((size as f64 * s) as i64).max(1);
                let ratio = size as f64 / scaled as f64;
                (scaled, ratio, ratio.max(1.0))
            };
            let (sw, rx, bx) = axis(tex.width);
            let (sh, ry, by) = axis(tex.height);
            let up = (tex.width as i64) < sw;
            let up_y = (tex.height as i64) < sh;
            let start = |p: i32, ratio: f64, boxw: f64, size: usize| {
                let block = p.div_euclid(32) * 32;
                let u = (((block as f64 + 0.5) * ratio - boxw * 0.5) * 256.0) as i64;
                (block, u.rem_euclid(size as i64 * 256))
            };
            let mut out = vec![0u8; w * h];
            for row in 0..h {
                let y = y0 + row as i32;
                let (by0, v0) = start(y, ry, by, tex.height);
                let v = v0 + (y - by0) as i64 * (ry * 256.0) as i64;
                for col in 0..w {
                    let x = x0 + col as i32;
                    let (bx0, u0) = start(x, rx, bx, tex.width);
                    let u = u0 + (x - bx0) as i64 * (rx * 256.0) as i64;
                    out[row * w + col] = if up || up_y {
                        let su = u0 * 256 + (x - bx0) as i64 * (rx * 65536.0) as i64;
                        let sv = v0 * 256 + (y - by0) as i64 * (ry * 65536.0) as i64;
                        bilinear(tex, su, sv)
                    } else {
                        area(tex, u, v, u + (bx * 256.0) as i64, v + (by * 256.0) as i64)
                    } as u8;
                }
            }
            out
        }
        let tex = PaperTexture {
            width: 37,
            height: 29,
            gray: (0..37 * 29).map(|i| ((i * 53 + 17) % 256) as u8).collect(),
            rgb: None,
        };
        for &scale in &[10u16, 13, 37, 75, 99, 100, 101, 133, 250, 400, 500] {
            for &(x0, y0, w, h) in &[(0, 0, 64, 48), (-45, -17, 64, 48), (110, 205, 70, 33)] {
                let got = sample(&tex, scale, x0, y0, w, h);
                let want = reference(&tex, scale, x0, y0, w, h);
                assert_eq!(got, want, "scale={scale} rect=({x0},{y0},{w},{h})");
            }
        }
        // квадратная текстура 256×256 и нечётные размеры
        let sq = PaperTexture { width: 64, height: 64, gray: (0..4096).map(|i| ((i * 7 + 3) % 256) as u8).collect(), rgb: None };
        for &scale in &[10u16, 50, 100, 200, 500] {
            let got = sample(&sq, scale, -13, 29, 40, 40);
            let want = reference(&sq, scale, -13, 29, 40, 40);
            assert_eq!(got, want, "sq scale={scale}");
        }
    }

    #[test]
    fn dark_paper_thickens_light_paper_lightens() {
        let one = 0x4000;
        let px = [one / 4, one / 2, one / 4, one / 2];
        // середина текстуры почти ничего не меняет, нулевая сила — ничего
        let mid = apply_q14(px, 128, 100);
        assert!((0..4).all(|i| (mid[i] - px[i]).abs() <= 16), "{mid:?}");
        assert_eq!(apply_q14(px, 0, 0), px);
        let dark = apply_q14(px, 0, 100);
        assert!(dark[3] > px[3], "{dark:?}");
        let light = apply_q14(px, 255, 100);
        assert_eq!(light[3], px[3]);
        assert!(light[0] > px[0] && light[0] <= light[3], "{light:?}");
        // прозрачное не трогается
        assert_eq!(apply_q14([0; 4], 0, 100), [0; 4]);
    }

    /// Отпечатки берутся из `tips` своей папки; замена файла меняет слепок, сброс кэша даёт новую
    /// картинку (так «笔尖» обновляется без перезапуска).
    #[test]
    fn tips_refresh_from_the_user_folder() {
        let _guard = USER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("gs-tips-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("tips")).unwrap();
        set_user_dir(Some(dir.clone()));
        let ink = [0u8, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 255, 0, 0, 0, 0];
        crate::io::save_image(&dir.join("tips/проба.png"), 2, 2, &ink).unwrap();
        assert!(tip_names().iter().any(|n| n == "проба"));
        let before = tips_stamp();
        assert_eq!(stamp_of("проба").unwrap().alpha, vec![255, 0, 255, 0]);
        // картинку заменили: слепок другой, после сброса читается новое содержимое
        let other = [0u8, 0, 0, 0, 0, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 255];
        crate::io::save_image(&dir.join("tips/проба.png"), 2, 2, &other).unwrap();
        assert_ne!(before, tips_stamp());
        forget_tips();
        assert_eq!(stamp_of("проба").unwrap().alpha, vec![0, 255, 0, 255]);
        // набор: «имя.2.png» — вторая картинка, а не отдельный отпечаток
        std::fs::remove_file(dir.join("tips/проба.png")).unwrap();
        std::fs::write(dir.join("tips/проба.2.png"), b"not a png").unwrap();
        assert!(!tip_names().iter().any(|n| n == "проба.2"));
        forget_tips();
        std::fs::remove_dir_all(&dir).ok();
        set_user_dir(None);
    }

    /// Текстуры бумаги читаются из всех форматов картинок (PNG, JPEG, BMP, TGA, TIFF, WebP,
    /// QOI): серый канал — яркость, цвет сохраняется для режима «原色», прозрачность
    /// подмешивается к белому.
    #[test]
    fn paper_texture_reads_all_image_formats() {
        let _guard = USER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("gs-paper-fmt-{}", std::process::id()));
        let tex_dir = dir.join("papertex");
        std::fs::create_dir_all(&tex_dir).unwrap();
        let rgba = [10u8, 10, 10, 255, 240, 240, 240, 255, 200, 20, 40, 255, 80, 80, 80, 128];
        for f in ["fmt_png.png", "fmt_jpg.jpg", "fmt_bmp.bmp", "fmt_tga.tga", "fmt_tiff.tiff", "fmt_webp.webp", "fmt_qoi.qoi"] {
            crate::io::save_image(&tex_dir.join(f), 2, 2, &rgba).unwrap_or_else(|e| panic!("{f}: {e}"));
        }
        let gray_rgba = [40u8, 40, 40, 255, 220, 220, 220, 255, 90, 90, 90, 255, 160, 160, 160, 255];
        crate::io::save_image(&tex_dir.join("fmt_gray.png"), 2, 2, &gray_rgba).unwrap();
        set_folder(Some(dir.clone()));
        let names = names_of("papertex");
        for n in ["fmt_png", "fmt_jpg", "fmt_bmp", "fmt_tga", "fmt_tiff", "fmt_webp", "fmt_qoi", "fmt_gray"] {
            assert!(names.iter().any(|x| x == n), "нет {n}: {names:?}");
        }
        // PNG: яркость по 77/150/29, исходный цвет сохранён, альфа подмешана к белому.
        let png = texture_of("papertex", "fmt_png").unwrap();
        assert_eq!((png.width, png.height), (2, 2));
        assert_eq!(png.gray[0], 10);
        assert_eq!(png.gray[1], 240);
        assert_eq!(png.rgb.as_ref().unwrap()[2], [200, 20, 40]);
        assert_eq!(png.gray[3], ((80u32 * 128 + 255 * 127 + 127) / 255) as u8);
        assert_eq!(png.rgb.as_ref().unwrap()[3], [167, 167, 167]);
        // Остальные форматы (JPEG с потерями — только размер и наличие цвета).
        for n in ["fmt_jpg", "fmt_bmp", "fmt_tga", "fmt_tiff", "fmt_webp", "fmt_qoi"] {
            let t = texture_of("papertex", n).unwrap_or_else(|| panic!("{n} не прочитан"));
            assert_eq!((t.width, t.height), (2, 2), "{n}");
            assert!(t.rgb.is_some(), "{n}: цветная картинка должна помнить цвет");
        }
        // Серая PNG — без rgb (только «монохромная»), значения как в файле.
        let g = texture_of("papertex", "fmt_gray").unwrap();
        assert_eq!(g.gray, vec![40, 220, 90, 160]);
        assert!(g.rgb.is_none());
        set_folder(None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Пользовательский узор «渗化»: картинка пишется в свою папку (`blotmap`, 256×256 BMP),
    /// находится по имени, повторный импорт не плодит копий, старый общий узор скрыт.
    #[test]
    fn blot_saves_to_user_folder_and_lists() {
        let _guard = USER_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("gs-blot-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("blotmap")).unwrap();
        set_user_dir(Some(dir.clone()));
        let ink = [0u8, 0, 0, 255, 0, 0, 0, 0, 0, 0, 0, 255, 0, 0, 0, 0];
        let n = save_blot_rgba("проба узора", 2, 2, &ink).unwrap();
        assert_eq!(n, "проба узора");
        let t = texture_of("blotmap", &n).unwrap();
        assert_eq!((t.width, t.height), (256, 256));
        assert_eq!((t.gray[0], t.gray[255]), (0, 255));
        assert!(blot_names().iter().any(|x| x == &n));
        assert_eq!(save_blot_rgba("проба узора", 2, 2, &ink).unwrap(), n);
        let other = [255u8, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255];
        assert_eq!(save_blot_rgba("проба узора", 2, 2, &other).unwrap(), "проба узора 2");
        std::fs::write(dir.join("blotmap/渗化和杂色.bmp"), PaperTexture { width: 2, height: 2, gray: vec![0; 4], rgb: None }.to_bmp()).unwrap();
        assert!(!blot_names().iter().any(|x| x == "渗化和杂色"));
        std::fs::remove_dir_all(&dir).ok();
        set_user_dir(None);
    }

    /// Проверка на настоящих отпечатках: `TIPS_DIR=папка_с_tips_рядом cargo test -p paint-core -- --ignored reads_local_tips`.
    #[test]
    #[ignore]
    fn reads_local_tips() {
        let Some(dir) = std::env::var_os("TIPS_DIR") else { return };
        set_user_dir(Some(std::path::PathBuf::from(dir)));
        let names = tip_names();
        println!("отпечатков: {}", names.len());
        assert!(names.len() >= 10, "{names:?}");
        for n in &names {
            let s = stamp_of(n).unwrap_or_else(|| panic!("«{n}» не прочитан"));
            println!("  «{n}» {}x{} краски {}", s.width, s.height, s.alpha.iter().filter(|&&a| a > 0).count());
            assert!(s.width > 0 && s.height > 0 && s.alpha.iter().any(|&a| a > 0));
        }
        set_user_dir(None);
    }

    #[test]
    fn xiao_p_linear_burn_keeps_alpha_and_uses_curve() {
        // Прямой (не предумноженный) линейный затемнитель: base + mark − 1, альфа не меняется.
        let mut buf = [
            [0.5f32, 0.75, 0.25, 1.0],
            [0.2, 0.3, 0.1, 0.5],
            [0.0, 0.0, 0.0, 0.0],
        ];
        let vals = [[0.25f32, 0.5, 0.4], [0.5, 0.5, 0.5], [1.0, 0.0, 0.5]];
        let identity = curve_lut(&default_curve());
        apply_linear_burn(&mut buf, &vals, &identity);
        assert!((buf[0][0] - 0.0).abs() < 1e-6);
        assert!((buf[0][1] - 0.25).abs() < 1e-6);
        assert!((buf[0][2] - 0.0).abs() < 1e-6);
        assert_eq!(buf[0][3], 1.0);
        // полупрозрачный: прямой цвет [0.4, 0.6, 0.2] + 0.5 − 1 → [0, 0.1, 0], умножается на 0.5
        assert!((buf[1][0] - 0.0).abs() < 1e-6);
        assert!((buf[1][1] - 0.05).abs() < 1e-6);
        assert!((buf[1][2] - 0.0).abs() < 1e-6);
        assert_eq!(buf[1][3], 0.5);
        assert_eq!(buf[2], [0.0, 0.0, 0.0, 0.0]);

        // Своя кривая: f(x) = x² по таблице, значение берётся из интерполяции f32.
        let sq_points: Vec<CurvePoint> = vec![
            CurvePoint::new(0.0, 0.0),
            CurvePoint::new(1.0 / 3.0, 1.0 / 9.0),
            CurvePoint::new(2.0 / 3.0, 4.0 / 9.0),
            CurvePoint::new(1.0, 1.0),
        ];
        let sq = curve_lut(&Curves { master: sq_points.clone(), per_channel: [default_curve_points(), default_curve_points(), default_curve_points()] });
        let mut one = [[1.0f32, 1.0, 1.0, 1.0]];
        apply_linear_burn(&mut one, &[[0.5, 0.5, 0.5]], &sq);
        assert!((one[0][0] - 0.25).abs() < 0.01, "{:?}", one[0]);

        // R-канал идёт по своей кривой x², G/B — по тождественной; общая — тоже.
        let rgb = curve_lut(&Curves {
            master: default_curve_points(),
            per_channel: [sq_points.clone(), default_curve_points(), default_curve_points()],
        });
        let mut c = [[1.0f32, 1.0, 1.0, 1.0]];
        apply_linear_burn(&mut c, &[[0.5, 0.5, 0.5]], &rgb);
        assert!((c[0][0] - 0.25).abs() < 0.01, "R {:?}", c[0]);
        assert!((c[0][1] - 0.5).abs() < 1e-5 && (c[0][2] - 0.5).abs() < 1e-5, "GB {:?}", c[0]);

        // Как в C3: сначала общая кривая (0.25), затем R-канал x² → 0.0625; G/B остаются 0.25.
        let flat = vec![CurvePoint::new(0.0, 0.25), CurvePoint::new(1.0 / 3.0, 0.25), CurvePoint::new(2.0 / 3.0, 0.25), CurvePoint::new(1.0, 0.25)];
        let composed = curve_lut(&Curves {
            master: flat,
            per_channel: [sq_points, default_curve_points(), default_curve_points()],
        });
        let mut m = [[1.0f32, 1.0, 1.0, 1.0]];
        apply_linear_burn(&mut m, &[[0.5, 0.5, 0.5]], &composed);
        assert!((m[0][0] - 0.0625).abs() < 0.01 && (m[0][1] - 0.25).abs() < 1e-4 && (m[0][2] - 0.25).abs() < 1e-4, "{:?}", m[0]);
    }

    #[test]
    fn strength_curve_interpolates_in_float_without_steps() {
        let identity = curve_lut(&default_curve());
        for ch in 0..3 {
            for i in 0..=255 {
                assert_eq!(identity.channels[ch][i], i as f32 / 255.0);
            }
        }
        let curve = Curves {
            master: vec![
                CurvePoint::new(0.0, 0.0),
                CurvePoint::new(1.0 / 3.0, 1.0 / 9.0),
                CurvePoint::new(2.0 / 3.0, 4.0 / 9.0),
                CurvePoint::new(1.0, 1.0),
            ],
            per_channel: [default_curve_points(), default_curve_points(), default_curve_points()],
        };
        let lut = curve_lut(&curve);
        let lut = &lut.channels[0];
        let a = curve_value(lut, 100.0 / 255.0);
        let b = curve_value(lut, 100.5 / 255.0);
        let c = curve_value(lut, 101.0 / 255.0);
        // Между отсчётами значение меняется плавно, а не ступенькой: середина ≈ среднее.
        assert!((b - (a + c) * 0.5).abs() < 2e-4, "{a} {b} {c}");
        assert!(b > a && c > b);
        // Вне диапазона — крайние значения без паники.
        assert_eq!(curve_value(lut, -1.0), 0.0);
        assert_eq!(curve_value(lut, 2.0), 1.0);
    }

    #[test]
    fn color_sampler_uses_original_rgb_and_float_bilinear() {
        let tex = PaperTexture {
            width: 2,
            height: 1,
            gray: vec![10, 240],
            rgb: Some(vec![[255, 0, 0], [0, 0, 255]]),
        };
        let orig = sample_color_f(&tex, 100, 0.0, (0.5, 0.0), TexColorMode::Original, 0, 0, 2, 1);
        assert_eq!(orig[0], [1.0, 0.0, 0.0]);
        assert_eq!(orig[1], [0.0, 0.0, 1.0]);
        // Вдвое крупнее: в центре между красным и синим — плавная смесь без 8-битного округления.
        let big = sample_color_f(&tex, 200, 0.0, (1.0, 0.0), TexColorMode::Original, 0, 0, 4, 1);
        assert!((big[1][0] - 0.5).abs() < 1e-6 && (big[1][2] - 0.5).abs() < 1e-6, "{:?}", big[1]);
        assert!(big[1][1] == 0.0);
        // Монохромный режим — по серому значению, а не по исходному цвету.
        let mono = sample_color_f(&tex, 100, 0.0, (0.5, 0.0), TexColorMode::Mono, 0, 0, 2, 1);
        assert!((mono[0][0] - 10.0 / 255.0).abs() < 1e-6);
        assert_eq!(mono[0][0], mono[0][1]);
        assert!((mono[1][2] - 240.0 / 255.0).abs() < 1e-6);
    }

    #[test]
    fn rotation_about_canvas_center_maps_texels_losslessly() {
        // Холст 2×2, текстура 2×2: поворот 0 — точка в точку.
        let tex = PaperTexture { width: 2, height: 2, gray: vec![10, 30, 20, 40], rgb: None };
        let center = (0.5, 0.5);
        let flat = sample_color_f(&tex, 100, 0.0, center, TexColorMode::Mono, 0, 0, 2, 2);
        assert!((flat[0][0] - 10.0 / 255.0).abs() < 1e-6);
        assert!((flat[1][0] - 30.0 / 255.0).abs() < 1e-6);
        assert!((flat[2][0] - 20.0 / 255.0).abs() < 1e-6);
        assert!((flat[3][0] - 40.0 / 255.0).abs() < 1e-6);
        // +90° по часовой: верхний левый угол уходит наверх-направо.
        let cw = sample_color_f(&tex, 100, 90.0, center, TexColorMode::Mono, 0, 0, 2, 2);
        let g = |c: [f32; 3]| (c[0] * 255.0).round() as i32;
        assert_eq!([g(cw[0]), g(cw[1]), g(cw[2]), g(cw[3])], [20, 10, 40, 30]);
        // 180°: без сдвига на полтекселя — просто разворот.
        let half = sample_color_f(&tex, 100, 180.0, center, TexColorMode::Mono, 0, 0, 2, 2);
        assert_eq!([g(half[0]), g(half[1]), g(half[2]), g(half[3])], [40, 20, 30, 10]);
        // У SAI-выборки с поворотом 90° то же направление.
        let rot = sample_rot_center(&tex, 100, 90.0, center, 0, 0, 2, 2);
        assert_eq!(rot, vec![20, 10, 40, 30]);
    }

    #[test]
    fn paper_extras_text_round_trip() {
        let mut p = Paper::new("水彩1", 28, 260, 1);
        // По умолчанию — тождественные кривые (по 4 узла), и лишних полей в тексте нет.
        assert_eq!(p.extras_text(), "");
        assert!(is_identity_curves(&p.curve));
        assert_eq!(p.curve.master.len(), 4);
        p.rotation = -37.0;
        p.tex_color = TexColorMode::Original;
        p.color_mode = PaperColorMode::XiaoP;
        p.curve.master = vec![
            CurvePoint::new(0.0, 0.0),
            CurvePoint::new(0.2, 0.35),
            CurvePoint::new(0.7, 0.85),
            CurvePoint::new(1.0, 1.0),
        ];
        p.curve.per_channel[2] = vec![
            CurvePoint::new(0.0, 0.1),
            CurvePoint::new(1.0 / 3.0, 0.25),
            CurvePoint::new(2.0 / 3.0, 0.7),
            CurvePoint::new(1.0, 0.9),
        ];
        let text = p.extras_text();
        assert!(text.contains("curve=") && text.contains("curve_b=") && !text.contains("curve_r="));
        let mut back = Paper::new("水彩1", 0, 100, 0);
        back.apply_extras_text(&text);
        assert!((back.rotation - -37.0).abs() < 1e-3);
        assert_eq!(back.tex_color, TexColorMode::Original);
        assert_eq!(back.color_mode, PaperColorMode::XiaoP);
        assert_eq!(back.curve.master.len(), 4);
        assert!((back.curve.master[1].input - 0.2).abs() < 1e-3 && (back.curve.master[1].output - 0.35).abs() < 1e-3);
        assert_eq!(back.curve.per_channel[2].len(), 4);
        assert!((back.curve.per_channel[2][2].input - 2.0 / 3.0).abs() < 1e-3 && (back.curve.per_channel[2][2].output - 0.7).abs() < 1e-3);
        assert!(is_identity_curve(&back.curve.per_channel[0]));
        // Значения вне диапазона приводятся к допустимым; старая кривая из 2 узлов даёт 4 узла.
        let mut bad = Paper::new("x", 15, 100, 0);
        bad.apply_extras_text("rot=999;tex=9;mode=x;curve=0.5:1.5;0.2:0.2");
        assert!((-180.0..=180.0).contains(&bad.rotation));
        assert_eq!(bad.tex_color, TexColorMode::Mono);
        assert_eq!(bad.color_mode, PaperColorMode::Sai);
        assert_eq!(bad.curve.master.len(), 4);
        assert!(bad.curve.master.windows(2).all(|w| w[0].input <= w[1].input));
        assert!(bad.curve.master.iter().all(|q| (0.0..=1.0).contains(&q.output)));
        // Старая кривая с 5 узлами тоже сжимается до 4.
        let mut old = Paper::new("x", 15, 100, 0);
        old.apply_extras_text("curve=0.1:0.1;0.3:0.5;0.5:0.2;0.7:0.8;0.9:0.9");
        assert_eq!(old.curve.master.len(), 4);
        assert_eq!(old.curve.master[0].input, 0.0);
        assert_eq!(old.curve.master[3].input, 1.0);
    }

    #[test]
    fn tip_dedup_reuses_exact_content_without_touching_pixels() {
        let old_user = USER.lock().unwrap().clone();
        let root = std::env::temp_dir().join(format!("grazysai-tip-dedup-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        set_user_dir(Some(root.clone()));
        let mk = |v: u8| {
            let mut rgba = vec![0u8; 16];
            for (i, p) in rgba.chunks_exact_mut(4).enumerate() {
                p[3] = v.wrapping_add((i as u8) * 7);
            }
            crate::stroke::Stamp::from_rgba(2, 2, &rgba)
        };
        let a = mk(10);
        let b = mk(10);
        let c = mk(90);
        let n1 = save_tip("First", &a).unwrap();
        let n2 = save_tip("Second", &b).unwrap();
        let n3 = save_tip("Third", &c).unwrap();
        assert_eq!(n1, n2, "одинаковое содержимое должно использовать один файл");
        assert_ne!(n1, n3);
        let count_png = || std::fs::read_dir(root.join("tips")).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "png")).count();
        assert_eq!(count_png(), 2);
        // Пиксели/размер сохранённого файла совпадают с исходным отпечатком (без потери качества).
        let raw = std::fs::read(root.join("tips").join(format!("{n1}.png"))).unwrap();
        let (w, h, px) = crate::io::decode_png(&raw).unwrap();
        assert_eq!((w as usize, h as usize), (a.width, a.height));
        assert!(px.chunks_exact(4).zip(a.alpha.iter()).all(|(p, &al)| p[0] == 0 && p[1] == 0 && p[2] == 0 && p[3] == al));
        // Набор из нескольких кадров дедуплицируется отдельно от одиночного отпечатка.
        let m1 = save_tips("Set", &[a.clone(), c.clone()]).unwrap();
        let m2 = save_tips("Other set", &[b.clone(), c.clone()]).unwrap();
        assert_eq!(m1, m2);
        assert!(root.join("tips").join(format!("{m1}.2.png")).exists());
        assert_eq!(count_png(), 4);
        set_user_dir(old_user);
        let _ = std::fs::remove_dir_all(&root);
    }
}


#[cfg(test)]
mod tip_shape_tests {
    use super::*;

    #[test]
    fn default_tip_shapes_are_written_and_decodable() {
        let dir = std::env::temp_dir().join(format!("gs-tip-shapes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert_eq!(write_default_tip_shapes(&dir), 7);
        let names = list_tip_shapes(&dir);
        assert_eq!(names.len(), 7);
        for n in &names {
            let (w, h, px) = crate::io::decode_png(&std::fs::read(dir.join(format!("{n}.png"))).unwrap()).unwrap();
            assert_eq!((w, h), (128, 128));
            let alpha = px.chunks_exact(4).map(|p| p[3]).max().unwrap();
            assert!(alpha > 240, "{n} пустая");
            // силуэт не должен быть сплошным квадратом: есть прозрачные углы
            assert_eq!(px[3], 0, "{n}: угол должен быть прозрачным");
        }
        ensure_default_tip_shapes(&dir);
        assert_eq!(list_tip_shapes(&dir).len(), 7);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
