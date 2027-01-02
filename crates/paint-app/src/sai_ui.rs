//! Внешний вид в духе PaintTool SAI 2 (docs/04-ui-layout.md):
//! светло-серые панели, мелкий шрифт, сиреневое выделение, числовые поля-полоски, цветовой круг,
//! значки инструментов, нарисованные линиями.

use eframe::egui::{self, Align2, Color32, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, Vec2};
use std::f32::consts::{PI, TAU};

static DARK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Тёмная тема интерфейса (холст и цвета рисунка не меняются).
pub fn set_dark(on: bool) {
    DARK.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn is_dark() -> bool {
    DARK.load(std::sync::atomic::Ordering::Relaxed)
}

/// Ширина левой панели кистей (в точках). Панель пресетов берёт ту же ширину,
/// чтобы клетки сетки пресетов были ровно такими же, как у кистей.
pub const TOOLS_PANEL_W: f32 = 236.0;

/// Серый интерфейса в текущей теме: в светлой — как есть, в тёмной — зеркально в тёмный
/// диапазон (белое поле 32, панель 43, рамка 102, текст 206), разница оттенков сохраняется.
pub fn gray(g: u8) -> Color32 {
    if is_dark() {
        Color32::from_gray((32.0 + f32::from(255 - g) * 0.74).round() as u8)
    } else {
        Color32::from_gray(g)
    }
}

pub fn pick(light: Color32, dark: Color32) -> Color32 {
    if is_dark() { dark } else { light }
}

pub fn panel() -> Color32 { gray(248) }
pub fn field() -> Color32 { gray(176) }
pub fn border() -> Color32 { gray(160) }
/// Обводка кнопок: 80 % чёрного (20 % белого).
pub fn outline() -> Color32 { gray(51) }
/// Единая высота всех контролов кисти (чуть ниже прежних 20 px).
pub const CTRL_H: f32 = 16.0;
/// Малый радиус скругления полей и выпадающих списков, как в SAI 2.
pub const RADIUS: f32 = 2.0;
pub fn select_bg() -> Color32 { pick(Color32::from_rgb(219, 219, 255), Color32::from_rgb(58, 62, 108)) }
pub fn select_edge() -> Color32 { pick(Color32::from_rgb(128, 128, 255), Color32::from_rgb(120, 128, 220)) }
pub fn header() -> Color32 { pick(Color32::from_rgb(160, 70, 30), Color32::from_rgb(232, 150, 100)) }
pub fn ink() -> Color32 { gray(20) }
pub fn dim() -> Color32 { pick(Color32::from_gray(160), Color32::from_gray(128)) }

/// Оформление: светлая тема, мелкий шрифт, плотные отступы.
pub fn apply_style(ctx: &egui::Context) {
    let mut style = (*ctx.style()).clone();
    style.visuals = if is_dark() { egui::Visuals::dark() } else { egui::Visuals::light() };
    let v = &mut style.visuals;
    v.panel_fill = panel();
    v.window_fill = panel();
    v.extreme_bg_color = gray(255);
    v.faint_bg_color = gray(232);
    v.selection.bg_fill = select_bg();
    v.selection.stroke = Stroke::new(1.0_f32, outline());
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, outline());
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, ink());
    v.widgets.inactive.bg_fill = gray(232);
    v.widgets.inactive.weak_bg_fill = gray(255);
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, outline());
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, ink());
    v.widgets.hovered.bg_fill = gray(222);
    v.widgets.hovered.weak_bg_fill = gray(255);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, outline());
    v.widgets.active.bg_fill = gray(218);
    v.widgets.active.weak_bg_fill = gray(218);
    v.widgets.active.bg_stroke = Stroke::new(1.0_f32, outline());
    v.widgets.open.bg_stroke = Stroke::new(1.0_f32, outline());
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.rounding = egui::Rounding::same(RADIUS);
    }
    v.window_rounding = egui::Rounding::ZERO;
    v.menu_rounding = egui::Rounding::ZERO;
    // без теней: стандартная тень egui (сдвиг 10×20, размытие 15) налезает на соседние панели
    v.window_shadow = egui::epaint::Shadow::NONE;
    v.popup_shadow = egui::epaint::Shadow {
        offset: Vec2::new(1.0, 1.0),
        blur: 0.0,
        spread: 0.0,
        color: Color32::from_black_alpha(70),
    };
    // Меню в SAI 2 — тонкая рамка плюс мягкая тень, а не отдельная рамка внутри контента.
    v.window_stroke = Stroke::new(1.0_f32, gray(130));
    // без плавных анимаций: панели и окна появляются сразу
    style.animation_time = 0.0;
    style.spacing.item_spacing = Vec2::new(4.0, 3.0);
    // В выпадающих меню SAI 2 у кнопок остаётся 1,5 px воздуха по краям и между строками.
    style.spacing.menu_margin = egui::Margin::same(1.5);
    style.spacing.menu_spacing = 1.5;
    style.spacing.button_padding = Vec2::new(4.0, 0.0);
    style.spacing.interact_size = Vec2::new(CTRL_H, CTRL_H);
    style.spacing.icon_width = CTRL_H;
    style.spacing.icon_width_inner = 11.0;
    style.spacing.combo_height = 300.0;
    // Полосы прокрутки — тонкие всплывающие: в стыкуемых панелях спокойное состояние
    // не должно рисовать широкую чёрную полосу поверх панели.
    style.spacing.scroll = {
        let mut s = egui::style::ScrollStyle::floating();
        s.bar_width = 8.0;
        s.floating_width = 3.0;
        s.floating_allocated_width = 0.0;
        s
    };
    use egui::{FontId, TextStyle};
    style.text_styles = [
        (TextStyle::Heading, FontId::proportional(14.0)),
        (TextStyle::Body, FontId::proportional(12.0)),
        (TextStyle::Button, FontId::proportional(11.0)),
        (TextStyle::Monospace, FontId::monospace(11.0)),
        (TextStyle::Small, FontId::proportional(10.0)),
    ]
    .into();
    // стиль — обеим темам egui, а тема закреплена: иначе eframe переключается вслед за системной
    // темой на второй, ненастроенный стиль, и окно выходит наполовину светлым, наполовину тёмным
    let theme = if is_dark() { egui::Theme::Dark } else { egui::Theme::Light };
    ctx.set_theme(theme);
    let style = std::sync::Arc::new(style);
    ctx.set_style_of(egui::Theme::Dark, style.clone());
    ctx.set_style_of(egui::Theme::Light, style);
}

/// Полоса прокрутки в отдельной колонке у правого края окна: не всплывает поверх содержимого
/// и всегда занимает собственную ширину (в цвета темы). Для окон «Параметры кисти» и
/// «Настройки холста».
pub fn solid_scroll_for(ui: &mut egui::Ui) {
    let mut s = egui::style::ScrollStyle::solid();
    s.bar_width = 8.0;
    s.bar_inner_margin = 2.0;
    s.bar_outer_margin = 2.0;
    s.handle_min_length = 24.0;
    ui.spacing_mut().scroll = s;
}

/// Ширина колонки, которую у содержимого забирает `solid_scroll_for` (2 + 8 + 2).
pub const SOLID_SCROLL_W: f32 = 12.0;

/// Ответ степпера «− / полоса / +»: значение менялось или просили сброс двойным щелчком.
pub struct StepperResponse {
    pub changed: bool,
    pub reset: bool,
}

/// Строка «− [значение] +» одной высоты с соседними полями: кнопки и полоса рисуются в
/// общем прямоугольнике `CTRL_H`, поэтому верх/низ совпадают с «Толщиной» и «Поворотом».
pub fn stepper_bar(ui: &mut Ui, value: &mut f32, min: f32, max: f32, text: String, width: f32, enabled: bool) -> StepperResponse {
    let gap = 6.0;
    let width = width.max(CTRL_H * 2.0 + gap * 2.0 + 8.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, CTRL_H), Sense::hover());
    // `allocate_exact_size` может вернуть высоту больше CTRL_H (минимальный размер
    // взаимодействия темы). Кнопки берут ровно высоту полосы, иначе «−» и «+» ниже неё.
    let btn = rect.height();
    let bar_rect = Rect::from_min_max(
        egui::pos2(rect.left() + btn + gap, rect.top()),
        egui::pos2(rect.right() - btn - gap, rect.bottom()),
    );
    let minus_rect = Rect::from_min_size(rect.min, Vec2::splat(btn));
    let plus_rect = Rect::from_min_size(egui::pos2(rect.right() - btn, rect.top()), Vec2::splat(btn));
    let mut changed = false;
    for (r, sign, name) in [(minus_rect, -1.0, "minus"), (plus_rect, 1.0, "plus")] {
        let response = ui.interact(
            r,
            ui.id().with(("stepper", name, r.left() as i32, r.top() as i32)),
            if enabled { Sense::click() } else { Sense::hover() },
        );
        let p = ui.painter();
        // как тёмные кнопки навигатора: серая плашка, белый знак
        let (bg, edge, fg) = if !enabled {
            (gray(235), gray(205), dim())
        } else if response.hovered() {
            (gray(138), gray(90), gray(255))
        } else {
            (gray(150), gray(100), gray(255))
        };
        p.rect_filled(r, 3.0, bg);
        p.rect_stroke(r.shrink(0.5), 3.0, Stroke::new(1.0_f32, edge));
        glyph(p, r.shrink(2.0), fg, name);
        if enabled && response.clicked() {
            *value = (*value + sign).round().clamp(min, max);
            changed = true;
        }
    }
    let mut bar_response = ui.interact(
        bar_rect,
        ui.id().with(("stepper", "bar", bar_rect.left() as i32, bar_rect.top() as i32)),
        if enabled { Sense::click_and_drag() } else { Sense::hover() },
    );
    if enabled {
        if let Some(pos) = bar_response.interact_pointer_pos() {
            let t = ((pos.x - bar_rect.left()) / bar_rect.width()).clamp(0.0, 1.0);
            let new = min + t * (max - min);
            if (new - *value).abs() > f32::EPSILON {
                *value = new;
                bar_response.mark_changed();
            }
        }
        if bar_response.hovered() {
            let scroll = ui.input(|i| i.raw_scroll_delta.y);
            if scroll != 0.0 {
                *value = (*value + scroll.signum() * (max - min) / 100.0).clamp(min, max);
                bar_response.mark_changed();
            }
        }
    }
    let p = ui.painter();
    p.rect_filled(bar_rect, RADIUS, gray(255));
    let inner = bar_rect.shrink(2.0);
    p.rect_filled(inner, 1.0, gray(248));
    let t = ((*value - min) / (max - min)).clamp(0.0, 1.0);
    p.rect_filled(
        Rect::from_min_size(inner.min, Vec2::new(inner.width() * t, inner.height())),
        1.0,
        if enabled { gray(192) } else { gray(235) },
    );
    p.rect_stroke(bar_rect, RADIUS, Stroke::new(1.0_f32, outline()));
    p.text(
        inner.right_center() - Vec2::new(4.0, 0.0),
        egui::Align2::RIGHT_CENTER,
        text,
        egui::FontId::proportional(12.0),
        if enabled { ink() } else { dim() },
    );
    StepperResponse { changed: changed || bar_response.changed(), reset: bar_response.double_clicked() }
}

/// Числовое поле-полоска, как «Плотн.» и «Непроз.» у образца: рамка, заливка по значению, число
/// справа. Тянуть мышью, крутить колесом.
pub fn bar(
    ui: &mut Ui,
    value: &mut f32,
    min: f32,
    max: f32,
    text: String,
    width: f32,
    enabled: bool,
) -> Response {
    // Полоса никогда не выходит за отведённую строке область: иначе правый край
    // уезжает под рамку панели и обрезается — все строки должны кончаться на одном x.
    let avail = ui.available_width();
    let width = if avail.is_finite() { width.min(avail) } else { width }.max(8.0);
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(width, CTRL_H),
        if enabled {
            Sense::click_and_drag()
        } else {
            Sense::hover()
        },
    );
    bar_in_rect(ui, rect, value, min, max, text, enabled, response)
}

/// Та же полоса, но в заданном прямоугольнике: строке с цветным образцом нужно поставить
/// полосу ровно в колонку контролов (как у соседних строк), а не «после образца».
fn bar_in_rect(
    ui: &Ui,
    rect: Rect,
    value: &mut f32,
    min: f32,
    max: f32,
    text: String,
    enabled: bool,
    mut response: Response,
) -> Response {
    if enabled {
        if let Some(pos) = response.interact_pointer_pos() {
            let t = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0);
            let new = min + t * (max - min);
            if (new - *value).abs() > f32::EPSILON {
                *value = new;
                response.mark_changed();
            }
        }
        if response.hovered() {
            let scroll = ui.input(|i| i.raw_scroll_delta.y);
            if scroll != 0.0 {
                *value = (*value + scroll.signum() * (max - min) / 100.0).clamp(min, max);
                response.mark_changed();
            }
        }
    }
    let p = ui.painter();
    p.rect_filled(rect, RADIUS, gray(255));
    let inner = rect.shrink(2.0);
    p.rect_filled(inner, 1.0, gray(248));
    let t = ((*value - min) / (max - min)).clamp(0.0, 1.0);
    let fill = Rect::from_min_size(inner.min, Vec2::new(inner.width() * t, inner.height()));
    p.rect_filled(
        fill,
        1.0,
        if enabled {
            gray(192)
        } else {
            gray(235)
        },
    );
    // SAI 2: плоское поле, без светлых/тёмных фасок; заливка отступает 2 px от рамки.
    p.rect_stroke(rect, RADIUS, Stroke::new(1.0_f32, outline()));
    p.text(
        inner.right_center() - Vec2::new(4.0, 0.0),
        egui::Align2::RIGHT_CENTER,
        text,
        egui::FontId::proportional(12.0),
        if enabled { ink() } else { dim() },
    );
    response
}

/// Поле размера кисти как в SAI 2: `[−] [значение] [+]`. Тянуть по числу —
/// менять значение шагами влево/вправо, без привязки к положению курсора.
pub fn size_stepper(
    ui: &mut Ui,
    value: &mut f32,
    min: f32,
    max: f32,
    step: f32,
    text: String,
    width: f32,
) -> Response {
    let gap = 6.0;
    let avail = ui.available_width();
    let width = if avail.is_finite() { width.min(avail) } else { width }
        .max(CTRL_H * 2.0 + gap * 2.0 + 8.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, CTRL_H), Sense::hover());
    let btn = rect.height();
    let minus_rect = Rect::from_min_size(rect.min, Vec2::splat(btn));
    let plus_rect = Rect::from_min_size(egui::pos2(rect.right() - btn, rect.top()), Vec2::splat(btn));
    let field_rect = Rect::from_min_max(
        egui::pos2(minus_rect.right() + gap, rect.top()),
        egui::pos2(plus_rect.left() - gap, rect.bottom()),
    );
    let step = step.max(0.000_1);
    let snap = |v: f32| -> f32 { ((v / step).round() * step).clamp(min, max) };
    let mut changed = false;
    for (r, sign, name) in [(minus_rect, -1.0_f32, "minus"), (plus_rect, 1.0_f32, "plus")] {
        let response = ui.interact(
            r,
            ui.id().with(("size_step", name, r.left() as i32, r.top() as i32)),
            Sense::click(),
        );
        let p = ui.painter();
        // Как тёмные кнопки навигатора: серая плашка, белый знак.
        let (bg, edge, fg) = if response.hovered() {
            (gray(138), gray(90), gray(255))
        } else if response.is_pointer_button_down_on() {
            (gray(128), gray(90), gray(255))
        } else {
            (gray(150), gray(100), gray(255))
        };
        p.rect_filled(r, 3.0, bg);
        p.rect_stroke(r.shrink(0.5), 3.0, Stroke::new(1.0_f32, edge));
        glyph(p, r.shrink(2.0), fg, name);
        if response.clicked() {
            let next = snap(*value + sign * step);
            if (next - *value).abs() > 1e-5 {
                *value = next;
                changed = true;
            }
        }
    }
    let field_id = ui.id().with(("size_step", "field", field_rect.left() as i32, field_rect.top() as i32));
    let mut field_response = ui.interact(field_rect, field_id, Sense::click_and_drag());
    let acc_id = field_id.with("drag_acc");
    if field_response.drag_started() {
        ui.ctx().data_mut(|d| d.insert_temp(acc_id, 0.0_f32));
    }
    if field_response.dragged() {
        let dx = field_response.drag_delta().x;
        let prev = ui.ctx().data(|d| d.get_temp::<f32>(acc_id)).unwrap_or(0.0);
        let acc = prev + dx;
        // Горизонтальное перетаскивание меняет значение по шагам; позиция курсора
        // внутри поля ничего не задаёт (в отличие от полосы с пропорциональной шкалой).
        const PX_PER_STEP: f32 = 2.5;
        let steps = (acc / PX_PER_STEP).trunc();
        if steps != 0.0 {
            let next = snap(*value + steps * step);
            if (next - *value).abs() > 1e-5 {
                *value = next;
                changed = true;
            }
            ui.ctx().data_mut(|d| d.insert_temp(acc_id, acc - steps * PX_PER_STEP));
        } else {
            ui.ctx().data_mut(|d| d.insert_temp(acc_id, acc));
        }
    }
    if field_response.drag_stopped() {
        ui.ctx().data_mut(|d| d.remove::<f32>(acc_id));
    }
    if field_response.hovered() {
        let scroll = ui.input(|i| i.raw_scroll_delta.y);
        if scroll != 0.0 {
            let next = snap(*value + scroll.signum() * step);
            if (next - *value).abs() > 1e-5 {
                *value = next;
                changed = true;
            }
        }
    }
    let p = ui.painter();
    let field_bg = if field_response.hovered() || field_response.dragged() { gray(250) } else { gray(255) };
    p.rect_filled(field_rect, RADIUS, field_bg);
    p.rect_stroke(field_rect, RADIUS, Stroke::new(1.0_f32, outline()));
    p.text(field_rect.center(), Align2::CENTER_CENTER, text, egui::FontId::proportional(12.0), ink());
    if changed {
        field_response.mark_changed();
    }
    field_response
}

/// Флажок SAI 2: белая клетка с тонкой серой рамкой, а не серая кнопка темы.
pub fn check(ui: &mut Ui, checked: &mut bool, text: &str) -> Response {
    check_enabled(ui, true, checked, text)
}

/// Клетка с галочкой в едином стиле (как у переключателей в колонке категорий):
/// скруглённый квадрат, рамка 1.2, галочка 1.8 при стороне 18 pt.
/// Используется всеми флажками панелей, чтобы «对号» везде выглядел одинаково.
pub fn draw_check(p: &egui::Painter, rect: Rect, on: bool, fill: Color32, edge: Color32, tick: Color32) {
    p.rect_filled(rect, 3.0, fill);
    p.rect_stroke(rect, 3.0, Stroke::new(1.2_f32, edge));
    if on {
        let s = Stroke::new((rect.width() * 0.1).clamp(1.4, 1.8), tick);
        let w = rect.width();
        let at = |fx: f32, fy: f32| rect.left_top() + Vec2::new(w * fx, w * fy);
        p.line_segment([at(0.23, 0.52), at(0.42, 0.72)], s);
        p.line_segment([at(0.42, 0.72), at(0.77, 0.30)], s);
    }
}

