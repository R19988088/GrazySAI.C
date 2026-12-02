//! Импорт документов Clip Studio Paint. Формат проприетарный: неизвестные объекты
//! сохраняются для просмотра через встроенный предварительный рендер холста.

use clipfile::{ClipFile, Database, LayerTree, Limits, PixelFormat, RasterDataState};
use paint_core::{blend::BlendMode, document::Document, layer::Layer, pixel::from_rgba8};
use std::{error::Error, fs::File, path::Path};

type Res<T> = Result<T, Box<dyn Error>>;

pub fn load(path: &Path) -> Res<(Document, Vec<String>)> {
    let mut clip = ClipFile::open(File::open(path)?)?;
    let model = clip.read_document()?;
    let canvas = model
        .project()
        .primary_canvas_id()
        .and_then(|id| model.canvas(id))
        .or_else(|| model.canvases().first())
        .ok_or("В .clip нет холста")?;
    let (width, height) = (dimension(canvas.width())?, dimension(canvas.height())?);
    let tree = model
        .layer_tree(canvas.id())
        .ok_or("В .clip нет дерева слоёв")?;
    let database = clip.open_database()?;
    let mut warnings = Vec::new();
    let mut unsupported = false;
    let layers = read_children(
        &mut clip,
        &database,
        &model,
        tree,
        tree.root_layer_id(),
        &mut warnings,
        &mut unsupported,
    )?;
    let mut doc = Document::new(width, height);
    doc.layers = if layers.is_empty() {
        vec![Layer::new("Слой 1")]
    } else {
        layers
    };
    doc.background = None;
    doc.bg_code = 0;
    if canvas.resolution().is_finite() && canvas.resolution() > 0.0 {
        doc.resolution = (canvas.resolution() / 2.54 * 65536.0).clamp(0.0, u32::MAX as f64) as u32;
    }
    if unsupported {
        if let Some(preview) = database.canvas_preview(canvas.id(), Limits::default())? {
            let mut layer = preview_layer(preview.data(), width, height)?;
            layer.name = "Предпросмотр CLIP — неподдерживаемые объекты".into();
            for layer in &mut doc.layers {
                layer.visible = false;
            }
            doc.layers.push(layer);
            warnings.push("Часть объектов .clip (например, 3D) не имеет доступного редактируемого растра. Показан сохранённый Clip Studio предпросмотр; исходные слои оставлены скрытыми.".into());
        } else {
            warnings.push("Часть объектов .clip не может быть отображена: файл не содержит доступного предпросмотра.".into());
        }
    }
    Ok((doc, warnings))
}

fn dimension(value: f64) -> Res<u32> {
    if !value.is_finite() || value < 1.0 || value > 30_000.0 || value.fract() != 0.0 {
        return Err(format!("недопустимый размер холста .clip: {value}").into());
    }
    Ok(value as u32)
}

fn read_children(
    clip: &mut ClipFile<File>,
    database: &Database,
    model: &clipfile::Document,
    tree: &LayerTree,
    parent: i64,
    warnings: &mut Vec<String>,
    unsupported: &mut bool,
) -> Res<Vec<Layer>> {
    // Связанный список CLIP идёт снизу вверх (Paper у образца — первый).
    let mut output = Vec::new();
    for &id in tree.children_of(parent).unwrap_or_default() {
        let source = model.layer(id).ok_or("Слой .clip отсутствует в базе")?;
        let name = source.name().filter(|s| !s.is_empty()).unwrap_or("Слой");
        let mut layer = Layer::new(name);
        layer.visible = source.is_visible();
        layer.opacity = source.opacity_fraction().clamp(0.0, 1.0) as f32;
        layer.clipping = source.is_clipped();
        layer.lock_all = source.lock_flags() != 0;
        let raw_mode = source.blend_mode().raw();
        layer.mode = blend(raw_mode, warnings, name);
        if !matches!(raw_mode, 0..=22 | 30 | 36) {
            *unsupported = true;
        }
        if source.mask_mipmap_id().is_some() {
            *unsupported = true;
            warnings.push(format!(
                "Маска слоя «{name}» показана через предпросмотр .clip"
            ));
        }
        if source.is_folder() {
            layer.children = Some(read_children(
                clip,
                database,
                model,
                tree,
                id,
                warnings,
                unsupported,
            )?);
            layer.pass_through = source.blend_mode().raw() == 30;
        } else if let Some(raster_source) = database.layer_raster_source(id)? {
            let raster = clip.decode_raster(database, &raster_source)?;
            if raster.data_state() == RasterDataState::Present {
                layer.pixels = pixels(&raster)?;
                if !source.kind().is_pixel() {
                    warnings.push(format!(
                        "Слой «{name}» перенесён как растр; исходный тип {} в GrazySAI не редактируется",
                        source.kind().raw()
                    ));
                }
            } else if name.eq_ignore_ascii_case("paper") {
                // В CLIP бумага часто задана сплошной заливкой, без внешнего блока.
                if raster.pixels().first().copied() == Some(255) {
                    layer.pixels = pixels(&raster)?;
                } else {
                    *unsupported = true;
                    warnings.push(format!("Бумага «{name}» показана через предпросмотр .clip"));
                }
            } else if !source.kind().is_pixel() {
                *unsupported = true;
                warnings.push(format!(
                    "Слой «{name}» имеет тип {}, который нельзя изменить в GrazySAI как растровый",
                    source.kind().raw()
                ));
            } else if raster.data_state() == RasterDataState::MissingExternalChunk {
                *unsupported = true;
                warnings.push(format!(
                    "Для слоя «{name}» в .clip отсутствует блок пикселей"
                ));
            }
        } else if !source.kind().is_pixel() {
            *unsupported = true;
            warnings.push(format!(
                "Слой «{name}» имеет тип {}, который пока не читается",
                source.kind().raw()
            ));
        }
        output.push(layer);
    }
    Ok(output)
}

