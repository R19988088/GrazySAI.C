//! «Листок» в интерфейсе: обводка, заливка на GPU, одна запись истории.

use crate::gpu_filter;
use crate::gpu_willow;
use crate::i18n::{tr, tr_any};
use eframe::egui::{self, Color32, Pos2, Vec2};
use std::sync::atomic::{AtomicU64, Ordering};
use crate::{PaintApp, Tool};
use paint_brush::ToolKind;

/// C3's mask sampling step, in document pixels. Points are emitted by distance along the
/// segment, never by event rate: a fast flick and a slow drag produce the same spacing.
const WILLOW_POINT_SPACING: f32 = 4.0;
/// C3's `cleanedPoints` threshold for the release point.
const WILLOW_CLEAN_DISTANCE: f32 = 0.75;

/// C3's `webUILassoFillJitteredColor`: hue ±180°, saturation ±45 and value ±35 (of 255),
/// scaled by the jitter strength. One colour per stroke, resolved at the press.
static NEXT_WILLOW_SEED: AtomicU64 = AtomicU64::new(1);

/// Ошибки gpu_willow — русские ключи переводов; динамическую причину подставляем в шаблон.
fn status_text(error: &str) -> String {
    if let Some(rest) = error.strip_prefix("Листок недоступен: ") { // не перевод
        return tr("Листок недоступен: {e}").replace("{e}", rest);
    }
    tr_any(error)
}

impl PaintApp {
    /// Полный сброс видеопамяти листка. Нужен после очистки/отмены/смены документа:
    /// сессия хранит копию пикселей и маску, и её нельзя переиспользовать для нового состояния.
    pub(crate) fn willow_drop_session(&mut self) {
        self.willow_session = None;
        self.willow_last = None;
        self.willow_accum = 0.0;
        self.willow_points.clear();
        self.willow_stroke_color = None;
        crate::mouse_track::set_active(false);
    }

    /// Начать сессию: пиксели текущего слоя уходят в видеопамять.
    pub(crate) fn willow_begin(&mut self) -> bool {
        if let Some(session) = &self.willow_session {
            if session.tab == self.active_tab && session.mark == self.doc.history_mark() {
                return true;
            }
            self.willow_session = None;
            self.willow_last = None;
            self.willow_accum = 0.0;
            self.willow_points.clear();
            self.willow_stroke_color = None;
        }
        let Some(gpu) = gpu_filter::current() else {
            self.status = tr("Листку нужна видеокарта (wgpu)").into();
            return false;
        };
        let path = self.selected.clone();
        let Some(layer) = self.doc.layer(&path) else {
            self.status = tr("Слой не найден").into();
            return false;
        };
        if !layer.paintable() || layer.adjust.is_some() || layer.children.is_some() {
            self.status = tr("Листок работает с обычным слоем без запрета рисования").into();
            return false;
        }
        let pixels = layer.pixels.clone();
        match gpu_willow::Session::new(gpu.device.clone(), gpu.queue.clone(), &self.doc, path, pixels, self.active_tab) {
            Ok(session) => {
                self.willow_session = Some(session);
                self.willow_points.clear();
                true
            }
            Err(e) => {
                self.status = status_text(&e);
                false
            }
        }
    }

    /// Одна запись истории; вызывается при отпускании, смене инструмента или вкладки.
    pub(crate) fn willow_commit(&mut self) {
        crate::mouse_track::set_active(false);
        let Some(session) = self.willow_session.take() else { return };
        self.willow_last = None;
        self.willow_accum = 0.0;
        self.willow_points.clear();
        self.willow_stroke_color = None;
        if session.tab != self.active_tab {
            return;
        }
        if session.mark != self.doc.history_mark() {
            return;
        }
        let changes = session.commit_changes(&self.doc);
        if !changes.is_empty() {
            self.doc.commit_tiles_many(changes);
            self.dirty = true;
            self.thumbs.clear();
        }
    }

