//! Миниатюры файлов для обозревателя: быстро, без загрузки всего рисунка, где можно.
//!
//! `.sai2` — встроенная миниатюра `thum` (`jssf`), без неё — сведённое изображение `intg`;
//! `.ora` — `Thumbnails/thumbnail.png`; `.psd` — сведение (только у небольших файлов);
//! плоские картинки — сами. Всё уменьшается до `max` по большей стороне.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// Картинка: ширина, высота, RGBA по 8 бит без предумножения.
pub type Rgba = (u32, u32, Vec<u8>);

/// Расширения файлов, которые обозреватель показывает и открывает.
pub fn supported(path: &Path) -> bool {
    let e = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    e == "sai" || e == "sai2" || e == "sssp" || e == "psd" || e == "psb" || e == "ora" || e == "gpl" || e == "kpl" || e == "sut" || e == "bfps" || e == "gbr" || e == "gih" || e == "kpp" || e == "bundle" || e == "abr" || e == "gsbrush" || e == "gsbrushes" || e == "gsplugin" || paint_core::io::IMAGE_EXTS.contains(&e.as_str())
}

/// Миниатюра файла не больше `max` по большей стороне; `None` — прочитать не удалось.
pub fn thumbnail(path: &Path, max: u32) -> Option<Rgba> {
    let e = path.extension()?.to_string_lossy().to_ascii_lowercase();
    let full = match e.as_str() {
        "sai" => sai1_preview(path)?,
        "sai2" => sai2_preview(path)?,
        "ora" => crate::ora::thumbnail(path).ok()?,
        "gpl" | "kpl" => {
            // миниатюра палитры — её цвета сеткой по 8 в ряд
            let pal = crate::palette::load(path).ok()?;
            let n = pal.colors.len().clamp(1, 256);
            let (cols, cell) = (8usize, 16usize);
            let rows = n.div_ceil(cols);
            let (w, h) = (cols * cell, rows * cell);
            let mut img = vec![0u8; w * h * 4];
            for (i, (c, _)) in pal.colors.iter().take(n).enumerate() {
                let (x0, y0) = ((i % cols) * cell, (i / cols) * cell);
                for y in y0 + 1..y0 + cell - 1 {
                    for x in x0 + 1..x0 + cell - 1 {
                        img[(y * w + x) * 4..][..4].copy_from_slice(&[c[0], c[1], c[2], 255]);
                    }
                }
            }
            (w as u32, h as u32, img)
        }
        "psd" | "psb" => psd_preview(path, std::fs::metadata(path).ok()?.len())?,
        "sssp" => sssp_preview_or_compose(path, max)?,
        _ => paint_core::io::load_image(path).ok()?,
    };
    Some(shrink(full, max))
}

