//! Чтение и запись картинок.
//!
//! Пиксели при чтении приводятся к sRGB: встроенный профиль ICC (или гамма PNG/QOI) применяется
//! один раз на входе (см. `crate::color`). Файлы без профиля и sRGB-профили не трогаются.

use crate::color::{self, ColorSpace, Source};
use std::fs::File;
use std::io::BufWriter;
use std::path::{Path, PathBuf};

/// Временный файл рядом с `path` (`имя.расширение.tmp`).
fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(".tmp");
    path.with_file_name(name)
}

/// Подменить `path` готовым временным файлом: сначала данные — на диск (`sync_all`), потом
/// переименование. Сбой или пропажа питания посреди записи оставляют прежний файл целым.
pub fn replace_with(tmp: &Path, path: &Path) -> std::io::Result<()> {
    // открыть для записи: в Windows сброс на диск (FlushFileBuffers) без права записи — «Доступ
    // запрещён» (os error 5), и сохранение не проходило (с 0.9.13 до 1.0.22; найдено самопроверкой)
    std::fs::OpenOptions::new().write(true).open(tmp)?.sync_all()?;
    std::fs::rename(tmp, path)?;
    #[cfg(unix)]
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        // и сама запись о переименовании — тоже на диск
        let _ = File::open(dir).and_then(|d| d.sync_all());
    }
    Ok(())
}

/// Записать файл целиком так, что прежний не пострадает при сбое (`replace_with`).
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = tmp_path(path);
    std::fs::write(&tmp, bytes)?;
    replace_with(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

/// Zlib-поток без сжатия (stored-блоки) + контрольная сумма Adler-32: для чанка iCCP.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 16);
    out.extend([0x78, 0x01]); // deflate, 32K окно, без словаря; проверка FCHECK верна для 0x7801
    let mut pos = 0usize;
    loop {
        let n = (data.len() - pos).min(65535);
        let last = pos + n >= data.len();
        out.push(if last { 1 } else { 0 });
        let len = n as u16;
        out.extend(len.to_le_bytes());
        out.extend((!len).to_le_bytes());
        out.extend_from_slice(&data[pos..pos + n]);
        pos += n;
        if last {
            break;
        }
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    out.extend(((b << 16) | a).to_be_bytes());
    out
}

/// Записать чанк iCCP до данных изображения (PNG 0.17 сам ICC не пишет).
fn write_iccp_chunk<W: std::io::Write>(w: &mut png::Writer<W>, icc: &[u8]) -> Result<(), png::EncodingError> {
    let mut data = Vec::with_capacity(icc.len() + 32);
    data.extend_from_slice(b"Display P3");
    data.push(0); // конец имени профиля
    data.push(0); // метод сжатия: deflate
    data.extend(zlib_stored(icc));
    w.write_chunk(png::chunk::ChunkType(*b"iCCP"), &data)
}

fn write_png_with_space<W: std::io::Write>(w: W, width: u32, height: u32, rgba: &[u8], space: ColorSpace) -> Result<(), Box<dyn std::error::Error>> {
    let mut enc = png::Encoder::new(w, width, height);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    if space == ColorSpace::Srgb {
        // 色域标记：写明是 sRGB，避免其他软件把 8 位数据当成自己的工作空间解释
        enc.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    }
    let mut writer = enc.write_header()?;
    if space != ColorSpace::Srgb {
        write_iccp_chunk(&mut writer, &space.icc())?;
    }
    writer.write_image_data(rgba)?;
    Ok(())
}

pub fn save_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), Box<dyn std::error::Error>> {
    save_png_space(path, width, height, rgba, ColorSpace::Srgb)
}

pub fn save_png_space(path: &Path, width: u32, height: u32, rgba: &[u8], space: ColorSpace) -> Result<(), Box<dyn std::error::Error>> {
    write_png_with_space(BufWriter::new(File::create(path)?), width, height, rgba, space)
}

/// Прочитать PNG как RGBA по 8 бит (палитра и серый разворачиваются).
pub fn load_png(path: &Path) -> Result<(u32, u32, Vec<u8>), Box<dyn std::error::Error>> {
    decode_png(&std::fs::read(path)?)
}

/// Результат декодирования плоской картинки: пиксели уже приведены к sRGB.
pub struct Decoded {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Имя профиля, из которого переведены пиксели (`None` — уже sRGB или профиля не было).
    pub color_from: Option<String>,
    /// Профиль был, но не прочитался: пиксели оставлены как есть (считаются sRGB).
    pub color_error: Option<String>,
}

impl Decoded {
    /// Замечание для списка заметок открытия (русский — как остальные заметки форматов).
    pub fn color_note(&self) -> Option<String> {
        if let Some(n) = &self.color_from {
            return Some(format!("Цветовой профиль «{n}» переведён в sRGB"));
        }
        self.color_error.as_ref().map(|e| format!("Цветовой профиль не применён ({e}); картинка считается sRGB"))
    }
}

/// Привести RGBA8 к sRGB по источнику профиля.
fn to_srgb(width: u32, height: u32, mut rgba: Vec<u8>, src: Source) -> Decoded {
    match color::apply8(&mut rgba, &src) {
        Ok(from) => Decoded { width, height, rgba, color_from: from, color_error: None },
        Err(e) => Decoded { width, height, rgba, color_from: None, color_error: Some(e) },
    }
}

/// Буфер под картинку PNG — только если размер правдоподобен: не больше 2^29 точек и не больше,
/// чем могут дать сжатые данные (Deflate — до ~1032:1). Иначе испорченный заголовок требует
/// гигабайты (в Windows это сразу падение программы).
fn png_buffer<R: std::io::Read>(reader: &png::Reader<R>, data_len: usize) -> Res<Vec<u8>> {
    let info = reader.info();
    let need = reader.output_buffer_size();
    if info.width as u64 * info.height as u64 > 1 << 29 || need > data_len.saturating_mul(1100).saturating_add(1 << 16) {
        return Err(format!("PNG: неверный размер {}×{}", info.width, info.height).into());
    }
    Ok(vec![0; need])
}

/// Прочитать JPEG как RGBA по 8 бит.
pub fn load_jpeg(path: &Path) -> Result<(u32, u32, Vec<u8>), Box<dyn std::error::Error>> {
    let data = std::fs::read(path)?;
    decode_jpeg_ex(&data).map(|d| (d.width, d.height, d.rgba))
}

