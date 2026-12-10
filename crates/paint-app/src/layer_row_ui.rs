//! Геометрия и отрисовка строки слоя: полоса непрозрачности/режима и её перетаскивание.
//!
//! Раньше это было размазано по `layer_rows`: новая капсула рисовалась вручную,
//! а старая `sai_ui::bar` умела заливку по значению. Здесь одна реализация на всё,
//! чтобы при следующей замене UI снова не потерять заливку, стрелку или жест.

use eframe::egui::{self, Color32, FontId, Pos2, Rect, Stroke};

use crate::sai_ui;

/// Высота строки слоя. Держим рядом с геометрией полосы, чтобы `layer_rows`
/// не расходился с расчётом попадания курсора. Значение — из кожи SAI2 (`44x42`).
pub const ROW_HEIGHT: f32 = crate::sai2_metrics::layer::ITEM_H;
/// Верх полосы относительно строки: ниже имени слоя, с зазором сверху.
pub const PROP_TOP: f32 = 19.0;
/// Отступ полосы от правого края строки.
pub const PROP_RIGHT_PAD: f32 = 3.0;
/// Отступ полосы от нижнего края строки: высота 42 − 19 − 5 = 18 px,
/// то есть на 4 px меньше прежней, с зазором сверху и снизу.
pub const PROP_BOTTOM_PAD: f32 = 5.0;

const CAPSULE_RADIUS: f32 = 2.0;
const FILL_ALPHA: u8 = 96;

/// Полоса «режим + процент» внутри строки слоя.
pub fn prop_rect(row: Rect, text_left: f32) -> Rect {
    Rect::from_min_max(
        Pos2::new(text_left, row.top() + PROP_TOP),
        Pos2::new(row.right() - PROP_RIGHT_PAD, row.bottom() - PROP_BOTTOM_PAD),
    )
}

/// Заливка капсулы: ширина ровно доля непрозрачности, высота — вся внутренняя область.
/// Пустая заливка при 0 %, полная при 100 %.
pub fn fill_rect(inner: Rect, opacity: f32) -> Rect {
    let t = opacity.clamp(0.0, 1.0);
    Rect::from_min_max(
        inner.left_top(),
        Pos2::new(inner.left() + inner.width() * t, inner.bottom()),
    )
}

/// Новое значение при относительном перетаскивании: база + смещение курсора,
/// с ограничением 0…1.
pub fn drag_opacity(base: f32, pointer_x: f32, start_x: f32, width: f32) -> f32 {
    (base + (pointer_x - start_x) / width.max(1.0)).clamp(0.0, 1.0)
}

pub fn format_percent(opacity: f32) -> String {
    format!("{:.0}%", opacity.clamp(0.0, 1.0) * 100.0)
}

/// Значение, которое надо записать в документ на отпускании, если оно
/// действительно изменилось. Допуск — чтобы дрожание мыши не плодило правки.
pub fn opacity_to_commit(current: f32, preview: f32) -> Option<f32> {
    ((current - preview).abs() > 1e-4).then_some(preview)
}

/// Состояние перетаскивания полосы: база, точка старта и preview.
/// В документ ничего не пишется до `commit`.
#[derive(Clone, Debug)]
pub struct OpacityDrag {
    path: Vec<usize>,
    base: f32,
    start_x: f32,
    preview: f32,
}

impl OpacityDrag {
    pub fn new(path: &[usize], opacity: f32, start_x: f32) -> Self {
        Self {
            path: path.to_vec(),
            base: opacity,
            start_x,
            preview: opacity,
        }
    }

    pub fn matches(&self, path: &[usize]) -> bool {
        self.path == path
    }

    pub fn drag_to(&mut self, pointer_x: f32, width: f32) {
        self.preview = drag_opacity(self.base, pointer_x, self.start_x, width);
    }

    pub fn preview(&self) -> f32 {
        self.preview
    }

    /// Возвращает значение для записи в документ, если оно изменилось.
    pub fn commit(self, current: f32) -> Option<f32> {
        opacity_to_commit(current, self.preview)
    }
}