/// Встроенная миниатюра PSD/PSB (`8BIM`-ресурс 1036/1033: 28 байт заголовка и JFIF/JPEG)
/// читается по диапазону: заголовок и секция ресурсов, без слоёв и сведённого изображения.
/// Если встроенной нет — сведение только для маленьких документов (≤ 2048 px и ≤ 64 МБ).
fn psd_preview(path: &Path, file_len: u64) -> Option<Rgba> {
    use std::io::{Read, Seek, SeekFrom};
    const MAX_RESOURCES: u32 = 32 << 20;
    const MAX_FALLBACK_FILE: u64 = 64 << 20;
    const MAX_FALLBACK_DECODED: u64 = 64 << 20;
    let mut file = File::open(path).ok()?;
    let mut header = [0u8; 26];
    file.read_exact(&mut header).ok()?;
    if &header[0..4] != b"8BPS" {
        return None;
    }
    let version = u16::from_be_bytes([header[4], header[5]]);
    if version != 1 && version != 2 {
        return None;
    }
    let channels = u16::from_be_bytes([header[12], header[13]]) as u64;
    let height = u32::from_be_bytes([header[14], header[15], header[16], header[17]]);
    let width = u32::from_be_bytes([header[18], header[19], header[20], header[21]]);
    let depth = u16::from_be_bytes([header[22], header[23]]);
    let mut cmd_len = [0u8; 4];
    file.read_exact(&mut cmd_len).ok()?;
    let cmd_len = u32::from_be_bytes(cmd_len);
    if cmd_len > 16 << 20 {
        return None;
    }
    file.seek(SeekFrom::Current(cmd_len as i64)).ok()?;
    let mut res_len = [0u8; 4];
    file.read_exact(&mut res_len).ok()?;
    let res_len = u32::from_be_bytes(res_len);
    if res_len > 0 && res_len <= MAX_RESOURCES && u64::from(res_len) <= file_len {
        let mut res = vec![0u8; res_len as usize];
        if file.read_exact(&mut res).is_ok() {
            if let Some(img) = psd_embedded_thumbnail(&res) {
                return Some(img);
            }
        }
    }
    if width == 0 || height == 0 || width > 2048 || height > 2048 || file_len > MAX_FALLBACK_FILE {
        return None;
    }
    let sample: u64 = match depth {
        1 | 8 => 1,
        16 => 2,
        32 => 4,
        _ => return None,
    };
    let decoded = u64::from(width).checked_mul(u64::from(height))?.checked_mul(channels)?.checked_mul(sample)?;
    if decoded > MAX_FALLBACK_DECODED {
        return None;
    }
    let doc = crate::psd::load(path).ok()?;
    Some((doc.width, doc.height, doc.flatten()))
}

/// Разобрать ресурсы PSD и достать встроенную JPEG-миниатюру (ресурсы 1036 или 1033).
fn psd_embedded_thumbnail(res: &[u8]) -> Option<Rgba> {
    let mut p = 0usize;
    while p + 12 <= res.len() {
        if &res[p..p + 4] != b"8BIM" {
            break;
        }
        let id = u16::from_be_bytes([res[p + 4], res[p + 5]]);
        let name_len = res[p + 6] as usize;
        let mut q = p + 6 + 1 + name_len;
        if (1 + name_len) % 2 == 1 {
            q += 1;
        }
        if q + 4 > res.len() {
            break;
        }
        let size = u32::from_be_bytes([res[q], res[q + 1], res[q + 2], res[q + 3]]) as usize;
        q += 4;
        if size > res.len() - q {
            break;
        }
        if (id == 1036 || id == 1033) && size > 28 {
            if let Ok((w, h, rgba)) = paint_core::io::decode_image(&res[q + 28..q + size]) {
                if w > 0 && h > 0 && rgba.len() == (w as usize) * (h as usize) * 4 {
                    return Some((w, h, rgba));
                }
            }
        }
        p = q + size + (size & 1);
    }
    None
}

/// Миниатюра `.sssp`: сначала PNG-превью из таблицы `previews` контейнера C3 (как C3 и
/// Photocraft — без сборки слоёв, работает и для многогигабайтных проектов); архив OpenRaster
/// под тем же расширением — его `Thumbnails/thumbnail.png`; JSON или контейнер без превью —
/// сведение слоёв, только если холст помещается в плоский кадр.
fn sssp_preview_or_compose(path: &Path, max: u32) -> Option<Rgba> {
    use std::io::Read;
    let mut magic = [0u8; 4];
    if let Ok(mut f) = File::open(path) {
        if f.read_exact(&mut magic).is_ok() && &magic == b"PK\x03\x04" {
            return crate::ora::thumbnail(path).ok().map(|full| shrink(full, max));
        }
    }
    if let Some(png) = crate::sssp::preview_png(path) {
        if png.len() <= 64 << 20 {
            if let Ok((w, h, rgba)) = paint_core::io::decode_png(&png) {
                if w > 0 && h > 0 && rgba.len() == (w as usize) * (h as usize) * 4 {
                    return Some(shrink((w, h, rgba), max));
                }
            }
        }
    }
    // Превью нет (старый контейнер или JSON): собираем, но не тянем в память гигантские файлы.
    if std::fs::metadata(path).ok()?.len() > 512 << 20 {
        return None;
    }
    let doc = crate::sssp::load(path).ok()?.document;
    if !doc.fits_flat() {
        return None;
    }
    Some(shrink((doc.width, doc.height, doc.flatten()), max))
}