pub fn check_enabled(ui: &mut Ui, enabled: bool, checked: &mut bool, text: &str) -> Response {
    // размер клетки — как у кнопки «p» в панели инструментов (CTRL_H)
    let box_sz = CTRL_H;
    let gap = 5.0;
    let text_w = text_w(ui.painter(), text, 12.0);
    let (rect, mut response) = ui.allocate_exact_size(
        Vec2::new(box_sz + gap + text_w, box_sz),
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let box_rect = Rect::from_min_size(rect.min, Vec2::splat(box_sz));
    let p = ui.painter();
    draw_check(
        p,
        box_rect,
        *checked,
        gray(255),
        outline(),
        if enabled { ink() } else { dim() },
    );
    fit_text(
        p,
        egui::pos2(box_rect.right() + gap, rect.center().y),
        egui::Align2::LEFT_CENTER,
        text,
        text_w + 2.0,
        12.0,
        if enabled { ink() } else { dim() },
    );
    if enabled && response.clicked() {
        *checked = !*checked;
        response.mark_changed();
    }
    response
}

/// Числовое поле SAI 2: серый фон без фаски.
pub fn num(ui: &mut Ui, enabled: bool, add: impl FnOnce(&mut Ui) -> Response) -> Response {
    ui.scope(|ui| {
        let visuals = &mut ui.style_mut().visuals.widgets;
        visuals.inactive.bg_fill = gray(192);
        visuals.inactive.weak_bg_fill = gray(192);
        visuals.inactive.bg_stroke = Stroke::new(1.0_f32, outline());
        visuals.hovered.bg_fill = gray(200);
        visuals.hovered.weak_bg_fill = gray(200);
        visuals.hovered.bg_stroke = Stroke::new(1.0_f32, outline());
        visuals.active.bg_fill = gray(205);
        visuals.active.weak_bg_fill = gray(205);
        visuals.active.bg_stroke = Stroke::new(1.0_f32, outline());
        ui.add_enabled_ui(enabled, add).inner
    })
    .inner
}

/// Поле с серой подписью-ячейкой слева и белым значением справа, как «强度» в SAI 2.
pub fn labeled_num(
    ui: &mut Ui,
    label: &str,
    value: &mut f32,
    min: f32,
    max: f32,
    width: f32,
    enabled: bool,
) -> Response {
    let h = CTRL_H;
    let (outer, _) = ui.allocate_exact_size(Vec2::new(width, h), Sense::hover());
    let pad = 2.0;
    let inner = outer.shrink(pad);
    let label_w = ((width * 0.5).max(30.0) - pad * 2.0).max(24.0);
    let label_rect = Rect::from_min_size(inner.min, Vec2::new(label_w, inner.height()));
    let value_rect = Rect::from_min_max(
        Pos2::new(label_rect.right(), inner.top()),
        inner.max,
    );

    // Серая ячейка и поле значения отделены от внешней рамки на 2 px со всех сторон.
    ui.painter().rect_filled(outer, RADIUS, gray(255));
    ui.painter().rect_filled(label_rect, RADIUS, gray(192));

    let response = ui
        .scope(|ui| {
            let visuals = &mut ui.style_mut().visuals.widgets;
            visuals.inactive.weak_bg_fill = gray(255);
            visuals.inactive.bg_fill = gray(255);
            visuals.inactive.bg_stroke = Stroke::NONE;
            visuals.hovered.weak_bg_fill = gray(255);
            visuals.hovered.bg_fill = gray(255);
            visuals.hovered.bg_stroke = Stroke::NONE;
            visuals.active.weak_bg_fill = gray(255);
            visuals.active.bg_fill = gray(255);
            visuals.active.bg_stroke = Stroke::NONE;
            ui.add_enabled_ui(enabled, |ui| {
                ui.put(
                    value_rect,
                    egui::DragValue::new(value).range(min..=max).speed(1.0),
                )
            })
            .inner
        })
        .inner;

    let p = ui.painter();
    p.text(
        label_rect.center(),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(12.0),
        if enabled { ink() } else { dim() },
    );
    p.rect_stroke(outer, RADIUS, Stroke::new(1.0_f32, outline()));
    p.line_segment(
        [label_rect.right_top(), label_rect.right_bottom()],
        Stroke::new(1.0_f32, outline()),
    );
    response
}

/// Ползунок навигатора как у SAI: сверху подпись слева и значение справа, под ними тонкая линия
/// с треугольным бегунком. Щелчок и перетаскивание ставят значение, колесо — шаг в 1 %.
pub fn nav_slider(ui: &mut Ui, label: &str, value: &mut f32, min: f32, max: f32, text: String, width: f32) -> Response {
    nav_slider_height(ui, label, value, min, max, text, width, CTRL_H)
}

/// Высокий вариант для двухстрочной строки «подпись / линия» (масштаб бумаги):
/// подпись и значение сверху, линия с треугольником ниже, без наложения на соседнюю строку.
pub fn nav_slider_tall(ui: &mut Ui, label: &str, value: &mut f32, min: f32, max: f32, text: String, width: f32) -> Response {
    nav_slider_height(ui, label, value, min, max, text, width, 22.0)
}

fn nav_slider_height(ui: &mut Ui, label: &str, value: &mut f32, min: f32, max: f32, text: String, width: f32, height: f32) -> Response {
    let (rect, mut response) = ui.allocate_exact_size(Vec2::new(width, height), Sense::click_and_drag());
    let track = egui::Rangef::new(rect.left() + 5.0, rect.right() - 5.0);
    if let Some(pos) = response.interact_pointer_pos() {
        let t = ((pos.x - track.min) / track.span()).clamp(0.0, 1.0);
        let new = min + t * (max - min);
        if (new - *value).abs() > f32::EPSILON {
            *value = new;
            response.mark_changed();
        }
    }
    if response.hovered() {
        let scroll = ui.input(|i| i.raw_scroll_delta.y);
        if scroll != 0.0 {
            *value = (*value + scroll.signum() * (max - min) / 100.0).clamp(min, max);
            response.mark_changed();
        }
    }
    let p = ui.painter();
    let ink = if ui.is_enabled() { ink() } else { dim() };
    let tall = height >= 20.0;
    let top = rect.top() + if tall { 6.0 } else { 1.0 };
    let value_w = text_w(p, &text, 12.0) + 4.0;
    p.text(Pos2::new(rect.right() - 2.0, top), egui::Align2::RIGHT_CENTER, &text, egui::FontId::proportional(12.0), ink);
    fit_text(p, Pos2::new(rect.left() + 2.0, top), egui::Align2::LEFT_CENTER, label, rect.width() - value_w - 6.0, 12.0, ink);
    let y = rect.top() + if tall { 17.0 } else { 11.0 };
    p.line_segment([Pos2::new(track.min, y), Pos2::new(track.max, y)], Stroke::new(1.0_f32, gray(150)));
    p.line_segment([Pos2::new(track.min, y + 1.0), Pos2::new(track.max, y + 1.0)], Stroke::new(1.0_f32, gray(255)));
    let t = ((*value - min) / (max - min)).clamp(0.0, 1.0);
    let x = (track.min + t * track.span()).round() + 0.5;
    let tri = vec![Pos2::new(x, y - 1.0), Pos2::new(x + 4.5, y + 4.5), Pos2::new(x - 4.5, y + 4.5)];
    let fill = if response.dragged() || response.hovered() { gray(225) } else { gray(255) };
    p.add(egui::Shape::convex_polygon(tri, fill, Stroke::new(1.0_f32, ink)));
    response
}

/// Подпись слева, дорожка `nav_slider` — в правой колонке фиксированной ширины.
pub fn row_nav(
    ui: &mut Ui,
    label: &str,
    label_w: f32,
    right_w: f32,
    enabled: bool,
    value: &mut f32,
    min: f32,
    max: f32,
    text: String,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let right_edge = ui.max_rect().right() - 8.0;
        let (r, _) = ui.allocate_exact_size(Vec2::new(label_w, CTRL_H), Sense::hover());
        fit_text(
            ui.painter(),
            egui::pos2(r.left() + 2.0, r.top() + 2.0),
            egui::Align2::LEFT_CENTER,
            label,
            label_w - 6.0,
            12.0,
            if enabled { ink() } else { dim() },
        );
        let cr = Rect::from_min_size(
            egui::pos2(right_edge - right_w, r.top()),
            Vec2::new(right_w, CTRL_H),
        );
        let gap = (cr.left() - ui.cursor().left()).max(0.0);
        if gap > 0.0 {
            ui.add_space(gap);
        }
        ui.scope_builder(egui::UiBuilder::new().max_rect(cr), |ui| {
            ui.add_enabled_ui(enabled, |ui| {
                if nav_slider(ui, "", value, min, max, text, right_w).changed() {
                    changed = true;
                }
            });
        });
    });
    changed
}

/// Высокая строка с подписью и `nav_slider_tall`: подпись не залезает на предыдущее поле.
pub fn row_nav_tall(
    ui: &mut Ui,
    label: &str,
    label_w: f32,
    right_w: f32,
    enabled: bool,
    value: &mut f32,
    min: f32,
    max: f32,
    text: String,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let right_edge = ui.max_rect().right() - 8.0;
        let (r, _) = ui.allocate_exact_size(Vec2::new(label_w, 22.0), Sense::hover());
        fit_text(
            ui.painter(),
            egui::pos2(r.left() + 2.0, r.top() + 6.0),
            egui::Align2::LEFT_CENTER,
            label,
            label_w - 6.0,
            12.0,
            if enabled { ink() } else { dim() },
        );
        let cr = Rect::from_min_size(
            egui::pos2(right_edge - right_w, r.top()),
            Vec2::new(right_w, 22.0),
        );
        let gap = (cr.left() - ui.cursor().left()).max(0.0);
        if gap > 0.0 {
            ui.add_space(gap);
        }
        ui.scope_builder(egui::UiBuilder::new().max_rect(cr), |ui| {
            ui.add_enabled_ui(enabled, |ui| {
                if nav_slider_tall(ui, "", value, min, max, text, right_w).changed() {
                    changed = true;
                }
            });
        });
    });
    changed
}

/// Вертикальный зазор между функциональными группами параметров (10 px).
pub const GROUP_SPACE: f32 = 10.0;
/// Отступ подписи от левого края, когда у группы есть цветная метка.
pub const GROUP_INDENT: f32 = 10.0;

pub fn group_space(ui: &mut Ui) {
    ui.add_space(GROUP_SPACE);
}

fn draw_group_mark(ui: &Ui, r: Rect) {
    let rect = Rect::from_min_size(
        egui::pos2(r.left(), r.center().y - 6.0),
        Vec2::new(3.0, 12.0),
    );
    ui.painter().rect_filled(rect, 1.0, Color32::from_rgb(231, 214, 188));
}

/// Строка-заголовок группы с маленькой цветной меткой слева; подпись сдвинута на 10 px,
/// правые контролы остаются на общей сетке панели.
pub fn group_row(ui: &mut Ui, label: &str, label_w: f32, enabled: bool, add: impl FnOnce(&mut Ui)) {
    row_impl(ui, label, label_w, enabled, true, add);
}

/// То же для `row_two`: метка слева у первой строки группы, правый контрол не двигается.
pub fn group_row_two(
    ui: &mut Ui,
    label: &str,
    label_w: f32,
    side_w: f32,
    right_w: f32,
    enabled: bool,
    side: impl FnOnce(&mut Ui),
    right: impl FnOnce(&mut Ui),
) {
    row_two_impl(ui, label, label_w, side_w, right_w, enabled, true, side, right);
}

/// Строка с чекбоксами/произвольным содержимым как первая строка группы: слева метка,
/// содержимое начинается на той же вертикали, что и подписи `group_row`.
pub fn group_row_begin(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let (r, _) = ui.allocate_exact_size(Vec2::new(GROUP_INDENT, CTRL_H), Sense::hover());
        draw_group_mark(ui, r);
        add(ui);
    });
}

/// Подпись слева и элемент справа в одну строку фиксированной ширины. Слишком длинная подпись
/// (перевод) ужимается, а не наезжает на элемент.
pub fn row(ui: &mut Ui, label: &str, label_w: f32, enabled: bool, add: impl FnOnce(&mut Ui)) {
    row_impl(ui, label, label_w, enabled, false, add);
}

fn row_impl(ui: &mut Ui, label: &str, label_w: f32, enabled: bool, mark: bool, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(Vec2::new(label_w, CTRL_H), Sense::hover());
        let dx = if mark {
            draw_group_mark(ui, r);
            GROUP_INDENT
        } else {
            0.0
        };
        fit_text(ui.painter(), r.left_center() + Vec2::new(dx, 0.0), egui::Align2::LEFT_CENTER, label, (label_w - 3.0 - dx).max(8.0), 12.0, if enabled { ink() } else { dim() });
        let content = row_content(ui);
        ui.scope_builder(egui::UiBuilder::new().max_rect(content), |ui| {
            ui.add_enabled_ui(enabled, add);
        });
    });
}

/// Область контролов строки: от текущей позиции курсора до правого края панели.
/// Считается по `max_rect`, но не шире видимой части (`clip_rect`): в узкой вкладке
/// содержимое бывает шире окна, и тогда правый край контролов обрезался бы.
fn row_content(ui: &Ui) -> Rect {
    let start = ui.cursor().min;
    let right = row_right(ui).max(start.x + 24.0);
    Rect::from_min_max(start, egui::pos2(right, start.y + CTRL_H))
}

/// Правый край контролов строки — один на все строки панели.
fn row_right(ui: &Ui) -> f32 {
    let mut right = ui.max_rect().right() - 4.0;
    let clip = ui.clip_rect();
    if clip.right().is_finite() {
        right = right.min(clip.right() - 8.0);
    }
    right
}

/// Цветная строка без подписи: образец слева, через 6 px — полоса до правого края панели
/// (как строка цвета обводки в SAI 2). Возвращает (цвет изменён, полоса изменена).
pub fn row_color_bar(
    ui: &mut Ui,
    label_w: f32,
    color: &mut [u8; 3],
    value: &mut f32,
    min: f32,
    max: f32,
    text: String,
    enabled: bool,
) -> (bool, bool) {
    let (c, b, _, _) = color_row(ui, label_w, color, value, min, max, text, enabled);
    (c, b)
}

/// Ширина цветного образца и зазор до полосы.
const CHIP_W: f32 = 18.0;
const CHIP_GAP: f32 = 6.0;
/// Зазор между боковым переключателем («p», «×1») и полосой справа.
const SIDE_GAP: f32 = 6.0;

/// Та же цветная строка, но отдаёт ещё и прямоугольники полосы и образца — для проверок раскладки.
fn color_row(ui: &mut Ui, label_w: f32, color: &mut [u8; 3], value: &mut f32, min: f32, max: f32, text: String, enabled: bool) -> (bool, bool, Rect, Rect) {
    let mut color_changed = false;
    let mut bar_changed = false;
    let mut bar_rect = Rect::from_min_size(Pos2::ZERO, Vec2::ZERO);
    let mut chip = bar_rect;
    ui.horizontal(|ui| {
        // Пустая колонка подписи: полоса встаёт в ту же колонку, что и контролы соседних строк.
        let (label_rect, _) = ui.allocate_exact_size(Vec2::new(label_w, CTRL_H), Sense::hover());
        let right = row_right(ui);
        let content = row_content(ui);
        let mut left = content.left();
        ui.scope_builder(egui::UiBuilder::new().max_rect(content), |ui| {
            ui.add_enabled_ui(enabled, |ui| {
                left = ui.cursor().left();
                bar_rect = Rect::from_min_max(egui::pos2(left, label_rect.top()), egui::pos2(right.max(left + 8.0), label_rect.bottom()));
                let resp = ui.interact(bar_rect, ui.id().with(("color_bar", bar_rect.top() as i32)), if enabled { Sense::click_and_drag() } else { Sense::hover() });
                bar_changed = bar_in_rect(ui, bar_rect, value, min, max, text, enabled, resp).changed();
            });
        });
        // Образец слева от полосы с зазором CHIP_GAP.
        chip = Rect::from_min_max(
            egui::pos2(left - CHIP_GAP - CHIP_W, label_rect.top()),
            egui::pos2(left - CHIP_GAP, label_rect.bottom()),
        );
        color_changed = color_swatch(ui, chip, color, enabled);
    });
    (color_changed, bar_changed, bar_rect, chip)
}

/// Квадратик цвета, открывающий палитру вниз. В отличие от `color_edit_button_srgb`,
/// не растягивает строку и не вылезает за панель.
pub fn color_swatch(ui: &mut Ui, rect: Rect, color: &mut [u8; 3], enabled: bool) -> bool {
    let id = ui.id().with(("color_swatch", rect.top() as i32));
    let resp = ui.interact(rect, id, if enabled { Sense::click() } else { Sense::hover() });
    let c = Color32::from_rgb(color[0], color[1], color[2]);
    let p = ui.painter();
    p.rect_filled(rect, 1.0, c);
    p.rect_stroke(rect, 1.0, egui::Stroke::new(1.0_f32, if enabled { ink() } else { dim() }));
    let mut changed = false;
    if enabled {
        let popup = id.with("popup");
        if resp.clicked() {
            ui.memory_mut(|m| m.toggle_popup(popup));
        }
        egui::popup_below_widget(ui, popup, &resp, egui::PopupCloseBehavior::CloseOnClick, |ui| {
            ui.set_min_width(180.0);
            let mut col = c;
            if egui::color_picker::color_picker_color32(ui, &mut col, egui::color_picker::Alpha::Opaque) {
                *color = [col.r(), col.g(), col.b()];
                changed = true;
            }
        });
    }
    changed
}

/// Строка с фиксированной сеткой: подпись и переключатель слева, значение справа.
/// Правый контрол всегда одной ширины `right_w` и прижат к правому краю панели
/// (с общим отступом 8 px), поэтому ширина полос/полей не зависит от содержимого строки.
pub fn row_two(
    ui: &mut Ui,
    label: &str,
    label_w: f32,
    side_w: f32,
    right_w: f32,
    enabled: bool,
    side: impl FnOnce(&mut Ui),
    right: impl FnOnce(&mut Ui),
) {
    row_two_impl(ui, label, label_w, side_w, right_w, enabled, false, side, right);
}

fn row_two_impl(
    ui: &mut Ui,
    label: &str,
    label_w: f32,
    side_w: f32,
    right_w: f32,
    enabled: bool,
    mark: bool,
    side: impl FnOnce(&mut Ui),
    right: impl FnOnce(&mut Ui),
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let right_edge = ui.max_rect().right() - 8.0;
        let dx = if mark { GROUP_INDENT } else { 0.0 };
        let label_advance = (text_w(ui.painter(), label, 12.0) + 8.0)
            .min((label_w - dx).max(0.0))
            .max(0.0)
            + dx;
        let (r, _) = ui.allocate_exact_size(Vec2::new(label_advance, CTRL_H), Sense::hover());
        if mark {
            draw_group_mark(ui, r);
        }
        let color = if enabled { ink() } else { dim() };
        fit_text(ui.painter(), r.left_center() + Vec2::new(dx, 0.0), egui::Align2::LEFT_CENTER, label, (label_w - 3.0 - dx).max(8.0), 12.0, color);
        let control_rect = Rect::from_min_size(
            egui::pos2(right_edge - right_w, r.top()),
            Vec2::new(right_w, CTRL_H),
        );
        // Боковой переключатель/поле стоит слева от правого контрола с зазором 6 px,
        // а не сразу после подписи: «p» и «×1» держатся у полосы и стоят в одном месте
        // во всех строках.
        let side_right = control_rect.left() - SIDE_GAP;
        let side_rect = Rect::from_min_max(
            egui::pos2(side_right - side_w.max(0.0), r.top()),
            egui::pos2(side_right, r.bottom()),
        );
        if side_w > 0.0 {
            let gap = (side_rect.left() - ui.cursor().left()).max(0.0);
            if gap > 0.0 {
                ui.add_space(gap);
            }
            ui.scope_builder(egui::UiBuilder::new().max_rect(side_rect), |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(2.0, 0.0);
                // Без лишней вложенной scope при включённом контроле: иначе `p`
                // съезжает вниз на величину межстрочного зазора.
                if enabled {
                    side(ui);
                } else {
                    ui.add_enabled_ui(false, side);
                }
            });
        }
        // `scope_builder` starts at the current cursor, not at `max_rect.min`, so move
        // the cursor to the common right-column edge explicitly.
        let gap = (control_rect.left() - ui.cursor().left()).max(0.0);
        if gap > 0.0 {
            ui.add_space(gap);
        }
        ui.scope_builder(egui::UiBuilder::new().max_rect(control_rect), |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(0.0, 0.0);
            if enabled {
                right(ui);
            } else {
                ui.add_enabled_ui(false, right);
            }
        });
    });
}

/// Строка с фиксированной сеткой, где слева находится произвольный контрол
/// (например, выбор формы), а справа — значение. Оба края заданы одной сеткой.
pub fn row_split(
    ui: &mut Ui,
    left_w: f32,
    right_w: f32,
    left: impl FnOnce(&mut Ui),
    right: impl FnOnce(&mut Ui),
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let right_edge = ui.max_rect().right() - 8.0;
        let (lr, _) = ui.allocate_exact_size(Vec2::new(left_w, CTRL_H), Sense::hover());
        let rr = Rect::from_min_size(
            egui::pos2(right_edge - right_w, lr.top()),
            Vec2::new(right_w, CTRL_H),
        );
        ui.scope_builder(egui::UiBuilder::new().max_rect(lr), |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            left(ui);
        });
        let gap = (rr.left() - ui.cursor().left()).max(0.0);
        if gap > 0.0 {
            ui.add_space(gap);
        }
        ui.scope_builder(egui::UiBuilder::new().max_rect(rr), |ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            right(ui);
        });
    });
}

/// Ширина колонки подписей: по самой длинной подписи (на выбранном языке), не меньше `min` и не
/// больше 45 % ширины панели — остальное `row` ужмёт.
pub fn label_w(ui: &Ui, min: f32, labels: &[&str]) -> f32 {
    let widest = labels.iter().map(|l| text_w(ui.painter(), l, 12.0)).fold(0.0, f32::max);
    (widest + 8.0).max(min).min((ui.available_width() * 0.45).max(min)).ceil()
}

pub fn text_w(p: &Painter, text: &str, size: f32) -> f32 {
    p.layout_no_wrap(text.to_string(), egui::FontId::proportional(size), ink()).size().x
}

