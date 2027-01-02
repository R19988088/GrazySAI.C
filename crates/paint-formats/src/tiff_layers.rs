//! Многослойный TIFF: слои Photoshop в тегах 37724 (`ImageSourceData`) и 34377 (ресурсы
//! изображения), как описано в «Photoshop TIFF Technical Notes» (март 2002) и в описании PSD.
//!
//! Запись: сведённая картинка страницы TIFF плюс раздел слоёв PSD в теге 37724 — тот же,
//! что пишется в `.psd` (имена, непрозрачность, видимость, режимы, обтравка, папки, маски).
//! Тег 37724 начинается строкой `Adobe Photoshop Document Data Block` и держит блоки `8BIM`
//! (`Layr` — раздел слоёв, `LMsk` — общая маска, `Patt`/`FMsk` — пустые блоки, которые пишет
//! Photoshop). Порядок байтов TIFF — старший первым (`MM`), как в PSD, поэтому данные слоёв
//! пишутся без преобразования порядка.
//!
//! Чтение: те же теги разбираются обратно, из них собирается PSD без сведённой картинки и
//! передаётся обычному чтению PSD (`psd::load_bytes`). Порядок Intel (`II`, блоки `MIB8`/`46B8`,
//! как у PhotoCraft и Photoshop) переводится в порядок PSD поле за полем — слои, имена, папки,
//! маски и счётчики строк RLE читаются так же, как из старшего порядка. 8- и 16-битные слои
//! остаются как есть, 32-битные (Lr32) приводятся к 16 битам при чтении PSD. Если тега нет
//! (обычный TIFF), файл открывается сведённым.
//!
//! Слои коррекции (в том числе три вида C3: CMYK, «线条强化», «网点») TIFF не хранит —
//! они остаются только в `.sssp`.

use crate::psd;
use paint_core::{Document, Layer};
use std::io::BufReader;
use std::path::Path;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// Тег TIFF: ресурсы изображения PSD.
const TAG_PHOTOSHOP: u16 = 34377;
/// Тег TIFF: данные Photoshop (`ImageSourceData`).
const TAG_IMAGE_SOURCE: u16 = 37724;
/// Тег TIFF: встроенный профиль ICC (`InterColorProfile`).
const TAG_ICC: u16 = 34675;

/// Начало тега 37724 с длинами PSD (по 4 байта).
const SIGNATURE: &[u8; 36] = b"Adobe Photoshop Document Data Block\0";
/// Начало тега 37724 с длинами PSB (по 8 байт у длинных ключей).
const SIGNATURE_PSB: &[u8; 36] = b"Adobe Photoshop Document Data V0002\0";

/// Наибольшая сторона, которую держит раздел слоёв PSD (`Layr`): 30 000.
const MAX_SIDE: u32 = 30000;

/// Общая маска, которую Photoshop пишет в `LMsk`, когда своей маски нет: красный слой
/// поверх с прозрачностью 50 %, вид 128 («как у слоя») и выравнивающий байт.
const GLOBAL_MASK_DEFAULT: [u8; 14] = [0, 0, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 50, 128, 0];

/// Блок `FMsk` — маска фильтра, которую Photoshop пишет рядом со слоями.
const FILTER_MASK_DEFAULT: [u8; 12] = [0, 0, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 50];

/// Ключи блоков, у которых в PSB длина 8 байт (спецификация Adobe).
const LONG_KEYS: [&[u8; 4]; 13] = [b"LMsk", b"Lr16", b"Lr32", b"Layr", b"Mt16", b"Mt32", b"Mtrn", b"Alph", b"FMsk", b"lnk2", b"FEid", b"FXid", b"PxSD"];

/// Один слой без всего, что требует данных слоёв: его TIFF точно так же хранит сведённым.
fn plain_single(doc: &Document) -> bool {
    let [layer] = doc.layers.as_slice() else { return false };
    layer.children.is_none()
        && layer.adjust.is_none()
        && layer.effect.is_none()
        && layer.styles.is_none()
        && layer.vector.is_none()
        && layer.scene3d.is_none()
        && layer.anim.is_none()
        && layer.puppet.is_none()
        && layer.mask.is_none()
        && layer.paper.is_none()
        && !layer.clipping
        && layer.mode == paint_core::blend::BlendMode::Normal
        && layer.opacity >= 1.0
        && layer.visible
}

/// Сохранить документ многослойным TIFF. Сведённая картинка — верхняя страница файла,
/// слои — в теге Photoshop. Возвращает замечания о том, что TIFF не хранит.
pub fn save(doc: &Document, path: &Path, o: psd::SaveOptions) -> Res<Vec<String>> {
    if !doc.fits_flat() {
        return Err(format!("холст {}×{} слишком велик для TIFF — нужна вся сведённая картинка разом", doc.width, doc.height).into());
    }
    let color = o.color;
    let mut warnings = Vec::new();
    let mut layers = psd::layers_for_save(doc, o);
    // Один простой слой TIFF хранит точно и без данных слоёв — так файл читают все программы.
    let layered = !plain_single(doc) && !layers.is_empty();
    if layered && color != paint_core::color::ColorSpace::Srgb {
        if let Some(t) = paint_core::color::plan_space16(color)? {
            paint_core::color::convert_layers(layers.to_mut(), &t)?;
        }
    }
    if layered && (doc.width > MAX_SIDE || doc.height > MAX_SIDE) {
        return Err(format!("холст {}×{} больше {MAX_SIDE}: многослойный TIFF такой размер не держит — сохраните в .psb", doc.width, doc.height).into());
    }
    let info = if layered {
        let mut info = psd::layer_info(layers.as_ref(), false, false, (doc.width as usize, doc.height as usize), true);
        // Длина блока в теге включает выравнивание до 4 байт (так пишет Photoshop).
        while info.len() % 4 != 0 {
            info.push(0);
        }
        if info.len() > u32::MAX as usize {
            return Err("раздел слоёв больше 4 ГБ — TIFF его не хранит".into());
        }
        // Коррекции в данных слоёв PSD нет: слой записывается пустым, вид остаётся в сведённой
        // картинке, а сама коррекция — только в .sssp.
        let mut adjustments = Vec::new();
        fn collect(layers: &[Layer], out: &mut Vec<String>) {
            for l in layers {
                if l.adjust.is_some() {
                    out.push(l.name.clone());
                }
                if let Some(ch) = &l.children {
                    collect(ch, out);
                }
            }
        }
        collect(layers.as_ref(), &mut adjustments);
        if !adjustments.is_empty() {
            warnings.push(format!(
                "TIFF не хранит слои коррекции ({}); они записаны пустыми, вид — в сведённой картинке, сами коррекции остаются только в .sssp",
                adjustments.join(", ")
            ));
        }
        Some(info)
    } else {
        None
    };
    let resources = resolution_resource(doc);
    let isd = info.as_deref().map(image_source_data);
    let dpi = dpi_of(doc);
    let mut rgba = doc.flatten();
    if color != paint_core::color::ColorSpace::Srgb {
        paint_core::color::convert_rgba8(&mut rgba, color)?;
    }
    write_tiff(path, doc.width, doc.height, &rgba, dpi, &resources, isd.as_deref(), color)?;
    Ok(warnings)
}

