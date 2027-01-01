//! Контурные значки PhotoCraft (Lucide): SVG встраиваются и красятся в белый, resvg
//! растрирует их в точный экранный размер (как `icons.rs` в PhotoCraft), поэтому при любом
//! масштабе они остаются чёткими. Тонируются при отрисовке.

use eframe::egui::{self, Color32, ColorImage, Pos2, Rect, TextureHandle, TextureOptions, Vec2};
use std::collections::HashMap;
use std::sync::Mutex;

const ICONS: &[(&str, &str)] = &[
    ("adjustment-layer", include_str!("../assets/svg_icons/adjustment-layer.svg")),
    ("square-plus", include_str!("../assets/svg_icons/square-plus.svg")),
    ("trash", include_str!("../assets/svg_icons/trash.svg")),
    ("chevron-down", include_str!("../assets/svg_icons/chevron-down.svg")),
];

static CACHE: Mutex<Option<HashMap<(&'static str, u32), TextureHandle>>> = Mutex::new(None);

fn rasterize(name: &'static str, side: u32) -> Option<ColorImage> {
    let raw = ICONS.iter().find(|(n, _)| *n == name)?.1;
    // Тот же стиль набора, что у PhotoCraft: currentColor → белый (тоним при отрисовке),
    // толщина штриха 1.75 вместо 2.
    let svg = raw
        .replace("currentColor", "#ffffff")
        .replace("stroke-width=\"2\"", "stroke-width=\"1.75\"");
    let tree = resvg::usvg::Tree::from_str(&svg, &resvg::usvg::Options::default()).ok()?;
    let sz = tree.size();
    let k = side as f32 / sz.width().max(sz.height());
    let mut pix = resvg::tiny_skia::Pixmap::new(side, side)?;
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(k, k), &mut pix.as_mut());
    let mut img = ColorImage::new([side as usize, side as usize], Color32::TRANSPARENT);
    for (dst, src) in img.pixels.iter_mut().zip(pix.data().chunks_exact(4)) {
        let a = src[3];
        if a > 0 {
            *dst = Color32::from_rgba_premultiplied(a, a, a, a);
        }
    }
    Some(img)
}

fn texture(ctx: &egui::Context, name: &'static str, side: u32) -> Option<TextureHandle> {
    let mut cache = CACHE.lock().unwrap();
    let map = cache.get_or_insert_with(HashMap::new);
    if let Some(t) = map.get(&(name, side)) {
        return Some(t.clone());
    }
    let img = rasterize(name, side)?;
    let t = ctx.load_texture(format!("svg-{name}-{side}"), img, TextureOptions::LINEAR);
    map.insert((name, side), t.clone());
    Some(t)
}

/// Нарисовать значок по центру `rect` размером `size` пунктов, тонированным в `tint`.
pub fn paint(ui: &egui::Ui, rect: Rect, name: &str, size: f32, tint: Color32) {
    let Some((name, _)) = ICONS.iter().find(|(n, _)| *n == name) else { return };
    let ppp = ui.ctx().pixels_per_point().max(1.0);
    let side = (size * ppp).ceil().clamp(8.0, 512.0) as u32;
    let Some(tex) = texture(ui.ctx(), name, side) else { return };
    let r = Rect::from_center_size(rect.center(), Vec2::splat(size));
    ui.painter().image(tex.id(), r, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), tint);
}