fn sai1_preview(path: &Path) -> Option<Rgba> {
    let (volume, _info) = crate::sai1::read_info(path).ok()?;
    let thumb = volume.find("/thumbnail").ok()??;
    let data = volume.read_file(&thumb).ok()?;
    decode_sai1_thumbnail(&data)
}

/// Миниатюра SAI 1: `u32` ширина, `u32` высота, затем `w*h` пикселей BGRA
/// без предумножения; в конце файла может быть 4 лишних байта.
fn decode_sai1_thumbnail(data: &[u8]) -> Option<Rgba> {
    let w = u32::from_le_bytes(data.get(0..4)?.try_into().ok()?);
    let h = u32::from_le_bytes(data.get(4..8)?.try_into().ok()?);
    if w == 0 || h == 0 || w > 8192 || h > 8192 {
        return None;
    }
    let count = (w as usize).checked_mul(h as usize)?;
    if count > 64 * 1024 * 1024 {
        return None;
    }
    let src = data.get(8..8usize.checked_add(count.checked_mul(4)?)?)?;
    let mut out = Vec::with_capacity(count * 4);
    for p in src.chunks_exact(4) {
        out.extend_from_slice(&[p[2], p[1], p[0], p[3]]);
    }
    Some((w, h, out))
}

fn sai2_preview(path: &Path) -> Option<Rgba> {
    let info = crate::sai2::read_info(path).ok()?;
    let mut file = File::open(path).ok()?;
    let mut read = |tag: &[u8; 4]| -> Option<Vec<u8>> {
        let e = info.entries.iter().find(|e| &e.tag == tag)?;
        let mut data = vec![0u8; e.len as usize];
        file.seek(SeekFrom::Start(e.offset)).ok()?;
        file.read_exact(&mut data).ok()?;
        Some(data)
    };
    if let Some(t) = read(b"thum") {
        // u32 ширина, u32 высота, метка `jssf`, поток
        if t.get(8..12) == Some(b"jssf") {
            if let Some((w, h, rgb)) = crate::jssf::decode(&t[12..]) {
                return Some((w, h, rgb.chunks(3).flat_map(|c| [c[0], c[1], c[2], 255]).collect()));
            }
        }
    }
    let intg = read(b"intg")?;
    let rgba = crate::sai2_pixels::decode_intg(&intg, info.width, info.height).ok()?;
    Some((info.width, info.height, rgba))
}