/// Текст не шире `max_w`: обрезает с многоточием по фактической ширине шрифта.
pub fn elide_text(ui: &Ui, text: &str, size: f32, max_w: f32) -> String {
    let font = egui::FontId::proportional(size);
    let width = |s: &str| ui.painter().layout_no_wrap(s.to_string(), font.clone(), ink()).size().x;
    if width(text) <= max_w {
        return text.to_string();
    }
    let mut chars: Vec<char> = text.chars().collect();
    while chars.len() > 1 {
        chars.pop();
        let mut shown: String = chars.iter().collect();
        shown = shown.trim_end().to_string();
        shown.push('…');
        if width(&shown) <= max_w {
            return shown;
        }
    }
    "…".to_string()
}

/// Текст не шире `max_w`: сначала мельче (до 3/4 размера), потом с многоточием.
pub fn fit_text(p: &Painter, pos: egui::Pos2, align: egui::Align2, text: &str, max_w: f32, size: f32, color: Color32) {
    let mut s = size;
    while s > size * 0.75 && text_w(p, text, s) > max_w {
        s -= 0.5;
    }
    let mut shown = text.to_string();
    if text_w(p, &shown, s) > max_w {
        let mut chars: Vec<char> = text.chars().collect();
        while chars.len() > 1 && text_w(p, &(chars.iter().collect::<String>() + "…"), s) > max_w {
            chars.pop();
        }
        shown = chars.iter().collect::<String>().trim_end().to_string() + "…";
    }
    p.text(pos, align, shown, egui::FontId::proportional(s), color);
}

/// Сворачиваемый раздел «▸ Текстура»: возвращает, открыт ли он.
pub fn section(ui: &mut Ui, id: &str, title: &str) -> bool {
    section_with_default(ui, id, title, false)
}

/// Раздел, открытый при первом показе (как «特殊效果» в SAI 2).
pub fn section_open(ui: &mut Ui, id: &str, title: &str) -> bool {
    section_with_default(ui, id, title, true)
}

fn section_with_default(ui: &mut Ui, id: &str, title: &str, default_open: bool) -> bool {
    let id = ui.make_persistent_id(id);
    let mut open = ui.data_mut(|d| *d.get_persisted_mut_or(id, default_open));
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), 18.0), Sense::click());
    if response.clicked() {
        open = !open;
        ui.data_mut(|d| d.insert_persisted(id, open));
    }
    let p = ui.painter();
    let arrow_bg = if is_dark() {
        Color32::from_gray(if response.hovered() { 124 } else { 104 })
    } else {
        gray(if response.hovered() { 200 } else { 214 })
    };
    p.rect_filled(
        Rect::from_min_size(Pos2::new(rect.left() + 1.0, rect.center().y - 8.0), Vec2::new(16.0, 16.0)),
        2.0,
        arrow_bg,
    );
    let c = rect.left_center() + Vec2::new(9.0, 0.0);
    let tri = if open {
        vec![
            c + Vec2::new(-4.0, -2.5),
            c + Vec2::new(4.0, -2.5),
            c + Vec2::new(0.0, 3.0),
        ]
    } else {
        vec![
            c + Vec2::new(-2.5, -4.0),
            c + Vec2::new(3.0, 0.0),
            c + Vec2::new(-2.5, 4.0),
        ]
    };
    p.add(Shape::convex_polygon(tri, header(), Stroke::NONE));
    p.text(
        rect.left_center() + Vec2::new(22.0, 0.0),
        egui::Align2::LEFT_CENTER,
        title,
        egui::FontId::proportional(12.0),
        header(),
    );
    p.line_segment(
        [rect.left_bottom(), rect.right_bottom()],
        Stroke::new(1.0_f32, gray(215)),
    );
    open
}

/// Раздел, у которого главное поле видно и в свёрнутом виде (как «[ Простой круг ]» и
/// «[ Нет текстуры ]» в SAI 2): треугольник слева раскрывает подробности, справа — `add`.
pub fn section_row(ui: &mut Ui, id: &str, add: impl FnOnce(&mut Ui)) -> bool {
    section_row_open(ui, id, false, add)
}

/// То же, но с заданным состоянием при первом показе: разделы SAI 2 с параметрами
/// (形状/纹理/散布) открыты сразу, чтобы их ползунки были видны без лишнего клика.
pub fn section_row_open(ui: &mut Ui, id: &str, default_open: bool, add: impl FnOnce(&mut Ui)) -> bool {
    let id = ui.make_persistent_id(id);
    let mut open = ui.data_mut(|d| *d.get_persisted_mut_or(id, default_open));
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        let (rect, response) = ui.allocate_exact_size(Vec2::new(CTRL_H, CTRL_H), Sense::click());
        // в SAI 2 у стрелки раздела нет плашки: треугольник лежит прямо на панели
        if response.clicked() {
            open = !open;
            ui.data_mut(|d| d.insert_persisted(id, open));
        }
        let c = rect.center();
        let tri = if open {
            vec![c + Vec2::new(-4.0, -2.5), c + Vec2::new(4.0, -2.5), c + Vec2::new(0.0, 3.0)]
        } else {
            vec![c + Vec2::new(-2.5, -4.0), c + Vec2::new(3.0, 0.0), c + Vec2::new(-2.5, 4.0)]
        };
        ui.painter().add(Shape::convex_polygon(tri, header(), Stroke::NONE));
        add(ui);
    });
    open
}

/// Серая подложка под стрелкой выпадающего списка (как в SAI 2): плоская кнопка
/// с тонкой рамкой и разделительной линией слева. В тёмной теме подложка светлее панели.
/// Пустой значок у ComboBox: стрелку рисует `combo_arrow_plate`, иначе
/// штатный тёмный треугольник остаётся слева под нашей кнопкой и «обрезает» её.
pub fn no_combo_icon(
    _ui: &Ui,
    _rect: Rect,
    _visuals: &egui::style::WidgetVisuals,
    _is_open: bool,
    _above_or_below: egui::AboveOrBelow,
) {
}

pub fn combo_arrow_plate(ui: &mut Ui, rect: Rect) {
    // Кнопка-стрелка sits inside the field with 2 px air on every visible side.
    let pad = 2.0;
    let side = (rect.height() - pad * 2.0).max(10.0);
    let plate = Rect::from_min_size(
        Pos2::new(rect.right() - pad - side, rect.top() + pad),
        Vec2::splat(side),
    );
    let bg = if is_dark() {
        Color32::from_gray(if ui.rect_contains_pointer(rect) { 124 } else { 104 })
    } else {
        gray(if ui.rect_contains_pointer(rect) { 142 } else { 150 })
    };
    let p = ui.painter();
    p.rect_filled(plate, RADIUS, bg);
    p.rect_stroke(plate, RADIUS, Stroke::new(1.0_f32, outline()));
    p.line_segment(
        [plate.left_top(), plate.left_bottom()],
        Stroke::new(1.0_f32, outline()),
    );
    let c = plate.center();
    let tri = vec![
        c + Vec2::new(-4.0, -2.5),
        c + Vec2::new(4.0, -2.5),
        c + Vec2::new(0.0, 3.0),
    ];
    p.add(Shape::convex_polygon(
        tri,
        if is_dark() { ink() } else { gray(248) },
        Stroke::NONE,
    ));
}

/// Кнопка-значок: рамка, сиреневый фон у выбранной, рисунок — замыканием.
pub fn icon_button(
    ui: &mut Ui,
    size: Vec2,
    selected: bool,
    enabled: bool,
    tip: &str,
    draw: impl FnOnce(&Painter, Rect, Color32),
) -> Response {
    icon_button_impl(ui, size, selected, enabled, tip, false, false, draw)
}

/// Тёмная кнопка со скруглёнными углами — для новых кнопок-квадратов.
pub fn icon_button_dark_round(
    ui: &mut Ui,
    size: Vec2,
    selected: bool,
    enabled: bool,
    tip: &str,
    draw: impl FnOnce(&Painter, Rect, Color32),
) -> Response {
    icon_button_impl(ui, size, selected, enabled, tip, true, true, draw)
}

/// Кнопка навигатора: стандартная тёмная плашка SAI 2 и белый значок.
pub fn icon_button_dark(
    ui: &mut Ui,
    size: Vec2,
    selected: bool,
    enabled: bool,
    tip: &str,
    draw: impl FnOnce(&Painter, Rect, Color32),
) -> Response {
    icon_button_impl(ui, size, selected, enabled, tip, true, false, draw)
}

/// Кнопка-иконка без постоянной рамки/квадрата: как панель инструментов слоёв в SAI 2.
/// Подсветка появляется только под курсором, фон и рамка не рисуются.
pub fn icon_button_flat(
    ui: &mut Ui,
    size: Vec2,
    selected: bool,
    enabled: bool,
    tip: &str,
    draw: impl FnOnce(&Painter, Rect, Color32),
) -> Response {
    let (rect, response) = ui.allocate_exact_size(
        size,
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let p = ui.painter();
    if enabled && response.hovered() {
        p.rect_filled(rect, RADIUS, gray(235));
    }
    let color = if !enabled {
        dim()
    } else if selected {
        select_edge()
    } else {
        ink()
    };
    draw(p, rect.shrink(2.0), color);
    response.on_hover_text(tip)
}

/// Кнопка подвала панели слоёв в духе PhotoCraft: квадрат 26 pt, контурная иконка 14 pt по
/// центру, тонкая рамка в покое и мягкая заливка под курсором.
pub fn footer_icon_button(ui: &mut Ui, icon: &str, tip: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::click());
    let hovered = response.hovered();
    let p = ui.painter();
    if hovered {
        p.rect_filled(rect, 4.0, gray(232));
    } else {
        p.rect_stroke(rect.shrink(0.5), 4.0, Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(160, 160, 160, 80)));
    }
    let tint = if hovered { ink() } else { gray(45) };
    crate::svg_icons::paint(ui, rect, icon, 14.0, tint);
    if tip.is_empty() {
        response
    } else {
        response.on_hover_text(tip)
    }
}

/// Всплывающее меню в оформлении плавающих окон приложения: тонкая линия-обводка цвета
/// системного окна (`dialog_frame_color`, 1 pt), тело цветом панели, скругление `RADIUS`
/// и мягкая гауссова тень `dialog_shadow_shape` в слое этого же окна под рамкой (без
/// штатной линейной тени egui). `above` — раскрывается вверх от кнопки (подвал панели:
/// не уходит за нижний край), иначе вниз. `width` > 0 — фиксированная ширина, иначе меню
/// сжимается по самой широкой строке (без пустого места справа). Закрывается по щелчку
/// мимо и по Esc.
pub fn styled_popup<R>(
    ui: &Ui,
    popup_id: egui::Id,
    anchor: &Response,
    above: bool,
    width: f32,
    add_contents: impl FnOnce(&mut Ui) -> R,
) -> Option<R> {
    if !ui.memory(|m| m.is_popup_open(popup_id)) {
        return None;
    }
    const POPUP_BORDER_W: f32 = 1.0;
    const POPUP_PAD_X: f32 = 6.0;
    const POPUP_PAD_Y: f32 = 5.0;
    // Текст пунктов меню на кегль крупнее обычных подписей панелей (Button 11 / Body 12).
    const POPUP_FONT: f32 = 13.0;
    let ctx = ui.ctx().clone();
    let ppp = ctx.pixels_per_point().max(0.1);
    let (pos, pivot) = if above {
        (anchor.rect.left_top() - Vec2::new(0.0, 3.0), egui::Align2::LEFT_BOTTOM)
    } else {
        (anchor.rect.left_bottom() + Vec2::new(0.0, 3.0), egui::Align2::LEFT_TOP)
    };
    // Слот тени резервируем до показа окна: форма ляжет под рамкой, но над панелями.
    let layer_id = egui::LayerId::new(egui::Order::Foreground, popup_id);
    let shadow_idx = ctx.layer_painter(layer_id).add(egui::Shape::Noop);
    let fixed = width > 0.0;
    let outer_w = width - 2.0 * POPUP_BORDER_W;
    let inner_w = outer_w - 2.0 * POPUP_PAD_X;
    let mut area = egui::Area::new(popup_id)
        .kind(egui::UiKind::Popup)
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .pivot(pivot);
    if fixed {
        area = area.default_width(outer_w.max(40.0));
    }
    let mut sizing_pass = false;
    let response = area.show(&ctx, |ui| {
        sizing_pass = ui.is_sizing_pass();
        // Пункты меню: мягкая подсветка со скруглением, без тёмной рамки темы.
        {
            let st = ui.style_mut();
            st.text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(POPUP_FONT));
            st.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(POPUP_FONT));
            let v = &mut st.visuals.widgets;
            for w in [&mut v.inactive, &mut v.hovered, &mut v.active, &mut v.open] {
                w.rounding = egui::Rounding::same(RADIUS);
                w.expansion = 0.0;
            }
            v.hovered.bg_stroke = Stroke::NONE;
            v.hovered.bg_fill = gray(232);
            v.hovered.weak_bg_fill = gray(232);
            v.active.bg_stroke = Stroke::NONE;
        }
        egui::Frame::none()
            .fill(panel())
            .stroke(Stroke::new(POPUP_BORDER_W, dialog_frame_color()))
            .rounding(egui::Rounding::same(RADIUS))
            .inner_margin(egui::Margin::symmetric(POPUP_PAD_X, POPUP_PAD_Y))
            .show(ui, |ui| {
                ui.with_layout(egui::Layout::top_down_justified(egui::Align::LEFT), |ui| {
                    if fixed {
                        ui.set_min_width(inner_w.max(40.0));
                    }
                    add_contents(ui)
                })
                .inner
            })
            .inner
    });
    if sizing_pass {
        // Ширина меню подбирается по содержимому: первый кадр — обмерный и невидим,
        // сразу просим следующий кадр, иначе меню ждало бы нового события мыши.
        ctx.request_repaint();
    } else {
        ctx.layer_painter(layer_id)
            .set(shadow_idx, dialog_shadow_shape(response.response.rect, 1.0, ppp));
    }
    if anchor.clicked_elsewhere() || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        ctx.memory_mut(|m| m.close_popup());
    }
    Some(response.inner)
}

fn icon_button_impl(
    ui: &mut Ui,
    size: Vec2,
    selected: bool,
    enabled: bool,
    tip: &str,
    dark: bool,
    round: bool,
    draw: impl FnOnce(&Painter, Rect, Color32),
) -> Response {
    let (rect, response) = ui.allocate_exact_size(
        size,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let p = ui.painter();
    let (bg, edge) = if selected {
        (select_bg(), select_edge())
    } else if dark {
        if enabled && response.hovered() {
            (gray(138), gray(90))
        } else {
            (gray(150), gray(100))
        }
    } else if enabled && response.hovered() {
        (gray(232), gray(170))
    } else {
        (gray(240), gray(185))
    };
    let radius = if round { 3.0 } else { 0.0 };
    p.rect_filled(rect, radius, bg);
    p.rect_stroke(rect.shrink(0.5), radius, Stroke::new(1.0_f32, edge));
    let color = if dark && !selected {
        gray(255)
    } else if enabled {
        ink()
    } else {
        dim()
    };
    draw(p, rect.shrink(2.0), color);
    if tip.is_empty() {
        response
    } else {
        response.on_hover_text(tip)
    }
}

/// Ячейка сетки инструментов: имя сверху слева, необязательная вторая строка под ним,
/// значок вида снизу справа. Одна и та же отрисовка у сетки кистей и у панели пресетов,
/// чтобы вид карточек не расходился с основным интерфейсом.
pub fn tool_cell(
    ui: &mut Ui,
    size: Vec2,
    selected: bool,
    enabled: bool,
    tip: &str,
    title: &str,
    extra: &str,
    icon: &str,
    badge: Option<&egui::TextureHandle>,
) -> Response {
    icon_button(ui, size, selected, enabled, tip, |p, r, c| {
        fit_text(p, r.left_top(), egui::Align2::LEFT_TOP, title, r.width(), 10.0, c);
        if !extra.is_empty() {
            fit_text(p, r.left_top() + Vec2::new(0.0, 11.0), egui::Align2::LEFT_TOP, extra, r.width() - 16.0, 9.0, c);
        }
        let br = Rect::from_min_size(r.right_bottom() - Vec2::splat(16.0), Vec2::splat(16.0));
        if let Some(t) = badge {
            // Свой значок-форма отпечатка (из папки `tip_shapes`) вместо глифа вида кисти.
            p.rect_filled(br, 2.0, Color32::from_rgba_unmultiplied(255, 255, 255, 235));
            let ts = t.size_vec2();
            let k = (16.0 / ts.x.max(1.0)).min(16.0 / ts.y.max(1.0));
            p.image(t.id(), Rect::from_center_size(br.center(), ts * k), Rect::from_min_max(Pos2::ZERO, egui::pos2(1.0, 1.0)), Color32::WHITE);
        } else {
            glyph_or_bmp(p, br, c, icon);
        }
    })
}

/// Вкладка группы инструментов: прямоугольная плашка во всю ширину сетки,
/// выбранная — как в SAI 2 (лавандовая заливка и сиреневая рамка).
pub fn tab_button(ui: &mut Ui, text: &str, selected: bool, width: f32) -> Response {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(width.max(1.0), CTRL_H),
        Sense::click(),
    );
    let p = ui.painter();
    let (bg, edge) = if selected {
        (select_bg(), select_edge())
    } else if response.hovered() {
        (gray(236), gray(170))
    } else {
        (panel(), gray(185))
    };
    p.rect_filled(rect, 3.0, bg);
    p.rect_stroke(rect.shrink(0.5), 3.0, Stroke::new(1.0_f32, edge));
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(12.0),
        ink(),
    );
    response
}

/// Группа сегментов-переключателей «один из нескольких»: общая внешняя рамка со
/// скруглёнными внешними углами, сегменты вплотную без зазора и без двойной рамки.
/// Выбранный сегмент — лавандовая заливка и сиреневая рамка (включая общую границу
/// с соседом), остальные — фон панели с серой внешней рамкой. Возвращает ответы по
/// порядку сегментов.
pub fn tab_group(ui: &mut Ui, items: &[(&str, bool, f32)]) -> Vec<Response> {
    let mut out: Vec<Response> = Vec::with_capacity(items.len());
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let mut rects = Vec::with_capacity(items.len());
        for (_, _, w) in items {
            let (rect, resp) = ui.allocate_exact_size(Vec2::new((*w).max(1.0), CTRL_H), Sense::click());
            rects.push(rect);
            out.push(resp);
        }
        if rects.is_empty() {
            return;
        }
        let p = ui.painter();
        let full = rects.iter().fold(rects[0], |a, r| a.union(*r));
        let radius = 3.0_f32;
        // общий фон и внешняя серая рамка
        p.rect_filled(full, radius, panel());
        p.rect_stroke(full.shrink(0.5), radius, Stroke::new(1.0_f32, gray(185)));
        let n = items.len();
        for (i, (text, selected, _)) in items.iter().enumerate() {
            let rect = rects[i];
            let first = i == 0;
            let last = i + 1 == n;
            let rounding = |inset: f32| {
                let r = (radius - inset).max(0.0);
                egui::Rounding {
                    nw: if first { r } else { 0.0 },
                    sw: if first { r } else { 0.0 },
                    ne: if last { r } else { 0.0 },
                    se: if last { r } else { 0.0 },
                }
            };
            if *selected {
                p.add(egui::epaint::RectShape::new(
                    rect.shrink(0.5),
                    rounding(0.5),
                    select_bg(),
                    Stroke::new(1.0_f32, select_edge()),
                ));
            } else if out[i].hovered() {
                let r = egui::Rect { min: rect.min + Vec2::splat(1.0), max: rect.max - Vec2::splat(1.0) };
                p.add(egui::epaint::RectShape::filled(r, rounding(1.0), gray(236)));
            }
            p.text(
                rect.center(),
                egui::Align2::CENTER_CENTER,
                *text,
                egui::FontId::proportional(12.0),
                ink(),
            );
        }
    });
    out
}

/// Кнопка бокового списка категорий в окне «Параметры кисти» (как в C3): выбранная —
/// светлая плашка с тонкой сиреневой рамкой, остальные — подпись на панели, при наведении
/// слегка подсвечивается. Подписи выровнены по левому краю; у однорежимных категорий
/// переключатель включения (`toggle`) нарисован внутри кнопки слева от подписи.
/// Возвращает ответ кнопки и новое состояние переключателя, если щёлкнули именно по нему.
pub fn side_tab_button(
    ui: &mut Ui,
    text: &str,
    selected: bool,
    width: f32,
    toggle: Option<bool>,
) -> (Response, Option<bool>) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width.max(1.0), 24.0), Sense::hover());
    side_tab_button_rect(ui, rect, text, selected, toggle)
}

