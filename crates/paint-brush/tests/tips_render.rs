//! Настоящие отпечатки из `tips` действительно рисуют: на каждый — мазок в PNG.
//!
//! `TIPS_DIR=<папка, где лежит tips> TIPS_OUT=<куда класть мазки> cargo test --release -p paint-brush --test tips_render -- --ignored --nocapture`

use paint_brush::ToolKind;

#[test]
#[ignore]
fn renders_local_tips() {
    let (Some(dir), Some(out)) = (std::env::var_os("TIPS_DIR"), std::env::var_os("TIPS_OUT")) else { return };
    paint_core::paper::set_user_dir(Some(dir.into()));
    let out = std::path::PathBuf::from(out);
    std::fs::create_dir_all(&out).unwrap();
    let names = paint_core::paper::tip_names();
    assert!(names.len() >= 10, "{names:?}");
    for n in names {
        let mut b = ToolKind::Pencil.new_brush();
        b.params.size = 48.0;
        // шаг больше диаметра: в мазке видны отдельные отпечатки, а не сплошная лента
        b.params.spacing = 1.8;
        b.grain.tip = Some(n.clone());
        let (w, h) = (360u32, 96u32);
        let layer = b.preview_layer_rgba(w, h);
        // мазок кладём на белое: так видно и форму, и край
        let mut rgba = Vec::with_capacity(layer.len());
        for p in layer.as_chunks::<4>().0 {
            let a = p[3] as u32;
            rgba.extend((0..3).map(|c| ((p[c] as u32 * a + 255 * (255 - a)) / 255) as u8));
            rgba.push(255);
        }
        let path = out.join(format!("{n}.png"));
        paint_core::io::save_image(&path, w, h, &rgba).unwrap();
        println!("  «{n}» -> {}", path.display());
    }
    paint_core::paper::set_user_dir(None);
}

/// Смешивающая кисть (как «Кисть» с混色 50) с картинкой-кончиком: три мазка при разной
/// концентрации. До правки `Pending` не нёс плотность, и все три были одинаково непрозрачными.
#[test]
#[ignore]
fn mixing_tip_density_preview() {
    let (Some(dir), Some(out)) = (std::env::var_os("TIPS_DIR"), std::env::var_os("TIPS_OUT")) else { return };
    paint_core::paper::set_user_dir(Some(dir.into()));
    let out = std::path::PathBuf::from(out);
    std::fs::create_dir_all(&out).unwrap();
    let mut b = ToolKind::Brush.new_brush();
    b.params.size = 58.0;
    b.params.spacing = 0.05;
    b.params.density_by_pressure = false;
    b.params.mix = Some(paint_core::mix::MixParams { blend_by_pressure: false, blur_by_pressure: false, ..paint_core::mix::MixParams::new(0.5, 0.0, 0.5) });
    b.grain.tip = Some("三角".to_string());
    let (w, h) = (600u32, 240u32);
    let mut doc = paint_core::Document::new(w, h);
    let white = paint_core::pixel::from_rgba8([255, 255, 255, 255]);
    doc.layers[0].pixels.write_rect(0, 0, w as usize, h as usize, &vec![white; w as usize * h as usize]);
    for (i, density) in [1.0f32, 0.55, 0.3].iter().enumerate() {
        let mut bb = b.clone();
        bb.params.density = *density;
        let mut st = bb.stroke(None);
        let y = 42.0 + i as f32 * 74.0;
        let points: Vec<paint_core::InputPoint> = (0..=60)
            .map(|k| {
                let t = k as f32 / 60.0;
                paint_core::InputPoint { x: 24.0 + t * (w as f32 - 48.0), y, pressure: 1.0 }
            })
            .collect();
        st.add_points(&points);
        doc.live_finish(paint_core::LiveStroke::new(vec![0], st, [0, 0, 0]));
    }
    let rgba = doc.flatten();
    let path = out.join("mixing-tip-density.png");
    paint_core::io::save_image(&path, w, h, &rgba).unwrap();
    println!("  смешивающая кисть, концентрация 100 / 55 / 30 -> {}", path.display());
    paint_core::paper::set_user_dir(None);
}

