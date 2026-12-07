//! Замеры сведения плиток и штриха на больших холстах (вручную):
//! `cargo test --release -p paint-core --test perf_probe -- --ignored --nocapture`

use paint_core::pixel::{from_rgba8, to_rgba8};
use paint_core::tile::{ColorMap, TILE};
use paint_core::{BrushParams, Document, InputPoint, Layer, LiveStroke, Stroke};
use std::time::Instant;

fn painted_doc(w: u32, h: u32, layers: usize) -> Document {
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

fn all_keys(w: u32, h: u32) -> Vec<(i32, i32)> {
    let tw = (w as i32 + TILE - 1) / TILE;
    let th = (h as i32 + TILE - 1) / TILE;
    (0..th).flat_map(|ty| (0..tw).map(move |tx| (tx, ty))).collect()
}

#[test]
#[ignore = "замер"]
fn render_speed() {
    for (w, h, layers) in [(2048, 2048, 1), (2048, 2048, 10), (4096, 4096, 3), (4096, 4096, 10)] {
        let doc = painted_doc(w, h, layers);
        let keys = all_keys(w, h);
        let n = 300.min(keys.len());
        // прогрев
        for k in &keys[..n.min(20)] {
            std::hint::black_box(doc.render_tile(*k));
        }
        let threads = paint_core::threads();
        let t = Instant::now();
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if i >= n {
                        break;
                    }
                    std::hint::black_box(doc.render_tile(keys[i]));
                });
            }
        });
        let us = t.elapsed().as_secs_f64() * 1e6 / n as f64;
        eprintln!("холст {w}×{h}, слоёв {layers}: {us:.1} мкс/плитка, всего {:.2} мс/1000 плиток", us * 1000.0 / 1000.0);
    }
    // пустой холст: белый фон
    let doc = Document::new(4096, 4096);
    let keys = all_keys(4096, 4096);
    let n = 500;
    let t = Instant::now();
    for k in &keys[..n] {
        std::hint::black_box(doc.render_tile(*k));
    }
    eprintln!("пустой 4096: {:.1} мкс/плитка", t.elapsed().as_secs_f64() * 1e6 / n as f64);
    // весь пустой холст 8192 в потоках — как показ в окне
    let doc = Document::new(8192, 8192);
    let keys = all_keys(8192, 8192);
    let threads = paint_core::threads();
    let t = Instant::now();
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        for _ in 0..threads {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                if i >= keys.len() {
                    break;
                }
                std::hint::black_box(doc.render_tile(keys[i]));
            });
        }
    });
    eprintln!("пустой 8192 целиком: {:?} ({} плиток, {} потоков)", t.elapsed(), keys.len(), threads);
}

fn stroke_params(size: f32) -> BrushParams {
    let mut p = BrushParams::default();
    p.size = size;
    p
}

fn run_stroke(w: u32, size: f32, layers: usize, steps: usize) -> (f64, f64, usize) {
    let mut doc = painted_doc(w, w, layers);
    let mut live = paint_core::LiveStroke::new(vec![doc.layers.len() - 1], Stroke::new(stroke_params(size)), [30, 60, 200]);
    let step = 2.0;
    let mut add = 0.0;
    let mut upd = 0.0;
    let mut keys = 0;
    for i in 0..steps {
        let p = InputPoint { x: 400.0 + i as f32 * step, y: 500.0 + (i as f32 * 0.1).sin() * 50.0, pressure: 1.0 };
        let t = Instant::now();
        live.stroke.add_point(p);
        add += t.elapsed().as_secs_f64();
        let t = Instant::now();
        let k = doc.live_update(&mut live);
        upd += t.elapsed().as_secs_f64();
        keys += k.len();
    }
    (add * 1000.0 / steps as f64, upd * 1000.0 / steps as f64, keys)
}

