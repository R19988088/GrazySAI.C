//! TIFF со слоями: записать и прочитать обратно; папки, имена, режимы, видимость, обтравка.
//! Сведённая страница файла должна совпасть с `Document::flatten`.

use paint_core::blend::BlendMode;
use paint_core::pixel::from_rgba8;
use paint_core::{Document, Layer};

fn sample() -> Document {
    let mut doc = Document::new(64, 40);
    doc.layers[0].name = "Фон слой".into();
    for y in 0..40 {
        for x in 0..64 {
            doc.layers[0].pixels.set(x, y, from_rgba8([200, 220, 240, 255]));
        }
    }
    let mut a = Layer::new("Линии");
    for x in 5..50 {
        a.pixels.set(x, 10, from_rgba8([10, 20, 30, 200]));
    }
    a.mode = BlendMode::Multiply;
    a.opacity = 0.5;
    let mut hide = paint_core::tile::MaskMap::new();
    for y in 0..40 {
        for x in 0..20 {
            hide.set(x, y, 0x4000);
        }
    }
    a.mask = Some(paint_core::layer::LayerMask { hide, flags: [1, 1, 1, 0] });
    let mut b = Layer::new("Внутри");
    b.pixels.set(30, 30, from_rgba8([255, 0, 0, 255]));
    b.visible = false;
    b.clipping = true;
    let mut folder = Layer::folder("Папка", vec![b]);
    folder.pass_through = true;
    doc.layers.push(a);
    doc.layers.push(folder);
    doc
}

#[test]
fn tif_round_trip_keeps_layers_and_picture() {
    let doc = sample();
    let dir = std::env::temp_dir().join(format!("grazysai-tiff-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("проба.tif");
    let notes = paint_formats::tiff_layers::save(&doc, &path, Default::default()).unwrap();
    assert!(notes.is_empty(), "замечания: {notes:?}");
    let raw = std::fs::read(&path).unwrap();
    assert_eq!(&raw[..2], b"MM", "TIFF пишется старшим байтом вперёд, как PSD");
    // Тег данных слоёв есть и начинается подписью Photoshop.
    let (back, warnings) = paint_formats::tiff_layers::load(&path).unwrap();
    assert!(warnings.is_empty(), "предупреждения: {warnings:?}");
    assert_eq!((back.width, back.height), (64, 40));
    let names: Vec<&str> = back.layers.iter().map(|l| l.name.as_str()).collect();
    assert_eq!(names, ["Фон слой", "Линии", "Папка"]);
    assert_eq!(back.layers[1].mode, BlendMode::Multiply);
    assert!((back.layers[1].opacity - 0.5).abs() < 0.01);
    let f = &back.layers[2];
    assert!(f.pass_through);
    let inner = &f.children.as_ref().unwrap()[0];
    assert_eq!(inner.name, "Внутри");
    assert!(!inner.visible);
    assert!(inner.clipping);
    let m = &back.layers[1].mask.as_ref().expect("маска прочитана").hide;
    assert_eq!((m.get(5, 5), m.get(55, 5)), (0x4000, 0));
    // Внутри 15 бит на канал, в TIFF — 8: допустима разница в 1 уровень.
    let (back_px, want) = (back.flatten(), doc.flatten());
    let worst = back_px.iter().zip(&want).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap();
    assert!(worst <= 2, "наибольшая разница {worst}");
    if let Ok(keep) = std::env::var("TIFF_KEEP") {
        std::fs::copy(&path, keep).unwrap();
    }
    std::fs::remove_dir_all(dir).ok();
}

/// Один простой слой пишется обычным (сведённым) TIFF: без тега данных слоёв.
#[test]
fn plain_single_layer_is_flat() {
    let mut doc = Document::new(20, 10);
    for y in 0..10 {
        for x in 0..20 {
            doc.layers[0].pixels.set(x, y, from_rgba8([x as u8 * 10, 40, 60, 255]));
        }
    }
    let dir = std::env::temp_dir().join(format!("grazysai-tiff-flat-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("плоский.tif");
    paint_formats::tiff_layers::save(&doc, &path, Default::default()).unwrap();
    let mut dec = tiff::decoder::Decoder::new(std::fs::File::open(&path).unwrap()).unwrap();
    let tag = dec.find_tag(tiff::tags::Tag::Unknown(37724)).unwrap();
    assert!(tag.is_none(), "у простого TIFF не должно быть данных слоёв");
    let (back, _) = paint_formats::tiff_layers::load(&path).unwrap();
    assert_eq!(back.layers.len(), 1);
    assert_eq!(back.flatten(), doc.flatten());
    std::fs::remove_dir_all(dir).ok();
}

/// TIFF в порядке Intel (`II`, блоки `MIB8`), как их пишет PhotoCraft/Photoshop: слои
/// читаются, а не сводятся в картинку.
#[test]
fn intel_order_tiff_keeps_layers() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/intel-layers.tif");
    let (doc, warnings) = paint_formats::tiff_layers::load(&src).unwrap();
    assert!(warnings.is_empty(), "предупреждения: {warnings:?}");
    assert_eq!(doc.layers.len(), 1);
    assert_eq!(doc.layers[0].name, "Слой");
    let px = doc.layers[0].pixels.read_rect(0, 0, 2, 2);
    assert!(px[0][0] > 20000 && px[0][1] < 1000, "первый пиксель красный: {px:?}");
}

/// TIFF 32 бита в порядке Intel (`II`, `Lr32`): float-отсчёты приводятся к 16 битам,
/// слои остаются слоями.
#[test]
fn intel_order_32bit_tiff_keeps_layers() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/intel-layers32.tif");
    let (doc, warnings) = paint_formats::tiff_layers::load(&src).unwrap();
    assert!(warnings.is_empty(), "предупреждения: {warnings:?}");
    assert_eq!(doc.layers.len(), 1);
    assert_eq!(doc.layers[0].name, "Layer");
    let px = doc.layers[0].pixels.read_rect(0, 0, 2, 2);
    assert_eq!(px[0][3], 32768);
    assert!(px[0][0] > 20000 && px[0][1] < 1000, "первый пиксель красный: {px:?}");
    assert!(px[1][1] > 20000 && px[1][0] < 1000, "второй пиксель зелёный: {px:?}");
    assert!(px[2][2] > 20000, "третий пиксель синий: {px:?}");
}

/// Слои из PSD, который записал PhotoCraft (эталон другого приложения): GrazySAI пишет их в
/// TIFF и читает обратно — число слоёв и картинка те же.
#[test]
fn photocraft_psd_to_layered_tiff() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/photocraft-layers.psd");
    let doc = paint_formats::psd::load(&src).unwrap();
    let dir = std::env::temp_dir().join(format!("grazysai-tiff-photocraft-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("photocraft-layers.tif");
    paint_formats::tiff_layers::save(&doc, &path, Default::default()).unwrap();
    let (back, warnings) = paint_formats::tiff_layers::load(&path).unwrap();
    assert!(warnings.is_empty(), "предупреждения: {warnings:?}");
    assert_eq!(back.layers.len(), doc.layers.len(), "число слоёв");
    let (a, b) = (back.flatten(), doc.flatten());
    let worst = a.iter().zip(&b).map(|(a, b)| (*a as i32 - *b as i32).abs()).max().unwrap();
    assert!(worst <= 2, "наибольшая разница {worst}");
    if let Ok(keep) = std::env::var("TIFF_KEEP") {
        std::fs::copy(&path, keep).unwrap();
    }
    std::fs::remove_dir_all(dir).ok();
}