    /// Записать текущий штрих, но оставить сессию и пиксели в видеопамяти для следующего.
    pub(crate) fn willow_commit_keep(&mut self) {
        let Some(session) = self.willow_session.as_ref() else { return };
        if session.tab != self.active_tab || session.mark != self.doc.history_mark() {
            self.willow_session = None;
            self.willow_last = None;
            self.willow_accum = 0.0;
            self.willow_points.clear();
            self.willow_stroke_color = None;
            return;
        }
        let changes = session.commit_changes(&self.doc);
        let keys: Vec<_> = changes.iter().flat_map(|(_, tiles)| tiles.iter().map(|(k, _)| *k)).collect();
        if !changes.is_empty() {
            self.doc.commit_tiles_many(changes);
            self.dirty = true;
            self.thumbs.clear();
        }
        if let Some(session) = self.willow_session.as_mut() {
            session.rebase(&self.doc, &keys);
        }
    }

    /// Сменить/закрыть инструмент, слой, вкладку, отменить — здесь же ставится запись истории.
    pub(crate) fn willow_tick(&mut self) {
        let active = self.tool == Tool::Brush && self.kind() == ToolKind::Willow;
        if !active {
            self.willow_commit();
            return;
        }
        if self.willow_session.is_none() {
            // При включении инструмента пиксели слоя сразу уходят в видеопамять.
            self.willow_begin();
        }
        let Some(session) = &self.willow_session else { return };
        if session.tab != self.active_tab {
            self.willow_session = None;
            self.willow_last = None;
            self.willow_accum = 0.0;
            self.willow_points.clear();
            self.willow_stroke_color = None;
            return;
        }
        if session.mark != self.doc.history_mark() {
            self.willow_session = None;
            self.willow_last = None;
            self.willow_accum = 0.0;
            self.willow_points.clear();
            self.willow_stroke_color = None;
            return;
        }
        if session.path() != self.selected.as_slice() {
            self.willow_commit();
        }
    }

    /// Нажатие: начинаем обводку.
    pub(crate) fn willow_press(&mut self, p: Vec2) {
        if !self.willow_begin() {
            return;
        }
        crate::mouse_track::clear();
        crate::mouse_track::set_active(true);
        self.willow_points.clear();
        self.willow_points.push(p);
        self.willow_last = Some(p);
        self.willow_accum = 0.0;
        self.willow_stroke_color = Some(jittered_color(self.color(), self.willow_jitter));
    }

    /// Движение: выпускаем точки строго через 4 px пути. Накопитель идёт по каждому
    /// сырому сэмплу (1 мс), поэтому шаг не зависит ни от частоты событий, ни от частоты кадров:
    /// остаток от одного отрезка переносится в следующий, а не округляется на каждом событии.
    pub(crate) fn willow_move(&mut self, p: Vec2) {
        let Some(last) = self.willow_last else { return };
        let (dx, dy) = (p.x - last.x, p.y - last.y);
        let distance = (dx * dx + dy * dy).sqrt();
        if distance < 1e-4 {
            return;
        }
        let mut accum = self.willow_accum;
        willow_resample(last, p, &mut accum, &mut self.willow_points);
        self.willow_accum = accum;
        // Следующий отрезок начинается от реального сырого сэмпла, а не от последней
        // выпущенной точки: иначе остаток каждого события превращал бы путь в хорды.
        self.willow_last = Some(p);
    }

    /// Отпускание: добавить последнюю точку пути, даже если до шага 4 px не хватило.
    pub(crate) fn willow_finish_point(&mut self, p: Vec2) {
        self.willow_move(p);
        let Some(last) = self.willow_points.last().copied() else { return };
        let (dx, dy) = (p.x - last.x, p.y - last.y);
        if (dx * dx + dy * dy).sqrt() > WILLOW_CLEAN_DISTANCE {
            self.willow_points.push(p);
            self.willow_last = Some(p);
        }
    }

