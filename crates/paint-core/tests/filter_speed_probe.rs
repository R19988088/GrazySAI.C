//! Замер всех фильтров на холсте 960×540: время и отпечаток результата (ускорение не должно
//! менять отпечаток). Запуск:
//! `cargo test --release -p paint-core --test filter_speed_probe -- --ignored --nocapture`;
//! `FILTER_ONLY=имя` — только один фильтр.
use paint_core::curve::PressureCurve;
use paint_core::filters::*;
use paint_core::pixel::{from_rgba8, ONE};
use paint_core::tile::ColorMap;
use std::time::Instant;

const W: u32 = 960;
const H: u32 = 540;

fn fnv(h: &mut u64, v: u64) {
    *h ^= v;
    *h = h.wrapping_mul(0x100000001b3);
}

fn hash_map(m: &ColorMap) -> u64 {
    let mut keys: Vec<_> = m.tiles.keys().copied().collect();
    keys.sort_unstable();
    let mut h = 0xcbf29ce484222325;
    for k in keys {
        fnv(&mut h, (k.0 as u64) << 32 | k.1 as u32 as u64);
        for p in m.tiles[&k].0.iter() {
            for c in p {
                fnv(&mut h, u64::from(*c));
            }
        }
    }
    h
}

/// Непрозрачная картинка на весь холст: полосы, круги и градиент.
fn picture() -> ColorMap {
    let mut m = ColorMap::new();
    for y in 0..H as i32 {
        for x in 0..W as i32 {
            let r = ((x * 255 / W as i32) % 256) as u8;
            let g = ((y * 255 / H as i32) % 256) as u8;
            let dx = x - W as i32 / 2;
            let dy = y - H as i32 / 2;
            let d = ((dx * dx + dy * dy) as f32).sqrt();
            let b = if d % 160.0 < 80.0 { 220 } else { 40 };
            m.set(x, y, from_rgba8([r, g, b, 255]));
        }
    }
    m
}

fn run(name: &str, f: impl FnOnce() -> ColorMap) {
    if let Ok(only) = std::env::var("FILTER_ONLY") {
        if only != name {
            return;
        }
    }
    let t = Instant::now();
    let out = f();
    let ms = t.elapsed().as_secs_f64() * 1000.0;
    let h = hash_map(&out);
    println!("{name:<22} {ms:>9.1} ms  {h:016x}");
}

#[test]
#[ignore = "замер скорости всех фильтров, только по запросу"]
fn filter_speed_probe() {
    let pic = picture();
    let all = |_: i32, _: i32| ONE;
    let (w, h) = (W, H);
    println!("потоков: {}, холст {w}×{h}", paint_core::threads());

    run("hue-saturation", || map_pixels(&pic, &all, &|p| HueSaturation { hue: 30, saturation: 20, luminance: 10, colorize: false }.apply(p)));
    run("brightness-contrast", || brightness_contrast_map(&pic, &all, &BrightnessContrast { brightness: 20, contrast: 30, depth: 10 }));
    run("brightness-default", || brightness_contrast_map(&pic, &all, &BrightnessContrast { brightness: 20, contrast: 30, depth: 0 }));
    run("levels", || levels_map(&pic, &all, &Levels { in_black: 10, in_white: 240, gamma: 1.3, out_black: 5, out_white: 250 }));
    run("curves", || {
        let c = PressureCurve { points: [[0.25, 0.15], [0.7, 0.85]] };
        curves_map(&pic, &all, &c)
    });
    run("replace-color", || replace_color(&pic, &all, &ReplaceColor { source: [128, 80, 200], tolerance: 40, hue: 60, saturation: 20, lightness: 10 }));
    run("gaussian r=10", || gaussian_blur(&pic, w, h, 10.0, &all));
    run("gaussian r=40", || gaussian_blur(&pic, w, h, 40.0, &all));
    run("sharpen", || sharpen(&pic, w, h, 0.5, &all));
    run("unsharp r=10", || unsharp_mask(&pic, w, h, 10.0, 1.0, 2, &all));
    run("line-width", || adjust_line_width(&pic, w, h, 2, true, &all));
    run("dust", || remove_dust(&pic, w, h, 4, DustMode::FromTransparency, &all));
    run("aberration", || chromatic_aberration(&pic, w, h, true, 4.0, 30.0, &all));
    run("noise", || noise(&pic, w, h, false, 0.2, &all));
    run("mosaic 12", || mosaic(&pic, w, h, 12, &all));
    run("crystallize 16", || crystallize(&pic, w, h, 16, 0.8, false, &all));
    run("retro-film", || retro_film(&pic, w, h, RetroFilm { preset: 0, effect: 3, intensity: 0.8, noise: 0.05 }, &all));
    run("perlin", || perlin_noise(&pic, w, h, Perlin { scale: 64.0, amplitude: 1.0, attenuation: 0.5, repetition: 4, offset: [0.0, 0.0] }, &all));
    run("pencil", || pencil_drawing(&pic, w, h, Pencil { thickness: 3.0, darkness: 0.5, hatching: 0.6, color: false }, &all));
    run("artistic", || artistic(&pic, w, h, Artistic { radius: 4, levels: 5, edges: 0.6 }, &all));
    run("median r=2", || median(&pic, w, h, 2, &all));
    run("median r=3", || median(&pic, w, h, 3, &all));
    run("average", || average(&pic, w, h, &all));
    run("blur", || box_blur(&pic, w, h, 1, &all));
    run("blur-strong", || box_blur(&pic, w, h, 2, &all));
    run("motion", || motion_blur(&pic, w, h, Streak { strength: 20.0, angle: 30.0, dir: 0, smooth: false }, &all));
    let center = content_center(&pic, w, h);
    run("radial", || radial_blur(&pic, w, h, center, Streak { strength: 0.1, angle: 0.0, dir: 0, smooth: false }, &all));
    run("spin", || spin_blur(&pic, w, h, center, 20.0, 0, &all));
    run("smoothing", || smoothing(&pic, w, h, &all));
    run("lens r=20", || lens_blur(&pic, w, h, 20.0, 6, 0.5, &all));
    for (label, kind) in [("pinch", DistortKind::Pinch), ("ripple", DistortKind::Ripple), ("fisheye", DistortKind::Fisheye), ("polar", DistortKind::Polar), ("wave", DistortKind::Wave), ("twirl", DistortKind::Twirl)] {
        let d = Distort { kind, center: (w as f64 / 2.0, h as f64 / 2.0), radius: w.min(h) as f64 / 2.0, amount: 0.5, amplitude: 12.0, wavelength: 40.0, angle: 20.0, shape: 0, to_polar: true };
        run(&format!("distort-{label}"), || distort(&pic, w, h, &d, &all));
    }
}