fn pixels(raster: &clipfile::RasterImage) -> Res<paint_core::tile::ColorMap> {
    let mut map = paint_core::tile::ColorMap::new();
    let width = raster.width();
    let height = raster.height();
    let stride = match raster.format() {
        PixelFormat::Rgba8 => 4,
        PixelFormat::GrayAlpha8 => 2,
        PixelFormat::Gray8 => 1,
        _ => return Err("неизвестный формат пикселей .clip".into()),
    };
    for (i, px) in raster.pixels().chunks_exact(stride).enumerate() {
        let rgba = match raster.format() {
            PixelFormat::Rgba8 => [px[0], px[1], px[2], px[3]],
            PixelFormat::GrayAlpha8 => [px[0], px[0], px[0], px[1]],
            PixelFormat::Gray8 => [px[0], px[0], px[0], 255],
            _ => unreachable!(),
        };
        if rgba[3] != 0 {
            map.set(
                (i as u32 % width) as i32,
                (i as u32 / width) as i32,
                from_rgba8(rgba),
            );
        }
    }
    debug_assert_eq!(
        raster.pixels().len() / stride,
        width as usize * height as usize
    );
    Ok(map)
}

fn preview_layer(png_data: &[u8], width: u32, height: u32) -> Res<Layer> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(png_data));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info()?;
    let mut buffer = vec![0u8; reader.output_buffer_size()];
    let frame = reader.next_frame(&mut buffer)?;
    let bytes = &buffer[..frame.buffer_size()];
    let channels = match frame.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Grayscale => 1,
        _ => return Err("неизвестный цветовой формат предпросмотра .clip".into()),
    };
    let mut layer = Layer::new("Предпросмотр CLIP");
    for y in 0..height {
        let sy = (u64::from(y) * u64::from(frame.height) / u64::from(height)) as usize;
        for x in 0..width {
            let sx = (u64::from(x) * u64::from(frame.width) / u64::from(width)) as usize;
            let i = (sy * frame.width as usize + sx) * channels;
            let p = match channels {
                4 => [bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]],
                3 => [bytes[i], bytes[i + 1], bytes[i + 2], 255],
                2 => [bytes[i], bytes[i], bytes[i], bytes[i + 1]],
                _ => [bytes[i], bytes[i], bytes[i], 255],
            };
            if p[3] != 0 {
                layer.pixels.set(x as i32, y as i32, from_rgba8(p));
            }
        }
    }
    Ok(layer)
}

fn blend(raw: i64, warnings: &mut Vec<String>, name: &str) -> BlendMode {
    match raw {
        0 | 30 => BlendMode::Normal,
        1 => BlendMode::Darken,
        2 => BlendMode::Multiply,
        3 => BlendMode::ColorBurn,
        4 => BlendMode::LinearBurn,
        5 => BlendMode::Subtract,
        6 => BlendMode::DarkerColor,
        7 => BlendMode::Lighten,
        8 => BlendMode::Screen,
        9 | 10 => BlendMode::ColorDodge,
        11 | 12 => BlendMode::LinearDodge,
        13 => BlendMode::LighterColor,
        14 => BlendMode::Overlay,
        15 => BlendMode::SoftLight,
        16 => BlendMode::HardLight,
        17 => BlendMode::VividLight,
        18 => BlendMode::LinearLight,
        19 => BlendMode::PinLight,
        20 => BlendMode::HardMix,
        21 => BlendMode::Difference,
        22 => BlendMode::Exclusion,
        36 => BlendMode::Divide,
        _ => {
            warnings.push(format!(
                "Неизвестный режим наложения {raw} у слоя «{name}»: показан обычный"
            ));
            BlendMode::Normal
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "set CLIP_SAMPLE to a locally available .clip file"]
    fn sample_import_and_thumbnail() {
        let path = std::env::var_os("CLIP_SAMPLE").expect("CLIP_SAMPLE");
        let path = Path::new(&path);
        let (doc, warnings) = load(path).expect("import CLIP");
        assert!(doc.width > 0 && doc.height > 0);
        assert!(!doc.layers.is_empty());
        let (width, height, rgba) = crate::preview::thumbnail(path, 128).expect("CLIP thumbnail");
        assert_eq!(width.max(height), 128);
        assert_eq!(rgba.len(), (width * height * 4) as usize);
        println!(
            "{}x{}, {} layers, {} warnings",
            doc.width,
            doc.height,
            doc.layers.len(),
            warnings.len()
        );
    }
}
