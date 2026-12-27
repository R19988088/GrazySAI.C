//! Значки панелей — 64×64 PNG из набора `assets/sai2-icons/all/ref` (исходники вынуты
//! из `sai2.exe`, `.data`/`.appskin`). Часть значков уже перерисована вручную, поэтому
//! здесь только растр: рисуется он через LINEAR в 24 pt и не рассыпается на квадраты.

use eframe::egui::{self, Color32, ColorImage, TextureHandle, TextureOptions};
use std::collections::HashMap;
use std::sync::Mutex;

const ICONS: &[(&str, &[u8])] = &[
    ("select", include_bytes!("../assets/sai2_icons/select.png")),
    ("lasso", include_bytes!("../assets/sai2_icons/lasso.png")),
    ("wand", include_bytes!("../assets/sai2_icons/wand.png")),
    ("bucket", include_bytes!("../assets/sai2_icons/bucket.png")),
    ("enclosefill", include_bytes!("../assets/sai2_icons/enclosefill.png")),
    ("text", include_bytes!("../assets/sai2_icons/text.png")),
    ("move", include_bytes!("../assets/sai2_icons/move.png")),
    ("zoom", include_bytes!("../assets/sai2_icons/zoom.png")),
    ("rotate", include_bytes!("../assets/sai2_icons/rotate.png")),
    ("hand", include_bytes!("../assets/sai2_icons/hand.png")),
    ("picker", include_bytes!("../assets/sai2_icons/picker.png")),
    ("lock_alpha", include_bytes!("../assets/sai2_icons/lock_alpha.png")),
    ("lock_paint", include_bytes!("../assets/sai2_icons/lock_paint.png")),
    ("lock_all", include_bytes!("../assets/sai2_icons/lock_all.png")),
    ("new_layer", include_bytes!("../assets/sai2_icons/new_layer.png")),
    ("new_linework", include_bytes!("../assets/sai2_icons/new_linework.png")),
    ("new_folder", include_bytes!("../assets/sai2_icons/new_folder.png")),
    ("merge", include_bytes!("../assets/sai2_icons/merge.png")),
    ("mask", include_bytes!("../assets/sai2_icons/mask.png")),
    ("clear", include_bytes!("../assets/sai2_icons/clear.png")),
    ("delete", include_bytes!("../assets/sai2_icons/delete.png")),
    // кисти и состояния слоя: источников в exe нет (или это не те картинки), рисованы вручную
    ("pen", include_bytes!("../assets/sai2_icons/pen.png")),
    ("airbrush", include_bytes!("../assets/sai2_icons/airbrush.png")),
    ("brush", include_bytes!("../assets/sai2_icons/brush.png")),
    ("water", include_bytes!("../assets/sai2_icons/water.png")),
    ("marker", include_bytes!("../assets/sai2_icons/marker.png")),
    ("eraser", include_bytes!("../assets/sai2_icons/eraser.png")),
    ("selpen", include_bytes!("../assets/sai2_icons/selpen.png")),
    ("selers", include_bytes!("../assets/sai2_icons/selers.png")),
    ("gradient", include_bytes!("../assets/sai2_icons/gradient.png")),
    ("liquify", include_bytes!("../assets/sai2_icons/liquify.png")),
    ("willow", include_bytes!("../assets/sai2_icons/willow.png")),
    ("eye", include_bytes!("../assets/sai2_icons/eye.png")),
];

/// Размер значка в точках.
const ICON_PT: f32 = 24.0;

static CACHE: Mutex<Option<HashMap<(&'static str, bool), TextureHandle>>> = Mutex::new(None);

/// Нарисовать значок по центру `r`. `false` — такого значка нет, пусть рисуется запасной
/// из `sai_ui::glyph`. `c` нужен, чтобы понять выключенную кнопку (`dim()`).
pub fn draw(p: &egui::Painter, r: egui::Rect, c: Color32, name: &str) -> bool {
    let Some((key, bytes)) = ICONS.iter().find(|(n, _)| *n == name) else {
        return false;
    };
    let dark = crate::sai_ui::is_dark();
    let side = ICON_PT.min(r.width()).min(r.height()).max(8.0);
    let t = texture(p.ctx(), key, bytes, dark);
    let rect = egui::Rect::from_center_size(r.center(), egui::vec2(side, side));
    let tint = if c == crate::sai_ui::dim() {
        Color32::from_white_alpha(110)
    } else {
        Color32::WHITE
    };
    p.image(
        t.id(),
        rect,
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        tint,
    );
    true
}

fn texture(ctx: &egui::Context, key: &'static str, bytes: &'static [u8], dark: bool) -> TextureHandle {
    let mut cache = CACHE.lock().unwrap();
    let map = cache.get_or_insert_with(HashMap::new);
    if let Some(t) = map.get(&(key, dark)) {
        return t.clone();
    }
    let image = raster(bytes, dark).unwrap_or_else(|| {
        ColorImage::new([64, 64], Color32::TRANSPARENT)
    });
    let t = ctx.load_texture(format!("sai2icon-{key}-{dark}"), image, TextureOptions::LINEAR);
    map.insert((key, dark), t.clone());
    t
}

fn raster(bytes: &[u8], dark: bool) -> Option<ColorImage> {
    let mut img = image::load_from_memory_with_format(bytes, image::ImageFormat::Png).ok()?.to_rgba8();
    if dark {
        for px in img.pixels_mut() {
            let a = px[3];
            px[0] = 255 - px[0];
            px[1] = 255 - px[1];
            px[2] = 255 - px[2];
            px[3] = a;
        }
    }
    let (w, h) = img.dimensions();
    Some(ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &img.into_raw()))
}