/// JPEG из памяти: применить встроенный ICC (APP2), если он есть.
fn decode_jpeg_ex(data: &[u8]) -> Res<Decoded> {
    let opts = zune_core::options::DecoderOptions::default().jpeg_set_out_colorspace(zune_core::colorspace::ColorSpace::RGBA);
    let mut dec = zune_jpeg::JpegDecoder::new_with_options(data, opts);
    let pixels = dec.decode()?;
    let (w, h) = dec.dimensions().ok_or("JPEG: нет размеров")?;
    let src = match dec.icc_profile() {
        Some(icc) if !icc.is_empty() => Source::Icc(icc),
        _ => Source::Srgb,
    };
    Ok(to_srgb(w as u32, h as u32, pixels, src))
}

type Image = (u32, u32, Vec<u8>);
type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// Расширения плоских картинок, которые программа открывает и сохраняет.
pub const IMAGE_EXTS: [&str; 9] = ["png", "jpg", "jpeg", "bmp", "tga", "tif", "tiff", "webp", "qoi"];

/// Прочитать картинку по расширению (RGBA по 8 бит без предумножения).
pub fn load_image(path: &Path) -> Res<Image> {
    load_image_ex(path).map(|d| (d.width, d.height, d.rgba))
}

/// Прочитать картинку по расширению вместе со сведениями о применённом цветовом профиле.
pub fn load_image_ex(path: &Path) -> Res<Decoded> {
    match path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("jpg") | Some("jpeg") => decode_jpeg_ex(&std::fs::read(path)?),
        Some("bmp") => Ok(decode_bmp_ex(&std::fs::read(path)?)?),
        Some("tga") => {
            let (w, h, rgba) = decode_tga(&std::fs::read(path)?)?;
            Ok(to_srgb(w, h, rgba, Source::Srgb))
        }
        Some("tif") | Some("tiff") => load_tiff_ex(path),
        Some("webp") => load_webp_ex(path),
        Some("qoi") => Ok(decode_qoi_ex(&std::fs::read(path)?)?),
        _ => decode_png_ex(&std::fs::read(path)?),
    }
}

/// Прочитать картинку из байтов по первым байтам (PNG, JPEG, WebP, BMP, QOI) — для текстур моделей.
pub fn decode_image(data: &[u8]) -> Res<Image> {
    decode_image_ex(data).map(|d| (d.width, d.height, d.rgba))
}

/// То же, что `decode_image`, но с замечанием о применённом цветовом профиле.
pub fn decode_image_ex(data: &[u8]) -> Res<Decoded> {
    if data.starts_with(b"\x89PNG") {
        decode_png_ex(data)
    } else if data.starts_with(&[0xFF, 0xD8]) {
        decode_jpeg_ex(data)
    } else if data.len() > 12 && &data[0..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        decode_webp_ex(data)
    } else if data.starts_with(b"BM") {
        Ok(decode_bmp_ex(data)?)
    } else if data.starts_with(b"qoif") {
        Ok(decode_qoi_ex(data)?)
    } else {
        Err("картинка неизвестного вида".into())
    }
}

/// Сохранить картинку по расширению: PNG, JPEG (92), BMP, TGA, TIFF, WebP (без потерь), QOI.
/// В файл пишутся пиксели в пространстве sRGB.
pub fn save_image(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Res<()> {
    save_image_space(path, width, height, rgba, ColorSpace::Srgb)
}

/// То же, но пиксели sRGB переводятся в выбранное пространство (`space`) и файл помечается
/// профилем ICC там, где формат это позволяет (PNG, JPEG, TIFF, WebP, BMP).
pub fn save_image_space(path: &Path, width: u32, height: u32, rgba: &[u8], space: ColorSpace) -> Res<()> {
    // пишется во временный файл, потом подменяет прежний (сбой не портит старый экспорт)
    let tmp = tmp_path(path);
    let ext = path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase());
    let owned;
    let data = if space == ColorSpace::Srgb {
        rgba
    } else {
        let mut v = rgba.to_vec();
        color::convert_rgba8(&mut v, space)?;
        owned = v;
        &owned[..]
    };
    let r = save_image_as(&tmp, ext.as_deref(), width, height, data, space).and_then(|_| Ok(replace_with(&tmp, path)?));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

fn save_image_as(path: &Path, ext: Option<&str>, width: u32, height: u32, rgba: &[u8], space: ColorSpace) -> Res<()> {
    match ext {
        Some("jpg") | Some("jpeg") => save_jpeg_space(path, width, height, rgba, 92, space),
        Some("bmp") => Ok(std::fs::write(path, encode_bmp_space(width, height, rgba, space))?),
        Some("tga") => Ok(std::fs::write(path, encode_tga(width, height, rgba))?),
        Some("tif") | Some("tiff") => save_tiff_space(path, width, height, rgba, space),
        Some("webp") => save_webp_space(path, width, height, rgba, space),
        Some("qoi") => Ok(std::fs::write(path, encode_qoi(width, height, rgba))?),
        _ => save_png_space(path, width, height, rgba, space),
    }
}

/// Быстро сохранить серый+альфа NSG-отпечаток (PNG `GrayscaleAlpha`, без `fsync`):
/// каждая кисть импорта сохраняет до двух таких файлов, дисковый сброс на каждый файл
/// растягивал импорт сотен кистей на десятки секунд.
pub fn save_gray_alpha_png_fast(path: &Path, width: u32, height: u32, ga: &[u8]) -> Res<()> {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut name = path.file_name().map(|n| n.to_os_string()).unwrap_or_default();
    name.push(format!(".{}.{}.tmp", std::process::id(), seq));
    let tmp = path.with_file_name(name);
    let r = (|| -> Result<(), Box<dyn std::error::Error>> {
        let mut enc = png::Encoder::new(BufWriter::new(File::create(&tmp)?), width, height);
        enc.set_color(png::ColorType::GrayscaleAlpha);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_compression(png::Compression::Fast);
        enc.write_header()?.write_image_data(ga)?;
        Ok(())
    })();
    let r = r.and_then(|_| Ok(std::fs::rename(&tmp, path)?));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// PNG в память (sRGB).
pub fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Res<Vec<u8>> {
    encode_png_space(width, height, rgba, ColorSpace::Srgb)
}

/// PNG в память с выбранным цветовым пространством: для sRGB пишется чанк sRGB,
/// для Display P3 — чанк iCCP с профилем P3.
pub fn encode_png_space(width: u32, height: u32, rgba: &[u8], space: ColorSpace) -> Res<Vec<u8>> {
    let mut out = Vec::new();
    write_png_with_space(&mut out, width, height, rgba, space)?;
    Ok(out)
}

/// PNG из памяти.
pub fn decode_png(data: &[u8]) -> Res<Image> {
    decode_png_ex(data).map(|d| (d.width, d.height, d.rgba))
}

/// Цветовой источник PNG по его чанкам (приоритет по спецификации: iCCP → sRGB → gAMA).
fn png_source(info: &png::Info) -> Source {
    if let Some(icc) = &info.icc_profile {
        if icc.len() >= 128 {
            return Source::Icc(icc.to_vec());
        }
    }
    if info.srgb.is_some() {
        return Source::Srgb;
    }
    if let Some(g) = info.source_gamma {
        let file_gamma = g.into_value();
        if file_gamma.is_finite() && file_gamma > 0.0 {
            // 0.45455 (≈1/2.2) — обычная «sRGB-подобная» метка; такие файлы не трогаем
            if (file_gamma - 0.45455).abs() < 0.01 {
                return Source::Srgb;
            }
            // gAMA хранит гамму файла; показатель декодирования = 1 / гамма (линейный = 1.0 → 1.0)
            return Source::Gamma(1.0 / file_gamma);
        }
    }
    Source::Srgb
}

/// PNG из памяти: развернуть палитру/серый, применить встроенный профиль (iCCP/sRGB/gAMA).
pub fn decode_png_ex(data: &[u8]) -> Res<Decoded> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(data));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = dec.read_info()?;
    let src = png_source(reader.info());
    let mut buf = png_buffer(&reader, data.len())?;
    let info = reader.next_frame(&mut buf)?;
    buf.truncate(info.buffer_size());
    let rgba = expand(info.color_type, buf)?;
    Ok(to_srgb(info.width, info.height, rgba, src))
}