/// Точек на дюйм из `Document::resolution` (точек на сантиметр × 65536).
fn dpi_of(doc: &Document) -> f64 {
    (f64::from(doc.resolution) / 65536.0 * 2.54).max(1.0)
}

/// Ресурс 1005 (ResolutionInfo, 16 байт) — разрешение, как его видит Photoshop в данных слоёв.
fn resolution_resource(doc: &Document) -> Vec<u8> {
    let fixed = (dpi_of(doc) * 65536.0).round().clamp(0.0, u32::MAX as f64) as u32;
    let mut data = Vec::with_capacity(16);
    data.extend(fixed.to_be_bytes()); // точек на дюйм, 16.16
    data.extend(1u16.to_be_bytes()); // единица показа: дюймы
    data.extend(1u16.to_be_bytes()); // единица линейки ширины: дюймы
    data.extend(fixed.to_be_bytes());
    data.extend(1u16.to_be_bytes());
    data.extend(1u16.to_be_bytes());
    let mut out = b"8BIM".to_vec();
    out.extend(1005u16.to_be_bytes());
    out.extend([0u8, 0]); // имя ресурса: пустая строка Pascal, выровненная до чётного
    out.extend((data.len() as u32).to_be_bytes());
    out.extend(data);
    out
}

/// Тег 37724: подпись и блоки `8BIM` с выравниванием до 4 байт.
fn image_source_data(info: &[u8]) -> Vec<u8> {
    let mut out = SIGNATURE.to_vec();
    block(&mut out, b"Layr", info);
    block(&mut out, b"LMsk", &GLOBAL_MASK_DEFAULT);
    block(&mut out, b"Patt", &[]);
    block(&mut out, b"FMsk", &FILTER_MASK_DEFAULT);
    out
}