#[test]
#[ignore = "замер"]
fn stroke_speed() {
    for (w, size, layers) in [(4096, 40.0, 10), (4096, 200.0, 10), (4096, 500.0, 10), (4096, 1000.0, 10), (8192, 200.0, 3), (8192, 500.0, 3)] {
        let (add, upd, keys) = run_stroke(w, size, layers, 200);
        eprintln!("штрих {w}, кисть {size}, слоёв {layers}: добавить {add:.2} мс, наложить {upd:.2} мс на точку, плиток {keys}");
    }
}

#[test]
#[ignore = "замер"]
fn pixel_convert_speed() {
    let mut out = 0u32;
    let t = Instant::now();
    for i in 0..20_000_000u32 {
        let p = [i as u16 % 30000, 200, 100, 30000];
        let c = to_rgba8(p);
        out = out.wrapping_add(c[0] as u32);
    }
    eprintln!("to_rgba8: {:.1} нс/пиксель ({out})", t.elapsed().as_secs_f64() * 1e9 / 20_000_000.0);
}

fn checksum(bytes: &[u8]) -> u64 {
    let (mut a, mut b) = (0xcbf2_9ce4_8422_2325u64, 0x9e37_79b9_7f4a_7c15u64);
    for &v in bytes {
        a = (a ^ v as u64).wrapping_mul(0x0000_0100_0000_01B3);
        b = b.rotate_left(7).wrapping_add(v as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    a ^ b
}

/// Отпечаток сведения: после ускорений он обязан совпасть с прежним.
#[test]
#[ignore = "эталон"]
fn render_fingerprint() {
    use paint_core::blend::BlendMode;
    let mut report = String::new();
    for (w, h, bg) in [(512u32, 512u32, Some([255u8, 255, 255])), (640, 384, None), (300, 700, Some([40, 90, 200]))] {
        let (wi, hi) = (w as i32, h as i32);
        let mut doc = Document::new(w, h);
        doc.background = bg;
        doc.bg_code = if bg.is_some() { 0x01 } else { 0x00 };
        doc.layers.clear();
        let modes = [BlendMode::ALL[0], BlendMode::ALL[1], BlendMode::ALL[3], BlendMode::ALL[10], BlendMode::ALL[18]];
        for (li, mode) in modes.iter().enumerate() {
            let mut l = Layer::new("l");
            l.mode = *mode;
            l.opacity = [1.0, 0.7, 0.35, 0.9, 0.5][li];
            for i in 0..(w * h / 3) as i32 {
                let x = (i * 37 + li as i32 * 51) % wi;
                let y = (i * 91 + li as i32 * 13) % hi;
                let a = ((i * 7 + li as i32 * 29) % 256) as u8;
                l.pixels.set(x, y, from_rgba8([(x % 256) as u8, (y % 256) as u8, ((x + y) % 256) as u8, a]));
            }
            doc.layers.push(l);
        }
        let mut mask = paint_core::layer::LayerMask { hide: paint_core::tile::MaskMap::new(), flags: [0; 4] };
        for y in 0..hi {
            for x in (wi / 2)..wi {
                mask.hide.set(x, y, (((x + y) as u32 * 13) % 0x4000) as u16);
            }
        }
        doc.layers[1].mask = Some(mask);
        let keys = all_keys(w, h);
        let mut sum = 0u64;
        for k in keys {
            let tile = doc.render_tile(k);
            // показ процессора кладёт плитку как непрозрачную: альфа обязана быть 255
            assert!(tile.chunks_exact(4).all(|p| p[3] == 255), "плитка {k:?} с альфой");
            sum ^= checksum(&tile).rotate_left(3);
        }
        report.push_str(&format!("{w}×{h}, bg {:?}: {sum:016x}\n", bg));
    }
    eprintln!("{report}");
}

/// Слой контура берёт копию фона до стопки. Проверка, что копия не «съедает» слои под ним.
#[test]
#[ignore = "эталон"]
fn line_art_fingerprint() {
    use paint_core::adjust::Adjust;
    let (w, h) = (256u32, 256u32);
    let mut doc = Document::new(w, h);
    doc.background = Some([255, 255, 255]);
    doc.layers.clear();
    let solid = |name: &str, c: [u8; 4]| {
        let mut l = Layer::new(name);
        for y in 0..h as i32 {
            for x in 0..w as i32 {
                l.pixels.set(x, y, from_rgba8(c));
            }
        }
        l
    };
    doc.layers.push(solid("red", [220, 30, 40, 255]));
    let mut blue = Layer::new("blue");
    for y in 40..180i32 {
        for x in 60..200i32 {
            blue.pixels.set(x, y, from_rgba8([30, 70, 220, 255]));
        }
    }
    doc.layers.push(blue);
    let mut line = Layer::new("line");
    line.adjust = Some(Adjust::LineArt(Default::default()));
    doc.layers.push(line);
    let mut folder = Layer::new("folder");
    folder.opacity = 0.8;
    let mut green = solid("green", [20, 200, 40, 160]);
    green.opacity = 0.6;
    let mut inner_line = Layer::new("inner_line");
    inner_line.adjust = Some(Adjust::LineArt(Default::default()));
    folder.children = Some(vec![green, inner_line]);
    doc.layers.push(folder);
    let mut sum = 0u64;
    for ty in 0..(h as i32 + TILE - 1) / TILE {
        for tx in 0..(w as i32 + TILE - 1) / TILE {
            let tile = doc.render_tile((tx, ty));
            sum ^= checksum(&tile).rotate_left(3);
        }
    }
    assert_eq!(format!("{sum:016x}"), "7f82fa77330dcaba");
}

/// Пачка точек через `add_points` обязана давать тот же мазок, что по одной.
#[test]
#[ignore = "эталон"]
fn batch_points_same() {
    let points: Vec<InputPoint> = (0..120)
        .map(|i| InputPoint { x: 60.0 + i as f32 * 3.2, y: 200.0 + (i as f32 * 0.15).sin() * 40.0, pressure: 1.0 })
        .collect();
    let stroke = || {
        let mut p = stroke_params(300.0);
        p.spacing = 0.08;
        Stroke::new(p)
    };
    let paint = |batched: bool| {
        let mut doc = painted_doc(512, 512, 3);
        let mut live = LiveStroke::new(vec![doc.layers.len() - 1], stroke(), [30, 60, 200]);
        if batched {
            for chunk in points.chunks(8) {
                live.stroke.add_points(chunk);
                doc.live_update(&mut live);
            }
        } else {
            for p in &points {
                live.stroke.add_point(*p);
                doc.live_update(&mut live);
            }
        }
        doc.live_finish(live);
        let mut sum = 0u64;
        for ty in 0..(512 / TILE) {
            for tx in 0..(512 / TILE) {
                sum ^= checksum(&doc.render_tile((tx, ty))).rotate_left(3);
            }
        }
        format!("{sum:016x}")
    };
    assert_eq!(paint(true), paint(false));
}

/// Отпечаток обычного мазка: пропуск жёсткой маски у немаскированных кистей его не меняет.
#[test]
#[ignore = "эталон"]
fn stroke_hash() {
    let mut doc = Document::new(512, 512);
    doc.background = Some([255, 255, 255]);
    doc.layers.clear();
    doc.layers.push(Layer::new("l"));
    let mut live = LiveStroke::new(vec![0], Stroke::new(stroke_params(600.0)), [30, 60, 200]);
    for i in 0..120 {
        let p = InputPoint { x: 60.0 + i as f32 * 3.2, y: 200.0 + (i as f32 * 0.15).sin() * 40.0, pressure: 1.0 };
        live.stroke.add_point(p);
        doc.live_update(&mut live);
    }
    doc.live_finish(live);
    let mut sum = 0u64;
    for ty in 0..(512 / TILE) {
        for tx in 0..(512 / TILE) {
            sum ^= checksum(&doc.render_tile((tx, ty))).rotate_left(3);
        }
    }
    eprintln!("stroke hash {sum:016x}");
}
