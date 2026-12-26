//! Замер стоимости показа плиток при открытии файла с коррекцией и холстовой текстурой «小p».
//! `cargo test --release -p paint-core --test open_canvas_paper_probe -- --ignored --nocapture`

use paint_core::adjust::{Adjust, CurvePoint, Curves};
use paint_core::canvas_paper::CanvasPaperFx;
use paint_core::paper::{Paper, PaperColorMode, PaperTexture, TexColorMode};
use paint_core::tile::TILE;
use paint_core::{Document, Layer};
use std::sync::Arc;
use std::time::Instant;

fn texture(w: usize, h: usize) -> Arc<PaperTexture> {
    let mut rgba = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            let v = ((x * 37 + y * 53) % 251) as u8;
            let r = ((x * 11 + y * 7) % 256) as u8;
            rgba.extend_from_slice(&[v.saturating_add(r / 8), v, v.saturating_sub(r / 8), 255]);
        }
    }
    let mut t = PaperTexture::from_rgba(w, h, &rgba).unwrap();
    let _ = &mut t;
    Arc::new(t)
}

fn paper() -> Paper {
    let mut p = Paper::new("中粗纹".into(), 15, 100, 0);
    p.texture = Some(texture(1132, 1248));
    p.color_mode = PaperColorMode::XiaoP;
    let mut curve = Curves::default();
    curve.master = vec![
        CurvePoint::new(0.0, 0.906),
        CurvePoint::new(0.286, 0.91),
        CurvePoint::new(0.576, 0.941),
        CurvePoint::new(1.0, 1.0),
    ];
    p.curve = curve;
    p.rotation = 0.0;
    p.tex_color = TexColorMode::Mono;
    p
}

#[test]
#[ignore = "замер"]
fn open_canvas_paper_costs() {
    let mut doc = Document::new(3000, 3000);
    doc.layers.clear();
    doc.background = None;
    doc.bg_code = 0x00;
    doc.canvas_paper = Some(paper());
    let mut paint = Layer::new("paint");
    // немного краски в одном углу, как в файле с рисунком
    let mut px = vec![[0u16; 4]; 200 * 200];
    for (i, p) in px.iter_mut().enumerate() {
        let x = i % 200;
        let y = i / 200;
        *p = paint_core::pixel::from_f32([x as f32 / 200.0, y as f32 / 200.0, 0.4, 1.0]);
    }
    paint.pixels.write_rect(20, 20, 200, 200, &px);
    doc.layers.push(paint);
    let mut adj = Layer::new("curves");
    let mut c = Curves::default();
    c.master = vec![CurvePoint::new(0.0, 0.0), CurvePoint::new(0.5, 0.68), CurvePoint::new(1.0, 1.0)];
    adj.adjust = Some(Adjust::Curves(c));
    doc.layers.push(adj);

    let mut dr = doc.display_render();
    dr.skip_canvas_paper = doc.canvas_paper_active();
    let blank_keys: Vec<(i32, i32)> = (0..8).flat_map(|y| (0..6).map(move |x| (x + 10, y + 10))).collect();
    let paint_keys: Vec<(i32, i32)> = (0..4).flat_map(|y| (0..4).map(move |x| (x, y))).collect();

    // 1. Сам CanvasPaperFx::new
    let t = Instant::now();
    for _ in 0..100 {
        std::hint::black_box(CanvasPaperFx::new(doc.canvas_paper.as_ref(), 3000, 3000));
    }
    eprintln!("CanvasPaperFx::new: {:.1} мкс", t.elapsed().as_secs_f64() * 1e6 / 100.0);
    let t = Instant::now();
    for _ in 0..100 {
        std::hint::black_box(paint_core::paper::curve_lut(&doc.canvas_paper.as_ref().unwrap().curve));
    }
    eprintln!("curve_lut: {:.1} мкс", t.elapsed().as_secs_f64() * 1e6 / 100.0);

    // 2. apply_rgba_tile на непрозрачной белой плите (вся площадь сэмплируется)
    let fx = CanvasPaperFx::new(doc.canvas_paper.as_ref(), 3000, 3000).unwrap();
    let tile = vec![255u8; TILE as usize * TILE as usize * 4];
    let t = Instant::now();
    for i in 0..20 {
        let mut t2 = tile.clone();
        fx.apply_rgba_tile(&mut t2, 10 * TILE + i, 10 * TILE);
        std::hint::black_box(&t2);
    }
    let per = t.elapsed().as_secs_f64() * 1000.0 / 20.0;
    eprintln!("CanvasPaperFx::apply_rgba_tile (непрозрачная): {per:.3} мс/плитка");

    // 3. Тонкий холст: canvas_paper_display_bytes на пустой (прозрачной) плите
    let base = doc.render_tile_with(blank_keys[0], &dr);
    let t = Instant::now();
    for k in &blank_keys {
        let b = doc.render_tile_with(*k, &dr);
        let full = doc.canvas_paper_display_bytes(*k, &b);
        std::hint::black_box(&full);
    }
    eprintln!("render+display пустой плитки: {:.3} мс/плитка", t.elapsed().as_secs_f64() * 1000.0 / blank_keys.len() as f64);

    let t = Instant::now();
    for k in &blank_keys {
        let full = doc.canvas_paper_display_bytes(*k, &base);
        std::hint::black_box(&full);
    }
    eprintln!("canvas_paper_display_bytes пустой плитки: {:.3} мс/плитка", t.elapsed().as_secs_f64() * 1000.0 / blank_keys.len() as f64);

    // 4. С рисунком
    let t = Instant::now();
    for k in &paint_keys {
        let b = doc.render_tile_with(*k, &dr);
        let full = doc.canvas_paper_display_bytes(*k, &b);
        std::hint::black_box(&full);
    }
    eprintln!("render+display плитки с рисунком: {:.3} мс/плитка", t.elapsed().as_secs_f64() * 1000.0 / paint_keys.len() as f64);

    let t = Instant::now();
    for k in &paint_keys {
        let b = doc.render_tile_with(*k, &dr);
        std::hint::black_box(&b);
    }
    eprintln!("render плитки с рисунком: {:.3} мс/плитка", t.elapsed().as_secs_f64() * 1000.0 / paint_keys.len() as f64);

    // 5. Параллельно 48 пустых плиток (как в кадре открытия)
    let t = Instant::now();
    let outs = paint_core::par::collect(blank_keys.len(), |i| {
        let k = blank_keys[i];
        let b = doc.render_tile_with(k, &dr);
        doc.canvas_paper_display_bytes(k, &b)
    });
    std::hint::black_box(&outs);
    eprintln!("48 пустых плиток параллельно: {:.2} мс", t.elapsed().as_secs_f64() * 1000.0);
}