/// Уменьшить средним по квадрату до `max` по большей стороне (меньшие — как есть).
pub fn shrink(img: Rgba, max: u32) -> Rgba {
    let (w, h, px) = img;
    if w.max(h) <= max || w == 0 || h == 0 {
        return (w, h, px);
    }
    let k = w.max(h) as f64 / max as f64;
    let (tw, th) = (((w as f64 / k).round() as u32).max(1), ((h as f64 / k).round() as u32).max(1));
    let mut out = vec![0u8; (tw * th * 4) as usize];
    for ty in 0..th {
        let (y0, y1) = ((ty as f64 * k) as u32, (((ty + 1) as f64 * k) as u32).clamp(ty + 1, h));
        for tx in 0..tw {
            let (x0, x1) = ((tx as f64 * k) as u32, (((tx + 1) as f64 * k) as u32).clamp(tx + 1, w));
            let mut acc = [0u64; 4];
            let mut n = 0u64;
            for y in y0..y1.min(h) {
                for x in x0..x1.min(w) {
                    let p = &px[((y * w + x) * 4) as usize..][..4];
                    let a = p[3] as u64;
                    for c in 0..3 {
                        acc[c] += p[c] as u64 * a;
                    }
                    acc[3] += a;
                    n += 1;
                }
            }
            let o = &mut out[((ty * tw + tx) * 4) as usize..][..4];
            for c in 0..3 {
                o[c] = acc[c].checked_div(acc[3]).unwrap_or(0) as u8;
            }
            o[3] = (acc[3] / n.max(1)) as u8;
        }
    }
    (tw, th, out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sai1_thumbnail_is_raw_bgra() {
        // 2×1: ширина, высота, затем B,G,R,A; хвостовые 4 байта не влияют.
        let mut data = Vec::new();
        data.extend_from_slice(&2u32.to_le_bytes());
        data.extend_from_slice(&1u32.to_le_bytes());
        data.extend_from_slice(&[30, 20, 10, 128, 60, 50, 40, 255]);
        data.extend_from_slice(&[0xde, 0xad, 0xbe, 0xef]);
        let (w, h, px) = decode_sai1_thumbnail(&data).expect("миниатюра SAI 1");
        assert_eq!((w, h), (2, 1));
        assert_eq!(px, [10, 20, 30, 128, 40, 50, 60, 255]);
    }

    #[test]
    fn shrinks_and_reads_own_files() {
        let (w, h, px) = shrink((300, 100, vec![255; 300 * 100 * 4]), 60);
        assert_eq!((w, h), (60, 20));
        assert!(px.iter().all(|v| *v == 255));
        let dir = std::env::temp_dir().join(format!("grazysai-preview-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let doc = paint_core::Document::new(800, 600);
        let p = dir.join("t.sai2");
        crate::sai2_write::save(&doc, &p).unwrap();
        let (tw, th, _) = thumbnail(&p, 128).expect("миниатюра своего .sai2");
        assert_eq!(tw.max(th), 128);
        let o = dir.join("t.ora");
        crate::ora::save(&doc, &o).unwrap();
        assert!(thumbnail(&o, 128).is_some());
        let s = dir.join("t.sssp");
        crate::sssp::save(&doc, &s).unwrap();
        let png = crate::sssp::preview_png(&s).expect("sssp container carries a previews page");
        assert!(png.starts_with(b"\x89PNG"), "previews page is a PNG");
        let (tw, th, _) = thumbnail(&s, 128).expect("миниатюра своего .sssp из встроенного превью");
        assert_eq!(tw.max(th), 128);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn psd_embedded_thumbnail_resource_is_read_before_layers() {
        let dir = std::env::temp_dir().join(format!("grazysai-preview-psd-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let jpg = dir.join("thumb.jpg");
        paint_core::io::save_jpeg(&jpg, 64, 48, &vec![200u8; 64 * 48 * 4], 80).ok();
        let jpeg = std::fs::read(&jpg).unwrap_or_default();
        if jpeg.is_empty() {
            std::fs::remove_dir_all(&dir).ok();
            return;
        }
        // Ресурс 1036: 28 байт заголовка миниатюры + JFIF.
        let mut data = vec![0u8; 28];
        data.extend_from_slice(&jpeg);
        let mut res = Vec::new();
        res.extend_from_slice(b"8BIM");
        res.extend_from_slice(&1036u16.to_be_bytes());
        res.extend_from_slice(&[0, 0]); // пустое имя (паддинг до чётного)
        res.extend_from_slice(&(data.len() as u32).to_be_bytes());
        res.extend_from_slice(&data);
        if data.len() % 2 == 1 {
            res.push(0);
        }
        let (w, h, px) = psd_embedded_thumbnail(&res).expect("встроенная миниатюра PSD");
        assert_eq!((w, h), (64, 48));
        assert_eq!(px.len(), 64 * 48 * 4);
        std::fs::remove_dir_all(dir).ok();
    }
}