fn expand(color: png::ColorType, buf: Vec<u8>) -> Res<Vec<u8>> {
    Ok(match color {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.chunks(3).flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf.chunks(2).flat_map(|c| [c[0], c[0], c[0], c[1]]).collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|&v| [v, v, v, 255]).collect(),
        png::ColorType::Indexed => return Err("палитра не развёрнута".into()),
    })
}

/// BMP: 32 бита с альфой (заголовок BITMAPV4, маски каналов), строки сверху вниз.
pub fn encode_bmp(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    encode_bmp_space(width, height, rgba, ColorSpace::Srgb)
}

/// BMP с выбранным пространством: для sRGB — прежний BITMAPV4HEADER, для Display P3 —
/// BITMAPV5HEADER со встроенным профилем ICC (CSType = PROFILE_EMBEDDED).
pub fn encode_bmp_space(width: u32, height: u32, rgba: &[u8], space: ColorSpace) -> Vec<u8> {
    let data_len = width * height * 4;
    if space == ColorSpace::Srgb {
        let mut out = Vec::with_capacity(122 + data_len as usize);
        out.extend(b"BM");
        out.extend((122 + data_len).to_le_bytes());
        out.extend([0u8; 4]);
        out.extend(122u32.to_le_bytes());
        out.extend(108u32.to_le_bytes());
        out.extend((width as i32).to_le_bytes());
        out.extend((-(height as i32)).to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(32u16.to_le_bytes());
        out.extend(3u32.to_le_bytes()); // BI_BITFIELDS
        out.extend(data_len.to_le_bytes());
        out.extend(2835u32.to_le_bytes());
        out.extend(2835u32.to_le_bytes());
        out.extend([0u8; 8]);
        for m in [0x00ff_0000u32, 0x0000_ff00, 0x0000_00ff, 0xff00_0000] {
            out.extend(m.to_le_bytes());
        }
        out.extend(b"BGRs");
        out.extend([0u8; 48]);
        for p in rgba.chunks(4) {
            out.extend([p[2], p[1], p[0], p[3]]);
        }
        return out;
    }
    let icc = space.icc();
    let data_off = 14usize + 124;
    let icc_off = data_off + data_len as usize;
    let total = icc_off + icc.len();
    let mut out = Vec::with_capacity(total);
    out.extend(b"BM");
    out.extend((total as u32).to_le_bytes());
    out.extend([0u8; 4]);
    out.extend((data_off as u32).to_le_bytes());
    // BITMAPV5HEADER, 124 байта
    out.extend(124u32.to_le_bytes());
    out.extend((width as i32).to_le_bytes());
    out.extend((-(height as i32)).to_le_bytes());
    out.extend(1u16.to_le_bytes());
    out.extend(32u16.to_le_bytes());
    out.extend(3u32.to_le_bytes()); // BI_BITFIELDS
    out.extend(data_len.to_le_bytes());
    out.extend(2835u32.to_le_bytes());
    out.extend(2835u32.to_le_bytes());
    out.extend([0u8; 8]);
    for m in [0x00ff_0000u32, 0x0000_ff00, 0x0000_00ff, 0xff00_0000] {
        out.extend(m.to_le_bytes());
    }
    out.extend(0x4D42_4544u32.to_le_bytes()); // 'MBED' = PROFILE_EMBEDDED
    out.extend([0u8; 36]); // концы цветовых координат
    out.extend([0u8; 12]); // гамма R/G/B
    out.extend(0u32.to_le_bytes()); // намерение рендеринга
    out.extend((icc_off as u32).to_le_bytes()); // смещение профиля от начала файла
    out.extend((icc.len() as u32).to_le_bytes());
    out.extend(0u32.to_le_bytes()); // резерв
    debug_assert_eq!(out.len(), data_off);
    for p in rgba.chunks(4) {
        out.extend([p[2], p[1], p[0], p[3]]);
    }
    out.extend(&icc);
    out
}

/// BMP: 24 и 32 бита (без сжатия или с масками каналов), 8 бит с палитрой.
pub fn decode_bmp(d: &[u8]) -> Res<Image> {
    decode_bmp_ex(d).map(|r| (r.width, r.height, r.rgba))
}

/// Цветовой профиль BMP: только BITMAPV5HEADER (размер 124+), поля CSType/ProfileData/ProfileSize.
fn bmp_source(d: &[u8]) -> Source {
    let u32_at = |i: usize| d.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let Some(hsize) = u32_at(14) else { return Source::Srgb };
    if hsize < 124 {
        return Source::Srgb;
    }
    let cstype = d.get(14 + 56..14 + 60).unwrap_or(&[]);
    if cstype == b"sRGB" || cstype == b"BGRs" {
        return Source::Srgb;
    }
    if cstype == b"Win " || cstype == b"MBED" || cstype == b"DEBM" {
        let off = u32_at(14 + 112).unwrap_or(0);
        let size = u32_at(14 + 116).unwrap_or(0);
        if (128..=16 << 20).contains(&size) {
            // смещение профиля бывает от начала файла и от начала заголовка — пробуем оба
            for pos in [off, 14 + off] {
                if let Some(p) = d.get(pos..pos + size) {
                    if p.get(36..40) == Some(b"acsp") {
                        return Source::Icc(p.to_vec());
                    }
                }
            }
        }
    }
    Source::Srgb
}

/// BMP из байтов: развернуть, применить профиль (если V5 его несёт).
pub fn decode_bmp_ex(d: &[u8]) -> Res<Decoded> {
    let src = bmp_source(d);
    let (w, h, rgba) = decode_bmp_raw(d)?;
    Ok(to_srgb(w, h, rgba, src))
}

fn decode_bmp_raw(d: &[u8]) -> Res<Image> {
    let u16_at = |i: usize| -> Res<u16> { Ok(u16::from_le_bytes(d.get(i..i + 2).ok_or("BMP: обрезан")?.try_into()?)) };
    let u32_at = |i: usize| -> Res<u32> { Ok(u32::from_le_bytes(d.get(i..i + 4).ok_or("BMP: обрезан")?.try_into()?)) };
    if d.get(..2) != Some(b"BM") {
        return Err("не BMP".into());
    }
    let off = u32_at(10)? as usize;
    let hsize = u32_at(14)?;
    let w = u32_at(18)? as i32;
    let h = u32_at(22)? as i32;
    let bpp = u16_at(28)?;
    let comp = u32_at(30)?;
    if w <= 0 || h == 0 || !matches!(comp, 0 | 3) || !matches!(bpp, 8 | 24 | 32) {
        return Err(format!("BMP: такой вид не поддержан ({bpp} бит, сжатие {comp})").into());
    }
    let (w, top_down, h) = (w as usize, h < 0, h.unsigned_abs() as usize);
    let masks = if comp == 3 {
        let base = if hsize >= 52 { 54 } else { 14 + hsize as usize };
        [u32_at(base)?, u32_at(base + 4)?, u32_at(base + 8)?, if hsize >= 56 { u32_at(base + 12)? } else { 0 }]
    } else {
        [0x00ff_0000, 0x0000_ff00, 0x0000_00ff, 0]
    };
    let chan = |v: u32, m: u32| if m == 0 { 255 } else { ((v & m) >> m.trailing_zeros()) as u8 };
    let palette = |i: u8| -> [u8; 4] {
        let p = 14 + hsize as usize + i as usize * 4;
        d.get(p..p + 3).map_or([0, 0, 0, 255], |c| [c[2], c[1], c[0], 255])
    };
    let row = (w * bpp as usize).div_ceil(32) * 4;
    // все строки должны быть в файле — до того, как выделять память под картинку
    if row.checked_mul(h).and_then(|n| n.checked_add(off)).is_none_or(|end| end > d.len()) {
        return Err("BMP: обрезан".into());
    }
    let mut out = vec![0u8; w * h * 4];
    let mut any_alpha = false;
    for y in 0..h {
        let src = off + row * if top_down { y } else { h - 1 - y };
        let line = d.get(src..src + row).ok_or("BMP: обрезан")?;
        for x in 0..w {
            let px = match bpp {
                8 => palette(line[x]),
                24 => [line[x * 3 + 2], line[x * 3 + 1], line[x * 3], 255],
                _ => {
                    let v = u32::from_le_bytes(line[x * 4..x * 4 + 4].try_into()?);
                    let a = chan(v, masks[3]);
                    any_alpha |= masks[3] != 0 && a != 0;
                    [chan(v, masks[0]), chan(v, masks[1]), chan(v, masks[2]), a]
                }
            };
            out[(y * w + x) * 4..][..4].copy_from_slice(&px);
        }
    }
    // 32 бита, где альфа вся нулевая, — на деле без альфы
    if bpp == 32 && masks[3] != 0 && !any_alpha {
        out.chunks_mut(4).for_each(|p| p[3] = 255);
    }
    Ok((w as u32, h as u32, out))
}

/// TGA: 32 бита с альфой, без сжатия, строки сверху вниз.
pub fn encode_tga(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = vec![0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    out.extend((width as u16).to_le_bytes());
    out.extend((height as u16).to_le_bytes());
    out.extend([32, 0x28]);
    for p in rgba.chunks(4) {
        out.extend([p[2], p[1], p[0], p[3]]);
    }
    out
}

/// TGA: цветной 24/32 и серый 8 бит, без сжатия и RLE.
pub fn decode_tga(d: &[u8]) -> Res<Image> {
    if d.len() < 18 {
        return Err("TGA: обрезан".into());
    }
    let (idlen, cmap, kind) = (d[0] as usize, d[1], d[2]);
    let w = u16::from_le_bytes([d[12], d[13]]) as usize;
    let h = u16::from_le_bytes([d[14], d[15]]) as usize;
    let (bpp, desc) = (d[16], d[17]);
    if cmap != 0 || !matches!(kind, 2 | 3 | 10 | 11) || !matches!(bpp, 8 | 24 | 32) || w == 0 || h == 0 {
        return Err(format!("TGA: такой вид не поддержан (вид {kind}, {bpp} бит)").into());
    }
    let bytes = bpp as usize / 8;
    // данных должно хватать: без сжатия — на все точки, с RLE — пакет даёт не больше 128 точек
    let body = d.len().saturating_sub(18 + idlen);
    let enough = if kind >= 9 { w * h <= body.saturating_mul(128) } else { w * h * bytes <= body };
    if !enough {
        return Err("TGA: обрезан".into());
    }
    let mut px = Vec::with_capacity(w * h * bytes);
    let mut i = 18 + idlen;
    if kind >= 9 {
        while px.len() < w * h * bytes {
            let head = *d.get(i).ok_or("TGA: обрезан")?;
            i += 1;
            let n = (head & 0x7f) as usize + 1;
            if head & 0x80 != 0 {
                let p = d.get(i..i + bytes).ok_or("TGA: обрезан")?;
                for _ in 0..n {
                    px.extend_from_slice(p);
                }
                i += bytes;
            } else {
                px.extend_from_slice(d.get(i..i + n * bytes).ok_or("TGA: обрезан")?);
                i += n * bytes;
            }
        }
        px.truncate(w * h * bytes);
    } else {
        px.extend_from_slice(d.get(i..i + w * h * bytes).ok_or("TGA: обрезан")?);
    }
    let top = desc & 0x20 != 0;
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let sy = if top { y } else { h - 1 - y };
        for x in 0..w {
            let p = &px[(sy * w + x) * bytes..][..bytes];
            let c = match bytes {
                1 => [p[0], p[0], p[0], 255],
                3 => [p[2], p[1], p[0], 255],
                _ => [p[2], p[1], p[0], p[3]],
            };
            out[(y * w + x) * 4..][..4].copy_from_slice(&c);
        }
    }
    Ok((w as u32, h as u32, out))
}

/// Значение тега TIFF типа UNDEFINED (ICC-профиль в теге 34675).
struct TiffUndefined<'a>(&'a [u8]);

