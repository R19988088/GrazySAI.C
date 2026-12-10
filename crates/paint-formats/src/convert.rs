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
        "psd" | "psb" => (crate::psd::load(path)?, Vec::new()),
        "ora" => (crate::ora::load(path)?, Vec::new()),
        "sssp" => {
            let loaded = crate::sssp::load(path)?;
            (loaded.document, loaded.warnings)
        }
        "tif" | "tiff" => match crate::tiff_layers::load(path) {
            Ok(v) => v,
            // Палитра, CMYK и прочее, чего нет в нашем чтении слоёв, — обычной картинкой.
            Err(e) => {
                let (w, h, rgba) = paint_core::io::load_image(path)
                    .map_err(|e2| format!("TIFF: {e}; обычное чтение тоже не удалось: {e2}"))?;
                (Document::from_rgba(w, h, &rgba), vec![format!("TIFF открыт как картинка без слоёв: {e}")])
            }
        },
        _ => {
            let (w, h, rgba) = paint_core::io::load_image(path)?;
            (Document::from_rgba(w, h, &rgba), Vec::new())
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
        "sai2" => crate::sai2_write::save(doc, path)?,
        "sssp" => return Ok(crate::sssp::save(doc, path)?),
        "psd" => crate::psd::save_with(doc, path, crate::psd::SaveOptions { big: false, ..psd })?,
        "psb" => crate::psd::save_with(doc, path, crate::psd::SaveOptions { big: true, ..psd })?,
        "ora" => crate::ora::save(doc, path)?,
        "tif" | "tiff" => return Ok(crate::tiff_layers::save(doc, path, psd)?),
        e if paint_core::io::IMAGE_EXTS.contains(&e) => paint_core::io::save_image(path, doc.width, doc.height, &doc.flatten())?,
        e => return Err(format!("не умею писать .{e}").into()),
    }
    Ok(Vec::new())
}