/// То же, но прямоугольник строки задаётся снаружи: так левая колонка может стоять
/// ровно в 3 pt от края панели, не наследуя отступ окна.
pub fn side_tab_button_rect(
    ui: &mut Ui,
    rect: Rect,
    text: &str,
    selected: bool,
    toggle: Option<bool>,
) -> (Response, Option<bool>) {
    let response = ui.interact(rect, ui.make_persistent_id(("side_tab", text)), Sense::click());
    let toggle_rect = egui::Rect::from_min_size(
        egui::pos2(rect.left() + 6.0, rect.center().y - 8.0),
        Vec2::splat(16.0),
    );
    let over_toggle = toggle.is_some()
        && ui.input(|i| i.pointer.latest_pos().is_some_and(|p| toggle_rect.expand(2.0).contains(p)));
    let new_toggle = if toggle.is_some()
        && response.clicked()
        && response
            .interact_pointer_pos()
            .is_some_and(|p| toggle_rect.expand(2.0).contains(p))
    {
        toggle.map(|v| !v)
    } else {
        None
    };
    let p = ui.painter();
    if selected {
        p.rect_filled(rect, 5.0, pick(Color32::from_rgb(252, 252, 255), gray(54)));
        p.rect_stroke(rect.shrink(0.5), 5.0, Stroke::new(1.5_f32, select_edge()));
    }
    p.text(
        egui::pos2(rect.left() + 28.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        text,
        egui::FontId::proportional(12.0),
        ink(),
    );
    if let Some(on) = toggle {
        // включённый переключатель — в цвете темы (сиреневая заливка и белая галочка),
        // выключенный — белая клетка, как обычный флажок SAI; рисунок общий с панелями
        let fill = if on {
            select_edge()
        } else if over_toggle {
            gray(236)
        } else {
            gray(255)
        };
        let edge = if on { select_edge() } else { gray(32) };
        let tick = if on { Color32::WHITE } else { gray(30) };
        draw_check(p, toggle_rect, on, fill, edge, tick);
    }
    (response, new_toggle)
}

/// Маленький квадратный переключатель (`p`) с постоянной рамкой 80 % чёрного.
pub fn toggle_box(
    ui: &mut Ui,
    selected: bool,
    enabled: bool,
    tip: &str,
    draw: impl FnOnce(&Painter, Rect, Color32),
) -> Response {
    let (rect, response) = ui.allocate_exact_size(
        Vec2::new(CTRL_H, CTRL_H),
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let p = ui.painter();
    p.rect_filled(rect, RADIUS, if selected { gray(218) } else { gray(255) });
    p.rect_stroke(rect, RADIUS, Stroke::new(1.0_f32, outline()));
    draw(p, rect.shrink(2.0), if enabled { ink() } else { dim() });
    response.on_hover_text(tip)
}

/// Кнопка нижней строки: плоская, без объёма. Тёмный флаг оставлен для совместимости вызовов,
/// но заливки-«спиннера» больше нет — все значки рисуются тонко, как в SAI 2.
pub fn quick_button(
    ui: &mut Ui,
    size: Vec2,
    selected: bool,
    enabled: bool,
    _dark: bool,
    tip: &str,
    draw: impl FnOnce(&Painter, Rect, Color32),
) -> Response {
    let (rect, response) = ui.allocate_exact_size(
        size,
        if enabled { Sense::click() } else { Sense::hover() },
    );
    let p = ui.painter();
    let (bg, edge) = if selected {
        (select_bg(), select_edge())
    } else if enabled && response.hovered() {
        (gray(232), gray(170))
    } else {
        (gray(240), gray(185))
    };
    p.rect_filled(rect, 0.0, bg);
    p.rect_stroke(rect.shrink(0.5), 0.0, Stroke::new(1.0_f32, edge));
    draw(p, rect.shrink(2.0), if enabled { ink() } else { dim() });
    response.on_hover_text(tip)
}

/// Значки нижней строки: толще и «плотнее», чем обычные линейные, как в SAI 1.x.
pub fn quick_glyph(p: &Painter, r: Rect, c: Color32, name: &str) {
    let k = r.width().min(r.height()) / 2.0;
    let ctr = r.center();
    let s = Stroke::new(1.05_f32, c);
    match name {
        "undo" | "redo" => {
            // круг с разрывом внизу; остриё справа (у redo — слева), как в SAI 2
            let flip = name == "redo";
            let rad = k * 0.62;
            let start = PI * 0.667;
            let sweep = PI * 1.5;
            let pts: Vec<Pos2> = (0..=26)
                .map(|i| {
                    let t = start + i as f32 / 26.0 * sweep;
                    let x = if flip { -t.cos() } else { t.cos() };
                    Pos2::new(ctr.x + x * rad, ctr.y + t.sin() * rad)
                })
                .collect();
            let end = *pts.last().unwrap();
            p.add(Shape::line(pts, s));
            let dir = if flip { -1.0 } else { 1.0 };
            p.add(Shape::convex_polygon(
                vec![
                    end + Vec2::new(dir * k * 0.42, 0.0),
                    end + Vec2::new(0.0, -k * 0.27),
                    end + Vec2::new(0.0, k * 0.27),
                ],
                c,
                Stroke::NONE,
            ));
        }
        "deselect" => {
            // как в SAI 2: просто пунктирный квадрат
            dashed_rect(p, r.shrink(0.8), Stroke::new(1.0_f32, c));
        }
        "invert" => {
            // пунктирная рамка и сплошной квадрат внутри
            let q = r.shrink(0.8);
            dashed_rect(p, q, Stroke::new(1.0_f32, c));
            p.rect_filled(Rect::from_center_size(ctr, Vec2::splat(k * 0.62)), 0.0, c);
        }
        "eye" => {
            // как в SAI 2: миндалевидный контур и сплошной зрачок, без брови и ресниц
            let w = k * 1.0;
            let h = k * 0.44;
            let upper: Vec<Pos2> = (0..=16)
                .map(|i| {
                    let x = -1.0 + 2.0 * i as f32 / 16.0;
                    Pos2::new(ctr.x + x * w, ctr.y - h * (1.0 - x * x).max(0.0).sqrt())
                })
                .collect();
            let lower: Vec<Pos2> = (0..=16)
                .map(|i| {
                    let x = 1.0 - 2.0 * i as f32 / 16.0;
                    Pos2::new(ctr.x + x * w, ctr.y + h * 0.78 * (1.0 - x * x).max(0.0).sqrt())
                })
                .collect();
            p.add(Shape::line(upper, Stroke::new(1.35_f32, c)));
            p.add(Shape::line(lower, Stroke::new(1.15_f32, c)));
            p.circle_filled(ctr + Vec2::new(0.0, k * 0.04), k * 0.34, c);
        }
        "minus" => {
            p.line_segment(
                [ctr - Vec2::X * k * 0.72, ctr + Vec2::X * k * 0.72],
                Stroke::new(1.15_f32, c),
            );
        }
        "plus" => {
            p.line_segment(
                [ctr - Vec2::X * k * 0.72, ctr + Vec2::X * k * 0.72],
                Stroke::new(1.15_f32, c),
            );
            p.line_segment(
                [ctr - Vec2::Y * k * 0.72, ctr + Vec2::Y * k * 0.72],
                Stroke::new(1.15_f32, c),
            );
        }
        "reset" => {
            p.rect_filled(Rect::from_center_size(ctr, Vec2::splat(k * 0.8)), 1.0, c);
        }
        "fit" => {
            // Четыре стрелки из центра к углам — «по окну» (как Corners Out в меню вида).
            for (dx, dy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let d = Vec2::new(dx, dy).normalized();
                let start = ctr + d * (k * 0.22);
                let end = ctr + d * (k * 0.82);
                p.line_segment([start, end], Stroke::new(1.0_f32, c));
                let base = end - d * (k * 0.3);
                let side = Vec2::new(-d.y, d.x) * (k * 0.2);
                p.add(egui::Shape::convex_polygon(
                    vec![end + d * (k * 0.08), base + side, base - side],
                    c,
                    egui::Stroke::NONE,
                ));
            }
        }
        "ccw" | "cw" => {
            let flip = name == "cw";
            let rad = k * 0.56;
            let start = PI * 0.22;
            let sweep = PI * 1.55;
            let pts: Vec<Pos2> = (0..=20)
                .map(|i| {
                    let t = start + i as f32 / 20.0 * sweep;
                    let x = if flip { -t.cos() } else { t.cos() };
                    Pos2::new(ctr.x + x * rad, ctr.y - t.sin() * rad)
                })
                .collect();
            let end = *pts.last().unwrap();
            let prev = pts[pts.len() - 2];
            let d = (end - prev).normalized();
            let side = Vec2::new(-d.y, d.x) * k * 0.17;
            p.add(Shape::line(pts, Stroke::new(1.05_f32, c)));
            p.add(Shape::convex_polygon(
                vec![end + d * k * 0.2, end - d * k * 0.24 + side, end - d * k * 0.24 - side],
                c,
                Stroke::NONE,
            ));
        }
        "flip" => {
            // ↔ как в SAI 2: одна линия и две стрелки
            let y = 0.0;
            p.line_segment(
                [ctr + Vec2::new(-k * 0.7, y), ctr + Vec2::new(k * 0.7, y)],
                Stroke::new(1.6_f32, c),
            );
            p.add(Shape::convex_polygon(
                vec![
                    ctr + Vec2::new(-k * 0.95, y),
                    ctr + Vec2::new(-k * 0.68, y - k * 0.24),
                    ctr + Vec2::new(-k * 0.68, y + k * 0.24),
                ],
                c,
                Stroke::NONE,
            ));
            p.add(Shape::convex_polygon(
                vec![
                    ctr + Vec2::new(k * 0.95, y),
                    ctr + Vec2::new(k * 0.68, y - k * 0.24),
                    ctr + Vec2::new(k * 0.68, y + k * 0.24),
                ],
                c,
                Stroke::NONE,
            ));
        }
        "line" => {
            p.line_segment(
                [
                    ctr + Vec2::new(-k * 0.75, k * 0.75),
                    ctr + Vec2::new(k * 0.75, -k * 0.75),
                ],
                Stroke::new(1.5_f32, c),
            );
        }
        "ruler" => {
            // тонкая восьмилучевая звезда (линейка/перспективная сетка)
            let n = 8;
            let mut pts = Vec::with_capacity(n + 1);
            for i in 0..n {
                let a = -PI / 2.0 + i as f32 * TAU / n as f32;
                let rad = if i % 2 == 0 { k * 0.95 } else { k * 0.55 };
                pts.push(ctr + Vec2::new(a.cos() * rad, a.sin() * rad));
            }
            pts.push(pts[0]);
            p.add(Shape::line(pts, Stroke::new(1.0_f32, c)));
        }
        other => glyph(p, r, c, other),
    }
}

/// Пунктирная рамка (схваченный слой на старом месте).
pub fn dashed_rect(p: &Painter, r: Rect, stroke: Stroke) {
    let pts = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
    for w in pts.windows(2) {
        p.extend(egui::Shape::dashed_line(&[w[0], w[1]], stroke, 4.0, 3.0));
    }
}

/// Лист с загнутым верхним правым углом — общий мотив значков слоёв.
fn page_outline(p: &Painter, rect: Rect, s: Stroke) {
    let fold = rect.width().min(rect.height()) * 0.22;
    let tr = Pos2::new(rect.right() - fold, rect.top());
    let fb = Pos2::new(rect.right(), rect.top() + fold);
    p.add(Shape::line(
        vec![rect.left_top(), tr, fb, rect.right_bottom(), rect.left_bottom(), rect.left_top()],
        s,
    ));
    p.line_segment([tr, fb], s);
}

/// Значки общих инструментов и кнопок, нарисованные линиями.
/// Значок панели: если он вынут из SAI 2 (`sai2_icons`), рисуется его настоящая картинка,
/// иначе — векторный `glyph`. Цвет `c` нужен только векторному запасному варианту.
pub fn glyph_or_bmp(p: &Painter, r: Rect, c: Color32, name: &str) {
    if crate::sai2_icons::draw(p, r, c, name) {
        return;
    }
    glyph(p, r, c, name);
}

/// Тоновая палитра значков панели цвета — та же, что у цветового круга (PR #127).
fn hue_palette() -> [Color32; 7] {
    [
        Color32::from_rgb(235, 80, 80),
        Color32::from_rgb(235, 210, 70),
        Color32::from_rgb(90, 210, 100),
        Color32::from_rgb(70, 210, 220),
        Color32::from_rgb(90, 140, 255),
        Color32::from_rgb(220, 90, 220),
        Color32::from_rgb(235, 80, 80),
    ]
}

pub fn glyph(p: &Painter, r: Rect, c: Color32, name: &str) {
    let s = Stroke::new(1.05_f32, c);
    let ctr = r.center();
    let k = r.width().min(r.height()) / 2.0;
    match name {
        // Переключатели панели цвета (верхний ряд над кругом). Раньше рисовались прямо
        // в `left_panel`; вынесены сюда, чтобы их можно было заменить файлом из
        // `assets/sai2_icons` — как остальные значки.
        "view_wheel" => {
            // Как у цветового круга: красный слева вверху, тон растёт по часовой (PR #127).
            let hue_stops = hue_palette();
            let center = r.center();
            // Ноль тона — тот же, что у кольца цветового круга: красный слева вверху.
            let start = HUE0;
            let color_at = move |t: f32| -> Color32 {
                let f = t.rem_euclid(1.0) * (hue_stops.len() - 1) as f32;
                let k = (f.floor() as usize).min(hue_stops.len() - 1);
                let f = f - k as f32;
                let c0 = hue_stops[k];
                let c1 = hue_stops[(k + 1).min(hue_stops.len() - 1)];
                Color32::from_rgb(
                    (c0.r() as f32 + (c1.r() as f32 - c0.r() as f32) * f).round() as u8,
                    (c0.g() as f32 + (c1.g() as f32 - c0.g() as f32) * f).round() as u8,
                    (c0.b() as f32 + (c1.b() as f32 - c0.b() as f32) * f).round() as u8,
                )
            };
            let stroke = egui::epaint::PathStroke::new_uv(2.0_f32, move |_, pos| {
                let t = ((pos - center).angle() - start) / TAU;
                color_at(t)
            });
            let n = 96;
            let points: Vec<Pos2> = (0..n)
                .map(|i| {
                    let a = start + TAU * i as f32 / n as f32;
                    center + Vec2::new(a.cos(), a.sin()) * (r.width() / 2.0)
                })
                .collect();
            p.add(egui::Shape::Path(egui::epaint::PathShape::closed_line(points, stroke)));
        }
        // RGB и HSV — разные значки: у RGB три цветные линии каналов, у HSV три полосы
        // (тон, насыщенность, яркость). Раньше были одинаковыми (PR #127).
        "view_rgb" => {
            let colors = [
                Color32::from_rgb(235, 80, 80),
                Color32::from_rgb(90, 205, 100),
                Color32::from_rgb(90, 150, 255),
            ];
            for (i, color) in colors.into_iter().enumerate() {
                let y = r.top() + 2.0 + i as f32 * 4.0;
                p.line_segment([Pos2::new(r.left(), y), Pos2::new(r.right(), y)], Stroke::new(1.5_f32, color));
            }
        }
        "view_hsv" => {
            let gradient = |p: &Painter, y: f32, colors: &[Color32]| {
                let mut mesh = egui::Mesh::default();
                let last = (colors.len() - 1) as f32;
                for (i, color) in colors.iter().enumerate() {
                    let x = r.left() + r.width() * i as f32 / last;
                    mesh.colored_vertex(Pos2::new(x, y - 0.75), *color);
                    mesh.colored_vertex(Pos2::new(x, y + 0.75), *color);
                    if i > 0 {
                        let v = (i * 2) as u32;
                        mesh.add_triangle(v - 2, v - 1, v);
                        mesh.add_triangle(v - 1, v + 1, v);
                    }
                }
                p.add(egui::Shape::mesh(mesh));
            };
            gradient(p, r.top() + 2.0, &hue_palette());
            gradient(p, r.top() + 6.0, &[Color32::WHITE, Color32::from_rgb(235, 80, 80)]);
            gradient(p, r.top() + 10.0, &[Color32::BLACK, Color32::from_rgb(235, 80, 80)]);
        }
        "view_mix" => {
            // Четыре линии по центру кнопки, а не от верха (PR #127).
            let step = 3.5;
            let y0 = r.center().y - step * 1.5;
            for i in 0..4 {
                let y = y0 + i as f32 * step;
                p.line_segment([Pos2::new(r.left(), y), Pos2::new(r.right(), y)], Stroke::new(1.5_f32, c));
            }
        }
        "view_swatch" => {
            // Сетка 3×3 ровно по ширине значка: ячейка и зазор считаются от `r` (PR #127).
            let gap = 1.0;
            let cell = (r.width() - 2.0 * gap) / 3.0;
            let step = cell + gap;
            for i in 0..3 {
                for j in 0..3 {
                    let q = Rect::from_min_size(
                        r.min + Vec2::new(j as f32 * step, i as f32 * step),
                        Vec2::splat(cell),
                    );
                    p.rect_filled(q, 0.0, c);
                }
            }
        }
        "view_draft" => {
            p.rect_stroke(r.shrink(1.0), 0.0, Stroke::new(1.0_f32, c));
            let pts: Vec<Pos2> = (0..=8)
                .map(|i| Pos2::new(r.left() + 3.0 + i as f32 * (r.width() - 6.0) / 8.0, r.center().y + ((i as f32) * 1.4).sin() * r.height() * 0.22))
                .collect();
            p.add(egui::Shape::line(pts, Stroke::new(1.5_f32, c)));
        }
        "select" => {
            let q = r.shrink(1.0);
            for (a, b) in [
                (q.left_top(), q.right_top()),
                (q.right_top(), q.right_bottom()),
                (q.right_bottom(), q.left_bottom()),
                (q.left_bottom(), q.left_top()),
            ] {
                let n = 4;
                for i in 0..n {
                    if i % 2 == 0 {
                        p.line_segment(
                            [
                                a + (b - a) * (i as f32 / n as f32),
                                a + (b - a) * ((i + 1) as f32 / n as f32),
                            ],
                            s,
                        );
                    }
                }
            }
        }
        "lasso" => {
            let pts: Vec<Pos2> = (0..=24)
                .map(|i| {
                    let t = i as f32 / 24.0 * TAU;
                    ctr + Vec2::new(t.cos() * k * 0.9, t.sin() * k * 0.55 - k * 0.2)
                })
                .collect();
            p.add(Shape::line(pts, s));
            p.line_segment(
                [
                    ctr + Vec2::new(-k * 0.2, k * 0.3),
                    ctr + Vec2::new(-k * 0.5, k * 0.9),
                ],
                s,
            );
        }
        "wand" => {
            p.line_segment(
                [
                    ctr + Vec2::new(-k * 0.8, k * 0.8),
                    ctr + Vec2::new(k * 0.2, -k * 0.2),
                ],
                Stroke::new(2.0_f32, c),
            );
            for a in 0..4 {
                let t = a as f32 * PI / 2.0 + PI / 4.0;
                let o = ctr + Vec2::new(k * 0.45, -k * 0.45);
                p.line_segment([o, o + Vec2::new(t.cos(), t.sin()) * k * 0.4], s);
            }
        }
        "bucket" => {
            p.add(Shape::convex_polygon(
                vec![
                    ctr + Vec2::new(-k * 0.6, -k * 0.1),
                    ctr + Vec2::new(0.0, -k * 0.7),
                    ctr + Vec2::new(k * 0.6, -k * 0.1),
                    ctr + Vec2::new(0.0, k * 0.5),
                ],
                Color32::TRANSPARENT,
                s,
            ));
            p.circle_filled(ctr + Vec2::new(k * 0.7, k * 0.5), k * 0.2, c);
        }
        "text" => {
            p.text(
                ctr,
                egui::Align2::CENTER_CENTER,
                "T",
                egui::FontId::proportional(r.height() + 2.0),
                c,
            );
        }
        "liquify" => {
            // капля
            p.circle_stroke(ctr + Vec2::new(0.0, k * 0.15), k * 0.5, s);
            p.add(Shape::convex_polygon(
                vec![
                    ctr + Vec2::new(0.0, -k * 0.9),
                    ctr + Vec2::new(-k * 0.42, k * 0.05),
                    ctr + Vec2::new(k * 0.42, k * 0.05),
                ],
                Color32::TRANSPARENT,
                s,
            ));
        }
        "willow" => {
            // листок с прожилкой
            let pts: Vec<Pos2> = (0..=16)
                .map(|i| {
                    let t = i as f32 / 16.0;
                    let y = -k * 0.85 + t * k * 1.7;
                    let w = (t * PI).sin() * k * 0.45;
                    ctr + Vec2::new(w, y)
                })
                .collect();
            let mut right = pts.clone();
            let left: Vec<Pos2> = pts.iter().rev().map(|q| ctr + Vec2::new(-(q.x - ctr.x), q.y - ctr.y)).collect();
            right.extend(left);
            p.add(Shape::closed_line(right, s));
            p.line_segment([ctr + Vec2::new(0.0, -k * 0.75), ctr + Vec2::new(0.0, k * 0.75)], s);
        }
        "move" => {
            p.line_segment([ctr - Vec2::X * k, ctr + Vec2::X * k], s);
            p.line_segment([ctr - Vec2::Y * k, ctr + Vec2::Y * k], s);
            for d in [Vec2::X, -Vec2::X, Vec2::Y, -Vec2::Y] {
                let tip = ctr + d * k;
                let side = Vec2::new(-d.y, d.x) * k * 0.3;
                p.add(Shape::convex_polygon(
                    vec![tip, tip - d * k * 0.35 + side, tip - d * k * 0.35 - side],
                    c,
                    Stroke::NONE,
                ));
            }
        }
        "zoom" => {
            p.circle_stroke(ctr + Vec2::new(-k * 0.2, -k * 0.2), k * 0.55, s);
            p.line_segment(
                [
                    ctr + Vec2::new(k * 0.2, k * 0.2),
                    ctr + Vec2::new(k * 0.85, k * 0.85),
                ],
                Stroke::new(2.0_f32, c),
            );
        }
        "rotate" | "undo" | "redo" | "ccw" | "cw" => {
            let flip = matches!(name, "redo" | "cw");
            let pts: Vec<Pos2> = (0..=18)
                .map(|i| {
                    let t = PI * 0.25 + i as f32 / 18.0 * PI * 1.5;
                    let t = if flip { PI - t } else { t };
                    ctr + Vec2::new(t.cos(), -t.sin()) * k * 0.75
                })
                .collect();
            let end = *pts.last().unwrap();
            p.add(Shape::line(pts, s));
            let d = if flip {
                Vec2::new(-1.0, 0.0)
            } else {
                Vec2::new(1.0, 0.0)
            };
            p.add(Shape::convex_polygon(
                vec![
                    end + Vec2::new(0.0, -k * 0.35),
                    end + Vec2::new(0.0, k * 0.35),
                    end + d * k * 0.4,
                ],
                c,
                Stroke::NONE,
            ));
        }
        "hand" => {
            for i in 0..4 {
                let x = ctr.x - k * 0.5 + i as f32 * k * 0.33;
                p.line_segment(
                    [
                        Pos2::new(x, ctr.y),
                        Pos2::new(x, ctr.y - k * 0.8 + (i as f32 - 1.5).abs() * k * 0.15),
                    ],
                    s,
                );
            }
            p.add(Shape::line(
                vec![
                    ctr + Vec2::new(-k * 0.55, 0.0),
                    ctr + Vec2::new(-k * 0.5, k * 0.6),
                    ctr + Vec2::new(k * 0.5, k * 0.6),
                    ctr + Vec2::new(k * 0.55, -k * 0.1),
                ],
                s,
            ));
        }
        "picker" => {
            p.line_segment(
                [
                    ctr + Vec2::new(-k * 0.8, k * 0.8),
                    ctr + Vec2::new(k * 0.3, -k * 0.3),
                ],
                Stroke::new(1.5_f32, c),
            );
            p.line_segment(
                [
                    ctr + Vec2::new(k * 0.1, -k * 0.6),
                    ctr + Vec2::new(k * 0.6, -k * 0.1),
                ],
                Stroke::new(3.0_f32, c),
            );
        }
        "minus" => {
            p.line_segment(
                [ctr - Vec2::X * k * 0.6, ctr + Vec2::X * k * 0.6],
                Stroke::new(2.0_f32, c),
            );
        }
        "plus" => {
            p.line_segment(
                [ctr - Vec2::X * k * 0.6, ctr + Vec2::X * k * 0.6],
                Stroke::new(2.0_f32, c),
            );
            p.line_segment(
                [ctr - Vec2::Y * k * 0.6, ctr + Vec2::Y * k * 0.6],
                Stroke::new(2.0_f32, c),
            );
        }
        "reset" => {
            p.rect_filled(Rect::from_center_size(ctr, Vec2::splat(k * 1.1)), 0.0, c);
        }
        "flip" => {
            p.add(Shape::convex_polygon(
                vec![
                    ctr + Vec2::new(-k, 0.0),
                    ctr + Vec2::new(-k * 0.3, -k * 0.5),
                    ctr + Vec2::new(-k * 0.3, k * 0.5),
                ],
                c,
                Stroke::NONE,
            ));
            p.add(Shape::convex_polygon(
                vec![
                    ctr + Vec2::new(k, 0.0),
                    ctr + Vec2::new(k * 0.3, -k * 0.5),
                    ctr + Vec2::new(k * 0.3, k * 0.5),
                ],
                c,
                Stroke::NONE,
            ));
            p.line_segment(
                [ctr - Vec2::X * k * 0.3, ctr + Vec2::X * k * 0.3],
                Stroke::new(2.0_f32, c),
            );
        }
        "line" => {
            p.line_segment(
                [
                    ctr + Vec2::new(-k * 0.8, k * 0.8),
                    ctr + Vec2::new(k * 0.8, -k * 0.8),
                ],
                s,
            );
        }
        "eye" => {
            let pts: Vec<Pos2> = (0..=16)
                .map(|i| {
                    let t = i as f32 / 16.0 * TAU;
                    ctr + Vec2::new(t.cos() * k * 0.9, t.sin() * k * 0.45)
                })
                .collect();
            p.add(Shape::line(pts, Stroke::new(1.0_f32, c)));
            p.circle_filled(ctr, k * 0.3, c);
        }
        "params" => {
            // три ползунка — «настройки кисти»
            for (i, off) in [-0.62_f32, 0.0, 0.62].into_iter().enumerate() {
                let y = ctr.y + off * k * 0.62;
                p.line_segment([Pos2::new(ctr.x - k * 0.92, y), Pos2::new(ctr.x + k * 0.92, y)], s);
                let knob = [-0.30_f32, 0.34, -0.02][i] * k;
                p.circle_filled(Pos2::new(ctr.x + knob, y), k * 0.16, c);
            }
        }
        "deselect" | "invert" => {
            glyph(p, r, c, "select");
            if name == "invert" {
                p.rect_filled(r.shrink(k * 0.6), 0.0, c);
            }
        }
        "new_layer" => {
            let q = r.shrink(k * 0.12);
            page_outline(p, Rect::from_min_max(q.left_top(), Pos2::new(q.right(), q.bottom())), s);
        }
        "new_linework" => {
            let q = r.shrink(k * 0.12);
            let sheet = Rect::from_min_max(q.left_top(), Pos2::new(q.left() + k * 1.25, q.bottom()));
            page_outline(p, sheet, s);
            // перо поверх листа, как на исходной иконке
            let a = q.left_bottom() + Vec2::new(k * 0.15, -k * 0.1);
            let b = q.right_top() + Vec2::new(-k * 0.05, k * 0.2);
            p.line_segment([a, b], Stroke::new(1.9_f32, c));
            let d = (b - a).normalized();
            let side = Vec2::new(-d.y, d.x) * k * 0.16;
            p.add(Shape::convex_polygon(vec![b, b - d * k * 0.4 + side, b - d * k * 0.4 - side], c, Stroke::NONE));
        }
        "new_folder" => {
            // две страницы со смещением — приближение к оригинальному значку папки
            let q = r.shrink(k * 0.12);
            let back = Rect::from_min_size(q.min, Vec2::new(k * 1.25, k * 1.45));
            let front = back.translate(Vec2::new(-k * 0.22, k * 0.28));
            page_outline(p, back, s);
            page_outline(p, front, s);
            let plus = front.right_bottom() + Vec2::new(-k * 0.28, -k * 0.28);
            p.line_segment([plus - Vec2::X * k * 0.22, plus + Vec2::X * k * 0.22], Stroke::new(1.0_f32, c));
            p.line_segment([plus - Vec2::Y * k * 0.22, plus + Vec2::Y * k * 0.22], Stroke::new(1.0_f32, c));
        }
        "ruler" => {
            let q = r.shrink(k * 0.1);
            let h = Pos2::new(q.left(), q.center().y);
            let h2 = Pos2::new(q.right(), q.center().y);
            let v = Pos2::new(q.center().x, q.top());
            let v2 = Pos2::new(q.center().x, q.bottom());
            p.line_segment([h, h2], Stroke::new(0.9_f32, c));
            p.line_segment([v, v2], Stroke::new(0.9_f32, c));
            // стрелки на горизонтальной оси
            let ah = k * 0.22;
            p.add(Shape::convex_polygon(vec![h, h + Vec2::new(ah, -ah * 0.6), h + Vec2::new(ah, ah * 0.6)], c, Stroke::NONE));
            p.add(Shape::convex_polygon(vec![h2, h2 - Vec2::new(ah, -ah * 0.6), h2 - Vec2::new(ah, ah * 0.6)], c, Stroke::NONE));
            // перспективная сетка/конус
            p.line_segment([ctr + Vec2::new(-k * 0.55, k * 0.45), ctr + Vec2::new(0.0, -k * 0.55)], s);
            p.line_segment([ctr + Vec2::new(k * 0.55, k * 0.45), ctr + Vec2::new(0.0, -k * 0.55)], s);
            p.line_segment([ctr + Vec2::new(-k * 0.7, k * 0.45), ctr + Vec2::new(k * 0.7, k * 0.45)], s);
            p.add(Shape::convex_polygon(
                vec![ctr + Vec2::new(k * 0.35, k * 0.55), ctr + Vec2::new(k * 0.8, k * 0.45), ctr + Vec2::new(k * 0.5, k * 0.8)],
                c,
                Stroke::NONE,
            ));
        }
        "mask" => {
            p.rect_filled(r.shrink(k * 0.12), 2.5, c);
            p.circle_filled(ctr, k * 0.34, Color32::WHITE);
        }
        "lower" => {
            let top = ctr + Vec2::new(0.0, -k * 0.45);
            let bot = ctr + Vec2::new(0.0, k * 0.35);
            p.line_segment([top, bot], Stroke::new(1.2_f32, c));
            p.add(Shape::convex_polygon(vec![bot + Vec2::new(0.0, k * 0.18), bot + Vec2::new(-k * 0.32, -k * 0.12), bot + Vec2::new(k * 0.32, -k * 0.12)], c, Stroke::NONE));
        }
        "up" => {
            let top = ctr + Vec2::new(0.0, -k * 0.35);
            let bot = ctr + Vec2::new(0.0, k * 0.45);
            p.line_segment([top, bot], Stroke::new(1.2_f32, c));
            p.add(Shape::convex_polygon(vec![top - Vec2::new(0.0, k * 0.18), top + Vec2::new(-k * 0.32, k * 0.12), top + Vec2::new(k * 0.32, k * 0.12)], c, Stroke::NONE));
        }
        "down" => {
            let q = r.shrink(k * 0.12);
            let sheet = Rect::from_min_max(q.left_top(), Pos2::new(q.left() + k * 1.15, q.top() + k * 1.35));
            page_outline(p, sheet, s);
            let a = Pos2::new(sheet.center().x, sheet.center().y - k * 0.05);
            let b = Pos2::new(sheet.center().x, q.bottom());
            p.line_segment([a, b], Stroke::new(1.4_f32, c));
            p.add(Shape::convex_polygon(vec![b + Vec2::new(0.0, k * 0.12), b + Vec2::new(-k * 0.28, -k * 0.16), b + Vec2::new(k * 0.28, -k * 0.16)], c, Stroke::NONE));
        }
        "merge" => {
            let q = r.shrink(k * 0.12);
            let a = Rect::from_min_size(q.min, Vec2::splat(k * 1.2));
            let b = a.translate(Vec2::new(k * 0.4, k * 0.4));
            p.rect_stroke(a, 0.0, s);
            p.rect_stroke(b, 0.0, s);
            let plus = b.right_bottom() + Vec2::new(-k * 0.22, -k * 0.22);
            p.line_segment([plus - Vec2::X * k * 0.2, plus + Vec2::X * k * 0.2], Stroke::new(1.0_f32, c));
            p.line_segment([plus - Vec2::Y * k * 0.2, plus + Vec2::Y * k * 0.2], Stroke::new(1.0_f32, c));
        }
        "clear" => {
            let q = r.shrink(k * 0.12);
            let sheet = Rect::from_min_max(q.left_top(), Pos2::new(q.left() + k * 1.25, q.top() + k * 1.35));
            page_outline(p, sheet, s);
            // ластик по диагонали
            let d = Vec2::new(1.0, 1.0).normalized();
            let side = Vec2::new(-d.y, d.x) * k * 0.18;
            let at = sheet.right_bottom() + Vec2::new(-k * 0.35, -k * 0.2);
            let a = at - d * k * 0.4;
            let b = at + d * k * 0.35;
            p.add(Shape::convex_polygon(vec![a + side, b + side, b - side, a - side], Color32::from_gray(220), s));
            p.line_segment([a, b], Stroke::new(0.9_f32, c));
        }
        "delete" => {
            let q = r.shrink(k * 0.1);
            let lid = q.top() + k * 0.36;
            p.line_segment([Pos2::new(q.left() + k * 0.12, lid), Pos2::new(q.right() - k * 0.12, lid)], s);
            p.line_segment([Pos2::new(ctr.x - k * 0.22, lid), Pos2::new(ctr.x - k * 0.22, lid - k * 0.2)], s);
            p.line_segment([Pos2::new(ctr.x + k * 0.22, lid), Pos2::new(ctr.x + k * 0.22, lid - k * 0.2)], s);
            p.line_segment([Pos2::new(ctr.x - k * 0.22, lid - k * 0.2), Pos2::new(ctr.x + k * 0.22, lid - k * 0.2)], s);
            let body = vec![
                Pos2::new(q.left() + k * 0.24, lid),
                Pos2::new(q.right() - k * 0.24, lid),
                Pos2::new(q.right() - k * 0.36, q.bottom()),
                Pos2::new(q.left() + k * 0.36, q.bottom()),
                Pos2::new(q.left() + k * 0.24, lid),
            ];
            p.add(Shape::line(body, s));
            for i in 0..3 {
                let x = ctr.x + (i as f32 - 1.0) * k * 0.26;
                p.line_segment([Pos2::new(x, lid + k * 0.22), Pos2::new(x, q.bottom() - k * 0.14)], Stroke::new(0.9_f32, c));
            }
        }
        "lock_alpha" => {
            p.rect_stroke(r.shrink(k * 0.2), 0.0, Stroke::new(1.0_f32, c));
            for i in 0..2 {
                for j in 0..2 {
                    if (i + j) % 2 == 0 {
                        let q = r.shrink(k * 0.2);
                        let h = q.width() / 2.0;
                        p.rect_filled(
                            Rect::from_min_size(
                                q.min + Vec2::new(i as f32 * h, j as f32 * h),
                                Vec2::splat(h),
                            ),
                            0.0,
                            gray(190),
                        );
                    }
                }
            }
        }
        "lock_paint" => {
            p.line_segment(
                [
                    ctr + Vec2::new(-k * 0.7, k * 0.7),
                    ctr + Vec2::new(k * 0.6, -k * 0.6),
                ],
                Stroke::new(2.0_f32, c),
            );
        }
        "lock_all" => {
            p.rect_filled(
                Rect::from_min_max(
                    ctr + Vec2::new(-k * 0.6, -k * 0.1),
                    ctr + Vec2::new(k * 0.6, k * 0.8),
                ),
                1.0,
                c,
            );
            p.circle_stroke(
                ctr + Vec2::new(0.0, -k * 0.25),
                k * 0.4,
                Stroke::new(1.5_f32, c),
            );
        }
        "p" => {
            // Descender у строчной `p` визуально уводит букву вниз: поднимаем её
            // на полпикселя, чтобы центр значка совпал с центром квадрата.
            p.text(
                ctr + Vec2::new(0.0, -0.8),
                egui::Align2::CENTER_CENTER,
                "p",
                egui::FontId::proportional(r.height() * 0.9),
                c,
            );
        }
        "pen" => {
            p.line_segment(
                [
                    ctr + Vec2::new(-k * 0.8, k * 0.8),
                    ctr + Vec2::new(k * 0.7, -k * 0.7),
                ],
                Stroke::new(2.0_f32, c),
            );
            p.line_segment(
                [
                    ctr + Vec2::new(-k * 0.8, k * 0.8),
                    ctr + Vec2::new(-k * 0.45, k * 0.75),
                ],
                Stroke::new(1.0_f32, c),
            );
        }
        "airbrush" => {
            p.circle_stroke(ctr + Vec2::new(k * 0.2, -k * 0.2), k * 0.45, s);
            for (dx, dy) in [(-0.6f32, 0.4f32), (-0.8, 0.7), (-0.4, 0.8), (-0.9, 0.2)] {
                p.circle_filled(ctr + Vec2::new(dx, dy) * k, 0.8, c);
            }
        }
        "brush" => {
            p.line_segment(
                [
                    ctr + Vec2::new(-k * 0.2, k * 0.2),
                    ctr + Vec2::new(k * 0.8, -k * 0.8),
                ],
                Stroke::new(1.5_f32, c),
            );
            p.add(Shape::convex_polygon(
                vec![
                    ctr + Vec2::new(-k * 0.9, k * 0.9),
                    ctr + Vec2::new(-k * 0.45, k * 0.05),
                    ctr + Vec2::new(0.05, k * 0.45),
                ],
                c,
                Stroke::NONE,
            ));
        }
        "water" => {
            glyph(p, r, c, "brush");
            p.circle_filled(
                ctr + Vec2::new(k * 0.6, k * 0.5),
                k * 0.25,
                Color32::from_rgb(90, 140, 220),
            );
        }
        "marker" => {
            p.line_segment(
                [
                    ctr + Vec2::new(-k * 0.6, k * 0.6),
                    ctr + Vec2::new(k * 0.6, -k * 0.6),
                ],
                Stroke::new(3.0_f32, c),
            );
        }
        "eraser" => {
            p.add(Shape::convex_polygon(
                vec![
                    ctr + Vec2::new(-k * 0.9, k * 0.3),
                    ctr + Vec2::new(-k * 0.1, -k * 0.6),
                    ctr + Vec2::new(k * 0.6, k * 0.0),
                    ctr + Vec2::new(-k * 0.2, k * 0.9),
                ],
                gray(150),
                Stroke::new(1.0_f32, c),
            ));
        }
        "binary" => {
            // перо и ступенька из точек — линия без сглаживания
            glyph(p, Rect::from_min_size(r.min + r.size() * 0.3, r.size() * 0.7), c, "pen");
            for i in 0..4 {
                let q = r.min + Vec2::new(1.0 + i as f32 * 2.0, r.height() * 0.55 - i as f32 * 2.0);
                p.rect_filled(Rect::from_min_size(q, Vec2::splat(2.0)), 0.0, c);
            }
        }
        "gradient" => {
            let q = r.shrink(2.0);
            let n = 8;
            for i in 0..n {
                let x0 = q.left() + q.width() * i as f32 / n as f32;
                let x1 = q.left() + q.width() * (i + 1) as f32 / n as f32;
                let g = (30 + 220 * i / (n - 1)) as u8;
                p.rect_filled(Rect::from_x_y_ranges(x0..=x1, q.y_range()), 0.0, Color32::from_gray(g));
            }
            p.rect_stroke(q, 0.0, Stroke::new(1.0_f32, c));
        }
        "selpen" | "selers" => {
            glyph(p, Rect::from_min_size(r.min, r.size() * 0.6), c, "select");
            glyph(
                p,
                Rect::from_min_size(r.min + r.size() * 0.35, r.size() * 0.65),
                c,
                if name == "selpen" { "pen" } else { "eraser" },
            );
        }
        "lassofill" => {
            // петля лассо и залитое пятно внутри
            p.circle_filled(ctr + Vec2::new(-k * 0.1, -k * 0.15), k * 0.4, c);
            glyph(p, r, c, "lasso");
        }
        "enclosefill" => {
            // замкнутый контур и залитая внутренность (Enclose & Fill)
            p.circle_filled(ctr, k * 0.42, c);
            p.circle_stroke(ctr, k * 0.78, s);
            // небольшой разрыв-«щель» сверху справа, который закрывает инструмент
            let a = ctr + Vec2::angled(-0.55) * k * 0.78;
            p.circle_filled(a, k * 0.12, Color32::from_gray(245));
        }
        "pixelpen" => {
            // клетки пикселей лесенкой
            let q = k * 0.32;
            for (i, j) in [(-1.0, 1.0), (0.0, 0.0), (1.0, -1.0), (0.0, 1.0), (1.0, 0.0)] {
                p.rect_filled(Rect::from_center_size(ctr + Vec2::new(i * q, j * q), Vec2::splat(q * 0.9)), 0.0, c);
            }
        }
        "binerase" | "binselpen" | "binselers" => {
            glyph(p, r, c, match name { "binerase" => "eraser", "binselpen" => "selpen", _ => "selers" });
            let q = k * 0.22;
            p.rect_filled(Rect::from_center_size(r.max - Vec2::splat(q), Vec2::splat(q * 1.4)), 0.0, c);
        }
        "gray" => {
            // круг: половина тёмная, половина светлая
            p.circle_stroke(ctr, k * 0.75, s);
            let pts: Vec<Pos2> = (0..=16).map(|i| ctr + Vec2::angled(PI / 2.0 + PI * i as f32 / 16.0) * k * 0.75).collect();
            p.add(Shape::convex_polygon(pts, c, Stroke::NONE));
        }
        "assets" => {
            // коробка с тремя ячейками
            let q = Rect::from_center_size(ctr, Vec2::new(k * 1.6, k * 1.3));
            p.rect_stroke(q, 1.0, s);
            for i in 1..3 {
                let x = q.left() + q.width() * i as f32 / 3.0;
                p.line_segment([Pos2::new(x, q.top()), Pos2::new(x, q.bottom())], s);
            }
            p.line_segment([Pos2::new(q.left(), q.center().y), Pos2::new(q.right(), q.center().y)], s);
        }
        "save" => {
            // дискета: корпус, окошко сверху, наклейка снизу
            let q = Rect::from_center_size(ctr, Vec2::splat(k * 1.5));
            p.rect_stroke(q, 1.0, s);
            p.rect_filled(Rect::from_min_max(q.left_top() + Vec2::new(q.width() * 0.25, 0.0), q.left_top() + Vec2::new(q.width() * 0.7, q.height() * 0.35)), 0.0, c);
            p.rect_stroke(Rect::from_min_max(q.left_top() + Vec2::new(q.width() * 0.2, q.height() * 0.55), q.right_bottom() - Vec2::new(q.width() * 0.2, 0.0)), 0.0, s);
        }
        "scatter" => {
            // россыпь точек разного размера
            for (x, y, rr) in [(-0.6, 0.4, 0.22), (-0.1, -0.5, 0.16), (0.45, 0.1, 0.26), (0.1, 0.6, 0.12), (0.65, -0.55, 0.14), (-0.55, -0.2, 0.1)] {
                p.circle_filled(ctr + Vec2::new(x * k, y * k), rr * k, c);
            }
        }
        "effectpen" => {
            // перо и звёздочка эффекта
            glyph(p, Rect::from_min_size(r.min + r.size() * 0.25, r.size() * 0.75), c, "pen");
            let o = ctr + Vec2::new(-k * 0.45, -k * 0.45);
            for i in 0..4 {
                let a = i as f32 * PI / 4.0;
                let d = Vec2::new(a.cos(), a.sin()) * k * 0.3;
                p.line_segment([o - d, o + d], s);
            }
        }
        // значки меню (новые пункты сверх SAI)
        "smudge" => {
            // палец: дуга и след
            let pts: Vec<Pos2> = (0..=12).map(|i| {
                let t = i as f32 / 12.0;
                ctr + Vec2::new(-k * 0.7 + t * k * 1.2, k * 0.5 - (t * PI).sin() * k * 0.9)
            }).collect();
            p.add(Shape::line(pts, s));
            p.circle_filled(ctr + Vec2::new(k * 0.55, -k * 0.2), k * 0.25, c);
        }
        "f_blur" | "blur" => {
            // размытое пятно: круги с убывающей плотностью
            for (i, a) in [(1.0, 60u8), (0.75, 110), (0.5, 200)] {
                p.circle_filled(ctr, k * i, Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (a as f32 * c.a() as f32 / 255.0) as u8));
            }
        }
        "f_sharpen" => {
            // ромб с жёсткой гранью
            let pts = vec![ctr + Vec2::new(0.0, -k), ctr + Vec2::new(k * 0.7, 0.0), ctr + Vec2::new(0.0, k), ctr + Vec2::new(-k * 0.7, 0.0)];
            p.add(Shape::closed_line(pts, s));
            p.add(Shape::convex_polygon(vec![ctr + Vec2::new(0.0, -k), ctr + Vec2::new(k * 0.7, 0.0), ctr + Vec2::new(0.0, k)], c, Stroke::NONE));
        }
        "f_correct" => {
            // линия разной толщины и пылинки
            p.line_segment([ctr + Vec2::new(-k, k * 0.5), ctr + Vec2::new(k * 0.2, -k * 0.7)], Stroke::new(2.4_f32, c));
            p.line_segment([ctr + Vec2::new(-k * 0.2, k * 0.9), ctr + Vec2::new(k, -k * 0.3)], Stroke::new(1.0_f32, c));
            p.circle_filled(ctr + Vec2::new(k * 0.7, k * 0.7), k * 0.12, c);
            p.circle_filled(ctr + Vec2::new(-k * 0.7, -k * 0.6), k * 0.12, c);
        }
        "f_effect" => {
            // искра: четырёхлучевая звезда
            let pts: Vec<Pos2> = (0..8)
                .map(|i| {
                    let t = i as f32 * PI / 4.0 - PI / 2.0;
                    let rr = if i % 2 == 0 { k } else { k * 0.28 };
                    ctr + Vec2::new(t.cos(), t.sin()) * rr
                })
                .collect();
            p.add(Shape::closed_line(pts.clone(), s));
            for i in (0..8).step_by(2) {
                p.add(Shape::convex_polygon(vec![ctr, pts[i], pts[(i + 1) % 8]], c, Stroke::NONE));
            }
        }
        "f_render" => {
            // шум: клетки разной яркости
            let cell = 2.0 * k / 3.0;
            for (i, a) in [230u8, 90, 160, 60, 200, 120, 150, 250, 80].into_iter().enumerate() {
                let o = r.center() - Vec2::splat(k) + Vec2::new((i % 3) as f32 * cell, (i / 3) as f32 * cell);
                p.rect_filled(Rect::from_min_size(o, Vec2::splat(cell - 0.4)), 0.0, Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (a as f32 * c.a() as f32 / 255.0) as u8));
            }
        }
        "f_distort" => {
            // волнистые линии
            for dy in [-0.5f32, 0.0, 0.5] {
                let pts: Vec<Pos2> = (0..=16)
                    .map(|i| {
                        let t = i as f32 / 16.0;
                        ctr + Vec2::new((t * 2.0 - 1.0) * k, dy * k * 1.3 + (t * TAU).sin() * k * 0.22)
                    })
                    .collect();
                p.add(Shape::line(pts, s));
            }
        }
        "preset_import" => {
            // лоток и стрелка вниз: взять чужой пресет
            p.add(Shape::line(
                vec![ctr + Vec2::new(-k * 0.9, k * 0.05), ctr + Vec2::new(-k * 0.9, k * 0.8), ctr + Vec2::new(k * 0.9, k * 0.8), ctr + Vec2::new(k * 0.9, k * 0.05)],
                s,
            ));
            p.line_segment([ctr + Vec2::new(0.0, -k * 0.95), ctr + Vec2::new(0.0, k * 0.28)], s);
            p.add(Shape::convex_polygon(
                vec![ctr + Vec2::new(0.0, k * 0.5), ctr + Vec2::new(-k * 0.34, k * 0.1), ctr + Vec2::new(k * 0.34, k * 0.1)],
                c,
                Stroke::NONE,
            ));
        }
        "export" => {
            // стрелка из коробки
            p.add(Shape::line(vec![ctr + Vec2::new(-k * 0.3, -k * 0.6), ctr + Vec2::new(-k * 0.9, -k * 0.6), ctr + Vec2::new(-k * 0.9, k * 0.9), ctr + Vec2::new(k * 0.6, k * 0.9), ctr + Vec2::new(k * 0.6, k * 0.3)], s));
            p.line_segment([ctr + Vec2::new(-k * 0.3, k * 0.3), ctr + Vec2::new(k * 0.9, -k * 0.9)], s);
            p.add(Shape::line(vec![ctr + Vec2::new(k * 0.2, -k * 0.9), ctr + Vec2::new(k * 0.9, -k * 0.9), ctr + Vec2::new(k * 0.9, -k * 0.2)], s));
        }
        "preset_tip" => {
            // наконечник пера: контур, прорезь и точка — вид «образцы мазков»
            let a = ctr + Vec2::new(-k * 0.55, -k * 0.9);
            let b = ctr + Vec2::new(k * 0.55, -k * 0.9);
            let tip = ctr + Vec2::new(0.0, k * 0.95);
            p.add(Shape::line(vec![a, b, tip, a], s));
            p.line_segment([ctr + Vec2::new(0.0, -k * 0.5), ctr + Vec2::new(0.0, k * 0.42)], s);
            p.circle_filled(ctr + Vec2::new(0.0, -k * 0.64), k * 0.14, c);
        }
        "preset_tiles" => {
            // четыре плитки — вид «имена и значки»
            let d = k * 0.48;
            let sz = k * 0.68;
            for (dx, dy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                let q = Rect::from_center_size(ctr + Vec2::new(dx * d, dy * d), Vec2::splat(sz));
                p.rect_stroke(q, 0.0, Stroke::new(1.0_f32, c));
            }
        }
        "sel_replace" | "sel_add" | "sel_sub" | "sel_int" => {
            // два квадрата: что остаётся выделенным — закрашено
            let a = Rect::from_min_size(ctr + Vec2::new(-k, -k), Vec2::splat(k * 1.3));
            let b = Rect::from_min_size(ctr + Vec2::new(-k * 0.3, -k * 0.3), Vec2::splat(k * 1.3));
            let fill = Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (c.a() as f32 * 0.55) as u8);
            match name {
                "sel_replace" => {
                    p.rect_filled(b, 0.0, fill);
                    p.rect_stroke(a, 0.0, Stroke::new(1.0_f32, c));
                }
                "sel_add" => {
                    p.rect_filled(a, 0.0, fill);
                    p.rect_filled(b, 0.0, fill);
                }
                "sel_sub" => {
                    p.rect_filled(a, 0.0, fill);
                    p.rect_filled(a.intersect(b), 0.0, gray(255));
                }
                _ => {
                    p.rect_filled(a.intersect(b), 0.0, fill);
                }
            }
            p.rect_stroke(a, 0.0, Stroke::new(1.0_f32, c));
            p.rect_stroke(b, 0.0, Stroke::new(1.0_f32, c));
        }
        "flip_h" | "flip_v" => {
            // половинки-треугольники по обе стороны оси
            let (ax, ay) = if name == "flip_h" { (Vec2::X, Vec2::Y) } else { (Vec2::Y, Vec2::X) };
            p.line_segment([ctr - ay * k, ctr + ay * k], Stroke::new(1.0_f32, c));
            p.add(Shape::convex_polygon(vec![ctr - ax * k * 0.2 - ay * k * 0.7, ctr - ax * k * 0.2 + ay * k * 0.7, ctr - ax * k], c, Stroke::NONE));
            p.add(Shape::closed_line(vec![ctr + ax * k * 0.2 - ay * k * 0.7, ctr + ax * k * 0.2 + ay * k * 0.7, ctr + ax * k], s));
        }
        "view_tab" => {
            // две вкладки одного холста
            p.rect_stroke(Rect::from_min_max(ctr + Vec2::new(-k * 0.9, -k * 0.5), ctr + Vec2::new(k * 0.4, k * 0.9)), 0.0, s);
            p.add(Shape::line(vec![ctr + Vec2::new(-k * 0.5, -k * 0.5), ctr + Vec2::new(-k * 0.5, -k * 0.9), ctr + Vec2::new(k * 0.9, -k * 0.9), ctr + Vec2::new(k * 0.9, k * 0.5), ctr + Vec2::new(k * 0.4, k * 0.5)], s));
        }
        "view_float" => {
            // окно с заголовком
            let q = Rect::from_center_size(ctr, Vec2::new(k * 1.8, k * 1.5));
            p.rect_stroke(q, 0.0, s);
            p.rect_filled(Rect::from_min_size(q.min, Vec2::new(q.width(), k * 0.45)), 0.0, c);
        }
        _ => {}
    }
}