/// Блок `8BIM`: подпись, ключ, длина (без выравнивания), данные, выравнивание до 4 байт.
fn block(out: &mut Vec<u8>, key: &[u8; 4], data: &[u8]) {
    out.extend(b"8BIM");
    out.extend(key);
    out.extend((data.len() as u32).to_be_bytes());
    out.extend(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

// ---- запись TIFF ----

/// Тег IFD с данными.
struct Entry {
    tag: u16,
    kind: u16,
    count: u32,
    data: Vec<u8>,
    /// Смещение данных в файле, когда они не влезают в 4 байта записи.
    offset: u32,
}

const TYPE_BYTE: u16 = 1;
const TYPE_ASCII: u16 = 2;
const TYPE_SHORT: u16 = 3;
const TYPE_LONG: u16 = 4;
const TYPE_RATIONAL: u16 = 5;
const TYPE_UNDEFINED: u16 = 7;

fn shorts(tag: u16, values: &[u16]) -> Entry {
    let mut data = Vec::with_capacity(values.len() * 2);
    for v in values {
        data.extend(v.to_be_bytes());
    }
    Entry { tag, kind: TYPE_SHORT, count: values.len() as u32, data, offset: 0 }
}

fn longs(tag: u16, values: &[u32]) -> Entry {
    let mut data = Vec::with_capacity(values.len() * 4);
    for v in values {
        data.extend(v.to_be_bytes());
    }
    Entry { tag, kind: TYPE_LONG, count: values.len() as u32, data, offset: 0 }
}

fn ascii(tag: u16, text: &str) -> Entry {
    let mut data: Vec<u8> = text.bytes().collect();
    data.push(0);
    Entry { tag, kind: TYPE_ASCII, count: data.len() as u32, data, offset: 0 }
}

fn rational(tag: u16, num: u32, den: u32) -> Entry {
    let mut data = Vec::with_capacity(8);
    data.extend(num.to_be_bytes());
    data.extend(den.to_be_bytes());
    Entry { tag, kind: TYPE_RATIONAL, count: 1, data, offset: 0 }
}

fn bytes(tag: u16, kind: u16, data: Vec<u8>) -> Entry {
    Entry { tag, kind, count: data.len() as u32, data, offset: 0 }
}

/// Сжать строки полосами: (полосы сжатых данных, число строк в полосе, длины).
fn strips(rgba: &[u8], w: u32, h: u32) -> (Vec<Vec<u8>>, u32) {
    let rows_per_strip = 256u32.min(h).max(1);
    let row = (w as usize) * 4;
    let mut out = Vec::new();
    let mut y = 0u32;
    while y < h {
        let n = rows_per_strip.min(h - y);
        let from = (y as usize) * row;
        let to = from + (n as usize) * row;
        let raw = &rgba[from..to.min(rgba.len())];
        out.push(miniz_oxide::deflate::compress_to_vec_zlib(raw, 6));
        y += n;
    }
    (out, rows_per_strip)
}

/// Записать TIFF (порядок байтов — старший первым, как у PSD), сжатие Deflate.
fn write_tiff(path: &Path, w: u32, h: u32, rgba: &[u8], dpi: f64, resources: &[u8], isd: Option<&[u8]>, color: paint_core::color::ColorSpace) -> Res<()> {
    if rgba.len() != (w as usize) * (h as usize) * 4 {
        return Err("TIFF: размер сведённой картинки не сходится".into());
    }
    let (parts, rows_per_strip) = strips(rgba, w, h);
    let mut sizes = Vec::with_capacity(parts.len());
    for p in &parts {
        sizes.push(p.len() as u32);
    }
    let mut entries = vec![
        longs(256, &[w]),
        longs(257, &[h]),
        shorts(258, &[8, 8, 8, 8]), // биты на канал: R, G, B, A
        shorts(259, &[8]),          // сжатие: Deflate
        shorts(262, &[2]),          // вид: RGB
        longs(273, &vec![0u32; parts.len()]), // смещения полос — ниже
        shorts(277, &[4]),          // каналов на точку
        longs(278, &[rows_per_strip]),
        longs(279, &sizes),         // длины полос
        rational(282, (dpi * 100.0).round().max(1.0) as u32, 100),
        rational(283, (dpi * 100.0).round().max(1.0) as u32, 100),
        shorts(284, &[1]),          // каналы построчно, не плоскостями
        shorts(296, &[2]),          // единица разрешения: дюймы
        ascii(305, "GrazySAI"),     // программа
        shorts(338, &[2]),          // альфа без предумножения
        bytes(TAG_PHOTOSHOP, TYPE_BYTE, resources.to_vec()),
        // 34675 (InterColorProfile): профиль выбранного пространства (sRGB или Display P3)
        bytes(TAG_ICC, TYPE_UNDEFINED, color.icc()),
    ];
    if let Some(isd) = isd {
        entries.push(bytes(TAG_IMAGE_SOURCE, TYPE_UNDEFINED, isd.to_vec()));
    }
    entries.sort_by_key(|e| e.tag);
    let ifd_len = 2 + entries.len() * 12 + 4;
    // Смещения значений: выравниваем по 4 байтам от начала файла, как и при записи.
    let mut at = 8 + ifd_len;
    for e in entries.iter_mut() {
        if e.data.len() > 4 {
            e.offset = at as u32;
            at += e.data.len();
            while at % 4 != 0 {
                at += 1;
            }
        }
    }
    let strip_start = at;
    let mut offsets = Vec::with_capacity(parts.len());
    let mut size_at = strip_start;
    for p in &parts {
        offsets.push(size_at as u32);
        size_at += p.len();
    }
    // Общий размер: смещения 32-битные, больше 4 ГБ классический TIFF не держит.
    if size_at > u32::MAX as usize - 4 {
        return Err("TIFF больше 4 ГБ — сохраните в .psb".into());
    }
    for e in entries.iter_mut() {
        if e.tag == 273 {
            e.data.clear();
            for v in &offsets {
                e.data.extend(v.to_be_bytes());
            }
        }
    }
    let mut out = Vec::with_capacity(size_at);
    out.extend(b"MM");
    out.extend(42u16.to_be_bytes());
    out.extend(8u32.to_be_bytes());
    // IFD
    out.extend((entries.len() as u16).to_be_bytes());
    for e in &entries {
        out.extend(e.tag.to_be_bytes());
        out.extend(e.kind.to_be_bytes());
        out.extend(e.count.to_be_bytes());
        if e.data.len() <= 4 {
            let mut v = e.data.clone();
            while v.len() < 4 {
                v.push(0);
            }
            out.extend(v);
        } else {
            out.extend(e.offset.to_be_bytes());
        }
    }
    out.extend(0u32.to_be_bytes()); // следующего IFD нет
    // Значения тегов
    for e in &entries {
        if e.data.len() > 4 {
            debug_assert_eq!(out.len(), e.offset as usize);
            out.extend(&e.data);
            while out.len() % 4 != 0 {
                out.push(0);
            }
        }
    }
    // Полосы
    for p in &parts {
        out.extend(p);
    }
    debug_assert_eq!(out.len(), size_at);
    paint_core::io::write_atomic(path, &out)?;
    Ok(())
}

// ---- чтение TIFF ----

/// Прочитать TIFF: многослойный — со слоями, обычный — сведённым. Замечания — что прочитано
/// приближённо (слои в порядке Intel, длины PSB и т. п.).
pub fn load(path: &Path) -> Res<(Document, Vec<String>)> {
    use tiff::decoder::{Decoder, DecodingResult};
    use tiff::ColorType;

    let mut dec = Decoder::new(BufReader::new(std::fs::File::open(path)?))?;
    let (w, h) = dec.dimensions()?;
    if w == 0 || h == 0 || u64::from(w) * u64::from(h) > 1 << 29 {
        return Err(format!("TIFF: неверный размер {w}×{h}").into());
    }
    let color = dec.colortype()?;
    let gray = matches!(color, ColorType::Gray(_) | ColorType::GrayA(_));
    // Слои Photoshop читаются до картинки: декодер отдаёт теги из того же IFD. Слои —
    // источник документа; сведённую страницу читаем, только если их нет или они не разобраны.
    let layer_tag = dec.find_tag(tiff::tags::Tag::Unknown(TAG_IMAGE_SOURCE)).ok().flatten().and_then(|v| v.into_u8_vec().ok());
    // Профиль ICC страницы (34675): переводим им весь документ в sRGB после сборки
    let icc = dec.find_tag(tiff::tags::Tag::Unknown(TAG_ICC)).ok().flatten().and_then(|v| v.into_u8_vec().ok()).filter(|v| v.len() >= 128);
    let mut warnings = Vec::new();
    let from_layers = match layer_tag.as_deref() {
        Some(tag) => match layers_from_tag(tag, w, h, &mut warnings) {
            Ok(Some(layers)) => {
                // Сведённой картинки в собранном PSD нет: чтение слоёв её не требует.
                let synthetic = psd_without_composite(&layers.info, w, h, layers.big, layers.depth, gray);
                match psd::load_bytes(&synthetic) {
                    Ok(doc) => Some(doc),
                    Err(e) => {
                        warnings.push(format!("слои TIFF не прочитаны ({e}); открыто сведённым"));
                        None
                    }
                }
            }
            Ok(None) => None,
            Err(e) => {
                warnings.push(format!("слои TIFF не прочитаны ({e}); открыто сведённым"));
                None
            }
        },
        None => None,
    };
    let mut doc = match from_layers {
        Some(doc) => doc,
        None => {
            let samples: Vec<u8> = match dec.read_image()? {
                DecodingResult::U8(v) => v,
                DecodingResult::U16(v) => v.iter().map(|x| (x >> 8) as u8).collect(),
                DecodingResult::F32(v) => v
                    .iter()
                    .map(|x| {
                        if x.is_nan() || *x <= 0.0 {
                            0
                        } else if *x >= 1.0 {
                            255
                        } else {
                            (x * 255.0).round() as u8
                        }
                    })
                    .collect(),
                _ => return Err("TIFF: такая глубина не поддержана".into()),
            };
            let rgba = match color {
                ColorType::RGBA(_) => samples,
                ColorType::RGB(_) => samples.chunks(3).flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
                ColorType::GrayA(_) => samples.chunks(2).flat_map(|c| [c[0], c[0], c[0], c[1]]).collect(),
                ColorType::Gray(_) => samples.iter().flat_map(|&v| [v, v, v, 255]).collect(),
                c => return Err(format!("TIFF: цвет {c:?} не поддержан").into()),
            };
            if rgba.len() != (w * h * 4) as usize {
                return Err("TIFF: размер данных не сходится".into());
            }
            Document::from_rgba(w, h, &rgba)
        }
    };
    // Цветовой профиль TIFF: пиксели слоёв или сведённой страницы переводим в sRGB.
    if let Some(icc) = icc {
        match paint_core::color::apply_to_document(&mut doc, &paint_core::color::Source::Icc(icc)) {
            Ok(Some(name)) => warnings.push(format!("Цветовой профиль «{name}» переведён в sRGB")),
            Ok(None) => {}
            Err(e) => warnings.push(format!("Цветовой профиль не применён ({e}); картинка считается sRGB")),
        }
    }
    // Разрешение: тег TIFF (точки на дюйм) → как в документе (точек на сантиметр × 65536).
    if let Some(dpi) = resolution_of(path) {
        doc.resolution = ((dpi / 2.54) * 65536.0).round().max(1.0) as u32;
    } else {
        // В документе по умолчанию 96 точек на дюйм, у сведённой картинки — как у файла.
        doc.resolution = (96.0f64 / 2.54 * 65536.0).round() as u32;
    }
    Ok((doc, warnings))
}

/// Разрешение по тегу 282/283 (точек на дюйм).
fn resolution_of(path: &Path) -> Option<f64> {
    let mut dec = tiff::decoder::Decoder::new(BufReader::new(std::fs::File::open(path).ok()?)).ok()?;
    let x = dec.find_tag(tiff::tags::Tag::XResolution).ok().flatten()?.into_f64().ok()?;
    let y = dec.find_tag(tiff::tags::Tag::YResolution).ok().flatten()?.into_f64().ok()?;
    // Берём меньшее из двух: так документ не «печатается» крупнее, чем записано.
    Some(x.min(y)).filter(|v| *v >= 1.0 && v.is_finite())
}

/// Раздел слоёв из тега 37724, приведённый к порядку PSD.
struct LayerData {
    /// Тело `Layr`/`Lr16`/`Lr32` в старшем порядке (`8BPS`-совместимое).
    info: Vec<u8>,
    /// PSB: длины каналов и длинных блоков по 8 байт.
    big: bool,
    /// Глубина слоёв: 8, 16 или 32 бита.
    depth: u16,
}

fn block_sig(rest: &[u8], little: bool) -> bool {
    let Some(s) = rest.get(..4) else { return false };
    if little { s == b"MIB8" || s == b"46B8" } else { s == b"8BIM" || s == b"8B64" }
}

/// Сколько байт выравнивания идёт после блока до следующего блока или конца.
fn block_pad(rest: &[u8], end: usize, little: bool) -> usize {
    for pad in 0..=3 {
        let p = end + pad;
        if p == rest.len() || (p < rest.len() && block_sig(&rest[p..], little)) {
            return pad;
        }
    }
    0
}

fn be16(v: u16) -> [u8; 2] {
    v.to_be_bytes()
}
fn be32(v: u32) -> [u8; 4] {
    v.to_be_bytes()
}
fn be64(v: u64) -> [u8; 8] {
    v.to_be_bytes()
}

/// Чтение данных слоёв в порядке Intel.
struct Le<'a> {
    d: &'a [u8],
    p: usize,
}

impl<'a> Le<'a> {
    fn new(d: &'a [u8]) -> Self {
        Le { d, p: 0 }
    }

    fn rem(&self) -> usize {
        self.d.len() - self.p
    }

    fn take(&mut self, n: usize) -> Res<&'a [u8]> {
        let end = self.p.checked_add(n).ok_or("TIFF: длина данных слоёв переполнена")?;
        if end > self.d.len() {
            return Err(format!("TIFF: данные слоёв обрываются на {}", self.p).into());
        }
        let s = &self.d[self.p..end];
        self.p = end;
        Ok(s)
    }

    fn u8(&mut self) -> Res<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Res<u16> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Res<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u64(&mut self) -> Res<u64> {
        let b = self.take(8)?;
        Ok(u64::from_le_bytes(b.try_into()?))
    }

    fn i16(&mut self) -> Res<i16> {
        Ok(self.u16()? as i16)
    }

    fn i32(&mut self) -> Res<i32> {
        Ok(self.u32()? as i32)
    }

    fn rest(&mut self) -> &'a [u8] {
        let s = &self.d[self.p..];
        self.p = self.d.len();
        s
    }
}

