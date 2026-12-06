//! Внешний вид в духе PaintTool SAI 2 (docs/04-ui-layout.md):
//! светло-серые панели, мелкий шрифт, сиреневое выделение, числовые поля-полоски, цветовой круг,
//! значки инструментов, нарисованные линиями.

use eframe::egui::{self, Color32, Painter, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, Vec2};
use std::f32::consts::{PI, TAU};

static DARK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Тёмная тема интерфейса (холст и цвета рисунка не меняются).
pub fn set_dark(on: bool) {
    DARK.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn is_dark() -> bool {
    DARK.load(std::sync::atomic::Ordering::Relaxed)
}

/// Серый интерфейса в текущей теме: в светлой — как есть, в тёмной — зеркально в тёмный
/// диапазон (белое поле 32, панель 43, рамка 102, текст 206), разница оттенков сохраняется.
pub fn gray(g: u8) -> Color32 {
    if is_dark() {
        Color32::from_gray((32.0 + f32::from(255 - g) * 0.74).round() as u8)
    } else {
        Color32::from_gray(g)
    }
}

fn pick(light: Color32, dark: Color32) -> Color32 {
    if is_dark() { dark } else { light }
}

pub fn panel() -> Color32 { gray(240) }
pub fn field() -> Color32 { gray(176) }
pub fn border() -> Color32 { gray(160) }
pub fn select_bg() -> Color32 { pick(Color32::from_rgb(220, 220, 250), Color32::from_rgb(58, 62, 108)) }
pub fn select_edge() -> Color32 { pick(Color32::from_rgb(140, 140, 220), Color32::from_rgb(120, 128, 220)) }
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
    v.selection.stroke = Stroke::new(1.0_f32, select_edge());
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, gray(200));
    v.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, ink());
    v.widgets.inactive.bg_fill = gray(232);
    v.widgets.inactive.weak_bg_fill = gray(232);
    v.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, border());
    v.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, ink());
    v.widgets.hovered.bg_fill = gray(222);
    v.widgets.hovered.weak_bg_fill = gray(222);
    v.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, select_edge());
    v.widgets.active.bg_fill = select_bg();
    v.widgets.active.weak_bg_fill = select_bg();
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.rounding = egui::Rounding::ZERO;
    }
    v.window_rounding = egui::Rounding::ZERO;
    v.menu_rounding = egui::Rounding::ZERO;
    // без теней: стандартная тень egui (сдвиг 10×20, размытие 15) налезает на соседние панели
    v.window_shadow = egui::epaint::Shadow::NONE;
    v.popup_shadow = egui::epaint::Shadow::NONE;
    // без плавных анимаций: панели и окна появляются сразу
    style.animation_time = 0.0;
    style.spacing.item_spacing = Vec2::new(4.0, 3.0);
    style.spacing.button_padding = Vec2::new(4.0, 1.0);
    style.spacing.interact_size = Vec2::new(18.0, 18.0);
    style.spacing.combo_height = 300.0;
    // полоса прокрутки видна всегда, когда есть что прокручивать, а не только под мышью
    style.spacing.scroll = egui::style::ScrollStyle::solid();
    use egui::{FontId, TextStyle};
    style.text_styles = [
        (TextStyle::Heading, FontId::proportional(14.0)),
        (TextStyle::Body, FontId::proportional(12.0)),
        (TextStyle::Button, FontId::proportional(12.0)),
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
    let (rect, mut response) = ui.allocate_exact_size(
        Vec2::new(width, 16.0),
        if enabled {
            Sense::click_and_drag()
        } else {
            Sense::hover()
        },
    );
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
    p.rect_filled(rect, 0.0, gray(255));
    let t = ((*value - min) / (max - min)).clamp(0.0, 1.0);
    let fill = Rect::from_min_size(rect.min, Vec2::new(rect.width() * t, rect.height()));
    p.rect_filled(
        fill,
        0.0,
        if enabled {
            gray(205)
        } else {
            gray(235)
        },
    );
    p.rect_stroke(rect, 0.0, Stroke::new(1.0_f32, border()));
    p.text(
        rect.right_center() - Vec2::new(4.0, 0.0),
        egui::Align2::RIGHT_CENTER,
        text,
        egui::FontId::proportional(12.0),
        if enabled { ink() } else { dim() },
    );
    response
}

/// Ползунок навигатора как у SAI: сверху подпись слева и значение справа, под ними тонкая линия
/// с треугольным бегунком. Щелчок и перетаскивание ставят значение, колесо — шаг в 1 %.
pub fn nav_slider(ui: &mut Ui, label: &str, value: &mut f32, min: f32, max: f32, text: String, width: f32) -> Response {
    let (rect, mut response) = ui.allocate_exact_size(Vec2::new(width, 28.0), Sense::click_and_drag());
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
    let top = rect.top() + 7.0;
    let value_w = text_w(p, &text, 12.0) + 4.0;
    p.text(Pos2::new(rect.right() - 2.0, top), egui::Align2::RIGHT_CENTER, &text, egui::FontId::proportional(12.0), ink);
    fit_text(p, Pos2::new(rect.left() + 2.0, top), egui::Align2::LEFT_CENTER, label, rect.width() - value_w - 6.0, 12.0, ink);
    let y = rect.top() + 18.0;
    p.line_segment([Pos2::new(track.min, y), Pos2::new(track.max, y)], Stroke::new(1.0_f32, gray(150)));
    p.line_segment([Pos2::new(track.min, y + 1.0), Pos2::new(track.max, y + 1.0)], Stroke::new(1.0_f32, gray(255)));
    let t = ((*value - min) / (max - min)).clamp(0.0, 1.0);
    let x = (track.min + t * track.span()).round() + 0.5;
    let tri = vec![Pos2::new(x, y - 1.0), Pos2::new(x + 4.5, y + 6.0), Pos2::new(x - 4.5, y + 6.0)];
    let fill = if response.dragged() || response.hovered() { gray(225) } else { gray(255) };
    p.add(egui::Shape::convex_polygon(tri, fill, Stroke::new(1.0_f32, ink)));
    response
}