/// Значок ступени жёсткости: профиль края от «колокола» до «ступеньки».
pub fn hardness_icon(p: &Painter, r: Rect, step: usize, c: Color32) {
    let n = 20;
    let mut pts = vec![r.left_bottom()];
    for i in 0..=n {
        let x = i as f32 / n as f32 * 2.0 - 1.0;
        let h = match step {
            0 => (1.0 - x * x).max(0.0).powf(1.5),
            1 => (1.0 - x.abs().powf(2.5)).max(0.0),
            2 => (1.0 - x.abs().powf(5.0)).max(0.0),
            3 => (1.0 - x.abs().powf(12.0)).max(0.0),
            _ => 1.0,
        };
        let w = if step == 4 { 0.85 } else { 1.0 };
        pts.push(Pos2::new(
            r.center().x + x * r.width() / 2.0 * w,
            r.bottom() - h * r.height(),
        ));
    }
    pts.push(r.right_bottom());
    // Совпадающие соседние точки (края кривой ложатся на углы) ломают заливку egui: при
    // некоторых ширинах значок рисовался пустым контуром.
    pts.dedup_by(|b, a| a.distance(*b) < 0.05);
    if pts.len() > 2 && pts[0].distance(pts[pts.len() - 1]) < 0.05 {
        pts.pop();
    }
    p.add(Shape::convex_polygon(pts, c, Stroke::NONE));
}