/// Рисует полосу выбранного слоя (капсула с заливкой и стрелкой) либо
/// невыбранного (просто «режим … процент» в одну строку, без подложки).
pub fn draw(painter: &egui::Painter, rect: Rect, selected: bool, mode: &str, opacity: f32) {
    let opacity = opacity.clamp(0.0, 1.0);
    if selected {
        painter.rect_filled(rect, CAPSULE_RADIUS, Color32::from_rgb(252, 252, 255));
        let inner = rect.shrink(1.0);
        if opacity > 0.0 {
            let edge = sai_ui::select_edge();
            painter.rect_filled(
                fill_rect(inner, opacity),
                1.0,
                Color32::from_rgba_unmultiplied(edge.r(), edge.g(), edge.b(), FILL_ALPHA),
            );
        }
        painter.rect_stroke(rect, CAPSULE_RADIUS, Stroke::new(1.0_f32, sai_ui::border()));
        painter.text(
            Pos2::new(rect.left() + 5.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            mode,
            FontId::proportional(11.0),
            sai_ui::ink(),
        );
        // Процент сдвинут левее, чтобы справа осталось место стрелке.
        painter.text(
            Pos2::new(rect.right() - 16.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            format_percent(opacity),
            FontId::proportional(11.0),
            sai_ui::ink(),
        );
        // Стрелка рисуется линиями: в шрифте без «▾» на её месте был пустой квадрат.
        let tip = Pos2::new(rect.right() - 6.0, rect.center().y + 1.0);
        let k = 4.0;
        painter.add(egui::Shape::convex_polygon(
            vec![
                Pos2::new(tip.x - k, tip.y - k * 0.7),
                Pos2::new(tip.x + k, tip.y - k * 0.7),
                Pos2::new(tip.x, tip.y + k * 0.8),
            ],
            sai_ui::gray(90),
            Stroke::NONE,
        ));
    } else {
        painter.text(
            Pos2::new(rect.left(), rect.center().y),
            egui::Align2::LEFT_CENTER,
            mode,
            FontId::proportional(10.0),
            sai_ui::ink(),
        );
        painter.text(
            Pos2::new(rect.right(), rect.center().y),
            egui::Align2::RIGHT_CENTER,
            format_percent(opacity),
            FontId::proportional(10.0),
            sai_ui::ink(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect() -> Rect {
        Rect::from_min_max(Pos2::new(100.0, 0.0), Pos2::new(300.0, 22.0))
    }

    #[test]
    fn fill_width_matches_opacity() {
        let r = rect();
        assert_eq!(fill_rect(r, 0.0).width(), 0.0);
        assert!((fill_rect(r, 0.42).width() - 84.0).abs() < 1e-4);
        assert_eq!(fill_rect(r, 1.0).width(), 200.0);
        assert_eq!(fill_rect(r, 1.5).width(), 200.0);
    }

    #[test]
    fn drag_is_relative_and_clamped() {
        assert!((drag_opacity(0.4, 180.0, 100.0, 200.0) - 0.8).abs() < 1e-4);
        assert_eq!(drag_opacity(0.4, 20.0, 100.0, 200.0), 0.0);
        assert_eq!(drag_opacity(0.4, 500.0, 100.0, 200.0), 1.0);
    }

    #[test]
    fn percent_is_rounded() {
        assert_eq!(format_percent(0.424), "42%");
        assert_eq!(format_percent(1.0), "100%");
    }

    #[test]
    fn prop_is_four_pixels_shorter_with_gaps() {
        let row = Rect::from_min_size(Pos2::new(20.0, 10.0), egui::vec2(160.0, ROW_HEIGHT));
        let r = prop_rect(row, 100.0);
        // высота полосы — отступ сверху PROP_TOP и зазор снизу PROP_BOTTOM_PAD, а не константа:
        // высота строки задаётся метриками SAI и меняется
        assert!((r.height() - (ROW_HEIGHT - PROP_TOP - PROP_BOTTOM_PAD)).abs() < 1e-4);
        assert!((r.top() - (row.top() + PROP_TOP)).abs() < 1e-4);
        assert!((row.bottom() - r.bottom() - PROP_BOTTOM_PAD).abs() < 1e-4);
    }

    #[test]
    fn commit_only_when_changed() {
        assert_eq!(opacity_to_commit(0.4, 0.4), None);
        assert_eq!(opacity_to_commit(0.4, 0.40001), None);
        assert_eq!(opacity_to_commit(0.4, 0.42), Some(0.42));
    }

    #[test]
    fn drag_state_keeps_preview_out_of_document() {
        let mut d = OpacityDrag::new(&[1, 2], 0.4, 100.0);
        assert!(d.matches(&[1, 2]));
        assert!(!d.matches(&[1, 3]));
        assert_eq!(d.preview(), 0.4);
        d.drag_to(180.0, 200.0);
        assert!((d.preview() - 0.8).abs() < 1e-4);
        assert_eq!(d.commit(0.4), Some(0.8));
    }
}