    /// Пересчитать заливку по текущим точкам (GPU) и показать плитки.
    pub(crate) fn willow_refresh(&mut self) {
        let color = self.willow_stroke_color.unwrap_or_else(|| self.color());
        let rgba = [color.r() as f32 / 255.0, color.g() as f32 / 255.0, color.b() as f32 / 255.0];
        let opacity = self.willow_opacity as f32 / 100.0;
        let aa = self.willow_aa;
        let closed = self.willow_closed;
        let points = self.willow_points.clone();
        let Some(session) = self.willow_session.as_mut() else { return };
        match session.preview(&mut self.doc, &points, rgba, opacity, aa, closed) {
            Ok(keys) => {
                self.invalidate(keys);
                self.dirty = true;
                self.thumbs.clear();
            }
            Err(e) => self.status = status_text(&e),
        }
    }

    /// Отпускание: последняя заливка и одна запись истории; сессия остаётся в памяти.
    pub(crate) fn willow_end(&mut self) {
        if self.willow_session.is_some() && self.willow_points.len() >= 3 {
            self.willow_refresh();
            self.willow_commit_keep();
        }
        self.willow_last = None;
        self.willow_accum = 0.0;
        self.willow_points.clear();
        self.willow_stroke_color = None;
        crate::mouse_track::clear();
        crate::mouse_track::set_active(false);
    }

    /// Позиции курсора, собранные между кадрами (Windows): физические пиксели экрана
    /// переводятся в точки окна через начало клиентской области.
    ///
    /// Раньше координаты привязывались к `anchor` (текущему egui-pointer) и самому свежему
    /// сырому сэмплу. Но egui-pointer приходит из событий окна и может отставать от сырого
    /// курсора на разное число миллисекунд каждый кадр — вся пачка точек сдвигалась вперёд/
    /// назад на эту разницу, и контур листка получал зубцы на каждом кадре. Теперь все
    /// сэмплы переводятся в одну постоянную систему координат клиентской области.
    pub(crate) fn willow_track_points(&mut self, ctx: &egui::Context, anchor: Option<Pos2>) -> Vec<Pos2> {
        let samples = crate::mouse_track::drain();
        if samples.is_empty() {
            return Vec::new();
        }
        #[cfg(windows)]
        {
            let Some((ox, oy)) = crate::mouse_track::client_origin(self.hwnd) else { return Vec::new() };
            let scale = self.ppp.max(1e-3);
            return raw_points_to_egui(&samples, (ox as f32, oy as f32), scale);
        }
        #[cfg(not(windows))]
        {
            if samples.len() < 2 {
                return Vec::new();
            }
            let Some(anchor) = anchor else { return Vec::new() };
            let first = samples[0];
            let newest = samples[samples.len() - 1];
            let span = ((first.0 - newest.0).powi(2) + (first.1 - newest.1).powi(2)).sqrt();
            if span < 2.0 {
                return Vec::new();
            }
            let scale = ctx.pixels_per_point().max(1e-3) as f32;
            let flip_y = -1.0;
            samples
                .iter()
                .map(|(x, y)| anchor + Vec2::new((*x - newest.0) / scale, (*y - newest.1) * flip_y))
                .collect()
        }
    }

    /// Панель настроек: непрозрачность, разброс цвета и сглаживание края.
    pub(crate) fn willow_panel(&mut self, ui: &mut egui::Ui, lw: f32, w: f32) {
        ui.label(tr("Листок"));
        crate::sai_ui::row(ui, tr("Непрозрачность"), lw, true, |ui| {
            let mut v = self.willow_opacity as f32;
            let text = format!("{v:.0}%");
            if crate::sai_ui::bar(ui, &mut v, 0.0, 100.0, text, w, true).changed() {
                self.willow_opacity = v.round().clamp(0.0, 100.0) as u8;
            }
        });
        crate::sai_ui::row(ui, tr("Цветовой разброс"), lw, true, |ui| {
            let mut v = self.willow_jitter as f32;
            let text = format!("{v:.0}%");
            if crate::sai_ui::bar(ui, &mut v, 0.0, 100.0, text, w, true).changed() {
                self.willow_jitter = v.round().clamp(0.0, 100.0) as u8;
            }
        });
        ui.checkbox(&mut self.willow_aa, tr("Сглаживание края"));
        let was_closed = self.willow_closed;
        ui.checkbox(&mut self.willow_closed, tr("Замкнутый контур"));
        if self.willow_closed != was_closed {
            self.willow_drop_session();
        }
    }
}