pub fn hsv_to_rgb(h: f32, s: f32, v: f32) -> Color32 {
    let h6 = (h.rem_euclid(1.0)) * 6.0;
    let i = h6.floor();
    let f = h6 - i;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    let (r, g, b) = match i as i32 {
        0 => (v, t, p),
        1 => (q, v, p),
        2 => (p, v, t),
        3 => (p, q, v),
        4 => (t, p, v),
        _ => (v, p, q),
    };
    Color32::from_rgb(
        (r * 255.0).round() as u8,
        (g * 255.0).round() as u8,
        (b * 255.0).round() as u8,
    )
}

pub fn rgb_to_hsv(c: Color32) -> [f32; 3] {
    let (r, g, b) = (
        c.r() as f32 / 255.0,
        c.g() as f32 / 255.0,
        c.b() as f32 / 255.0,
    );
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d == 0.0 {
        0.0
    } else if max == r {
        ((g - b) / d).rem_euclid(6.0) / 6.0
    } else if max == g {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    [h, if max == 0.0 { 0.0 } else { d / max }, max]
}

/// Угол кольца для тона 0 (красный — слева вверху, как у образца); тон растёт по часовой.
const HUE0: f32 = -0.75 * PI;

/// Цветовой круг: кольцо тона и квадрат насыщенности (вправо) и яркости (вверх).
pub fn color_wheel(ui: &mut Ui, hsv: &mut [f32; 3], size: f32) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(size), Sense::click_and_drag());
    let ctr = rect.center();
    let outer = size / 2.0 - 2.0;
    let inner = outer - 14.0;
    let half = inner * 0.70;
    let square = Rect::from_center_size(ctr, Vec2::splat(half * 2.0));
    let mut changed = false;
    let drag_id = response.id.with("part");
    // часть (кольцо или квадрат) — в кадре нажатия: перетаскивание начинается позже, и до него
    // бралась часть прошлого нажатия (нажатие на кольцо сдвигало точку в квадрате к краю)
    let pressed = ui.input(|i| i.pointer.any_pressed()) && response.is_pointer_button_down_on();
    if pressed || response.drag_started() || response.clicked() {
        if let Some(pos) = response.interact_pointer_pos() {
            let ring = (pos - ctr).length() > inner - 2.0;
            ui.data_mut(|d| d.insert_temp(drag_id, ring));
        }
    }
    if let Some(pos) = response.interact_pointer_pos() {
        if response.is_pointer_button_down_on() || response.clicked() {
            let ring = ui.data(|d| d.get_temp::<bool>(drag_id)).unwrap_or_else(|| (pos - ctr).length() > inner - 2.0);
            if ring {
                let a = (pos - ctr).angle();
                hsv[0] = ((a - HUE0) / TAU).rem_euclid(1.0);
            } else {
                hsv[1] = ((pos.x - square.left()) / square.width()).clamp(0.0, 1.0);
                hsv[2] = ((square.bottom() - pos.y) / square.height()).clamp(0.0, 1.0);
            }
            changed = true;
        }
    }
    let p = ui.painter();
    // кольцо
    let n = 120;
    let mut mesh = egui::Mesh::default();
    for i in 0..=n {
        let t = i as f32 / n as f32;
        let a = HUE0 + t * TAU;
        let dir = Vec2::new(a.cos(), a.sin());
        let c = hsv_to_rgb(t, 1.0, 1.0);
        mesh.colored_vertex(ctr + dir * outer, c);
        mesh.colored_vertex(ctr + dir * inner, c);
        if i > 0 {
            let b = (i * 2) as u32;
            mesh.add_triangle(b - 2, b - 1, b);
            mesh.add_triangle(b - 1, b + 1, b);
        }
    }
    p.add(Shape::mesh(mesh));
    p.circle_stroke(ctr, outer, Stroke::new(1.0_f32, Color32::from_gray(150)));
    p.circle_stroke(ctr, inner, Stroke::new(1.0_f32, Color32::from_gray(150)));
    // квадрат: насыщенность вправо, яркость вверх — сеткой, чтобы цвета внутри были точными
    let mut sq = egui::Mesh::default();
    let n = 16u32;
    for j in 0..=n {
        for i in 0..=n {
            let (s, v) = (i as f32 / n as f32, 1.0 - j as f32 / n as f32);
            let pos = square.min + Vec2::new(s * square.width(), (1.0 - v) * square.height());
            sq.colored_vertex(pos, hsv_to_rgb(hsv[0], s, v));
            if i > 0 && j > 0 {
                let k = j * (n + 1) + i;
                sq.add_triangle(k - n - 2, k - n - 1, k);
                sq.add_triangle(k - n - 2, k, k - 1);
            }
        }
    }
    p.add(Shape::mesh(sq));
    p.rect_stroke(square, 0.0, Stroke::new(1.0_f32, Color32::from_gray(120)));
    // метки
    let a = HUE0 + hsv[0] * TAU;
    let m = ctr + Vec2::new(a.cos(), a.sin()) * (outer + inner) / 2.0;
    p.circle_stroke(m, 5.0, Stroke::new(2.0_f32, Color32::from_gray(60)));
    p.circle_stroke(m, 5.0, Stroke::new(1.0_f32, Color32::WHITE));
    let sv = Pos2::new(
        square.left() + hsv[1] * square.width(),
        square.bottom() - hsv[2] * square.height(),
    );
    p.circle_stroke(sv, 4.0, Stroke::new(2.0_f32, Color32::from_gray(40)));
    p.circle_stroke(sv, 4.0, Stroke::new(1.0_f32, Color32::WHITE));
    changed
}

/// Ползунок одного канала цвета, как у образца: подпись, полоса с переходом цвета, метка,
/// число справа. `color(t)` — цвет полосы в доле `t` (0..1). Значение — 0..=`max`.
/// Насыщенность и яркость (или светлота) ползунков HSV в режиме SAI 2017 из обычных HSV (s, v),
/// всё 0..=1. `mode`: 0 — V-HSV (по умолчанию в SAI), 1 — HSL, 2 — HSV. В V-HSV хрома
/// C = max − min связана с насыщенностью как C = s′ + (v − 1)/2 · s′².
pub fn sliders_from_hsv(mode: u8, s: f32, v: f32) -> (f32, f32) {
    let c = s * v;
    match mode {
        1 => {
            let l = v - c / 2.0;
            let d = 1.0 - (2.0 * l - 1.0).abs();
            (if d > 1e-6 { (c / d).min(1.0) } else { 0.0 }, l)
        }
        2 => (s, v),
        _ => {
            let k = 1.0 - v;
            (if k < 1e-6 { c } else { ((1.0 - (1.0 - 2.0 * k * c).max(0.0).sqrt()) / k).clamp(0.0, 1.0) }, v)
        }
    }
}

/// Обратно: обычные HSV (s, v) из значений ползунков режима `mode`.
pub fn hsv_from_sliders(mode: u8, a: f32, b: f32) -> (f32, f32) {
    match mode {
        1 => {
            let c = (1.0 - (2.0 * b - 1.0).abs()) * a;
            let v = b + c / 2.0;
            (if v > 1e-6 { (c / v).clamp(0.0, 1.0) } else { 0.0 }, v.clamp(0.0, 1.0))
        }
        2 => (a, b),
        _ => {
            let c = a + (b - 1.0) / 2.0 * a * a;
            (if b > 1e-6 { (c / b).clamp(0.0, 1.0) } else { 0.0 }, b)
        }
    }
}

