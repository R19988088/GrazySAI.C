//! Замер чтения SSSP-файла с коррекцией и холстовой текстурой.
//! `PAINT_PROBE_SSSP=<файл> cargo test --release -p paint-formats --test open_load_probe -- --ignored --nocapture`

use std::time::Instant;

#[test]
#[ignore = "замер"]
fn sssp_open_load_cost() {
    let p = std::env::var("PAINT_PROBE_SSSP").expect("PAINT_PROBE_SSSP");
    let path = std::path::Path::new(&p);
    let t = Instant::now();
    let loaded = paint_formats::sssp::load(path).expect("load");
    eprintln!("sssp::load: {:.1} мс, {}×{}, слоёв {}", t.elapsed().as_secs_f64() * 1000.0, loaded.document.width, loaded.document.height, loaded.document.layers.len());
    let doc = &loaded.document;
    eprintln!("background={:?} bg_code=0x{:02x} canvas_paper={} adjusts={} tiles={}",
        doc.background, doc.bg_code, doc.canvas_paper_active(),
        doc.layers.iter().filter(|l| l.adjust.is_some()).count(),
        doc.layers.iter().map(|l| l.pixels.tiles.len()).sum::<usize>());
    let tex = doc.canvas_paper.as_ref().and_then(|p| p.texture.as_ref()).map(|t| (t.width, t.height, t.rgb.is_some()));
    eprintln!("paper texture={:?} params={:?}", tex, doc.canvas_paper.as_ref().map(|p| (p.strength, p.scale, p.rotation, p.color_mode)));
    let t = Instant::now();
    let fx = doc.canvas_paper_fx().unwrap();
    std::hint::black_box(&fx);
    eprintln!("canvas_paper_fx: {:.1} мкс", t.elapsed().as_secs_f64() * 1e6);
    let t = Instant::now();
    for _ in 0..1000 {
        std::hint::black_box(doc.canvas_paper_fx());
    }
    eprintln!("canvas_paper_fx steady: {:.3} мкс", t.elapsed().as_secs_f64() * 1e6 / 1000.0);
    // Полный вид 1920×1080 при 100%: 30×17 плиток.
    let keys: Vec<(i32, i32)> = (4..21).flat_map(|y| (6..36).map(move |x| (x, y))).collect();
    let dr = {
        let mut dr = doc.display_render();
        dr.skip_canvas_paper = doc.canvas_paper_active();
        dr
    };
    let t = Instant::now();
    let tiles = doc.render_tiles_with(&keys, &dr);
    eprintln!("render {} плиток вида: {:.1} мс", keys.len(), t.elapsed().as_secs_f64() * 1000.0);
    let t = Instant::now();
    let mut out = Vec::new();
    for (k, b) in keys.iter().zip(tiles.iter()) {
        out.push(doc.canvas_paper_display_bytes(*k, b));
    }
    eprintln!("display {} плиток (один поток): {:.1} мс", keys.len(), t.elapsed().as_secs_f64() * 1000.0);
    std::hint::black_box(&out);
    // Гистограмма альфы и стоимость самой текстуры без шашки
    let (mut z, mut full_a, mut mid) = (0usize, 0usize, 0usize);
    for b in &tiles {
        for p in b.chunks_exact(4) {
            if p[3] == 0 { z += 1 } else if p[3] == 255 { full_a += 1 } else { mid += 1 }
        }
    }
    eprintln!("alpha: zero={z} opaque={full_a} partial={mid}");
    let t = Instant::now();
    let mut buf = vec![0u8; 64 * 64 * 4];
    for (k, b) in keys.iter().zip(tiles.iter()).take(200) {
        buf.copy_from_slice(b);
        fx.apply_rgba_tile(&mut buf, k.0 * 64, k.1 * 64);
        std::hint::black_box(&buf);
    }
    eprintln!("apply_rgba_tile (реальные плитки, 200): {:.3} мс/плитка", t.elapsed().as_secs_f64() * 1000.0 / 200.0);
    let t = Instant::now();
    for _ in 0..2000 {
        buf.copy_from_slice(&vec![200u8; 64 * 64 * 4]);
        fx.apply_rgba_tile(&mut buf, 0, 0);
        std::hint::black_box(&buf);
    }
    eprintln!("apply_rgba_tile (непрозрачная 200): {:.3} мс/плитка", t.elapsed().as_secs_f64() * 1000.0 / 2000.0);
}