fn span(top: i32, bottom: i32) -> usize {
    (i64::from(bottom) - i64::from(top)).max(0) as usize
}

/// Раздел слоёв из тега 37724. `Ok(None)` — данных слоёв нет (обычный TIFF или пустой блок).
fn layers_from_tag(tag: &[u8], w: u32, h: u32, warnings: &mut Vec<String>) -> Res<Option<LayerData>> {
    let (big, rest) = match tag.get(..36) {
        Some(s) if s == SIGNATURE => (false, &tag[36..]),
        Some(s) if s == SIGNATURE_PSB => (true, &tag[36..]),
        _ => return Err("нет подписи Adobe Photoshop Document Data Block".into()),
    };
    let little = match rest.get(..4) {
        Some(s) if s == b"MIB8" || s == b"46B8" => true,
        Some(s) if s == b"8BIM" || s == b"8B64" => false,
        _ => return Err("не 8BIM-блок в теге TIFF".into()),
    };
    let mut at = 0usize;
    let mut found: Option<(Vec<u8>, [u8; 4])> = None;
    while at + 8 <= rest.len() && block_sig(&rest[at..], little) {
        let mut key: [u8; 4] = rest[at + 4..at + 8].try_into()?;
        if little {
            key.reverse();
        }
        let long = big && LONG_KEYS.contains(&&key);
        let len_bytes = if long { 8 } else { 4 };
        let body_at = at + 8 + len_bytes;
        if body_at > rest.len() {
            return Err("тег TIFF обрывается на длине блока".into());
        }
        let len = if long {
            let raw: [u8; 8] = rest[at + 8..body_at].try_into()?;
            if little { u64::from_le_bytes(raw) } else { u64::from_be_bytes(raw) }
        } else {
            let raw: [u8; 4] = rest[at + 8..body_at].try_into()?;
            if little { u64::from(u32::from_le_bytes(raw)) } else { u64::from(u32::from_be_bytes(raw)) }
        };
        let end = read_layer_block(rest, key, len, body_at, big, little, &mut found)?;
        at = end + block_pad(rest, end, little);
    }
    let Some((info, key)) = found else {
        warnings.push(format!("в TIFF нет раздела слоёв {w}×{h} — открыто сведённым"));
        return Ok(None);
    };
    let depth = match &key {
        b"Lr16" => 16,
        b"Lr32" => 32,
        _ => 8,
    };
    Ok(Some(LayerData { info, big, depth }))
}