pub fn channel_slider(ui: &mut Ui, label: &str, value: &mut f32, max: f32, color: impl Fn(f32) -> Color32) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        let (lr, _) = ui.allocate_exact_size(Vec2::new(12.0, 14.0), Sense::hover());
        ui.painter().text(lr.left_center(), egui::Align2::LEFT_CENTER, label, egui::FontId::proportional(11.0), ink());
        let w = (ui.available_width() - 34.0).max(40.0);
        let (rect, response) = ui.allocate_exact_size(Vec2::new(w, 12.0), Sense::click_and_drag());
        if let Some(pos) = response.interact_pointer_pos() {
            if response.is_pointer_button_down_on() || response.clicked() {
                let new = ((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0) * max;
                if (new - *value).abs() > f32::EPSILON {
                    *value = new.round();
                    changed = true;
                }
            }
        }
        if response.hovered() {
            let scroll = ui.input(|i| i.raw_scroll_delta.y);
            if scroll != 0.0 {
                *value = (*value + scroll.signum()).clamp(0.0, max);
                changed = true;
            }
        }
        let p = ui.painter();
        let mut mesh = egui::Mesh::default();
        let n = 24u32;
        for i in 0..=n {
            let t = i as f32 / n as f32;
            let x = rect.left() + t * rect.width();
            mesh.colored_vertex(Pos2::new(x, rect.top()), color(t));
            mesh.colored_vertex(Pos2::new(x, rect.bottom()), color(t));
            if i > 0 {
                let b = i * 2;
                mesh.add_triangle(b - 2, b - 1, b);
                mesh.add_triangle(b - 1, b + 1, b);
            }
        }
        p.add(Shape::mesh(mesh));
        p.rect_stroke(rect, 0.0, Stroke::new(1.0_f32, border()));
        let x = rect.left() + (*value / max).clamp(0.0, 1.0) * rect.width();
        p.line_segment([Pos2::new(x, rect.top() - 2.0), Pos2::new(x, rect.bottom() + 2.0)], Stroke::new(3.0_f32, Color32::WHITE));
        p.line_segment([Pos2::new(x, rect.top() - 2.0), Pos2::new(x, rect.bottom() + 2.0)], Stroke::new(1.0_f32, ink()));
        let (nr, _) = ui.allocate_exact_size(Vec2::new(26.0, 14.0), Sense::hover());
        ui.painter().text(nr.right_center(), egui::Align2::RIGHT_CENTER, format!("{}", value.round() as i32), egui::FontId::proportional(11.0), ink());
    });
    changed
}

/// Шахматка «прозрачного» фона.
pub fn checker(p: &Painter, r: Rect, cell: f32) {
    p.rect_filled(r, 0.0, Color32::WHITE);
    let (nx, ny) = (
        (r.width() / cell).ceil() as i32,
        (r.height() / cell).ceil() as i32,
    );
    for j in 0..ny {
        for i in 0..nx {
            if (i + j) % 2 == 1 {
                let c = Rect::from_min_size(
                    r.min + Vec2::new(i as f32 * cell, j as f32 * cell),
                    Vec2::splat(cell),
                )
                .intersect(r);
                p.rect_filled(c, 0.0, Color32::from_gray(200));
            }
        }
    }
}

/// Строка смесителя цвета, как у образца: края — два цвета (щелчок ставит туда текущий),
/// между ними градиент по RGB; щелчок или протяжка по нему берёт смешанный цвет и ставит метку.
/// Возвращает взятый цвет.
pub fn mixer_row(ui: &mut Ui, ends: &mut [Color32; 2], pos: &mut Option<f32>, current: Color32) -> Option<Color32> {
    let w = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(w, 15.0), Sense::click_and_drag());
    let edge = 14.0;
    let left = Rect::from_min_max(rect.min, Pos2::new(rect.left() + edge, rect.bottom()));
    let right = Rect::from_min_max(Pos2::new(rect.right() - edge, rect.top()), rect.max);
    let mid = Rect::from_min_max(Pos2::new(left.right(), rect.top()), Pos2::new(right.left(), rect.bottom()));
    let lerp = |ends: [Color32; 2], t: f32| {
        let m = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round() as u8;
        let [a, b] = ends;
        Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
    };
    let mut picked = None;
    if let Some(p) = response.interact_pointer_pos() {
        if response.clicked() && left.contains(p) {
            ends[0] = current;
        } else if response.clicked() && right.contains(p) {
            ends[1] = current;
        } else if (response.clicked() || response.dragged()) && p.x > mid.left() - 2.0 && p.x < mid.right() + 2.0 {
            let t = ((p.x - mid.left()) / mid.width()).clamp(0.0, 1.0);
            *pos = Some(t);
            picked = Some(lerp(*ends, t));
        }
    }
    let p = ui.painter();
    p.rect_filled(left, 0.0, ends[0]);
    p.rect_filled(right, 0.0, ends[1]);
    let mut mesh = egui::Mesh::default();
    let n = 16u32;
    for i in 0..=n {
        let t = i as f32 / n as f32;
        let x = mid.left() + t * mid.width();
        mesh.colored_vertex(Pos2::new(x, mid.top()), lerp(*ends, t));
        mesh.colored_vertex(Pos2::new(x, mid.bottom()), lerp(*ends, t));
        if i > 0 {
            let b = i * 2;
            mesh.add_triangle(b - 2, b - 1, b);
            mesh.add_triangle(b - 1, b + 1, b);
        }
    }
    p.add(Shape::mesh(mesh));
    p.line_segment([mid.left_top(), mid.left_bottom()], Stroke::new(1.0_f32, border()));
    p.line_segment([mid.right_top(), mid.right_bottom()], Stroke::new(1.0_f32, border()));
    p.rect_stroke(rect, 2.0, Stroke::new(1.0_f32, border()));
    if let Some(t) = *pos {
        let c = Pos2::new(mid.left() + t * mid.width(), mid.center().y);
        p.circle_stroke(c, 4.0, Stroke::new(2.0_f32, Color32::WHITE));
        p.circle_stroke(c, 5.5, Stroke::new(1.0_f32, Color32::from_gray(60)));
    }
    picked
}

/// Что сделали с образцами.
pub enum SwatchAction {
    Pick(Color32),
    Register(usize),
    Delete(usize),
}

/// Образцы цвета: ячейки по 14 точек; щелчок — выбрать ячейку (и взять её цвет), правый
/// щелчок — меню «Зарегистрировать цвет» / «Удалить цвет». Видны две строки, остальное —
/// прокруткой.
/// `cell` — размер ячейки: 10, 12 или 14 px («Swatches Size» Small, Middle, Large в SAI 2017).
/// Недавние цвета мазков одной строкой; щелчок — взять цвет.
pub fn recent_row(ui: &mut Ui, colors: &[Color32], cell: f32) -> Option<Color32> {
    let cols = ((ui.available_width() - 2.0) / cell).floor().max(1.0) as usize;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(cols as f32 * cell, cell), Sense::hover());
    let mut out = None;
    for (i, c) in colors.iter().take(cols).enumerate() {
        let r = Rect::from_min_size(rect.min + Vec2::new(i as f32 * cell, 0.0), Vec2::splat(cell));
        let resp = ui.interact(r, ui.id().with(("recent", i)), Sense::click());
        ui.painter().rect_filled(r.shrink(1.0), 0.0, *c);
        if resp.hovered() {
            ui.painter().rect_stroke(r.shrink(0.5), 0.0, Stroke::new(1.0_f32, ink()));
        }
        if resp.clicked() {
            out = Some(*c);
        }
    }
    out
}

pub fn swatches(ui: &mut Ui, cells: &[Option<Color32>], selected: &mut usize, labels: [&str; 2], cell: f32) -> Option<SwatchAction> {
    let cols = ((ui.available_width() - 2.0) / cell).floor().max(1.0) as usize;
    let rows = cells.len().div_ceil(cols);
    let mut action = None;
    egui::Frame::none().stroke(Stroke::new(1.0_f32, border())).inner_margin(1.0).show(ui, |ui| {
        egui::ScrollArea::vertical().id_salt("swatches").max_height(cell * 2.0).min_scrolled_height(cell * 2.0).show(ui, |ui| {
            let (rect, _) = ui.allocate_exact_size(Vec2::new(cols as f32 * cell, rows as f32 * cell), Sense::hover());
            for (i, c) in cells.iter().enumerate() {
                let r = Rect::from_min_size(
                    rect.min + Vec2::new((i % cols) as f32 * cell, (i / cols) as f32 * cell),
                    Vec2::splat(cell),
                );
                let resp = ui.interact(r, ui.id().with(("swatch", i)), Sense::click());
                let p = ui.painter();
                match c {
                    Some(c) => {
                        p.rect_filled(r.shrink(1.0), 0.0, *c);
                    }
                    None => checker(p, r, cell / 2.0),
                }
                if i == *selected {
                    p.rect_stroke(r.shrink(0.5), 0.0, Stroke::new(1.0_f32, ink()));
                }
                if resp.clicked() {
                    *selected = i;
                    if let Some(c) = c {
                        action = Some(SwatchAction::Pick(*c));
                    }
                }
                resp.context_menu(|ui| {
                    *selected = i;
                    if ui.button(labels[0]).clicked() {
                        action = Some(SwatchAction::Register(i));
                        ui.close_menu();
                    }
                    if c.is_some() && ui.button(labels[1]).clicked() {
                        action = Some(SwatchAction::Delete(i));
                        ui.close_menu();
                    }
                });
            }
        });
    });
    action
}

/// Редактор кривой нажима: квадрат `size`, по горизонтали — нажим пера, по вертикали — отклик;
/// две точки тянутся мышью. `true` — кривая изменилась.
pub fn curve_editor(ui: &mut Ui, curve: &mut paint_core::curve::PressureCurve, size: f32) -> bool {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(size), Sense::hover());
    let p = ui.painter_at(rect.expand(6.0));
    p.rect_filled(rect, 0.0, gray(255));
    for i in 1..4 {
        let t = i as f32 / 4.0;
        let x = rect.left() + rect.width() * t;
        let y = rect.bottom() - rect.height() * t;
        p.line_segment([Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())], Stroke::new(1.0_f32, gray(232)));
        p.line_segment([Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)], Stroke::new(1.0_f32, gray(232)));
    }
    let to_screen = |q: [f32; 2]| Pos2::new(rect.left() + q[0] * rect.width(), rect.bottom() - q[1] * rect.height());
    p.extend(egui::Shape::dashed_line(&[rect.left_bottom(), rect.right_top()], Stroke::new(1.0_f32, gray(190)), 4.0, 4.0));
    let pts: Vec<Pos2> = (0..=64).map(|i| {
        let x = i as f32 / 64.0;
        to_screen([x, curve.apply(x)])
    }).collect();
    p.add(egui::Shape::line(pts, Stroke::new(1.5_f32, select_edge())));
    p.rect_stroke(rect, 0.0, Stroke::new(1.0_f32, border()));
    let mut changed = false;
    for k in 0..2 {
        let at = to_screen(curve.points[k]);
        let hit = Rect::from_center_size(at, Vec2::splat(12.0));
        let resp = ui.interact(hit, ui.id().with(("curve_pt", k)), Sense::drag());
        if let Some(pos) = resp.interact_pointer_pos().filter(|_| resp.dragged()) {
            let x = ((pos.x - rect.left()) / rect.width()).clamp(0.02, 0.98);
            let y = ((rect.bottom() - pos.y) / rect.height()).clamp(0.0, 1.0);
            curve.points[k] = [x, y];
            changed = true;
        }
        let fill = if resp.hovered() || resp.dragged() { select_bg() } else { gray(255) };
        p.circle_filled(at, 4.5, fill);
        p.circle_stroke(at, 4.5, Stroke::new(1.0_f32, ink()));
    }
    changed
}

/// Кривая из 4 точек для динамики кисти: крайние двигаются только вверх-вниз, средние — и вбок
/// (между соседями). Кривая может и убывать.
pub fn points_editor(ui: &mut Ui, pts: &mut [[f32; 2]; 4], width: f32, height: f32) -> bool {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let p = ui.painter_at(rect.expand(6.0));
    p.rect_filled(rect, 0.0, gray(255));
    for i in 1..4 {
        let t = i as f32 / 4.0;
        let x = rect.left() + rect.width() * t;
        let y = rect.bottom() - rect.height() * t;
        p.line_segment([Pos2::new(x, rect.top()), Pos2::new(x, rect.bottom())], Stroke::new(1.0_f32, gray(232)));
        p.line_segment([Pos2::new(rect.left(), y), Pos2::new(rect.right(), y)], Stroke::new(1.0_f32, gray(232)));
    }
    let to_screen = |q: [f32; 2]| Pos2::new(rect.left() + q[0] * rect.width(), rect.bottom() - q[1] * rect.height());
    p.add(egui::Shape::line(pts.iter().map(|&q| to_screen(q)).collect(), Stroke::new(1.5_f32, select_edge())));
    p.rect_stroke(rect, 0.0, Stroke::new(1.0_f32, border()));
    let mut changed = false;
    for k in 0..4 {
        let at = to_screen(pts[k]);
        let hit = Rect::from_center_size(at, Vec2::splat(12.0));
        let resp = ui.interact(hit, ui.id().with(("dyn_pt", k)), Sense::drag());
        if let Some(pos) = resp.interact_pointer_pos().filter(|_| resp.dragged()) {
            let y = ((rect.bottom() - pos.y) / rect.height()).clamp(0.0, 1.0);
            let x = match k {
                0 => 0.0,
                3 => 1.0,
                _ => ((pos.x - rect.left()) / rect.width()).clamp(pts[k - 1][0] + 0.02, pts[k + 1][0] - 0.02),
            };
            pts[k] = [x, y];
            changed = true;
        }
        let fill = if resp.hovered() || resp.dragged() { select_bg() } else { gray(255) };
        p.circle_filled(at, 4.0, fill);
        p.circle_stroke(at, 4.0, Stroke::new(1.0_f32, ink()));
    }
    changed
}

// ─── Всплывающие окна ────────────────────────────────────────────────────────
// Оформление окон в духе SAI 2: тёмный обвод 8 px, полоса заголовка того же цвета
// с белым полужирным текстом, светлое тело цветом панели и малая мягкая тень.

/// Толщина тёмной внешней рамки всплывающего окна, физические пиксели (как в SAI 2).
pub const DIALOG_FRAME_PX: f32 = 8.0;
/// Высота полосы заголовка без рамки, физические пиксели.
pub const DIALOG_TITLE_H_PX: f32 = 40.0;
/// Кегль заголовка, физические пиксели: иероглифы дают высоту штриха ~22 px, как в SAI 2.
pub const DIALOG_TITLE_FONT_PX: f32 = 24.5;

/// Толщина рамки в логических точках egui для данного масштаба экрана.
pub fn dialog_frame(ppp: f32) -> f32 {
    DIALOG_FRAME_PX / ppp.max(0.1)
}

/// Высота полосы заголовка в логических точках egui для данного масштаба экрана.
pub fn dialog_title_h(ppp: f32) -> f32 {
    DIALOG_TITLE_H_PX / ppp.max(0.1)
}

/// Цвет рамки окна из системы: Windows — цвет рамки/акцента DWM (`DwmGetColorizationColor`),
/// macOS — системный акцентный цвет окна (`NSColor.controlAccentColor`).
#[cfg(windows)]
fn os_window_frame_color() -> Option<Color32> {
    use windows_sys::Win32::Graphics::Dwm::DwmGetColorizationColor;
    let mut color: u32 = 0;
    let mut opaque: windows_sys::core::BOOL = 0;
    let hr = unsafe { DwmGetColorizationColor(&mut color, &mut opaque) };
    if hr >= 0 {
        return Some(Color32::from_rgb(
            ((color >> 16) & 0xFF) as u8,
            ((color >> 8) & 0xFF) as u8,
            (color & 0xFF) as u8,
        ));
    }
    None
}

#[cfg(target_os = "macos")]
fn os_window_frame_color() -> Option<Color32> {
    use objc2_app_kit::{NSColor, NSColorSpace};
    let c = NSColor::controlAccentColor();
    let c = c.colorUsingColorSpace(&NSColorSpace::sRGBColorSpace())?;
    let ch = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    Some(Color32::from_rgb(ch(c.redComponent()), ch(c.greenComponent()), ch(c.blueComponent())))
}

#[cfg(not(any(windows, target_os = "macos")))]
fn os_window_frame_color() -> Option<Color32> {
    None
}

/// Цвет внешней рамки и полосы заголовка всплывающих окон: системный цвет рамки окна
/// (на Windows берётся из DWM, на macOS — системный акцент). Кэшируется на сессию.
pub fn dialog_frame_color() -> Color32 {
    static CACHE: std::sync::OnceLock<Color32> = std::sync::OnceLock::new();
    *CACHE.get_or_init(|| os_window_frame_color().unwrap_or(Color32::from_rgb(48, 48, 48)))
}

/// Функция распределения стандартной нормальной величины Φ(z) = 0.5·(1 + erf(z/√2)).
/// Приближение Абрамовица — Стигана 7.1.26 (погрешность < 1.5·10⁻⁷).
fn gauss_cdf(z: f32) -> f32 {
    let x = z * std::f32::consts::FRAC_1_SQRT_2;
    let sign = if x < 0.0 { -1.0 } else { 1.0 };
    let x = x.abs();
    let t = 1.0 / (1.0 + 0.3275911 * x);
    let y = 1.0 - (((((1.061405429 * t - 1.453152027) * t + 1.421413741) * t - 0.284496736) * t + 0.254829592) * t) * (-x * x).exp();
    0.5 * (1.0 + sign * y)
}

/// Плавная мягкая тень под всплывающим окном: гауссово размытие прямоугольника окна.
/// Профиль по каждой оси — Φ((x−L)/σ) − Φ((x−R)/σ), по двум осям перемножается (для
/// прямоугольника гауссово размытие разделимое), поэтому нет ступеньки линейного «пера»
/// epaint. Размер (σ·2.5 ≈ 15.9 физ. px, полоса 10–90 % ≈ 16 физ. px) и плотность
/// (базовая × 0.75) подобраны под прежнюю тень; по краям профиль затухает до нуля.
pub fn dialog_shadow_shape(rect: Rect, opacity: f32, ppp: f32) -> egui::Shape {
    let k = 1.0 / ppp.max(0.1);
    // те же физические размеры, что у прежней тени: сдвиг вниз 7.2 px, размытие 21.6 px
    let offset_y = 7.2 * k;
    let sigma = 21.6 * k / 3.4;
    let extent = sigma * 2.5;
    let base = if is_dark() { 120.0_f32 } else { 90.0_f32 } * 0.75;
    let alpha = (base * opacity).clamp(0.0, 255.0);
    let srect = rect.translate(Vec2::new(0.0, offset_y));
    // узлы сетки: слева и справа — плавный переход по 24 шага, между ними — плато
    const STEPS: usize = 24;
    let axis = |lo: f32, hi: f32| -> Vec<f32> {
        let mut v = Vec::with_capacity(2 * STEPS + 2);
        if hi - lo > 4.0 * extent {
            for i in 0..=STEPS {
                let t = i as f32 / STEPS as f32;
                v.push(lo - extent + 2.0 * extent * t);
            }
            for i in 0..=STEPS {
                let t = i as f32 / STEPS as f32;
                v.push(hi - extent + 2.0 * extent * t);
            }
        } else {
            // окно уже двух полос размытия — одна общая сетка без плато
            let span = hi - lo + 2.0 * extent;
            for i in 0..=(2 * STEPS) {
                v.push(lo - extent + span * i as f32 / (2 * STEPS) as f32);
            }
        }
        v
    };
    let xs = axis(srect.left(), srect.right());
    let ys = axis(srect.top(), srect.bottom());
    let edge = |v: f32, lo: f32, hi: f32| -> f32 { (gauss_cdf((v - lo) / sigma) - gauss_cdf((v - hi) / sigma)).clamp(0.0, 1.0) };
    let fx: Vec<f32> = xs.iter().map(|&x| edge(x, srect.left(), srect.right())).collect();
    let fy: Vec<f32> = ys.iter().map(|&y| edge(y, srect.top(), srect.bottom())).collect();
    let nx = xs.len();
    let ny = ys.len();
    let mut mesh = egui::Mesh::default();
    for (j, &y) in ys.iter().enumerate() {
        for (i, &x) in xs.iter().enumerate() {
            let a = (alpha * fx[i] * fy[j]).round().clamp(0.0, 255.0) as u8;
            mesh.colored_vertex(Pos2::new(x, y), Color32::from_black_alpha(a));
        }
    }
    for j in 0..ny - 1 {
        for i in 0..nx - 1 {
            let a = (j * nx + i) as u32;
            let b = a + 1;
            let c = a + nx as u32;
            let d = c + 1;
            mesh.add_triangle(a, b, c);
            mesh.add_triangle(b, d, c);
        }
    }
    egui::Shape::mesh(mesh)
}

/// Полужирный текст без отдельного жирного начертания: галерея рисуется дважды со
/// сдвигом в полпикселя — штрихи плотнее, как у заголовков и крупных кнопок SAI 2.
pub fn paint_bold(painter: &Painter, pos: Pos2, text: &str, size: f32, color: Color32) {
    let font = egui::FontId::proportional(size);
    let galley = painter.layout_no_wrap(text.to_string(), font, color);
    let dx = 0.55 / painter.ctx().pixels_per_point().max(0.1);
    painter.galley(pos, galley.clone(), color);
    painter.galley(pos + Vec2::new(dx, 0.0), galley, color);
}

