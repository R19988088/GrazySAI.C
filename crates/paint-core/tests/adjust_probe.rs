//! Замер: сколько стоит плитка показа при слоях коррекции CMYK / Line Art / Halftone.
//! `cargo test --release -p paint-core --test adjust_probe -- --ignored --nocapture`

use paint_core::adjust::{
    Adjust, ChromaticAberration, CmykScreen, ColorBalance, Details, Halftone, LineArt,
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
        ("Details", 8),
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
            8 => doc.layers.push(adjust_layer(Adjust::Details(Details::default()))),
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
        ("Details", 8),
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
            8 => doc.layers.push(adjust_layer(Adjust::Details(Details::default()))),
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
        ("Details", 8),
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
            8 => doc.layers.push(adjust_layer(Adjust::Details(Details::default()))),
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

#[test]
#[ignore = "замер"]
fn all_adjustments_tile_speed() {
    use paint_core::adjust::{CurvePoint, Curves, Stop};
    use paint_core::filters::{BrightnessContrast, HueSaturation, Levels};
    let (w, h) = (2048u32, 2048u32);
    let keys: Vec<(i32, i32)> = (0..8).flat_map(|y| (0..8).map(move |x| (x, y))).collect();
    let mut curves = Curves::default();
    curves.master = vec![CurvePoint::new(0.0, 0.0), CurvePoint::new(0.5, 0.68), CurvePoint::new(1.0, 1.0)];
    curves.per_channel[0] = vec![CurvePoint::new(0.0, 0.02), CurvePoint::new(1.0, 0.94)];
    curves.per_channel[2] = vec![CurvePoint::new(0.0, 0.1), CurvePoint::new(0.5, 0.4), CurvePoint::new(1.0, 1.0)];
    let cases: Vec<(&str, Option<Adjust>)> = vec![
        ("без коррекции", None),
        ("GradientMap", Some(Adjust::GradientMap(vec![Stop { at: 0.0, color: [10, 20, 40] }, Stop { at: 0.5, color: [200, 120, 60] }, Stop { at: 1.0, color: [255, 250, 235] }]))),
        ("Levels", Some(Adjust::Levels(Levels { in_black: 12, in_white: 240, gamma: 1.35, out_black: 6, out_white: 250 }))),
        ("HueSaturation", Some(Adjust::HueSaturation(HueSaturation { hue: 25, saturation: 18, luminance: 6, colorize: false }))),
        ("BrightnessContrast", Some(Adjust::BrightnessContrast(BrightnessContrast { brightness: 18, contrast: 12, depth: 0 }))),
        ("Invert", Some(Adjust::Invert)),
        ("Posterize", Some(Adjust::Posterize(6))),
        ("Threshold", Some(Adjust::Threshold(120))),
        ("Curves", Some(Adjust::Curves(curves.clone()))),
        ("ColorBalance", Some(Adjust::ColorBalance(ColorBalance {
            shadows: paint_core::adjust::ColorBalanceZone { cyan_red: 12, magenta_green: -6, yellow_blue: 4 },
            midtones: paint_core::adjust::ColorBalanceZone { cyan_red: -3, magenta_green: 8, yellow_blue: -5 },
            highlights: paint_core::adjust::ColorBalanceZone { cyan_red: 5, magenta_green: 2, yellow_blue: -7 },
            preserve_luminosity: true,
            tolerance: 0,
        }))),
        ("CMYK", Some(Adjust::CmykScreenPrint(CmykScreen::default()))),
        ("Halftone", Some(Adjust::Halftone(Halftone::default()))),
        ("LineArt", Some(Adjust::LineArt(LineArt::default()))),
        ("Chromatic", Some(Adjust::ChromaticAberration(ChromaticAberration::default()))),
    ];
    for (label, extra) in cases {
        let mut doc = painted(w, h, 4);
        if let Some(a) = extra {
            doc.layers.push(adjust_layer(a));
        }
        measure(&doc, label, &keys);
    }
}

#[test]
#[ignore = "замер"]
fn spatial_kernels_speed() {
    use paint_core::adjust::line_art_field;
    use paint_core::chromatic_apply;
    let n = 84usize;
    let mut px = vec![[0.0f32; 4]; n * n];
    for y in 0..n {
        for x in 0..n {
            let v = ((x * 7 + y * 13) % 200) as f32 / 255.0;
            let a = if (x / 9 + y / 11) % 5 == 0 { 0.0 } else { 1.0 };
            px[y * n + x] = [v * a, (1.0 - v) * a, v * 0.5 * a, a];
        }
    }
    let la = LineArt::default();
    let t = Instant::now();
    let mut field = Vec::new();
    for _ in 0..20 {
        field = line_art_field(&px, n, n, 10, 10, 64, 64, la.thickness);
    }
    eprintln!("line_art_field: {:.1} мкс", t.elapsed().as_secs_f64() * 1e6 / 20.0);
    let ca = ChromaticAberration::default();
    let pad = ca.reach() as usize;
    let pw = 64 + pad * 2;
    let p2 = vec![[0.2f32, 0.4, 0.6, 1.0]; pw * pw];
    let mut out = vec![[0.2f32, 0.4, 0.6, 1.0]; 4096];
    let t = Instant::now();
    for _ in 0..20 {
        chromatic_apply(&mut out, &p2, pw, pad, (5, 5), (2048, 2048), [0.0, 0.0, 0.0], &ca);
    }
    eprintln!("chromatic_apply: {:.1} мкс", t.elapsed().as_secs_f64() * 1e6 / 20.0);
}

const _: () = assert!(ONE == 32768);

#[test]
#[ignore = "замер"]
fn details_combine_speed() {
    let base: Vec<[f32; 4]> = (0..TILE * TILE)
        .map(|i| {
            let x = (i % 64) as f32 / 64.0;
            let y = (i / 64) as f32 / 64.0;
            [x, y, (x + y) * 0.5, 1.0]
        })
        .collect();
    let field: Vec<[f32; 4]> = (0..TILE * TILE)
        .map(|i| {
            let v = (i % 97) as f32 / 97.0;
            [v, v * 0.9, v * 0.8, 0.0]
        })
        .collect();
    let p = Details::default();
    // прогрев
    let mut warm = base.clone();
    paint_core::details_combine_tile(&mut warm, &base, &field, (0, 0), (1, 1), &p);
    let mut outs: Vec<Vec<[f32; 4]>> = (0..64).map(|_| base.clone()).collect();
    for round in 0..3 {
        let t = Instant::now();
        for o in outs.iter_mut() {
            paint_core::details_combine_tile(o, &base, &field, (0, 0), (1, 1), &p);
        }
        std::hint::black_box(&outs);
        let seq = t.elapsed().as_secs_f64() * 1000.0;
        let t = Instant::now();
        paint_core::par::for_each(&mut outs, |o| {
            paint_core::details_combine_tile(o, &base, &field, (0, 0), (1, 1), &p);
        });
        std::hint::black_box(&outs);
        let par = t.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "details combine round{round}: 64 sequential={seq:.3} ms, 64 parallel={par:.3} ms, threads={}",
            paint_core::threads()
        );
    }
}

#[test]
#[ignore = "замер"]
fn adjust_batch_speed() {
    let (w, h) = (2048u32, 2048u32);
    let keys: Vec<(i32, i32)> = (0..8).flat_map(|y| (0..8).map(move |x| (x, y))).collect();
    for (label, adj) in [
        ("Chromatic", Adjust::ChromaticAberration(ChromaticAberration::default())),
        ("CMYK", Adjust::CmykScreenPrint(CmykScreen::default())),
        ("Halftone", Adjust::Halftone(Halftone::default())),
        ("LineArt", Adjust::LineArt(LineArt::default())),
        ("Details", Adjust::Details(Details::default())),
    ] {
        let mut doc = painted(w, h, 4);
        doc.layers.push(adjust_layer(adj));
        let r = doc.display_render();
        let t = Instant::now();
        std::hint::black_box(doc.render_tiles_with(&keys, &r));
        eprintln!("{label}: пачка 64 плиток {:.2} мс", t.elapsed().as_secs_f64() * 1000.0);
    }
}