/// Разобрать один блок `Layr`/`Lr16`/`Lr32`: сохранить его данные и перейти к следующему.
fn read_layer_block(
    rest: &[u8],
    key: [u8; 4],
    len: u64,
    body_at: usize,
    big: bool,
    little: bool,
    found: &mut Option<(Vec<u8>, [u8; 4])>,
) -> Res<usize> {
    let end = body_at.checked_add(usize::try_from(len)?).ok_or("TIFF: длина раздела слоёв переполнена")?;
    let body = rest.get(body_at..end).ok_or("тег TIFF обрывается на данных слоёв")?;
    if matches!(&key, b"Layr" | b"Lr16" | b"Lr32") {
        let info = if little { transcode_layer_info(body, big)? } else { body.to_vec() };
        // Если в теге оказалось несколько разделов, `Layr` важнее прочих.
        let take = found.as_ref().map_or(true, |(_, k)| k != b"Layr" && key == *b"Layr");
        if take {
            *found = Some((info, key));
        }
    }
    Ok(end)
}

/// Перевести раздел слоёв из порядка Intel в старший (как в PSD), поле за полем.
/// Пиксели каналов и так лежат старшим байтом вперёд; меняются только счётчики строк RLE.
fn transcode_layer_info(data: &[u8], big: bool) -> Res<Vec<u8>> {
    let mut r = Le::new(data);
    let mut out = Vec::with_capacity(data.len());
    let count = r.i16()?;
    out.extend(be16(count as u16));
    let n = usize::from(count.unsigned_abs());
    struct Rec {
        chans: Vec<(i16, u64)>,
        height: usize,
        mask_height: usize,
    }
    let mut recs = Vec::with_capacity(n);
    for _ in 0..n {
        let top = r.i32()?;
        let left = r.i32()?;
        let bottom = r.i32()?;
        let right = r.i32()?;
        for v in [top, left, bottom, right] {
            out.extend(be32(v as u32));
        }
        let nch = r.u16()?;
        out.extend(be16(nch));
        let mut chans = Vec::with_capacity(usize::from(nch));
        for _ in 0..nch {
            let id = r.i16()?;
            let len = if big { r.u64()? } else { u64::from(r.u32()?) };
            out.extend(be16(id as u16));
            out.extend(if big { be64(len).to_vec() } else { be32(len as u32).to_vec() });
            chans.push((id, len));
        }
        let sig = r.take(4)?;
        let sig_be = match sig {
            b"MIB8" => b"8BIM".as_slice(),
            b"46B8" => b"8B64".as_slice(),
            s if s == b"8BIM" || s == b"8B64" => s,
            _ => return Err("слой без подписи 8BIM".into()),
        };
        out.extend(sig_be);
        let mut key: [u8; 4] = r.take(4)?.try_into()?;
        key.reverse();
        out.extend(key);
        out.extend(r.take(4)?); // непрозрачность, обтравка, признаки, выравнивание
        let extra_len = r.u32()? as usize;
        let extra = r.take(extra_len)?;
        let (extra_be, mask_height) = transcode_extra(extra, big)?;
        out.extend(be32(extra_be.len() as u32));
        out.extend(&extra_be);
        recs.push(Rec { chans, height: span(top, bottom), mask_height });
    }
    for rec in recs {
        for (id, len) in rec.chans {
            if len == 0 {
                continue;
            }
            let data = r.take(usize::try_from(len)?)?;
            let rows = if id == -2 { rec.mask_height } else { rec.height };
            out.extend(transcode_channel(data, rows, big)?);
        }
    }
    out.extend(r.rest());
    Ok(out)
}

