//! Замер кэша холста в двух сценариях, о которых просил пользователь:
//!  (1) крупная кисть при уменьшенном масштабе (LOD > 0);
//!  (2) стопка «много слоёв + слои коррекции».
//! `cargo test --release -p paint-core --test canvas_cache_probe -- --ignored --nocapture`

use paint_core::adjust::{
    Adjust, ChromaticAberration, ColorBalance, ColorBalanceZone, CmykScreen, CurvePoint, Curves,
    Halftone, LineArt,
};
use paint_core::filters::{BrightnessContrast, HueSaturation, Levels};
use paint_core::pixel::from_rgba8;
use paint_core::tile::{ColorMap, TILE};
use paint_core::{BrushParams, Document, InputPoint, Layer, LiveStroke, Stroke};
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
                    if l == 0 {
                        // нижний слой — плотная заливка с текстурой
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

fn adjust_layer(a: Adjust) -> Layer {
    let mut l = Layer::new("adj");
    l.adjust = Some(a);
    l
}

fn curves() -> Curves {
    let mut c = Curves::default();
    c.master = vec![CurvePoint::new(0.0, 0.0), CurvePoint::new(0.5, 0.68), CurvePoint::new(1.0, 1.0)];
    c
}

fn cfg_bc() -> Adjust {
    Adjust::BrightnessContrast(BrightnessContrast { brightness: 18, contrast: 12, depth: 0 })
}
fn cfg_curves() -> Adjust {
    Adjust::Curves(curves())
}
fn cfg_levels() -> Adjust {
    Adjust::Levels(Levels { in_black: 12, in_white: 240, gamma: 1.35, out_black: 6, out_white: 250 })
}
fn cfg_hs() -> Adjust {
    Adjust::HueSaturation(HueSaturation { hue: 25, saturation: 18, luminance: 6, colorize: false })
}
fn cfg_cb() -> Adjust {
    Adjust::ColorBalance(ColorBalance {
        shadows: ColorBalanceZone { cyan_red: 12, magenta_green: -6, yellow_blue: 4 },
        midtones: ColorBalanceZone { cyan_red: -3, magenta_green: 8, yellow_blue: -5 },
        highlights: ColorBalanceZone { cyan_red: 5, magenta_green: 2, yellow_blue: -7 },
        preserve_luminosity: true,
        tolerance: 0,
    })
}

fn time_single(doc: &Document, keys: &[(i32, i32)]) -> f64 {
    let dr = doc.display_render();
    let _ = doc.render_tile_with(keys[0], &dr);
    let t = Instant::now();
    let mut n = 0usize;
    for k in keys {
        let out = doc.render_tile_with(*k, &dr);
        n += out.len();
        std::hint::black_box(&out);
    }
    let _ = n;
    t.elapsed().as_secs_f64() * 1e6 / keys.len() as f64
}

fn time_parallel(doc: &Document, dr: &paint_core::document::DisplayRender, keys: &[(i32, i32)]) -> f64 {
    if keys.is_empty() {
        return 0.0;
    }
    let threads = paint_core::threads().max(1);
    let parts = keys.len().clamp(1, threads);
    let chunk = keys.len().div_ceil(parts);
    let t = Instant::now();
    std::thread::scope(|scope| {
        for part in keys.chunks(chunk) {
            let dr = dr;
            scope.spawn(move || {
                for k in part {
                    let out = doc.render_tile_with(*k, dr);
                    std::hint::black_box(&out);
                }
            });
        }
    });
    t.elapsed().as_secs_f64() * 1000.0
}

/// Как `decode_tile_level` из paint-app: целочисленное среднее k×k по RGBA-байтам.
fn decode_level(bytes: &[u8], level: u32) -> Vec<[u8; 3]> {
    if level == 0 {
        let mut out = Vec::with_capacity((TILE * TILE) as usize);
        for p in bytes.chunks_exact(4) {
            out.push([p[0], p[1], p[2]]);
        }
        out
    } else {
        let (k, cs) = (1usize << level, (TILE >> level) as usize);
        let n = (k * k) as u32;
        let mut out = Vec::with_capacity(cs * cs);
        for y in 0..cs {
            for x in 0..cs {
                let (mut r, mut g, mut b) = (0u32, 0u32, 0u32);
                for yy in 0..k {
                    for xx in 0..k {
                        let i = ((y * k + yy) * TILE as usize + x * k + xx) * 4;
                        r += bytes[i] as u32;
                        g += bytes[i + 1] as u32;
                        b += bytes[i + 2] as u32;
                    }
                }
                out.push([(r / n) as u8, (g / n) as u8, (b / n) as u8]);
            }
        }
        out
    }
}

#[test]
#[ignore = "замер"]
fn tile_stack_costs() {
    let (w, h) = (2048u32, 2048u32);
    let keys: Vec<(i32, i32)> = (0..8).flat_map(|y| (0..8).map(move |x| (x + 4, y + 4))).collect();
    let cases: Vec<(&str, usize, Vec<Adjust>)> = vec![
        ("1 слой", 1, vec![]),
        ("4 слоя", 4, vec![]),
        ("8 слоёв", 8, vec![]),
        ("4 слоя + BC", 4, vec![cfg_bc()]),
        ("8 слоёв + BC", 8, vec![cfg_bc()]),
        ("8 слоёв + BC + Curves", 8, vec![cfg_bc(), cfg_curves()]),
        ("8 слоёв + Levels", 8, vec![cfg_levels()]),
        ("8 слоёв + HueSat", 8, vec![cfg_hs()]),
        ("8 слоёв + ColorBalance", 8, vec![cfg_cb()]),
        ("4 слоя + CMYK", 4, vec![Adjust::CmykScreenPrint(CmykScreen::default())]),
        ("4 слоя + Halftone", 4, vec![Adjust::Halftone(Halftone::default())]),
        ("4 слоя + LineArt", 4, vec![Adjust::LineArt(LineArt::default())]),
        ("4 слоя + Chromatic", 4, vec![Adjust::ChromaticAberration(ChromaticAberration::default())]),
        ("8 слоёв + BC + Curves + CMYK + Halftone", 8, vec![cfg_bc(), cfg_curves(), Adjust::CmykScreenPrint(CmykScreen::default()), Adjust::Halftone(Halftone::default())]),
        ("8 слоёв + LineArt + BC", 8, vec![Adjust::LineArt(LineArt::default()), cfg_bc()]),
    ];
    for (label, layers, adjusts) in cases {
        let mut doc = painted(w, h, layers);
        for a in adjusts {
            doc.layers.push(adjust_layer(a));
        }
        // прогрев (в т.ч. поля LineArt в кэше соседей)
        for k in &keys[..8.min(keys.len())] {
            std::hint::black_box(doc.render_tile(*k));
        }
        let us = time_single(&doc, &keys);
        let par = time_parallel(&doc, &doc.display_render(), &keys);
        eprintln!("{label}: {:.1} мкс/плитка (один поток); 64 плитки параллельно: {:.1} мс", us, par);
    }
}

/// Раздельный замер штриха крупной кистью: `add_points` (наложение маски отпечатков) и
/// `live_update` (запись в слой и предпросмотр). Пачки — по 8 точек, как в `drain_points`.
#[test]
#[ignore = "замер"]
fn big_brush_mask_cost() {
    let (w, h) = (4096u32, 4096u32);
    let (pf, pm) = paint_core::stroke::bench_stroke_paths(300);
    let (tk_m, tk_i, tk_e, tk_ff) = paint_core::stroke::bench_tile_paths(200);
    eprintln!("ns/px: flat_avx2 {pf:.3}, mask_row {pm:.3}; tile: mask {tk_m:.3}, flat-tile {tk_i:.3}, edge-tile {tk_e:.3}, fill_full {tk_ff:.3}");
    let mut doc = painted(w, h, 6);
    let top = 5usize;
    for (label, step) in [("100% (шаг 7.9 px)", 7.9f32), ("25% (шаг 27.5 px)", 27.5f32)] {
        let mut params = BrushParams::default();
        params.size = 400.0;
        params.size_by_pressure = false;
        let mut live = LiveStroke::new(vec![top], Stroke::new(params), [30, 60, 200]);
        let mut p = InputPoint { x: 150.0, y: 900.0, pressure: 1.0 };
        live.stroke.add_point(p);
        let mut add = Vec::new();
        let mut upd = Vec::new();
        let mut keys = Vec::new();
        let mut batch = Vec::new();
        for i in 0..120 {
            p.x += step;
            batch.push(p);
            if batch.len() == 8 || i == 119 {
                let t0 = Instant::now();
                live.stroke.add_points(&batch);
                add.push(t0.elapsed().as_secs_f64() * 1000.0);
                let t1 = Instant::now();
                let ks = doc.live_update(&mut live);
                upd.push(t1.elapsed().as_secs_f64() * 1000.0);
                keys.push(ks.len());
                batch.clear();
            }
        }
        let stat = |v: &mut Vec<f64>| {
            v.sort_by(f64::total_cmp);
            let n = v.len();
            (v.iter().sum::<f64>() / n as f64, v[n / 2], v[n * 95 / 100], v[n - 1])
        };
        let (aa, am, a95, amax) = stat(&mut add);
        let (ua, um, u95, umax) = stat(&mut upd);
        let mean_keys = keys.iter().sum::<usize>() as f64 / keys.len() as f64;
        eprintln!(
            "{label}: add_points avg {aa:.2} med {am:.2} p95 {a95:.2} max {amax:.2} мс; live_update avg {ua:.2} med {um:.2} p95 {u95:.2} max {umax:.2} мс; keys сред. {mean_keys:.0}"
        );
    }
}

#[test]
#[ignore = "замер"]
fn big_brush_zoom_sim() {
    for (label, layers, adjustments) in [
        ("6 слоёв", 6usize, Vec::<Adjust>::new()),
        ("6 слоёв + BC + Curves", 6, vec![cfg_bc(), cfg_curves()]),
        ("6 слоёв + CMYK + Halftone", 6, vec![Adjust::CmykScreenPrint(CmykScreen::default()), Adjust::Halftone(Halftone::default())]),
        ("6 слоёв + LineArt + BC", 6, vec![Adjust::LineArt(LineArt::default()), cfg_bc()]),
    ] {
        for (zoom_label, step, level) in [("100%", 40.0f32, 0u32), ("25% (LOD2)", 160.0, 2)] {
            let (w, h) = (4096u32, 4096u32);
            let mut doc = painted(w, h, layers);
            for a in adjustments.clone() {
                doc.layers.push(adjust_layer(a));
            }
            let top = (layers - 1) as usize;
            let mut params = BrushParams::default();
            params.size = 400.0;
            params.size_by_pressure = false;
            let mut live = LiveStroke::new(vec![top], Stroke::new(params), [30, 60, 200]);
            let dr = doc.display_render();
            let mut p = InputPoint { x: 300.0, y: 1400.0, pressure: 1.0 };
            live.stroke.add_point(p);
            let mut t_live = Vec::new();
            let mut t_render = Vec::new();
            let mut t_decode = Vec::new();
            let mut keys_n = Vec::new();
            for _ in 0..36 {
                p.x += step;
                live.stroke.add_point(p);
                let t0 = Instant::now();
                let keys = doc.live_update(&mut live);
                t_live.push(t0.elapsed().as_secs_f64() * 1000.0);
                keys_n.push(keys.len());
                let t1 = Instant::now();
                let parts = keys.len().clamp(1, paint_core::threads());
                let chunk = keys.len().div_ceil(parts).max(1);
                if !keys.is_empty() {
                    // собираем байты, как render_pending
                    let doc_ref = &doc;
                    let out = std::thread::scope(|scope| {
                        let handles: Vec<_> = keys
                            .chunks(chunk)
                            .map(|ks| {
                                let dr = &dr;
                                scope.spawn(move || ks.iter().map(|k| doc_ref.render_tile_with(*k, dr)).collect::<Vec<_>>())
                            })
                            .collect();
                        let mut all = Vec::new();
                        for h in handles {
                            all.extend(h.join().unwrap_or_default());
                        }
                        all
                    });
                    t_render.push(t1.elapsed().as_secs_f64() * 1000.0);
                    let t2 = Instant::now();
                    for b in &out {
                        std::hint::black_box(decode_level(b, level));
                    }
                    t_decode.push(t2.elapsed().as_secs_f64() * 1000.0);
                }
            }
            let med = |v: &mut Vec<f64>| {
                if v.is_empty() {
                    return 0.0;
                }
                v.sort_by(f64::total_cmp);
                v[v.len() / 2]
            };
            let mean_keys = keys_n.iter().sum::<usize>() as f64 / keys_n.len() as f64;
            let max_keys = keys_n.iter().copied().max().unwrap_or(0);
            eprintln!(
                "{label} @ {zoom_label}: keys средnее {mean_keys:.0} (макс {max_keys}); штрих {:.1} мс, показ {:.1} мс, декод {:.1} мс",
                med(&mut t_live),
                med(&mut t_render),
                med(&mut t_decode)
            );
        }
    }
}