/// Физические пиксели экрана → точки окна (egui), без привязки к кадру/указателю.
fn raw_points_to_egui(samples: &[(f32, f32)], origin: (f32, f32), scale: f32) -> Vec<Pos2> {
    samples
        .iter()
        .map(|(x, y)| Pos2::new((*x - origin.0) / scale, (*y - origin.1) / scale))
        .collect()
}

/// Разложить отрезок `last → p` точками через `WILLOW_POINT_SPACING` документных пикселей.
/// `accum` — пройденный путь после последней выпущенной точки; он переносится на следующий
/// отрезок. Позиции считаются накопительно вдоль отрезка (`t`, `t + spacing`, ...), а не
/// от его начала: при быстром движении/уменьшении масштаба один сырой сэмпл длиннее шага
/// и раньше все точки отрезка схлопывались в одну, а остаток отрезка терялся (край шёл
/// зубцами/волной).
fn willow_resample(last: Vec2, p: Vec2, accum: &mut f32, out: &mut Vec<Vec2>) {
    let (dx, dy) = (p.x - last.x, p.y - last.y);
    let distance = (dx * dx + dy * dy).sqrt();
    if distance < 1e-4 {
        return;
    }
    let (ux, uy) = (dx / distance, dy / distance);
    let spacing = WILLOW_POINT_SPACING;
    let mut t = if *accum > 0.0 { spacing - *accum } else { spacing };
    let mut emitted_at = f32::NEG_INFINITY;
    let mut emitted = false;
    while t <= distance + 1e-6 {
        out.push(last + Vec2::new(ux * t, uy * t));
        emitted_at = t;
        emitted = true;
        t += spacing;
    }
    if emitted {
        *accum = (distance - emitted_at).max(0.0);
    } else {
        *accum += distance;
    }
}