/// Дополнительные данные записи слоя: маска, диапазоны, имя и блоки `luni`/`lsct`.
fn transcode_extra(extra: &[u8], big: bool) -> Res<(Vec<u8>, usize)> {
    let mut r = Le::new(extra);
    let mut out = Vec::with_capacity(extra.len());
    let mask_len = r.u32()? as usize;
    let mask = r.take(mask_len)?;
    let mut new_mask = mask.to_vec();
    let mut mask_height = 0;
    if mask_len >= 18 {
        for k in 0..4 {
            let v = i32::from_le_bytes(mask[k * 4..k * 4 + 4].try_into()?);
            new_mask[k * 4..k * 4 + 4].copy_from_slice(&v.to_be_bytes());
        }
        let top = i32::from_be_bytes(new_mask[0..4].try_into()?);
        let bottom = i32::from_be_bytes(new_mask[8..12].try_into()?);
        mask_height = span(top, bottom);
    }
    out.extend(be32(mask_len as u32));
    out.extend(&new_mask);
    let ranges_len = r.u32()? as usize;
    let ranges = r.take(ranges_len)?;
    out.extend(be32(ranges_len as u32));
    // Диапазоны наложения Photoshop пишет одними и теми же байтами в обоих порядках.
    out.extend(ranges);
    let name_len = usize::from(r.u8()?);
    let name = r.take(name_len)?;
    out.push(name_len as u8);
    out.extend(name);
    let total = 1 + name_len;
    let pad = (4 - total % 4) % 4;
    for _ in 0..pad {
        out.push(0);
    }
    r.take(pad)?; // пропустить выравнивание имени в исходных данных
    while r.rem() >= 12 {
        let sig = r.take(4)?;
        if sig != b"MIB8" && sig != b"46B8" && sig != b"8BIM" && sig != b"8B64" {
            break;
        }
        let mut key: [u8; 4] = r.take(4)?.try_into()?;
        key.reverse();
        let long = big && LONG_KEYS.contains(&&key);
        let len = if long { r.u64()? } else { u64::from(r.u32()?) };
        let body = r.take(usize::try_from(len)?)?;
        let data = match &key {
            b"luni" => Some(transcode_unicode(body)?),
            b"lsct" | b"lsdk" => Some(transcode_section(body)?),
            // Остальные блоки для дерева слоёв не нужны; их содержимое может быть
            // в порядке Intel, поэтому в синтетический PSD они не переносятся.
            _ => None,
        };
        if let Some(d) = data {
            push_block(&mut out, key, &d);
        }
        r.p += block_pad(extra, r.p, true);
    }
    Ok((out, mask_height))
}

/// Строка Photoshop: u32 длина в символах, затем UTF-16.
fn transcode_unicode(body: &[u8]) -> Res<Vec<u8>> {
    let mut r = Le::new(body);
    let n = usize::try_from(r.u32()?).map_err(|_| "TIFF: слишком длинное имя слоя")?;
    let need = n.checked_mul(2).ok_or("TIFF: длина имени слоя переполнена")?;
    let units = r.take(need)?;
    let mut out = Vec::with_capacity(body.len());
    out.extend(be32(n as u32));
    for c in units.chunks_exact(2) {
        out.extend(u16::from_le_bytes([c[0], c[1]]).to_be_bytes());
    }
    out.extend(r.rest());
    Ok(out)
}

/// `lsct`/`lsdk`: тип раздела, затем подпись, режим и (у некоторых версий) число.
fn transcode_section(body: &[u8]) -> Res<Vec<u8>> {
    let mut r = Le::new(body);
    let mut out = Vec::with_capacity(body.len());
    out.extend(be32(r.u32()?));
    if r.rem() >= 8 {
        let sig = r.take(4)?;
        let sig_be = match sig {
            b"MIB8" => b"8BIM".as_slice(),
            b"46B8" => b"8B64".as_slice(),
            s => s,
        };
        out.extend(sig_be);
        let mut key: [u8; 4] = r.take(4)?.try_into()?;
        key.reverse();
        out.extend(key);
    }
    if r.rem() >= 4 {
        out.extend(be32(r.u32()?));
    }
    out.extend(r.rest());
    Ok(out)
}

/// Блок дополнительных данных в том виде, как его читает PSD: длина включает выравнивание.
fn push_block(out: &mut Vec<u8>, key: [u8; 4], data: &[u8]) {
    out.extend(b"8BIM");
    out.extend(key);
    let mut d = data.to_vec();
    if d.len() % 2 != 0 {
        d.push(0);
    }
    out.extend(be32(d.len() as u32));
    out.extend(d);
}

/// Канал слоя: поле сжатия и счётчики строк RLE (порядок контейнера), данные — как есть.
fn transcode_channel(data: &[u8], rows: usize, big: bool) -> Res<Vec<u8>> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    if data.len() < 2 {
        return Err("TIFF: канал слоя короче поля сжатия".into());
    }
    let comp = u16::from_le_bytes([data[0], data[1]]);
    let mut out = Vec::with_capacity(data.len());
    out.extend(comp.to_be_bytes());
    let mut at = 2usize;
    if comp == 1 {
        let cb = if big { 4 } else { 2 };
        let need = rows.saturating_mul(cb);
        let end = at.checked_add(need).ok_or("TIFF: счётчики строк RLE переполнены")?;
        if end > data.len() {
            return Err("TIFF: счётчики строк RLE обрываются".into());
        }
        while at < end {
            if big {
                out.extend(u32::from_le_bytes(data[at..at + 4].try_into()?).to_be_bytes());
                at += 4;
            } else {
                out.extend(u16::from_le_bytes(data[at..at + 2].try_into()?).to_be_bytes());
                at += 2;
            }
        }
    }
    out.extend(&data[at..]);
    if out.len() != data.len() {
        return Err("TIFF: перестановка байтов изменила длину канала".into());
    }
    Ok(out)
}

/// Собрать PSD без сведённой картинки: заголовок, пустые ресурсы и раздел слоёв из тега.
/// Чтение PSD слои берёт из раздела, а сведённую картинку не трогает.
fn psd_without_composite(info: &[u8], w: u32, h: u32, big: bool, depth: u16, gray: bool) -> Vec<u8> {
    let mut p = Vec::with_capacity(64 + info.len());
    p.extend(b"8BPS");
    p.extend((if big { 2u16 } else { 1 }).to_be_bytes());
    p.extend([0u8; 6]);
    p.extend(4u16.to_be_bytes()); // R, G, B, альфа
    p.extend(h.to_be_bytes());
    p.extend(w.to_be_bytes());
    p.extend(depth.to_be_bytes());
    p.extend((if gray { 1u16 } else { 3 }).to_be_bytes());
    p.extend(0u32.to_be_bytes()); // данные цветового режима
    p.extend(0u32.to_be_bytes()); // ресурсы
    let len_bytes = if big { 8 } else { 4 };
    let section = len_bytes + info.len() as u64 + 4;
    if big {
        p.extend(section.to_be_bytes());
        p.extend((info.len() as u64).to_be_bytes());
    } else {
        p.extend((section as u32).to_be_bytes()); // раздел слоёв и масок
        p.extend((info.len() as u32).to_be_bytes());
    }
    p.extend(info);
    p.extend(0u32.to_be_bytes()); // общая маска
    p
}