/// Проверка «концентрация от нажима» у отпечатка-картинки: при `density_by_pressure` альфа в
/// начале мазка (слабый нажим) должна быть заметно ниже, чем в середине (полный нажим).
#[test]
#[ignore]
fn tip_density_follows_pressure() {    let Some(dir) = std::env::var_os("TIPS_DIR") else { return };
    paint_core::paper::set_user_dir(Some(dir.into()));
    for (on, expect_ratio) in [(true, 0.35), (false, 0.98)] {
        let mut b = ToolKind::Pencil.new_brush();
        b.params.size = 64.0;
        b.params.spacing = 0.15;
        b.params.density = 1.0;
        b.params.min_density = 0.0;
        b.params.density_by_pressure = on;
        b.grain.tip = Some("三角".to_string());
        let (w, h) = (480u32, 140u32);
        let rgba = b.preview_layer_rgba(w, h);
        let max_in = |x0: u32, x1: u32| -> u8 {
            let mut m = 0u8;
            for x in x0..x1 {
                for y in 0..h {
                    m = m.max(rgba[((y * w + x) * 4 + 3) as usize]);
                }
            }
            m
        };
        // начало мазка — нажим около 0.3, середина — 1.0
        let start = max_in(10, 60);
        let middle = max_in(220, 260);
        let ratio = start as f32 / middle.max(1) as f32;
        println!("density_by_pressure={on}: start={start} middle={middle} ratio={ratio:.2}");
        assert!(middle >= 200, "середина должна быть плотной: {middle}");
        assert!(
            (ratio - expect_ratio).abs() < 0.25 || (on && ratio < 0.7) || (!on && ratio > 0.9),
            "on={on}: начало {start}, середина {middle}, отношение {ratio:.2}"
        );
    }
    paint_core::paper::set_user_dir(None);
}

/// Наглядная проверка: один и тот же кончик «三角» при смешивании 0 и 100 % на цветных полосах.
#[test]
#[ignore]
fn mixing_tip_on_off_preview() {
    let (Some(dir), Some(out)) = (std::env::var_os("TIPS_DIR"), std::env::var_os("TIPS_OUT")) else { return };
    paint_core::paper::set_user_dir(Some(dir.into()));
    let out = std::path::PathBuf::from(out);
    std::fs::create_dir_all(&out).unwrap();
    let (w, h) = (640u32, 280u32);
    let mut doc = paint_core::Document::new(w, h);
    let red = paint_core::pixel::from_rgba8([225, 65, 65, 255]);
    let green = paint_core::pixel::from_rgba8([70, 190, 80, 255]);
    let blue = paint_core::pixel::from_rgba8([60, 85, 220, 255]);
    let mut buf = vec![red; w as usize * h as usize];
    for y in 0..h as usize {
        for x in 0..w as usize {
            buf[y * w as usize + x] = match x * 3 / w as usize {
                0 => red,
                1 => green,
                _ => blue,
            };
        }
    }
    doc.layers[0].pixels.write_rect(0, 0, w as usize, h as usize, &buf);
    for (i, blending) in [0.0f32, 0.5].into_iter().enumerate() {
        let mut b = ToolKind::Brush.new_brush();
        b.params.size = 64.0;
        b.params.spacing = 0.8;
        b.params.density = 1.0;
        b.params.density_by_pressure = false;
        b.params.mix = Some(paint_core::mix::MixParams { blend_by_pressure: false, blur_by_pressure: false, ..paint_core::mix::MixParams::new(blending, 0.0, 0.0) });
        b.grain.tip = Some("三角".to_string());
        let mut st = b.stroke(None);
        let y = 80.0 + i as f32 * 120.0;
        let pts: Vec<paint_core::InputPoint> = (0..=80)
            .map(|k| {
                let t = k as f32 / 80.0;
                paint_core::InputPoint { x: 48.0 + t * 544.0, y, pressure: 1.0 }
            })
            .collect();
        st.add_points(&pts);
        doc.live_finish(paint_core::LiveStroke::new(vec![0], st, [0, 0, 0]));
    }
    let path = out.join("mixing-tip-on-off.png");
    paint_core::io::save_image(&path, w, h, &doc.flatten()).unwrap();
    println!("смешивание 0 / 100 % -> {}", path.display());
    paint_core::paper::set_user_dir(None);
}

