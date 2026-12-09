//! Собирает холст с тремя коррекциями для проверки задержки штриха:
//! `cargo run --release -p paint-formats --example make_adjust_demo -- <путь.sai2>`

use paint_core::adjust::{Adjust, CmykScreen, Halftone, LineArt, LineArtBlend};
use paint_core::{Document, Layer};

fn main() {
    let path = std::env::args().nth(1).expect("нужен путь .sai2");
    let (w, h) = (1600i32, 1200i32);
    let mut doc = Document::new(w as u32, h as u32);
    doc.layers.clear();

    // нижний слой — «рисунок»: пятна и линии, чтобы контуру было что обводить
    let mut art = Layer::new("art");
    let mut px = vec![[0u16; 4]; (w * h) as usize];
    for y in 0..h {
        for x in 0..w {
            let (xf, yf) = (x as f32, y as f32);
            let mut c = [0.0f32; 3];
            let a = if (x - 700).pow(2) + (y - 500).pow(2) < 240 * 240 {
                0.9
            } else if (x - 1150).pow(2) + (y - 800).pow(2) < 180 * 180 {
                0.8
            } else if (yf - 900.0 - (xf * 0.02).sin() * 90.0).abs() < 24.0 {
                0.85
            } else {
                0.0
            };
            if a > 0.0 {
                c = [0.15 + 0.5 * (xf / w as f32), 0.35 + 0.4 * (yf / h as f32), 0.75];
            }
            if a > 0.0 {
                let a16 = (a * 32767.0) as u16;
                px[(y * w + x) as usize] = [((c[0] * a) * 32767.0) as u16, ((c[1] * a) * 32767.0) as u16, ((c[2] * a) * 32767.0) as u16, a16];
            }
        }
    }
    art.pixels.write_rect(0, 0, w as usize, h as usize, &px);
    doc.layers.push(art);

    let mut cmyk = Layer::new("CMYK");
    cmyk.adjust = Some(Adjust::CmykScreenPrint(CmykScreen { dot_size: 12.0, angle: 15.0, cyan: 6.0, magenta: -4.0, yellow: -6.0, black: 4.0 }));
    let mut line = Layer::new("Line Art");
    line.adjust = Some(Adjust::LineArt(LineArt { intensity: 100.0, sharpness: 100.0, thickness: 13.0, shadows: 24.0, midtones: 32.0, highlights: 90.0, color: [0, 0, 0], blend: LineArtBlend::Multiply }));
    let mut dots = Layer::new("Halftone");
    dots.adjust = Some(Adjust::Halftone(Halftone::default()));
    doc.layers.extend([cmyk, line, dots]);

    paint_formats::sai2_write::save(&doc, std::path::Path::new(&path)).expect("сохранить .sai2");
    eprintln!("готово: {path}");
}