// ---- для проверок ----

#[cfg(test)]
mod tests {
    use super::*;

    fn le16(out: &mut Vec<u8>, v: u16) {
        out.extend(v.to_le_bytes());
    }

    fn le32(out: &mut Vec<u8>, v: u32) {
        out.extend(v.to_le_bytes());
    }

    fn le_i32(out: &mut Vec<u8>, v: i32) {
        out.extend(v.to_le_bytes());
    }

    /// Раздел `Layr` в порядке Intel: два пикселя в ряд, альфа сжата RLE.
    fn little_layer_info() -> Vec<u8> {
        let mut b = Vec::new();
        le16(&mut b, 1); // слой
        for v in [0, 0, 2, 2] {
            le_i32(&mut b, v);
        }
        le16(&mut b, 4);
        // Каналы: альфа RLE (12 байт), затем R, G, B без сжатия (по 6).
        for (id, len) in [(-1i16, 12u32), (0, 6), (1, 6), (2, 6)] {
            le16(&mut b, id as u16);
            le32(&mut b, len);
        }
        b.extend(b"MIB8");
        b.extend(b"mron"); // norm задом наперёд
        b.extend([255, 0, 0, 0]); // непрозрачность, обтравка, признаки, выравнивание
        let mut extra = Vec::new();
        le32(&mut extra, 0); // маска
        le32(&mut extra, 0); // диапазоны наложения
        extra.push(5);
        extra.extend(b"Layer");
        extra.extend([0, 0]); // Pascal до 4 байт
        let mut luni = Vec::new();
        le32(&mut luni, 4);
        for c in "Слой".encode_utf16() {
            luni.extend(c.to_le_bytes());
        }
        extra.extend(b"MIB8"); // подпись блока в порядке Intel
        extra.extend(b"inul"); // luni задом наперёд
        le32(&mut extra, luni.len() as u32);
        extra.extend(luni);
        le32(&mut b, extra.len() as u32);
        b.extend(extra);
        // Данные каналов в том же порядке, что длины выше.
        b.extend([1, 0]); // сжатие RLE
        b.extend([3, 0, 3, 0]); // длины строк
        b.extend([1, 255, 255, 1, 255, 255]);
        for plane in [[255u8, 0, 0, 255], [0, 255, 0, 0], [0, 0, 255, 0]] {
            b.extend([0, 0]);
            b.extend(plane);
        }
        while b.len() % 4 != 0 {
            b.push(0);
        }
        b
    }

    /// Раздел `Lr16` в порядке Intel: по два байта на отсчёт, данные старшим вперёд.
    fn little_layer_info16() -> Vec<u8> {
        let mut b = Vec::new();
        le16(&mut b, 1);
        for v in [0, 0, 2, 2] {
            le_i32(&mut b, v);
        }
        le16(&mut b, 4);
        for id in [-1i16, 0, 1, 2] {
            le16(&mut b, id as u16);
            le32(&mut b, 10); // сжатие + 4 отсчёта по 2 байта
        }
        b.extend(b"MIB8");
        b.extend(b"mron");
        b.extend([255, 0, 0, 0]);
        let mut extra = Vec::new();
        le32(&mut extra, 0);
        le32(&mut extra, 0);
        extra.push(5);
        extra.extend(b"Layer");
        extra.extend([0, 0]);
        le32(&mut b, extra.len() as u32);
        b.extend(extra);
        b.extend([0, 0]); // альфа: без сжатия
        for _ in 0..4 {
            b.extend(65535u16.to_be_bytes());
        }
        for plane in [[65535u16, 0, 0, 65535], [0, 65535, 0, 0], [0, 0, 65535, 0]] {
            b.extend([0, 0]);
            for v in plane {
                b.extend(v.to_be_bytes());
            }
        }
        while b.len() % 4 != 0 {
            b.push(0);
        }
        b
    }

    /// Раздел `Lr32` в порядке Intel: те же два пикселя, но отсчёты — float32.
    fn little_layer_info32() -> Vec<u8> {
        let mut b = Vec::new();
        le16(&mut b, 1);
        for v in [0, 0, 2, 2] {
            le_i32(&mut b, v);
        }
        le16(&mut b, 4);
        for id in [-1i16, 0, 1, 2] {
            le16(&mut b, id as u16);
            le32(&mut b, 18); // сжатие + 4 отсчёта по 4 байта
        }
        b.extend(b"MIB8");
        b.extend(b"mron");
        b.extend([255, 0, 0, 0]);
        let mut extra = Vec::new();
        le32(&mut extra, 0);
        le32(&mut extra, 0);
        extra.push(5);
        extra.extend(b"Layer");
        extra.extend([0, 0]);
        le32(&mut b, extra.len() as u32);
        b.extend(extra);
        for plane in [[1.0f32, 1.0, 1.0, 1.0], [1.0, 0.0, 0.0, 1.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 1.0]] {
            b.extend([0, 0]); // без сжатия
            for v in plane {
                b.extend(v.to_be_bytes());
            }
        }
        while b.len() % 4 != 0 {
            b.push(0);
        }
        b
    }

    #[test]
    fn signature_length_is_36() {
        assert_eq!(super::SIGNATURE.len(), 36);
        assert_eq!(super::SIGNATURE_PSB.len(), 36);
    }