/// Всплывающее окно в оформлении окна SAI 2. Заменяет `egui::Window::new`:
/// те же методы-построители, но своя тёмная рамка, полоса заголовка, цветной
/// заголовок, крестик закрытия и малая тень.
pub struct Dialog<'open> {
    window: egui::Window<'open>,
    title: egui::WidgetText,
    id: Option<egui::Id>,
    open: Option<&'open mut bool>,
    pad: egui::Margin,
    opacity: f32,
    /// Единая форма фильтров/коррекции: поля тела 20×15 физ. px и постоянная ширина 419 px.
    form: bool,
    /// Убрать внешнюю рамку слева, справа и снизу (остаётся только тёмная полоса заголовка).
    /// Включено по умолчанию для всех всплывающих окон — единый внешний вид, как у «Параметров кисти».
    top_frame: bool,
    /// Можно ли тянуть окно (только за полосу заголовка, не за тело).
    movable: bool,
    /// Заголовок по центру полосы заголовка (по умолчанию — у левого края).
    title_center: bool,
    /// Множитель кегля заголовка (по умолчанию 1.0 — как у всех окон).
    title_scale: f32,
    /// Порядок слоя окна (нужен для точного LayerId при отрисовке тени под окном).
    order: egui::Order,
    /// Тонкая обводка вокруг всего окна (толщина в физических пикселях) вместо
    /// толстой рамки SAI 2: светлое тело, тёмная полоса заголовка и линия 2 px.
    outline_px: Option<f32>,
}

/// Создать всплывающее окно с заголовком (замена `egui::Window::new`).
pub fn dialog<'open>(title: impl Into<egui::WidgetText>) -> Dialog<'open> {
    let title: egui::WidgetText = title.into();
    Dialog {
        window: egui::Window::new(title.clone()),
        title,
        id: None,
        open: None,
        pad: egui::Margin::symmetric(12.0, 10.0),
        opacity: 1.0,
        form: false,
        top_frame: true,
        movable: true,
        title_center: false,
        title_scale: 1.0,
        order: egui::Order::Middle,
        outline_px: Some(5.0),
    }
}

impl<'open> Dialog<'open> {
    pub fn id(mut self, id: egui::Id) -> Self {
        self.id = Some(id);
        self.window = self.window.id(id);
        self
    }

    pub fn open(mut self, open: &'open mut bool) -> Self {
        self.open = Some(open);
        self
    }

    pub fn movable(mut self, movable: bool) -> Self {
        self.movable = movable;
        self
    }

    /// Заголовок по центру полосы заголовка.
    pub fn title_center(mut self) -> Self {
        self.title_center = true;
        self
    }

    /// Кегль заголовка относительно общего (1.0 — как у остальных окон).
    pub fn title_scale(mut self, scale: f32) -> Self {
        self.title_scale = scale.clamp(0.5, 2.0);
        self
    }

    /// Стандартная тонкая обводка всего окна (в физических пикселях) вместо толстой
    /// рамки SAI 2. Тень та же — гауссова `dialog_shadow_shape`.
    pub fn outline_px(mut self, px: f32) -> Self {
        self.outline_px = Some(px.max(0.0));
        self
    }

    pub fn order(mut self, order: egui::Order) -> Self {
        self.order = order;
        self.window = self.window.order(order);
        self
    }

    pub fn min_width(mut self, w: f32) -> Self {
        self.window = self.window.min_width(w);
        self
    }

    pub fn min_height(mut self, h: f32) -> Self {
        self.window = self.window.min_height(h);
        self
    }

    pub fn max_width(mut self, w: f32) -> Self {
        self.window = self.window.max_width(w);
        self
    }

    pub fn max_height(mut self, h: f32) -> Self {
        self.window = self.window.max_height(h);
        self
    }

    pub fn current_pos(mut self, pos: impl Into<Pos2>) -> Self {
        self.window = self.window.current_pos(pos);
        self
    }

    pub fn default_pos(mut self, pos: impl Into<Pos2>) -> Self {
        self.window = self.window.default_pos(pos);
        self
    }

    pub fn fixed_pos(mut self, pos: impl Into<Pos2>) -> Self {
        self.movable = false;
        self.window = self.window.fixed_pos(pos);
        self
    }

    pub fn anchor(mut self, align: Align2, offset: impl Into<Vec2>) -> Self {
        self.movable = false;
        self.window = self.window.anchor(align, offset);
        self
    }

    pub fn default_size(mut self, size: impl Into<Vec2>) -> Self {
        self.window = self.window.default_size(size);
        self
    }

    pub fn default_width(mut self, w: f32) -> Self {
        self.window = self.window.default_width(w);
        self
    }

    pub fn default_height(mut self, h: f32) -> Self {
        self.window = self.window.default_height(h);
        self
    }

    pub fn fixed_size(mut self, size: impl Into<Vec2>) -> Self {
        self.window = self.window.fixed_size(size);
        self
    }

    pub fn resizable(mut self, resizable: impl Into<egui::Vec2b>) -> Self {
        self.window = self.window.resizable(resizable);
        self
    }

    /// Свёртывание убрано у всех окон приложения — метод оставлен для совместимости.
    pub fn collapsible(self, _collapsible: bool) -> Self {
        self
    }

    /// Отступы светлого тела окна (по умолчанию 12×10).
    pub fn padding(mut self, pad: egui::Margin) -> Self {
        self.pad = pad;
        self
    }

    /// Прозрачность всего окна (для подложек вроде окон опорных картинок).
    pub fn opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity.clamp(0.0, 1.0);
        self
    }

    /// Тело под единую форму (фильтры, слои коррекции): поля 20×15 и внутренняя ширина 419 px.
    pub fn form(mut self) -> Self {
        self.form = true;
        self
    }

    /// Без внешней рамки слева, справа и снизу: тело окна доходит до краёв, сверху — полоса заголовка.
    pub fn top_frame(mut self) -> Self {
        self.top_frame = true;
        self
    }

    pub fn show<R>(self, ctx: &egui::Context, add_contents: impl FnOnce(&mut egui::Ui) -> R) -> Option<egui::InnerResponse<Option<R>>> {
        if let Some(open) = self.open.as_deref() {
            if !*open {
                return None;
            }
        }
        let Dialog { window, title, id, mut open, pad, opacity, form, top_frame, movable, title_center, title_scale, order, outline_px } = self;
        let has_open = open.is_some();
        let title_text = title.text().to_string();
        let area_id = id.unwrap_or_else(|| egui::Id::new(title_text.clone()));
        let window = window.id(area_id);
        let ppp = ctx.pixels_per_point().max(0.1);
        // Тонкая обводка окна в логических точках (толщина задана в физических пикселях).
        let outline_w = outline_px.map(|px| px / ppp);
        // Радиус скругления всех углов окна — 3 физических пикселя (и сверху, и снизу).
        let corner_r = 3.0 / ppp;
        // Тень рисуем отдельным мешем в самом начале слоя этого окна: слот резервируем до
        // показа окна, а форму подставляем после — она ляжет под фоном окна, но над окнами,
        // которые ниже по порядку слоёв.
        let layer_id = egui::LayerId::new(order, area_id);
        let shadow_idx = ctx.layer_painter(layer_id).add(egui::Shape::Noop);
        let pos_id = area_id.with("dialog_pos");
        let grab_id = area_id.with("dialog_title_grab");
        let title_drag_h = if outline_w.is_some() { dialog_title_h(ppp) } else { dialog_frame(ppp) + dialog_title_h(ppp) };
        let mut pos = ctx
            .data(|d| d.get_temp::<egui::Pos2>(pos_id))
            .or_else(|| ctx.memory(|m| m.area_rect(area_id)).map(|r| r.min));
        if movable {
            drag_dialog_by_title(ctx, area_id, pos_id, grab_id, &mut pos, title_drag_h);
        }
        let (pad, window) = if form {
            use crate::dialog_form::{CONTENT_W, PAD_X, PAD_Y};
            let pad = egui::Margin { left: PAD_X / ppp, right: PAD_X / ppp, top: PAD_Y / ppp, bottom: PAD_Y / ppp };
            let w = CONTENT_W / ppp + 2.0 * PAD_X / ppp;
            (pad, window.min_width(w).max_width(w))
        } else {
            (pad, window)
        };
        let frame_w = if outline_w.is_some() { 0.0 } else { dialog_frame(ppp) };
        let title_h = dialog_title_h(ppp);
        let body_fill = panel().gamma_multiply(opacity);
        let frame_fill = dialog_frame_color().gamma_multiply(opacity);
        let title_color = Color32::WHITE.gamma_multiply(opacity);
        let mut close_clicked = false;
        // egui не должен тянуть окно за тело: перетаскивание только за полосу заголовка
        // обрабатывается выше, а встроенный drag области отключён.
        let mut window = window.movable(false);
        if movable {
            if let Some(p) = pos {
                window = window.current_pos(p);
            }
        }
        let window_frame = if outline_w.is_some() {
            // Фон, полоса заголовка и обводка рисуются одним слоем под содержимым.
            egui::Frame::none().inner_margin(egui::Margin::same(0.0)).rounding(egui::Rounding::same(corner_r))
        } else {
            egui::Frame::none()
                .fill(frame_fill)
                .inner_margin(if top_frame {
                    egui::Margin { left: 0.0, right: 0.0, top: frame_w, bottom: 0.0 }
                } else {
                    egui::Margin::same(frame_w)
                })
                .rounding(egui::Rounding::same(corner_r))
        };
        // На первом кадре нового окна egui делает «кадр обмера» невидимым (sizing pass):
        // содержимое ещё не рисуется. Тень в этот кадр тоже не ставим, иначе она мелькает
        // раньше окна; на следующем кадре окно и тень появляются вместе.
        let mut sizing_pass = false;
        let inner = window
            .title_bar(false)
            .collapsible(false)
            .frame(window_frame)
            .show(ctx, |ui| {
                sizing_pass = ui.is_sizing_pass();
                let origin = ui.cursor().min;
                let bg_idx = ui.painter().add(egui::Shape::Noop);
                // Полоса заголовка — это просто тёмный фон рамки; тело начинается ниже.
                ui.add_space(title_h);
                let body_rounding = if top_frame {
                    egui::Rounding { nw: 0.0, ne: 0.0, sw: corner_r, se: corner_r }
                } else {
                    egui::Rounding::same(corner_r)
                };
                let body = egui::Frame::none()
                    .fill(if outline_w.is_some() { Color32::TRANSPARENT } else { body_fill })
                    .rounding(body_rounding)
                    .inner_margin(pad)
                    .show(ui, |ui| add_contents(ui));
                let content = ui.min_rect();
                // Тонкая обводка: светлое тело, тёмная полоса заголовка и линия 3 px
                // цветом полосы заголовка поверх всего, скругление 3 px со всех сторон.
                if let Some(w) = outline_w {
                    let rect = Rect::from_min_size(origin, Vec2::new(content.width().max(1.0), (content.bottom() - origin.y).max(title_h + 1.0)));
                    let bar = Rect::from_min_size(rect.min, Vec2::new(rect.width(), title_h + w * 0.5));
                    let bg = vec![
                        egui::Shape::rect_filled(rect, egui::Rounding::same(corner_r), body_fill),
                        egui::Shape::rect_filled(bar, egui::Rounding { nw: corner_r, ne: corner_r, sw: 0.0, se: 0.0 }, frame_fill),
                        egui::Shape::rect_stroke(rect.shrink(w * 0.5), egui::Rounding::same(corner_r), Stroke::new(w, frame_fill)),
                    ];
                    ui.painter().set(bg_idx, egui::Shape::Vec(bg));
                }
                // Заголовок и крестик рисуем после тела: ширина окна уже известна.
                let strip = Rect::from_min_size(origin, Vec2::new(content.width(), title_h));
                let painter = ui.painter().clone();
                let title_size = DIALOG_TITLE_FONT_PX * title_scale / ppp;
                let galley = painter.layout_no_wrap(title_text, egui::FontId::proportional(title_size), title_color);
                // Левый отступ: 4 px и полужирный сдвиг 0.55 px — как в SAI 2; у окна без боковой рамки —
                // пол-символа заголовка, чтобы надпись не липла к краю. По запросу — по центру полосы.
                let title_inset = if top_frame || outline_w.is_some() { title_size * 0.5 } else { 4.0 / ppp };
                let title_x = if title_center {
                    (strip.center().x - galley.size().x * 0.5).max(strip.left() + title_inset)
                } else {
                    strip.left() + title_inset
                };
                let pos = Pos2::new(title_x, strip.center().y - galley.size().y * 0.5);
                painter.galley(pos, galley.clone(), title_color);
                painter.galley(pos + Vec2::new(0.55 / ppp, 0.0), galley, title_color);
                if has_open {
                    let rect = Rect::from_center_size(Pos2::new(strip.right() - 20.0 / ppp, strip.center().y), Vec2::splat(28.0 / ppp));
                    let resp = ui.interact(rect, ui.id().with("dialog_close"), Sense::click());
                    if resp.hovered() {
                        painter.rect_filled(rect, 2.0 / ppp, Color32::from_white_alpha(30));
                    }
                    let cross = if resp.hovered() { title_color } else { Color32::from_rgb(226, 226, 226).gamma_multiply(opacity) };
                    let stroke = Stroke::new(1.5_f32 / ppp, cross);
                    let q = rect.shrink(9.0 / ppp);
                    painter.line_segment([q.left_top(), q.right_bottom()], stroke);
                    painter.line_segment([q.right_top(), q.left_bottom()], stroke);
                    if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(crate::i18n::tr("Закрыть")).clicked() {
                        close_clicked = true;
                    }
                }
                body.inner
            });
        if inner.is_some() && !sizing_pass {
            if let Some(rect) = ctx.memory(|m| m.area_rect(area_id)) {
                ctx.layer_painter(layer_id).set(shadow_idx, dialog_shadow_shape(rect, opacity, ppp));
            }
        }
        if close_clicked {
            if let Some(o) = open.as_deref_mut() {
                *o = false;
            }
        }
        if movable {
            if let Some(rect) = ctx.memory(|m| m.area_rect(area_id)) {
                ctx.data_mut(|d| d.insert_temp(pos_id, rect.min));
            }
        }
        inner
    }
}

/// Перетаскивание диалога только за полосу заголовка. Встроенный drag egui отключён
/// (`Window::movable(false)`), поэтому тело окна не двигает окно.
fn drag_dialog_by_title(
    ctx: &egui::Context,
    area: egui::Id,
    pos_id: egui::Id,
    grab_id: egui::Id,
    pos: &mut Option<Pos2>,
    title_h: f32,
) -> bool {
    let (pressed, down) = ctx.input(|i| (i.pointer.primary_pressed(), i.pointer.primary_down()));
    if pressed {
        let hit = ctx
            .memory(|m| m.area_rect(area))
            .zip(ctx.input(|i| i.pointer.interact_pos()));
        if let Some((rect, p)) = hit {
            if pos.is_none() {
                *pos = Some(rect.min);
                ctx.data_mut(|d| d.insert_temp(pos_id, rect.min));
            }
            let bar = egui::Rect::from_min_size(rect.min, egui::vec2(rect.width(), title_h));
            let on_top = ctx.layer_id_at(p).is_some_and(|l| l.id == area);
            if on_top && bar.contains(p) {
                ctx.data_mut(|d| d.insert_temp(grab_id, p - rect.min));
            }
        }
    }
    let grab = ctx.data(|d| d.get_temp::<egui::Vec2>(grab_id));
    match (grab, down) {
        (Some(grab), true) => {
            if pos.is_none() {
                if let Some(rect) = ctx.memory(|m| m.area_rect(area)) {
                    *pos = Some(rect.min);
                }
            }
            if let Some(p) = ctx.input(|i| i.pointer.latest_pos()) {
                let screen = ctx.screen_rect();
                let w = ctx.memory(|m| m.area_rect(area)).map_or(240.0, |r| r.width());
                if pos.is_some() {
                    let np = egui::pos2(
                        (p.x - grab.x).clamp(screen.left() - w + 48.0, screen.right() - 48.0),
                        (p.y - grab.y).clamp(screen.top(), screen.bottom() - 28.0),
                    );
                    *pos = Some(np);
                    ctx.data_mut(|d| d.insert_temp(pos_id, np));
                }
            }
            ctx.request_repaint();
            true
        }
        (Some(_), false) => {
            ctx.data_mut(|d| d.remove::<egui::Vec2>(grab_id));
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod slider_tests {
    use super::*;

    #[test]
    fn v_hsv_matches_sai() {
        // живая SAI 2017, режим V-HSV: (R, G, B) → S в процентах
        for (rgb, want) in [([13u8, 7, 243], 95), ([200, 98, 48], 64), ([58, 180, 118], 52), ([240, 230, 38], 81), ([88, 88, 160], 30)] {
            let [_, s, v] = rgb_to_hsv(Color32::from_rgb(rgb[0], rgb[1], rgb[2]));
            let (sv, vv) = sliders_from_hsv(0, s, v);
            assert_eq!((sv * 100.0).round() as i32, want, "{rgb:?}");
            let (s2, v2) = hsv_from_sliders(0, sv, vv);
            assert!((s2 - s).abs() < 1e-4 && (v2 - v).abs() < 1e-6);
        }
        // HSL: L = 49 у (13, 7, 243)
        let [_, s, v] = rgb_to_hsv(Color32::from_rgb(13, 7, 243));
        assert_eq!((sliders_from_hsv(1, s, v).1 * 100.0).round() as i32, 49);
    }
}

#[cfg(test)]
mod row_align_tests {
    use super::*;

    /// Строки панели — сетка: подпись слева, контролы справа. Цветная строка (образец + полоса)
    /// обязана кончаться на том же x, что и обычная, и ничего не должно вылезать за панель.
    #[test]
    fn color_row_and_plain_row_share_edges() {
        for width in [120.0f32, 141.0, 170.0, 236.0] {
            let ctx = egui::Context::default();
            let mut plain_edge = 0.0f32;
            let mut color_edge = 0.0f32;
            let mut area_right = 0.0f32;
            let mut plain = Rect::from_min_size(Pos2::ZERO, Vec2::ZERO);
            let mut area_left = 0.0f32;
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    let area = Rect::from_min_size(ui.max_rect().min + Vec2::new(4.0, 4.0), Vec2::new(width, 200.0));
                    area_right = area.right();
                    area_left = area.left();
                    ui.scope_builder(egui::UiBuilder::new().max_rect(area), |ui| {
                        let mut v = 5.0f32;
                        let label_w = 58.0f32;
                        // ширина полосы — как в панелях: available - lw - 18, где подпись = lw + 10
                        let w = ui.available_width() - (label_w - 10.0) - 18.0;
                        row(ui, "   Толщина", label_w, true, |ui| {
                            plain = bar(ui, &mut v, 0.0, 100.0, "5".to_string(), w, true).rect;
                        });
                        plain_edge = ui.min_rect().right();
                        let mut c = [0u8, 0, 0];
                        let mut op = 50.0f32;
                        let (_, _, bar_rect, chip_rect) = color_row(ui, label_w, &mut c, &mut op, 0.0, 100.0, "50".to_string(), true);
                        // цветная полоса стоит в той же колонке контролов, что и обычная
                        assert!((bar_rect.left() - plain.left()).abs() < 0.51, "ширина {width}: цветная полоса начинается на {}, обычная — на {}", bar_rect.left(), plain.left());
                        assert!((bar_rect.right() - plain.right()).abs() < 0.51, "ширина {width}: цветная полоса кончается на {}, обычная — на {}", bar_rect.right(), plain.right());
                        // образец отделён от полосы ровно на 6 px и не лезет за левый край
                        let gap = bar_rect.left() - chip_rect.right();
                        assert!((gap - 6.0).abs() < 0.51, "ширина {width}: зазор образец→полоса {gap}");
                        assert!(chip_rect.left() >= area_left - 0.51, "ширина {width}: образец вылез влево ({})", chip_rect.left());
                        color_edge = ui.min_rect().right();
                        // боковой «p»/«×1» отделён от полосы теми же 6 px
                        let mut side_r = Rect::from_min_size(Pos2::ZERO, Vec2::ZERO);
                        let mut ctrl_r = side_r;
                        let mut v2 = 7.0f32;
                        row_two(ui, "Минимум", label_w, 16.0, w, true,
                            |ui| { side_r = ui.allocate_exact_size(Vec2::new(16.0, CTRL_H), Sense::hover()).0; },
                            |ui| { ctrl_r = bar(ui, &mut v2, 0.0, 100.0, "7%".to_string(), w, true).rect; });
                        let sgap = ctrl_r.left() - side_r.right();
                        assert!((sgap - 6.0).abs() < 0.51, "ширина {width}: зазор переключатель→полоса {sgap}");
                        assert!(side_r.left() >= label_w * 0.5, "ширина {width}: переключатель наехал на подпись ({})", side_r.left());
                    });
                });
            });
            assert!((plain_edge - color_edge).abs() < 0.51, "ширина {width}: полосы кончаются на {plain_edge} и {color_edge}");
            assert!(color_edge <= area_right + 0.51, "ширина {width}: строка вылезла за панель ({color_edge} > {area_right})");
        }
    }
}

