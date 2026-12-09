//! Микрозамер «线条强化»: поле края и наложение.
use paint_core::adjust_fx::{line_art_apply, line_art_field};
use paint_core::adjust::LineArt;
use std::time::Instant;

fn main() {
    let n = 84usize;
    let mut px = vec![[0.0f32; 4]; n * n];
    for y in 0..n {
        for x in 0..n {
            let v = ((x * 7 + y * 13) % 200) as f32 / 255.0;
            px[y * n + x] = [v, 1.0 - v, (v * 0.5), 1.0];
        }
    }
    let la = LineArt::default();
    for pass in 0..3 {
        let t = Instant::now();
        let field = line_art_field(&px, n, n, 10, 10, 64, 64, la.thickness);
        let e1 = t.elapsed();
        let mut adj = px.clone();
        let t2 = Instant::now();
        line_art_apply(&mut adj, &field, &la);
        eprintln!("pass {pass}: поле {:?}, наложение {:?}", e1, t2.elapsed());
    }
}