/// Сравнение смешивающей кисти с картинкой-кончиком и круглой: на холсте из двух цветов
/// должно быть видно, как краска подхватывает цвет под мазком.
#[test]
#[ignore]
fn mixing_tip_vs_round_preview() {
    let (Some(dir), Some(out)) = (std::env::var_os("TIPS_DIR"), std::env::var_os("TIPS_OUT")) else { return };
    paint_core::paper::set_user_dir(Some(dir.into()));
    let out = std::path::PathBuf::from(out);
    std::fs::create_dir_all(&out).unwrap();
    for (name, tip) in [("round", None), ("triangle", Some("三角".to_string()))] {
        let mut b = ToolKind::Brush.new_brush();
        b.params.size = 100.0;
        b.params.spacing = 0.02;
        b.params.density = 1.0;
        b.params.density_by_pressure = false;
        b.params.mix = Some(paint_core::mix::MixParams { blend_by_pressure: false, blur_by_pressure: false, ..paint_core::mix::MixParams::new(1.0, 0.0, 0.0) });
        b.grain.tip = tip;
        let (w, h) = (600u32, 220u32);
        let mut doc = paint_core::Document::new(w, h);
        let red = paint_core::pixel::from_rgba8([220, 40, 40, 255]);
        let green = paint_core::pixel::from_rgba8([40, 190, 60, 255]);
        let blue = paint_core::pixel::from_rgba8([40, 60, 220, 255]);
        let mut buf = vec![red; w as usize * h as usize];
        for y in 0..h as usize {
            for x in 0..w as usize {
                buf[y * w as usize + x] = match x * 3 / w as usize {
                    0 => red,
                    1 => green,
                    _ => blue,
                };
            }
        }
        doc.layers[0].pixels.write_rect(0, 0, w as usize, h as usize, &buf);
        let mut st = b.stroke(None);
        let pts: Vec<paint_core::InputPoint> = (0..=200)
            .map(|i| {
                let t = i as f32 / 200.0;
                paint_core::InputPoint { x: 40.0 + t * 520.0, y: 110.0, pressure: 1.0 }
            })
            .collect();
        st.add_points(&pts);
        doc.live_finish(paint_core::LiveStroke::new(vec![0], st, [0, 0, 0]));
        let rgba = doc.flatten();
        let path = out.join(format!("mixing-{name}.png"));
        paint_core::io::save_image(&path, w, h, &rgba).unwrap();
        let at = |x: u32| {
            let i = ((110 * w + x) * 4) as usize;
            [rgba[i], rgba[i + 1], rgba[i + 2], rgba[i + 3]]
        };
        println!("{name}: x=80 {:?}, x=300 {:?}, x=520 {:?} -> {}", at(80), at(300), at(520), path.display());
    }
    paint_core::paper::set_user_dir(None);
}

/// Точный сценарий пользователя: «Кисть» + смешивание 50 + картинка «三角», длинный мазок с
/// плавным нажимом. Проверяет сразу две вещи:
/// 1) концентрация растёт от нажима и не насыщается вдоль мазка;
/// 2) при `size_by_pressure = false` динамика «нажим → размер» не меняет ширину.
#[test]
#[ignore]
fn mixing_tip_pressure_density_and_size() {
    let Some(dir) = std::env::var_os("TIPS_DIR") else { return };
    paint_core::paper::set_user_dir(Some(dir.into()));
    let mut b = ToolKind::Brush.new_brush();
    b.params.size = 140.0;
    b.params.spacing = 0.02;
    b.params.density = 1.0;
    b.params.min_density = 0.0;
    b.params.density_by_pressure = true;
    b.params.size_by_pressure = false;
    b.params.mix = Some(paint_core::mix::MixParams {
        blend_by_pressure: false, blur_by_pressure: false,
        ..paint_core::mix::MixParams::new(0.5, 0.0, 0.5)
    });
    b.grain.tip = Some("三角".to_string());
    b.dynamics.push(paint_core::dynamics::Dynamic::new(
        paint_core::dynamics::DynInput::Pressure,
        paint_core::dynamics::DynOutput::Size,
    ));
    let (w, h) = (800u32, 300u32);
    let mut doc = paint_core::Document::new(w, h);
    let white = paint_core::pixel::from_rgba8([255, 255, 255, 255]);
    doc.layers[0]
        .pixels
        .write_rect(0, 0, w as usize, h as usize, &vec![white; w as usize * h as usize]);
    let mut st = b.stroke(None);
    let pts: Vec<paint_core::InputPoint> = (0..=400)
        .map(|i| {
            let t = i as f32 / 400.0;
            paint_core::InputPoint { x: 30.0 + t * 740.0, y: 150.0, pressure: 0.15 + 0.85 * t }
        })
        .collect();
    st.add_points(&pts);
    doc.live_finish(paint_core::LiveStroke::new(vec![0], st, [0, 0, 0]));
    let rgba = doc.flatten();
    let lum = |x: u32, y: u32| rgba[((y * w + x) * 4) as usize] as f32 / 255.0;
    let column = |x: u32| {
        let mut min = 1.0f32;
        let mut width = 0u32;
        for y in 0..h {
            let v = lum(x, y);
            min = min.min(v);
            if v < 0.98 {
                width += 1;
            }
        }
        (min, width)
    };
    let (dark_start, wide_start) = column(80);
    let (dark_end, wide_end) = column(720);
    println!(
        "нажим 0,2: темнее {:.3}, ширина {}; нажим 1,0: темнее {:.3}, ширина {}",
        1.0 - dark_start,
        wide_start,
        1.0 - dark_end,
        wide_end
    );
    assert!(
        (1.0 - dark_end) > (1.0 - dark_start) + 0.15,
        "концентрация должна расти с нажимом: {:.3} -> {:.3}",
        1.0 - dark_start,
        1.0 - dark_end
    );
    assert!(
        (wide_start as i32 - wide_end as i32).abs() <= 18,
        "ширина не должна зависеть от нажима: {wide_start} / {wide_end}"
    );
    paint_core::paper::set_user_dir(None);
}