impl tiff::encoder::TiffValue for TiffUndefined<'_> {
    const BYTE_LEN: u8 = 1;
    const FIELD_TYPE: tiff::tags::Type = tiff::tags::Type::UNDEFINED;
    fn count(&self) -> usize {
        self.0.len()
    }
    fn data(&self) -> std::borrow::Cow<'_, [u8]> {
        std::borrow::Cow::Borrowed(self.0)
    }
}

/// TIFF: RGBA 8 бит, сжатие Deflate (sRGB).
pub fn save_tiff(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Res<()> {
    save_tiff_space(path, width, height, rgba, ColorSpace::Srgb)
}

/// TIFF: RGBA 8 бит, Deflate, с тегом 34675 (InterColorProfile) выбранного пространства.
pub fn save_tiff_space(path: &Path, width: u32, height: u32, rgba: &[u8], space: ColorSpace) -> Res<()> {
    let mut enc = tiff::encoder::TiffEncoder::new(BufWriter::new(File::create(path)?))?;
    let mut img = enc.new_image_with_compression::<tiff::encoder::colortype::RGBA8, _>(width, height, tiff::encoder::compression::Deflate::default())?;
    let icc = space.icc();
    img.encoder().write_tag(tiff::tags::Tag::Unknown(34675), TiffUndefined(&icc))?;
    img.write_data(rgba)?;
    Ok(())
}

/// TIFF: RGB/RGBA/серый 8 и 16 бит (первая страница).
pub fn load_tiff(path: &Path) -> Res<Image> {
    load_tiff_ex(path).map(|d| (d.width, d.height, d.rgba))
}

/// TIFF из файла: применить встроенный ICC (тег 34675), если он есть.
pub fn load_tiff_ex(path: &Path) -> Res<Decoded> {
    use tiff::decoder::{Decoder, DecodingResult};
    use tiff::ColorType;
    let mut dec = Decoder::new(std::io::BufReader::new(File::open(path)?))?;
    let (w, h) = dec.dimensions()?;
    // тег 34675 (InterColorProfile) — ICC профиль страницы
    let icc = dec.find_tag(tiff::tags::Tag::Unknown(34675)).ok().flatten().and_then(|v| v.into_u8_vec().ok());
    let color = dec.colortype()?;
    let samples: Vec<u8> = match dec.read_image()? {
        DecodingResult::U8(v) => v,
        DecodingResult::U16(v) => v.iter().map(|x| (x >> 8) as u8).collect(),
        _ => return Err("TIFF: такая глубина не поддержана".into()),
    };
    let out = match color {
        ColorType::RGBA(_) => samples,
        ColorType::RGB(_) => samples.chunks(3).flat_map(|c| [c[0], c[1], c[2], 255]).collect(),
        ColorType::GrayA(_) => samples.chunks(2).flat_map(|c| [c[0], c[0], c[0], c[1]]).collect(),
        ColorType::Gray(_) => samples.iter().flat_map(|&v| [v, v, v, 255]).collect(),
        c => return Err(format!("TIFF: цвет {c:?} не поддержан").into()),
    };
    if out.len() != (w * h * 4) as usize {
        return Err("TIFF: размер данных не сходится".into());
    }
    let src = match icc {
        Some(v) if v.len() >= 128 => Source::Icc(v),
        _ => Source::Srgb,
    };
    Ok(to_srgb(w, h, out, src))
}

/// Добавить в готовый WebP чанк ICCP (расширенный формат с VP8X): кодировщик image-webp 0.2.4
/// сам профиль не пишет, поэтому собираем RIFF-контейнер заново.
fn add_webp_icc(webp: &[u8], icc: &[u8], width: u32, height: u32, has_alpha: bool) -> Res<Vec<u8>> {
    if webp.len() < 12 || &webp[..4] != b"RIFF" || &webp[8..12] != b"WEBP" {
        return Err("WebP: плохой заголовок".into());
    }
    let riff_size = u32::from_le_bytes(webp[4..8].try_into()?) as usize;
    let end = (8 + riff_size).min(webp.len());
    let mut chunks: Vec<&[u8]> = Vec::new();
    let mut old_vp8x: Option<&[u8]> = None;
    let mut off = 12usize;
    while off + 8 <= end {
        let fourcc = &webp[off..off + 4];
        let len = u32::from_le_bytes(webp[off + 4..off + 8].try_into()?) as usize;
        let data_start = off + 8;
        let data_end = data_start.checked_add(len).filter(|e| *e <= end).ok_or("WebP: обрезан чанк")?;
        let padded_end = data_end + (len & 1);
        if padded_end > end {
            break;
        }
        if fourcc == b"VP8X" && len >= 10 {
            old_vp8x = Some(&webp[data_start..data_start + 10]);
        } else if fourcc != b"ICCP" && fourcc != b"VP8X" {
            chunks.push(&webp[off..padded_end]);
        }
        off = padded_end;
    }
    let mut vp8x = [0u8; 10];
    if let Some(old) = old_vp8x {
        vp8x.copy_from_slice(old);
        vp8x[0] |= 0x20;
        if has_alpha {
            vp8x[0] |= 0x10;
        }
    } else {
        vp8x[0] = 0x20 | if has_alpha { 0x10 } else { 0 };
        let w = width.max(1) - 1;
        let h = height.max(1) - 1;
        vp8x[4..7].copy_from_slice(&w.to_le_bytes()[..3]);
        vp8x[7..10].copy_from_slice(&h.to_le_bytes()[..3]);
    }
    let mut body = Vec::with_capacity(webp.len() + icc.len() + 32);
    body.extend_from_slice(b"WEBP");
    body.extend_from_slice(b"VP8X");
    body.extend_from_slice(&10u32.to_le_bytes());
    body.extend_from_slice(&vp8x);
    body.extend_from_slice(b"ICCP");
    body.extend_from_slice(&(icc.len() as u32).to_le_bytes());
    body.extend_from_slice(icc);
    if icc.len() % 2 == 1 {
        body.push(0);
    }
    for c in chunks {
        body.extend_from_slice(c);
    }
    let mut out = Vec::with_capacity(8 + body.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// WebP без потерь (sRGB).
pub fn save_webp(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Res<()> {
    save_webp_space(path, width, height, rgba, ColorSpace::Srgb)
}

/// WebP без потерь с выбранным пространством: для Display P3 добавляется чанк ICCP.
pub fn save_webp_space(path: &Path, width: u32, height: u32, rgba: &[u8], space: ColorSpace) -> Res<()> {
    let mut out = Vec::new();
    let enc = image_webp::WebPEncoder::new(&mut out);
    enc.encode(rgba, width, height, image_webp::ColorType::Rgba8)?;
    if space != ColorSpace::Srgb {
        let has_alpha = rgba.chunks_exact(4).any(|p| p[3] != 255);
        out = add_webp_icc(&out, &space.icc(), width, height, has_alpha)?;
    }
    std::fs::write(path, out)?;
    Ok(())
}

pub fn load_webp(path: &Path) -> Res<Image> {
    load_webp_ex(path).map(|d| (d.width, d.height, d.rgba))
}

/// WebP из файла: применить встроенный ICC (чанк ICCP), если он есть.
pub fn load_webp_ex(path: &Path) -> Res<Decoded> {
    let len = std::fs::metadata(path)?.len() as usize;
    let mut dec = image_webp::WebPDecoder::new(std::io::BufReader::new(File::open(path)?))?;
    let (w, h) = dec.dimensions();
    let need = dec.output_buffer_size().ok_or("WebP: слишком большой")?;
    // 42-байтный файл, заявивший 16383×16383, разбирался 46 с: размер должен сходиться с данными
    if w as u64 * h as u64 > 1 << 29 || need > len.saturating_mul(1100).saturating_add(1 << 20) {
        return Err(format!("WebP: неверный размер {w}×{h}").into());
    }
    let mut buf = vec![0u8; need];
    dec.read_image(&mut buf)?;
    let out = if dec.has_alpha() { buf } else { buf.chunks(3).flat_map(|c| [c[0], c[1], c[2], 255]).collect() };
    let icc = dec.icc_profile().ok().flatten();
    let src = match icc {
        Some(v) if v.len() >= 128 => Source::Icc(v),
        _ => Source::Srgb,
    };
    Ok(to_srgb(w, h, out, src))
}

fn decode_webp_ex(data: &[u8]) -> Res<Decoded> {
    let mut dec = image_webp::WebPDecoder::new(std::io::Cursor::new(data))?;
    let (w, h) = dec.dimensions();
    let need = dec.output_buffer_size().ok_or("WebP: слишком большой")?;
    if w as u64 * h as u64 > 1 << 29 || need > data.len().saturating_mul(1100).saturating_add(1 << 20) {
        return Err(format!("WebP: неверный размер {w}×{h}").into());
    }
    let mut buf = vec![0u8; need];
    dec.read_image(&mut buf)?;
    let out = if dec.has_alpha() { buf } else { buf.chunks(3).flat_map(|c| [c[0], c[1], c[2], 255]).collect() };
    let icc = dec.icc_profile().ok().flatten();
    let src = match icc {
        Some(v) if v.len() >= 128 => Source::Icc(v),
        _ => Source::Srgb,
    };
    Ok(to_srgb(w, h, out, src))
}

fn qoi_hash(p: [u8; 4]) -> usize {
    (p[0] as usize * 3 + p[1] as usize * 5 + p[2] as usize * 7 + p[3] as usize * 11) % 64
}

/// QOI (qoiformat.org): быстрый сжатый формат без потерь.
pub fn encode_qoi(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(14 + rgba.len() / 2);
    out.extend(b"qoif");
    out.extend(width.to_be_bytes());
    out.extend(height.to_be_bytes());
    out.extend([4, 0]);
    let mut seen = [[0u8; 4]; 64];
    let mut prev = [0u8, 0, 0, 255];
    let mut run = 0u8;
    let px: Vec<[u8; 4]> = rgba.chunks(4).map(|c| [c[0], c[1], c[2], c[3]]).collect();
    for (i, &p) in px.iter().enumerate() {
        if p == prev {
            run += 1;
            if run == 62 || i == px.len() - 1 {
                out.push(0xc0 | (run - 1));
                run = 0;
            }
            continue;
        }
        if run > 0 {
            out.push(0xc0 | (run - 1));
            run = 0;
        }
        let h = qoi_hash(p);
        if seen[h] == p {
            out.push(h as u8);
        } else {
            seen[h] = p;
            if p[3] == prev[3] {
                let d = [0, 1, 2].map(|c| p[c].wrapping_sub(prev[c]) as i8);
                let (dr_dg, db_dg) = (d[0].wrapping_sub(d[1]), d[2].wrapping_sub(d[1]));
                if d.iter().all(|v| (-2..=1).contains(v)) {
                    out.push(0x40 | (((d[0] + 2) as u8) << 4) | (((d[1] + 2) as u8) << 2) | (d[2] + 2) as u8);
                } else if (-32..=31).contains(&d[1]) && (-8..=7).contains(&dr_dg) && (-8..=7).contains(&db_dg) {
                    out.push(0x80 | (d[1] + 32) as u8);
                    out.push((((dr_dg + 8) as u8) << 4) | (db_dg + 8) as u8);
                } else {
                    out.extend([0xfe, p[0], p[1], p[2]]);
                }
            } else {
                out.extend([0xff, p[0], p[1], p[2], p[3]]);
            }
        }
        prev = p;
    }
    out.extend([0, 0, 0, 0, 0, 0, 0, 1]);
    out
}

pub fn decode_qoi(d: &[u8]) -> Res<Image> {
    decode_qoi_ex(d).map(|r| (r.width, r.height, r.rgba))
}

/// QOI: байт 13 заголовка — цветовое пространство (0 = sRGB, 1 = линейные отсчёты).
pub fn decode_qoi_ex(d: &[u8]) -> Res<Decoded> {
    let (w, h, rgba) = decode_qoi_raw(d)?;
    let src = if d.get(13) == Some(&1) { Source::Gamma(1.0) } else { Source::Srgb };
    Ok(to_srgb(w, h, rgba, src))
}

fn decode_qoi_raw(d: &[u8]) -> Res<Image> {
    if d.len() < 22 || &d[..4] != b"qoif" {
        return Err("не QOI".into());
    }
    let w = u32::from_be_bytes(d[4..8].try_into()?);
    let h = u32::from_be_bytes(d[8..12].try_into()?);
    let n = (w as usize).checked_mul(h as usize).filter(|n| *n <= 1 << 28).ok_or("QOI: слишком большой")?;
    // байт данных даёт не больше 62 точек (QOI_OP_RUN) — иначе размер ложный
    if n > d.len().saturating_mul(62) {
        return Err("QOI: размер не сходится с данными".into());
    }
    let mut out = Vec::with_capacity(n * 4);
    let mut seen = [[0u8; 4]; 64];
    let mut p = [0u8, 0, 0, 255];
    let mut i = 14;
    while out.len() < n * 4 {
        let b = *d.get(i).ok_or("QOI: обрезан")?;
        i += 1;
        let mut run = 1;
        match b {
            0xfe => {
                p[..3].copy_from_slice(d.get(i..i + 3).ok_or("QOI: обрезан")?);
                i += 3;
            }
            0xff => {
                p.copy_from_slice(d.get(i..i + 4).ok_or("QOI: обрезан")?);
                i += 4;
            }
            _ => match b >> 6 {
                0 => p = seen[b as usize],
                1 => {
                    p[0] = p[0].wrapping_add((b >> 4) & 3).wrapping_sub(2);
                    p[1] = p[1].wrapping_add((b >> 2) & 3).wrapping_sub(2);
                    p[2] = p[2].wrapping_add(b & 3).wrapping_sub(2);
                }
                2 => {
                    let b2 = *d.get(i).ok_or("QOI: обрезан")?;
                    i += 1;
                    let dg = (b & 0x3f).wrapping_sub(32);
                    p[0] = p[0].wrapping_add(dg).wrapping_add(b2 >> 4).wrapping_sub(8);
                    p[1] = p[1].wrapping_add(dg);
                    p[2] = p[2].wrapping_add(dg).wrapping_add(b2 & 15).wrapping_sub(8);
                }
                _ => run = (b & 0x3f) as usize + 1,
            },
        }
        seen[qoi_hash(p)] = p;
        for _ in 0..run.min(n - out.len() / 4) {
            out.extend(p);
        }
    }
    Ok((w, h, out))
}

/// Сохранить JPEG с качеством 1–100 (прозрачность ложится на белый), sRGB.
pub fn save_jpeg(path: &Path, width: u32, height: u32, rgba: &[u8], quality: u8) -> Result<(), Box<dyn std::error::Error>> {
    save_jpeg_space(path, width, height, rgba, quality, ColorSpace::Srgb)
}

/// То же с выбранным пространством: в файл пишется ICC-профиль этого пространства.
pub fn save_jpeg_space(path: &Path, width: u32, height: u32, rgba: &[u8], quality: u8, space: ColorSpace) -> Result<(), Box<dyn std::error::Error>> {
    let rgb: Vec<u8> = rgba
        .chunks(4)
        .flat_map(|p| {
            let a = p[3] as u32;
            [0, 1, 2].map(|c| ((p[c] as u32 * a + 255 * (255 - a) + 127) / 255) as u8)
        })
        .collect();
    let mut enc = jpeg_encoder::Encoder::new_file(path, quality.clamp(1, 100))?;
    // 写明 профиль, чтобы Photoshop и другие не гадали, в каком пространстве числа
    enc.add_icc_profile(&space.icc())?;
    enc.encode(&rgb, width as u16, height as u16, jpeg_encoder::ColorType::Rgb)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> (u32, u32, Vec<u8>) {
        let (w, h) = (13u32, 7u32);
        let mut v = Vec::new();
        for y in 0..h {
            for x in 0..w {
                v.extend([(x * 19) as u8, (y * 33) as u8, if (x + y) % 3 == 0 { 7 } else { 200 }, if x < 4 { 255 } else { (x * 20) as u8 }]);
            }
        }
        (w, h, v)
    }

    /// Каждый формат без потерь: записали — прочитали то же самое.
    #[test]
    fn lossless_formats_round_trip() {
        let (w, h, rgba) = sample();
        let dir = std::env::temp_dir().join(format!("grazysai-io-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for ext in ["png", "bmp", "tga", "tiff", "webp", "qoi"] {
            let p = dir.join(format!("t.{ext}"));
            save_image(&p, w, h, &rgba).unwrap();
            let back = load_image(&p).unwrap();
            assert_eq!((back.0, back.1), (w, h), "{ext}");
            assert!(back.2 == rgba, "{ext}: пиксели отличаются");
        }
        // RLE-TGA и 24-битный BMP снизу вверх, собранные вручную
        let tga = [0u8, 0, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 0, 1, 0, 24, 0, 0x82, 1, 2, 3];
        assert_eq!(decode_tga(&tga).unwrap().2, [3, 2, 1, 255, 3, 2, 1, 255, 3, 2, 1, 255]);
        std::fs::remove_dir_all(dir).ok();
    }

    // ---- цветовые профили при чтении ----

    fn crc32(data: &[u8]) -> u32 {
        let mut c = 0xFFFF_FFFFu32;
        for &b in data {
            c ^= b as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xEDB8_8320 ^ (c >> 1) } else { c >> 1 };
            }
        }
        !c
    }

    fn adler32(data: &[u8]) -> u32 {
        let (mut a, mut b) = (1u32, 0u32);
        for &x in data {
            a = (a + x as u32) % 65521;
            b = (b + a) % 65521;
        }
        (b << 16) | a
    }

    /// zlib без сжатия (блоки stored) — хватает для тестовых iCCP.
    fn zlib_store(data: &[u8]) -> Vec<u8> {
        let mut out = vec![0x78, 0x01];
        let mut i = 0;
        loop {
            let n = (data.len() - i).min(65535);
            let last = i + n == data.len();
            out.push(u8::from(last));
            out.extend((n as u16).to_le_bytes());
            out.extend((!(n as u16)).to_le_bytes());
            out.extend(&data[i..i + n]);
            i += n;
            if last {
                break;
            }
        }
        out.extend(adler32(data).to_be_bytes());
        out
    }

    /// Вставить чанк PNG сразу после IHDR.
    fn insert_png_chunk(png: &[u8], kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let pos = 8 + 25;
        let mut out = png[..pos].to_vec();
        out.extend((payload.len() as u32).to_be_bytes());
        out.extend(kind);
        out.extend(payload);
        let mut body = kind.to_vec();
        body.extend(payload);
        out.extend(crc32(&body).to_be_bytes());
        out.extend(&png[pos..]);
        out
    }

    fn p3_icc() -> Vec<u8> {
        moxcms::ColorProfile::new_display_p3().encode().expect("P3 ICC")
    }

    #[test]
    fn png_iccp_profile_is_applied() {
        let rgba = [200u8, 150, 130, 255, 128, 128, 128, 200, 255, 128, 0, 64, 11, 22, 33, 44];
        let plain = encode_png(2, 2, &rgba).unwrap();
        let d0 = decode_png_ex(&plain).unwrap();
        assert!(d0.color_from.is_none() && d0.color_error.is_none());
        assert_eq!(d0.rgba, rgba);
        // iCCP: имя "p\0", метод сжатия 0, сжатый профиль
        let mut payload = b"p\0\0".to_vec();
        payload.extend(zlib_store(&p3_icc()));
        let with_icc = insert_png_chunk(&plain, b"iCCP", &payload);
        let d = decode_png_ex(&with_icc).unwrap();
        assert!(d.color_from.is_some(), "iCCP должен примениться: {:?}", d.color_error);
        assert_ne!(&d.rgba[0..3], &rgba[0..3]);
        assert_eq!(d.rgba[3], 255);
        assert_eq!(d.rgba[7], 200);
    }

    #[test]
    fn png_linear_gamma_is_applied() {
        let mut out = Vec::new();
        {
            let mut enc = png::Encoder::new(&mut out, 1, 1);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_source_gamma(png::ScaledFloat::new(1.0));
            enc.write_header().unwrap().write_image_data(&[128, 128, 128, 255]).unwrap();
        }
        let d = decode_png_ex(&out).unwrap();
        assert!(d.color_from.is_some(), "gAMA=1.0 должен кодировать линейные данные: {:?}", d.color_error);
        assert!((d.rgba[0] as i32 - 188).abs() <= 2, "получилось {}", d.rgba[0]);
    }

    #[test]
    fn jpeg_icc_profile_is_applied() {
        let (w, h) = (4u16, 3u16);
        let mut rgb = Vec::new();
        for i in 0..(w as usize * h as usize) {
            rgb.extend([(i * 17 % 256) as u8, 150, 130]);
        }
        let mut plain = Vec::new();
        jpeg_encoder::Encoder::new(&mut plain, 95).encode(&rgb, w, h, jpeg_encoder::ColorType::Rgb).unwrap();
        let mut with_icc = Vec::new();
        let mut enc = jpeg_encoder::Encoder::new(&mut with_icc, 95);
        enc.add_icc_profile(&p3_icc()).unwrap();
        enc.encode(&rgb, w, h, jpeg_encoder::ColorType::Rgb).unwrap();
        let a = decode_jpeg_ex(&plain).unwrap();
        let b = decode_jpeg_ex(&with_icc).unwrap();
        assert!(a.color_from.is_none());
        assert!(b.color_from.is_some(), "APP2 ICC должен примениться: {:?}", b.color_error);
        assert_ne!(a.rgba, b.rgba);
    }

    #[test]
    fn webp_iccp_profile_is_applied() {
        let rgba = [200u8, 150, 130, 255, 10, 20, 30, 255];
        let mut plain = Vec::new();
        image_webp::WebPEncoder::new(&mut plain).encode(&rgba, 2, 1, image_webp::ColorType::Rgba8).unwrap();
        let icc = p3_icc();
        // Расширенный WebP: VP8X (флаг ICC 0x20) + ICCP + исходный VP8L
        let mut with_icc = plain[..12].to_vec();
        let mut vp8x = b"VP8X".to_vec();
        vp8x.extend(10u32.to_le_bytes());
        vp8x.extend([0x20, 0, 0, 0, 1, 0, 0, 0, 0, 0]); // холст 2×1
        with_icc.extend(vp8x);
        with_icc.extend(b"ICCP");
        with_icc.extend((icc.len() as u32).to_le_bytes());
        with_icc.extend(&icc);
        if icc.len() % 2 == 1 {
            with_icc.push(0);
        }
        with_icc.extend(&plain[12..]);
        let new_size = (with_icc.len() - 8) as u32;
        with_icc[4..8].copy_from_slice(&new_size.to_le_bytes());
        let a = decode_webp_ex(&plain).unwrap();
        let b = decode_webp_ex(&with_icc).unwrap();
        assert!(a.color_from.is_none());
        assert!(b.color_from.is_some(), "ICCP должен примениться: {:?}", b.color_error);
        assert_ne!(a.rgba, b.rgba);
    }

    #[test]
    fn qoi_linear_colorspace_is_applied() {
        let rgba = [128u8, 128, 128, 255];
        let mut q = encode_qoi(1, 1, &rgba);
        assert_eq!(q[13], 0);
        let d0 = decode_qoi_ex(&q).unwrap();
        assert_eq!(d0.rgba, rgba);
        q[13] = 1;
        let d = decode_qoi_ex(&q).unwrap();
        assert!(d.color_from.is_some());
        assert!((d.rgba[0] as i32 - 188).abs() <= 2, "получилось {}", d.rgba[0]);
    }

    #[test]
    fn saved_files_carry_srgb_mark() {
        // PNG: чанк sRGB; JPEG: APP2 ICC; всё читается обратно без изменений
        let rgba = [10u8, 200, 30, 255, 200, 100, 50, 128];
        let png = encode_png(2, 1, &rgba).unwrap();
        assert!(png.windows(4).any(|w| w == b"sRGB"));
        let d = decode_png_ex(&png).unwrap();
        assert!(d.color_from.is_none() && d.color_error.is_none());
        assert_eq!(d.rgba, rgba);
        let dir = std::env::temp_dir().join(format!("grazysai-color-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let jp = dir.join("a.jpg");
        save_jpeg(&jp, 2, 1, &rgba, 95).unwrap();
        let bytes = std::fs::read(&jp).unwrap();
        assert!(bytes.windows(12).any(|w| w == b"ICC_PROFILE\0"), "в JPEG должен быть ICC");
        let d = load_image_ex(&jp).unwrap();
        assert!(d.color_from.is_none() && d.color_error.is_none(), "свой sRGB-профиль не должен ничего менять");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn p3_saves_embed_profile_and_roundtrip() {
        // Сохранение в Display P3 переводит пиксели и пишет профиль; чтение возвращает sRGB.
        let rgba = [200u8, 150, 130, 255, 20, 220, 40, 200];
        let dir = std::env::temp_dir().join(format!("grazysai-p3-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for ext in ["png", "bmp", "webp", "tif"] {
            let p = dir.join(format!("a.{ext}"));
            save_image_space(&p, 2, 1, &rgba, ColorSpace::DisplayP3).unwrap();
            let d = load_image_ex(&p).unwrap();
            assert!(d.color_from.is_some(), "{ext}: P3-профиль не найден ({:?})", d.color_error);
            for (i, (a, b)) in d.rgba.iter().zip(rgba.iter()).enumerate() {
                assert!((*a as i32 - *b as i32).abs() <= 2, "{ext}[{i}]: {a} вместо {b}");
            }
            // sRGB-сохранение по-прежнему без чужих профилей
            let ps = dir.join(format!("s.{ext}"));
            save_image_space(&ps, 2, 1, &rgba, ColorSpace::Srgb).unwrap();
            let ds = load_image_ex(&ps).unwrap();
            assert!(ds.color_error.is_none(), "{ext}: {:?}", ds.color_error);
        }
        // JPEG с цветовой субдискретизацией: проверяем на ровном поле, без цветных краёв
        let jp = dir.join("a.jpg");
        let solid: Vec<u8> = [200u8, 150, 130, 255].repeat(64);
        save_image_space(&jp, 8, 8, &solid, ColorSpace::DisplayP3).unwrap();
        let dj = load_image_ex(&jp).unwrap();
        assert!(dj.color_from.is_some(), "jpeg: {:?}", dj.color_error);
        for (i, (a, b)) in dj.rgba.iter().zip([200u8, 150, 130].iter().cycle()).take(3).enumerate() {
            assert!((*a as i32 - *b as i32).abs() <= 10, "jpeg[{i}]: {a} вместо {b}");
        }
        std::fs::remove_dir_all(dir).ok();
    }
}