/// Splitmix64: a small deterministic value in 0..1 from a stroke seed and a stream id.
fn rand_unit(seed: u64, stream: u64) -> f32 {
    let mut x = seed.wrapping_add(stream.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    (x >> 40) as f32 / (1u32 << 24) as f32
}

fn rand_signed(seed: u64, stream: u64) -> f32 {
    rand_unit(seed, stream) * 2.0 - 1.0
}

/// One stroke's jittered colour; 0 % keeps the foreground exactly.
fn jittered_color(c: Color32, jitter_percent: u8) -> Color32 {
    let amount = (jitter_percent as f32 / 100.0).clamp(0.0, 1.0);
    if amount <= 0.0 {
        return c;
    }
    let seed = NEXT_WILLOW_SEED.fetch_add(1, Ordering::Relaxed);
    let [h, s, v] = rgb_to_hsv([c.r() as f32 / 255.0, c.g() as f32 / 255.0, c.b() as f32 / 255.0]);
    let dh = rand_signed(seed, 1) * 0.5 * amount;
    let ds = rand_signed(seed, 2) * (45.0 / 255.0) * amount;
    let dv = rand_signed(seed, 3) * (35.0 / 255.0) * amount;
    let [r, g, b] = hsv_to_rgb(h + dh, (s + ds).clamp(0.0, 1.0), (v + dv).clamp(0.0, 1.0));
    Color32::from_rgb((r * 255.0).round() as u8, (g * 255.0).round() as u8, (b * 255.0).round() as u8)
}

fn rgb_to_hsv(c: [f32; 3]) -> [f32; 3] {
    let mx = c[0].max(c[1]).max(c[2]);
    let mn = c[0].min(c[1]).min(c[2]);
    let d = mx - mn;
    let h = if d <= 0.0 {
        0.0
    } else if mx == c[0] {
        ((c[1] - c[2]) / d).rem_euclid(6.0)
    } else if mx == c[1] {
        (c[2] - c[0]) / d + 2.0
    } else {
        (c[0] - c[1]) / d + 4.0
    } / 6.0;
    [h, if mx > 0.0 { d / mx } else { 0.0 }, mx]
}

fn hsv_to_rgb(h: f32, s: f32, v: f32) -> [f32; 3] {
    let h6 = h.rem_euclid(1.0) * 6.0;
    let i = h6.floor();
    let f = h6 - i;
    let (p, q, t) = (v * (1.0 - s), v * (1.0 - s * f), v * (1.0 - s * (1.0 - f)));
    match i as i32 {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resample_long_segment_emits_all_points_in_order() {
        let mut out = Vec::new();
        let mut accum = 0.0;
        willow_resample(Vec2::new(0.0, 0.0), Vec2::new(12.0, 0.0), &mut accum, &mut out);
        assert_eq!(out, vec![Vec2::new(4.0, 0.0), Vec2::new(8.0, 0.0), Vec2::new(12.0, 0.0)]);
        assert_eq!(accum, 0.0);
    }

    #[test]
    fn resample_carries_remainder_across_segments() {
        let mut out = Vec::new();
        let mut accum = 0.0;
        willow_resample(Vec2::new(0.0, 0.0), Vec2::new(5.0, 0.0), &mut accum, &mut out);
        assert_eq!(out, vec![Vec2::new(4.0, 0.0)]);
        assert!((accum - 1.0).abs() < 1e-5);
        out.clear();
        willow_resample(Vec2::new(5.0, 0.0), Vec2::new(10.0, 0.0), &mut accum, &mut out);
        // Остаток 1 px + отрезок 5 px: следующая точка на 3 px от начала, затем ещё через 4.
        assert_eq!(out, vec![Vec2::new(8.0, 0.0)]);
        assert!((accum - 2.0).abs() < 1e-5);
    }

    #[test]
    fn resample_many_short_samples_no_duplicates_or_jumps() {
        let mut out = Vec::new();
        let mut accum = 0.0;
        let mut last = Vec2::new(0.0, 0.0);
        for i in 1..=20 {
            let p = Vec2::new(i as f32 * 2.3, 0.0);
            willow_resample(last, p, &mut accum, &mut out);
            last = p;
        }
        assert!(out.len() >= 11, "len={}", out.len());
        for w in out.windows(2) {
            assert!(w[1].x > w[0].x, "точки должны идти строго вперёд: {:?}", w);
            let d = (w[1].x - w[0].x - WILLOW_POINT_SPACING).abs();
            assert!(d < 1e-3, "шаг между точками {} вместо {}", w[1].x - w[0].x, WILLOW_POINT_SPACING);
        }
    }

    #[test]
    fn raw_track_coordinates_are_absolute_and_frame_independent() {
        let origin = (100.0, 50.0);
        let scale = 2.0;
        // Один и тот же сырой путь, разбитый на кадры по-разному, даёт одинаковые координаты.
        let path = [(200.0, 150.0), (204.0, 152.0), (208.0, 156.0), (212.0, 162.0)];
        let one = raw_points_to_egui(&path, origin, scale);
        let mut two = raw_points_to_egui(&path[..2], origin, scale);
        two.extend(raw_points_to_egui(&path[2..], origin, scale));
        assert_eq!(one, two);
        assert_eq!(one[0], Pos2::new(50.0, 50.0));
        assert_eq!(one[3], Pos2::new(56.0, 56.0));
        // Неподвижный указатель/другой anchor следующего кадра не сдвигает уже полученные точки.
        let again = raw_points_to_egui(&path[2..], origin, scale);
        assert_eq!(again, one[2..].to_vec());
    }
}
