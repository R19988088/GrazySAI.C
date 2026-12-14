//! Замер: сколько стоит плитка показа при слоях коррекции CMYK / Line Art / Halftone.
//! `cargo test --release -p paint-core --test adjust_probe -- --ignored --nocapture`

use paint_core::adjust::{
    Adjust, ChromaticAberration, CmykScreen, ColorBalance, Halftone, LineArt,
};
use paint_core::pixel::{from_rgba8, ONE};
use paint_core::tile::{ColorMap, TILE};
use paint_core::{Document, Layer, Stroke};
use std::time::Instant;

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
                    if (x / 8 + y / 8 + l as i32 * 3) % 7 != 0 {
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

fn adjust_layer(a: Adjust) -> Layer {
    let mut l = Layer::new("adj");
    l.adjust = Some(a);
    l
}

fn measure(doc: &Document, label: &str, keys: &[(i32, i32)]) {
    for k in &keys[..4.min(keys.len())] {
        std::hint::black_box(doc.render_tile(*k));
    }
    let threads = paint_core::threads();
    let t = Instant::now();
    // как в окне: пачку считают потоки
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some(k) = keys.get(i) else { break };
                std::hint::black_box(doc.render_tile(*k));
            });
        }
    });
    eprintln!(
        "{label}: {} плиток, {:.2} мс всего, {:.1} мкс/плитка ({} потоков)",
        keys.len(),
        t.elapsed().as_secs_f64() * 1000.0,
        t.elapsed().as_secs_f64() * 1e6 / keys.len() as f64,
        threads
    );
}

#[test]
#[ignore = "замер"]
fn adjust_tile_speed() {
    let (w, h) = (2048u32, 2048u32);
    let keys: Vec<(i32, i32)> = (0..8).flat_map(|y| (0..8).map(move |x| (x, y))).collect();
    for (label, extra) in [
        ("без коррекции", 0usize),
        ("CMYK", 1),
        ("Halftone", 2),
        ("Line Art", 3),
        ("все три", 4),
        ("Chromatic", 5),
        ("Chromatic high", 7),
        ("Color balance", 6),
    ] {
        let mut doc = painted(w, h, 4);
        match extra {
            1 => doc.layers.push(adjust_layer(Adjust::CmykScreenPrint(CmykScreen::default()))),
            2 => doc.layers.push(adjust_layer(Adjust::Halftone(Halftone::default()))),
            3 => doc.layers.push(adjust_layer(Adjust::LineArt(LineArt::default()))),
            4 => {
                doc.layers.push(adjust_layer(Adjust::CmykScreenPrint(CmykScreen::default())));
                doc.layers.push(adjust_layer(Adjust::Halftone(Halftone::default())));
                doc.layers.push(adjust_layer(Adjust::LineArt(LineArt::default())));
            }
            5 => doc.layers.push(adjust_layer(Adjust::ChromaticAberration(ChromaticAberration::default()))),
            6 => doc.layers.push(adjust_layer(Adjust::ColorBalance(ColorBalance::default()))),
            7 => doc.layers.push(adjust_layer(Adjust::ChromaticAberration(ChromaticAberration {
                strength: 98.0,
                edge_sharpen: 34.0,
                angle: 0.0,
                corner_boost: 32.0,
                dynamic_blur: 62.0,
            }))),
            _ => {}
        }
        measure(&doc, label, &keys);
    }
}