/// Подпись слева и элемент справа в одну строку фиксированной ширины. Слишком длинная подпись
/// (перевод) ужимается, а не наезжает на элемент.
pub fn row(ui: &mut Ui, label: &str, label_w: f32, enabled: bool, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(Vec2::new(label_w, 16.0), Sense::hover());
        fit_text(ui.painter(), r.left_center(), egui::Align2::LEFT_CENTER, label, label_w - 3.0, 12.0, if enabled { ink() } else { dim() });
        ui.add_enabled_ui(enabled, add);
    });
}

/// Ширина колонки подписей: по самой длинной подписи (на выбранном языке), не меньше `min` и не
/// больше 45 % ширины панели — остальное `row` ужмёт.
pub fn label_w(ui: &Ui, min: f32, labels: &[&str]) -> f32 {
    let widest = labels.iter().map(|l| text_w(ui.painter(), l, 12.0)).fold(0.0, f32::max);
    (widest + 8.0).max(min).min((ui.available_width() * 0.45).max(min)).ceil()
}

fn text_w(p: &Painter, text: &str, size: f32) -> f32 {
    p.layout_no_wrap(text.to_string(), egui::FontId::proportional(size), ink()).size().x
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
    let id = ui.make_persistent_id(id);
    let mut open = ui.data_mut(|d| *d.get_persisted_mut_or(id, false));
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
        let (rect, response) = ui.allocate_exact_size(Vec2::new(16.0, 20.0), Sense::click());
        // кликабельная стрелка раздела — с собственной серой подложкой;
        // в тёмной теме подложка светлее панели, чтобы стрелку было видно
        let arrow_bg = if is_dark() {
            Color32::from_gray(if response.hovered() { 124 } else { 104 })
        } else {
            gray(if response.hovered() { 200 } else { 214 })
        };
        ui.painter().rect_filled(rect.shrink2(Vec2::new(1.0, 2.0)), 2.0, arrow_bg);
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

/// Серая подложка под стрелкой выпадающего списка (как в SAI 2), без разделительной
/// вертикальной линии. В тёмной теме подложка светлее панели.
pub fn combo_arrow_plate(ui: &mut Ui, rect: Rect) {
    let plate = Rect::from_min_size(
        Pos2::new(rect.right() - 26.0, rect.top() + 1.0),
        Vec2::new(24.0, rect.height() - 2.0),
    );
    let bg = if is_dark() {
        Color32::from_gray(if ui.rect_contains_pointer(rect) { 124 } else { 104 })
    } else {
        gray(if ui.rect_contains_pointer(rect) { 200 } else { 214 })
    };
    let p = ui.painter();
    p.rect_filled(plate, 2.0, bg);
    let c = plate.center();
    let tri = vec![
        c + Vec2::new(-4.0, -2.5),
        c + Vec2::new(4.0, -2.5),
        c + Vec2::new(0.0, 3.0),
    ];
    p.add(Shape::convex_polygon(tri, ink(), Stroke::NONE));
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
    let (rect, response) = ui.allocate_exact_size(
        size,
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    let p = ui.painter();
    if selected {
        p.rect_filled(rect, 0.0, select_bg());
        p.rect_stroke(rect.shrink(0.5), 0.0, Stroke::new(1.0_f32, select_edge()));
    } else if enabled && response.hovered() {
        p.rect_filled(rect, 0.0, gray(225));
    }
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
    if selected {
        p.rect_filled(rect, 0.0, select_bg());
        p.rect_stroke(rect.shrink(0.5), 0.0, Stroke::new(1.0_f32, select_edge()));
    } else if enabled && response.hovered() {
        p.rect_filled(rect, 0.0, gray(226));
    }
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
pub fn glyph(p: &Painter, r: Rect, c: Color32, name: &str) {
    let s = Stroke::new(1.05_f32, c);
    let ctr = r.center();
    let k = r.width().min(r.height()) / 2.0;
    match name {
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
            p.text(
                ctr,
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
        "export" => {
            // стрелка из коробки
            p.add(Shape::line(vec![ctr + Vec2::new(-k * 0.3, -k * 0.6), ctr + Vec2::new(-k * 0.9, -k * 0.6), ctr + Vec2::new(-k * 0.9, k * 0.9), ctr + Vec2::new(k * 0.6, k * 0.9), ctr + Vec2::new(k * 0.6, k * 0.3)], s));
            p.line_segment([ctr + Vec2::new(-k * 0.3, k * 0.3), ctr + Vec2::new(k * 0.9, -k * 0.9)], s);
            p.add(Shape::line(vec![ctr + Vec2::new(k * 0.2, -k * 0.9), ctr + Vec2::new(k * 0.9, -k * 0.9), ctr + Vec2::new(k * 0.9, -k * 0.2)], s));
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
