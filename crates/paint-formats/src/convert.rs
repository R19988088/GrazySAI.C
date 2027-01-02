//! Какие форматы рисунка читаются и пишутся — одна таблица для рисовалки и конвертера.

use paint_core::document::Document;
use std::path::Path;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// Со слоями: SAI 2, PSD, PSB, OpenRaster, SSSP и TIFF (слои Photoshop в тегах);
/// остальное — картинки одним слоем.
pub const LAYERED: [&str; 7] = ["sai2", "psd", "psb", "ora", "sssp", "tif", "tiff"];

fn ext(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

/// Читается ли рисунок с таким расширением.
pub fn can_read(path: &Path) -> bool {
    let e = ext(path);
    LAYERED.contains(&e.as_str()) || paint_core::io::IMAGE_EXTS.contains(&e.as_str())
}

/// Рисунок любого читаемого формата; заметки — что прочитано приближённо.
pub fn load(path: &Path) -> Res<(Document, Vec<String>)> {
    Ok(match ext(path).as_str() {
        "sai2" => {
            let l = crate::sai2_doc::load(path)?;
            (l.document, l.warnings)
        }
        "psd" | "psb" => crate::psd::load_ex(path)?,
        "ora" => (crate::ora::load(path)?, Vec::new()),
        "sssp" => {
            let loaded = crate::sssp::load(path)?;
            (loaded.document, loaded.warnings)
        }
        "tif" | "tiff" => match crate::tiff_layers::load(path) {
            Ok(v) => v,
            // Палитра, CMYK и прочее, чего нет в нашем чтении слоёв, — обычной картинкой.
            Err(e) => {
                let d = paint_core::io::load_image_ex(path).map_err(|e2| format!("TIFF: {e}; обычное чтение тоже не удалось: {e2}"))?;
                let mut notes = vec![format!("TIFF открыт как картинка без слоёв: {e}")];
                if let Some(n) = d.color_note() {
                    notes.push(n);
                }
                (Document::from_rgba(d.width, d.height, &d.rgba), notes)
            }
        },
        _ => {
            // Встроенный профиль (ICC/гамма) уже применён при декодировании — документ в sRGB
            let d = paint_core::io::load_image_ex(path)?;
            (Document::from_rgba(d.width, d.height, &d.rgba), d.color_note().into_iter().collect())
        }
    })
}

/// Копия с «применёнными» стилями слоя (обводка, тень, свечение — пикселями): PSD и OpenRaster
/// наших стилей не знают и без этого теряют их.
fn with_baked_styles(doc: &Document) -> Option<Document> {
    fn collect(layers: &[paint_core::Layer], prefix: &[usize], out: &mut Vec<Vec<usize>>) {
        for (i, l) in layers.iter().enumerate() {
            let path = [prefix, &[i]].concat();
            match &l.children {
                Some(ch) => collect(ch, &path, out),
                None if l.styles.as_deref().is_some_and(|s| !s.is_empty()) => out.push(path),
                None => {}
            }
        }
    }
    let mut paths = Vec::new();
    collect(&doc.layers, &[], &mut paths);
    if paths.is_empty() {
        return None;
    }
    let mut d = doc.snapshot();
    for p in paths {
        d.bake_styles(&p);
    }
    Some(d)
}

/// Записать рисунок по расширению: форматы со слоями — со слоями, остальные — сведённым.
/// Возвращает замечания о том, что записано приближённо (например, папки SSSP).
pub fn save(doc: &Document, path: &Path, psd: crate::psd::SaveOptions) -> Res<Vec<String>> {
    let e = ext(path);
    // всем форматам, кроме .sai2 и .sssp (плитки), нужна вся сведённая картинка разом
    if e != "sai2" && e != "sssp" && !doc.fits_flat() {
        return Err(format!("холст {}×{} слишком велик для .{e} — сохраните его в .sai2 или .sssp", doc.width, doc.height).into());
    }
    // PSD/TIFF/SSSP хранят стили и коррекцию своими блоками — печь их не нужно.
    let baked = if e == "ora" { with_baked_styles(doc) } else { None };
    let doc = baked.as_ref().unwrap_or(doc);
    match e.as_str() {
        "sai2" => {
            if psd.color != paint_core::color::ColorSpace::Srgb {
                return Err("SAI 2 не хранит цветовой профиль — для него доступен только sRGB".into());
            }
            crate::sai2_write::save(doc, path)?
        }
        "sssp" => return Ok(crate::sssp::save_with_color(doc, path, psd.color)?),
        "psd" => crate::psd::save_with(doc, path, crate::psd::SaveOptions { big: false, ..psd })?,
        "psb" => crate::psd::save_with(doc, path, crate::psd::SaveOptions { big: true, ..psd })?,
        "ora" => crate::ora::save_with_color(doc, path, psd.color)?,
        "tif" | "tiff" => return Ok(crate::tiff_layers::save(doc, path, psd)?),
        e if paint_core::io::IMAGE_EXTS.contains(&e) => {
            if (e == "tga" || e == "qoi") && psd.color != paint_core::color::ColorSpace::Srgb {
                return Err(format!(".{e} не хранит цветовой профиль — для него доступен только sRGB").into());
            }
            paint_core::io::save_image_space(path, doc.width, doc.height, &doc.flatten(), psd.color)?
        }
        e => return Err(format!("не умею писать .{e}").into()),
    }
    Ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use super::*;
    use paint_core::color::ColorSpace;
    use paint_core::pixel::from_rgba8;

    fn sample_doc() -> Document {
        let mut doc = Document::new(4, 2);
        doc.layers.clear();
        let mut a = paint_core::Layer::new("a");
        // насыщенный красный и полупрозрачный зелёный — проверка преобразования без предумножения
        for x in 0..2 {
            a.pixels.set(x, 0, from_rgba8([255, 0, 0, 255]));
            a.pixels.set(x, 1, from_rgba8([20, 220, 40, 128]));
        }
        let mut b = paint_core::Layer::new("b");
        b.pixels.set(3, 1, from_rgba8([200, 150, 130, 255]));
        doc.layers.push(a);
        doc.layers.push(b);
        doc
    }

    #[test]
    fn p3_roundtrip_for_all_color_managed_formats() {
        let dir = std::env::temp_dir().join(format!("grazysai-fmt-p3-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = sample_doc();
        for ext in ["sssp", "psd", "psb", "ora", "tif", "tiff"] {
            let p = dir.join(format!("a.{ext}"));
            let opts = crate::psd::SaveOptions { big: ext == "psb", color: ColorSpace::DisplayP3, ..Default::default() };
            save(&src, &p, opts).unwrap();
            let (back, _) = load(&p).unwrap();
            assert_eq!((back.width, back.height), (4, 2), "{ext}: размер");
            for x in 0..2 {
                let want = [255u16, 0, 0];
                // пиксель (x,0) есть только в слое «a»; слои читаются снизу вверх
                let a0 = back.layers[0].pixels.get(x, 0);
                let straight = paint_core::pixel::to_rgba8(a0);
                assert_eq!(straight[3], 255, "{ext}: альфа ({x},0)");
                for c in 0..3 {
                    assert!((straight[c] as i32 - want[c] as i32).abs() <= 2, "{ext}: ({x},0) rgb {straight:?} вместо {want:?}");
                }
                let a1 = paint_core::pixel::to_rgba8(back.layers[0].pixels.get(x, 1));
                assert!((a1[3] as i32 - 128).abs() <= 2, "{ext}: альфа ({x},1) = {}", a1[3]);
                assert!((a1[0] as i32 - 20).abs() <= 3 && (a1[1] as i32 - 220).abs() <= 3 && (a1[2] as i32 - 40).abs() <= 3, "{ext}: полупрозрачный {a1:?}");
            }
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn srgb_default_roundtrip_unchanged() {
        let dir = std::env::temp_dir().join(format!("grazysai-fmt-srgb-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = sample_doc();
        let p = dir.join("a.tif");
        save(&src, &p, crate::psd::SaveOptions::default()).unwrap();
        let (back, _) = load(&p).unwrap();
        let got = paint_core::pixel::to_rgba8(back.layers[0].pixels.get(0, 0));
        assert_eq!(&got[..3], &[255, 0, 0]);
        std::fs::remove_dir_all(dir).ok();
    }
}