    #[test]
    fn intel_order_layers_are_read_not_merged() {
        let body = little_layer_info();
        let mut tag = SIGNATURE.to_vec();
        tag.extend(b"MIB8");
        tag.extend(b"ryaL");
        tag.extend((body.len() as u32).to_le_bytes());
        tag.extend(&body);
        let mut warnings = Vec::new();
        let data = layers_from_tag(&tag, 2, 2, &mut warnings).expect("слои из тега").expect("раздел есть");
        assert!(!data.big);
        assert_eq!(data.depth, 8);
        assert!(data.info.windows(8).any(|w| w == b"8BIMluni"), "в слоях нет luni: {:?}", data.info);
        let synthetic = psd_without_composite(&data.info, 2, 2, data.big, data.depth, false);
        let doc = psd::load_bytes(&synthetic).expect("PSD из данных слоёв");
        assert_eq!(doc.layers.len(), 1);
        assert_eq!(doc.layers[0].name, "Слой");
        let px = doc.layers[0].pixels.read_rect(0, 0, 2, 2);
        assert_eq!(px[0][3], 32768, "альфа первого пикселя");
        assert!(px[0][0] > 20000 && px[0][1] < 1000, "первый пиксель красный: {px:?}");
        assert!(px[2][2] > 20000, "третий пиксель синий: {px:?}");
    }

    #[test]
    fn intel_order_16bit_layers_are_read() {
        let body = little_layer_info16();
        let mut tag = SIGNATURE.to_vec();
        tag.extend(b"MIB8");
        tag.extend(b"61rL"); // Lr16 задом наперёд
        tag.extend((body.len() as u32).to_le_bytes());
        tag.extend(&body);
        let mut warnings = Vec::new();
        let data = layers_from_tag(&tag, 2, 2, &mut warnings).expect("слои из тега").expect("раздел есть");
        assert_eq!(data.depth, 16);
        let synthetic = psd_without_composite(&data.info, 2, 2, data.big, data.depth, false);
        let doc = psd::load_bytes(&synthetic).expect("PSD 16 бит из данных слоёв");
        assert_eq!(doc.layers.len(), 1);
        assert_eq!(doc.layers[0].name, "Layer");
        let px = doc.layers[0].pixels.read_rect(0, 0, 2, 2);
        assert_eq!(px[0][3], 32768);
        assert!(px[0][0] > 20000, "первый пиксель красный: {px:?}");
    }

    #[test]
    fn intel_order_32bit_layers_are_read() {
        let body = little_layer_info32();
        let mut tag = SIGNATURE.to_vec();
        tag.extend(b"MIB8");
        tag.extend(b"23rL"); // Lr32 задом наперёд
        tag.extend((body.len() as u32).to_le_bytes());
        tag.extend(&body);
        let mut warnings = Vec::new();
        let data = layers_from_tag(&tag, 2, 2, &mut warnings).expect("слои из тега").expect("раздел есть");
        assert_eq!(data.depth, 32);
        let synthetic = psd_without_composite(&data.info, 2, 2, data.big, data.depth, false);
        let doc = psd::load_bytes(&synthetic).expect("PSD 32 бита приведён к 16");
        assert_eq!(doc.layers.len(), 1);
        let px = doc.layers[0].pixels.read_rect(0, 0, 2, 2);
        assert_eq!(px[0][3], 32768);
        assert!(px[0][0] > 20000 && px[0][1] < 1000, "первый пиксель красный: {px:?}");
        assert!(px[1][1] > 20000 && px[1][0] < 1000, "второй пиксель зелёный: {px:?}");
        assert!(px[2][2] > 20000, "третий пиксель синий: {px:?}");
    }

    #[test]
    fn tiff_save_marks_srgb_and_foreign_icc_is_converted() {
        let dir = std::env::temp_dir().join(format!("gs-tiff-color-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // 1) Наш TIFF: тег 34675 с sRGB, чтение возвращает те же цвета
        let mut doc = Document::new(2, 1);
        doc.layers.clear();
        let mut l = Layer::new("p");
        l.pixels.set(0, 0, paint_core::pixel::from_rgba8([200, 150, 130, 255]));
        l.pixels.set(1, 0, paint_core::pixel::from_rgba8([128, 128, 128, 255]));
        doc.layers.push(l);
        let path = dir.join("ours.tiff");
        save(&doc, &path, psd::SaveOptions::default()).expect("TIFF saved");
        let mut dec = tiff::decoder::Decoder::new(BufReader::new(std::fs::File::open(&path).unwrap())).unwrap();
        let icc = dec.find_tag(tiff::tags::Tag::Unknown(34675)).ok().flatten().and_then(|v| v.into_u8_vec().ok());
        assert!(icc.is_some_and(|v| v.len() >= 128), "в нашем TIFF нет тега 34675");
        let (back, _) = load(&path).expect("TIFF loaded");
        let got = paint_core::pixel::to_rgba8(back.layers[0].pixels.get(0, 0));
        assert!((got[0] as i32 - 200).abs() <= 1 && (got[2] as i32 - 130).abs() <= 1, "sRGB TIFF поплыл: {got:?}");
        // 2) Чужой TIFF с Display P3: подменяем байты профиля внутри нашего файла (длина та же — добиваем нулями)
        let own = paint_core::color::srgb_icc();
        let p3 = moxcms::ColorProfile::new_display_p3().encode().unwrap();
        assert!(p3.len() <= own.len(), "P3 ICC длиннее нашего sRGB");
        let mut p3icc = p3.clone();
        p3icc.resize(own.len(), 0);
        let mut raw = std::fs::read(&path).unwrap();
        let pos = raw.windows(own.len()).position(|w| w == own.as_slice()).expect("не нашли свой ICC в TIFF");
        raw[pos..pos + own.len()].copy_from_slice(&p3icc);
        let p3path = dir.join("p3.tiff");
        std::fs::write(&p3path, &raw).unwrap();        let (d, notes) = load(&p3path).expect("P3 TIFF loaded");
        assert!(notes.iter().any(|n| n.contains("sRGB")), "нет замечания о профиле: {notes:?}");
        let c0 = paint_core::pixel::to_rgba8(d.layers[0].pixels.get(0, 0));
        assert_ne!(&c0[..3], &[200u8, 150, 130][..], "P3-цвета должны измениться");
        let c1 = paint_core::pixel::to_rgba8(d.layers[0].pixels.get(1, 0));
        assert!((c1[0] as i32 - 128).abs() <= 2, "серый поплыл: {c1:?}");
        std::fs::remove_dir_all(dir).ok();
    }
}