#[test]
#[ignore = "замер"]
fn adjust_single_tile_speed() {
    // одна плитка — как при штрихе: важно, за сколько она появится на экране
    let (w, h) = (2048u32, 2048u32);
    for (label, extra) in [
        ("без коррекции", 0usize), ("CMYK", 1), ("Halftone", 2), ("Line Art", 3), ("все три", 4),
        ("Chromatic", 5), ("Chromatic high", 7), ("Color balance", 6),
    ] {
        let mut doc = painted(w, h, 4);
        match extra {
            1 => doc.layers.push(adjust_layer(Adjust::CmykScreenPrint(CmykScreen::default()))),
            2 => doc.layers.push(adjust_layer(Adjust::Halftone(Halftone::default()))),
            3 => doc.layers.push(adjust_layer(Adjust::LineArt(LineArt::default()))),
            4 => {
                doc.layers.push(adjust_layer(Adjust::CmykScreenPrint(CmykScreen::default())));
                doc.layers.push(adjust_layer(Adjust::Halftone(Halftone::default())));
                doc.layers.push(adjust_layer(Adjust::LineArt(LineArt::default())));
            }
            5 => doc.layers.push(adjust_layer(Adjust::ChromaticAberration(ChromaticAberration::default()))),
            6 => doc.layers.push(adjust_layer(Adjust::ColorBalance(ColorBalance::default()))),
            7 => doc.layers.push(adjust_layer(Adjust::ChromaticAberration(ChromaticAberration {
                strength: 98.0,
                edge_sharpen: 34.0,
                angle: 0.0,
                corner_boost: 32.0,
                dynamic_blur: 62.0,
            }))),
            _ => {}
        }
        std::hint::black_box(doc.render_tile((0, 0)));
        let t = Instant::now();
        std::hint::black_box(doc.render_tile((3, 2)));
        eprintln!("{label}: одна плитка {:.2} мс", t.elapsed().as_secs_f64() * 1000.0);
    }
}

#[test]
#[ignore = "замер"]
fn stroke_with_adjust_speed() {
    // штрих на нижнем слое, коррекции сверху: сколько стоит один шаг штриха
    let (w, h) = (2048u32, 2048u32);
    for (label, extra) in [
        ("без коррекции", 0usize), ("CMYK", 1), ("Halftone", 2), ("Line Art", 3), ("все три", 4),
        ("Chromatic", 5), ("Chromatic high", 7), ("Color balance", 6),
    ] {
        let mut doc = painted(w, h, 4);
        match extra {
            1 => doc.layers.push(adjust_layer(Adjust::CmykScreenPrint(CmykScreen::default()))),
            2 => doc.layers.push(adjust_layer(Adjust::Halftone(Halftone::default()))),
            3 => doc.layers.push(adjust_layer(Adjust::LineArt(LineArt::default()))),
            4 => {
                doc.layers.push(adjust_layer(Adjust::CmykScreenPrint(CmykScreen::default())));
                doc.layers.push(adjust_layer(Adjust::Halftone(Halftone::default())));
                doc.layers.push(adjust_layer(Adjust::LineArt(LineArt::default())));
            }
            5 => doc.layers.push(adjust_layer(Adjust::ChromaticAberration(ChromaticAberration::default()))),
            6 => doc.layers.push(adjust_layer(Adjust::ColorBalance(ColorBalance::default()))),
            7 => doc.layers.push(adjust_layer(Adjust::ChromaticAberration(ChromaticAberration {
                strength: 98.0,
                edge_sharpen: 34.0,
                angle: 0.0,
                corner_boost: 32.0,
                dynamic_blur: 62.0,
            }))),
            _ => {}
        }
        // как в окне: холст уже показан, поля «линий» лежат в кэше до штриха
        for y in 5..10 {
            for x in 4..14 {
                std::hint::black_box(doc.render_tile((x, y)));
            }
        }
        let mut params = paint_core::BrushParams::default();
        params.size = 60.0;
        let mut live = paint_core::LiveStroke::new(vec![0], Stroke::new(params), [30, 60, 200]);
        let mut times: Vec<f64> = Vec::with_capacity(40);
        for i in 0..40 {
            let p = paint_core::InputPoint { x: 400.0 + i as f32 * 6.0, y: 500.0, pressure: 1.0 };
            live.stroke.add_point(p);
            let t = Instant::now();
            let keys = doc.live_update(&mut live);
            for k in keys {
                std::hint::black_box(doc.render_tile(k));
            }
            times.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        times.sort_by(f64::total_cmp);
        let med = times[times.len() / 2];
        let p90 = times[(times.len() * 9 / 10).min(times.len() - 1)];
        eprintln!(
            "{label}: шаг штриха медиана {med:.2} мс, 90% {p90:.2} мс, худший {:.2} мс",
            times[times.len() - 1]
        );
    }
}

const _: () = assert!(ONE == 32768);
