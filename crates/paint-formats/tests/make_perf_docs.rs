//! Генератор тестовых документов для замеров кадра в окне (виртуальное перо + PAINT_FRAMES).
//! `cargo test --release -p paint-formats --test make_perf_docs -- --ignored --nocapture`

use paint_core::adjust::{
    Adjust, ChromaticAberration, CmykScreen, CurvePoint, Curves, Halftone, LineArt,
};
use paint_core::filters::BrightnessContrast;
use paint_core::pixel::from_rgba8;
use paint_core::tile::{ColorMap, TILE};
use paint_core::{Document, Layer};
use std::path::PathBuf;

fn painted(w: u32, h: u32, layers: usize) -> Document {
    let mut doc = Document::new(w, h);
    doc.layers.clear();
    for l in 0..layers {
        let mut layer = Layer::new(&format!("l{l}"));
        let mut px = ColorMap::new();
        let tw = (w as i32 + TILE - 1) / TILE;
        let th = (h as i32 + TILE - 1) / TILE;
        for ty in 0..th {
            for tx in 0..tw {
                let t = px.tile_mut((tx, ty));
                for i in 0..t.0.len() {
                    let x = (i % 64) as i32 + tx * TILE;
                    let y = (i / 64) as i32 + ty * TILE;
                    if l == 0 {
                        t.0[i] = from_rgba8([200, 180, 160, 255]);
                    } else if (x / 8 + y / 8 + l as i32 * 3) % 7 != 0 {
                        let a = ((x * 3 + y + l as i32 * 31) % 256) as u8;
                        t.0[i] = from_rgba8([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8, a]);
                    }
                }
            }
        }
        layer.pixels = px;
        doc.layers.push(layer);
    }
    doc
}

fn adj(name: &str, a: Adjust) -> Layer {
    let mut l = Layer::new(name);
    l.adjust = Some(a);
    l
}

fn out_dir() -> PathBuf {
    let d = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tmp/perf");
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
#[ignore = "генератор документов для замеров"]
fn make_perf_docs() {
    let (w, h) = (4096u32, 4096u32);
    let dir = out_dir();
    // 1) 6 слоёв, без коррекций
    let mut doc = painted(w, h, 6);
    paint_formats::sai2_write::save(&doc, &dir.join("layers6.sai2")).unwrap();
    // 2) 6 слоёв + BC + Curves (стек, который умеет видеокарта)
    let mut curves = Curves::default();
    curves.master = vec![CurvePoint::new(0.0, 0.0), CurvePoint::new(0.5, 0.68), CurvePoint::new(1.0, 1.0)];
    doc.layers.push(adj("BC", Adjust::BrightnessContrast(BrightnessContrast { brightness: 18, contrast: 12, depth: 0 })));
    doc.layers.push(adj("Curves", Adjust::Curves(curves)));
    paint_formats::sai2_write::save(&doc, &dir.join("layers6_bc_curves.sai2")).unwrap();
    // 3) 6 слоёв + CMYK + Halftone + LineArt (тяжёлые печатные коррекции)
    let mut doc = painted(w, h, 6);
    doc.layers.push(adj("CMYK", Adjust::CmykScreenPrint(CmykScreen::default())));
    doc.layers.push(adj("Halftone", Adjust::Halftone(Halftone::default())));
    doc.layers.push(adj("LineArt", Adjust::LineArt(LineArt::default())));
    paint_formats::sai2_write::save(&doc, &dir.join("layers6_print3.sai2")).unwrap();
    // 4) 6 слоёв + BC + CMYK + Chromatic
    let mut doc = painted(w, h, 6);
    doc.layers.push(adj("BC", Adjust::BrightnessContrast(BrightnessContrast { brightness: 18, contrast: 12, depth: 0 })));
    doc.layers.push(adj("CMYK", Adjust::CmykScreenPrint(CmykScreen::default())));
    doc.layers.push(adj("Chromatic", Adjust::ChromaticAberration(ChromaticAberration::default())));
    paint_formats::sai2_write::save(&doc, &dir.join("layers6_bc_cmyk_chroma.sai2")).unwrap();
    eprintln!("written to {}", dir.display());
}