//! «Обводка и заливка» (Enclose & Fill из Ink Studio): обвести область, а по
//! отпускании залить всё, что замкнуто линиями внутри обводки.
//!
//! Семантика и параметры — как в Ink Studio (`fill_settings`): источник опирания,
//! только пустые места, допуск, закрытие зазоров, масштаб площади, AA, непрозрачность
//! и прозрачная (стирающая) заливка. Алгоритм — `paint_core::enclose_fill`; тяжёлое
//! замыкание барьера считается на видеокарте, при недоступности — на процессоре.

use crate::i18n::tr;
use crate::{gpu_fill, sai_ui, PaintApp, SelDrag};
use eframe::egui::{self, Vec2};
use paint_core::enclose_fill::{
    build_and_commit_with_data, close_barrier_cpu, EncloseFillOptions, EncloseTarget,
    ReferMode, MAX_GAP, MAX_SCALE,
};
use paint_core::selection::Combine;

/// Настройки инструмента.
#[derive(Clone, Copy, PartialEq)]
pub struct Settings {
    pub opts: EncloseFillOptions,
}

impl Default for Settings {
    fn default() -> Self {
        Self { opts: EncloseFillOptions::default() }
    }
}

impl Settings {
    pub fn save(&self, s: &mut crate::settings::Settings) {
        let o = &self.opts;
        s.set("enclosefill.refer", o.refer as u8);
        s.set("enclosefill.target", o.target as u8);
        s.set("enclosefill.tolerance", o.tolerance);
        s.set("enclosefill.gap", o.close_gap);
        s.set("enclosefill.area_scale", o.area_scale as i32);
        s.set("enclosefill.aa", o.anti_alias as u8);
        s.set("enclosefill.opacity", (o.opacity.clamp(0.0, 1.0) * 100.0).round() as u32);
        s.set("enclosefill.erase", o.erase as u8);
        s.set("enclosefill.pass_through", (!o.clip) as u8);
    }

    pub fn load(&mut self, s: &crate::settings::Settings) {
        let f = |k: &str| s.f32(k);
        if let Some(v) = f("enclosefill.refer") {
            self.opts.refer = match v as u32 {
                1 => ReferMode::AllVisible,
                2 => ReferMode::Active,
                _ => ReferMode::Reference,
            };
        }
        if let Some(v) = f("enclosefill.target") {
            self.opts.target = if v as u32 == 1 { EncloseTarget::UnfilledOnly } else { EncloseTarget::AllEnclosed };
        }
        if let Some(v) = f("enclosefill.tolerance") {
            self.opts.tolerance = v.clamp(0.0, 255.0) as u8;
        }
        if let Some(v) = f("enclosefill.gap") {
            self.opts.close_gap = v.clamp(0.0, MAX_GAP as f32) as u32;
        }
        if let Some(v) = f("enclosefill.area_scale") {
            self.opts.area_scale = v.round().clamp(-MAX_SCALE as f32, MAX_SCALE as f32) as i32;
        }
        if let Some(v) = f("enclosefill.aa") {
            self.opts.anti_alias = v != 0.0;
        }
        if let Some(v) = f("enclosefill.opacity") {
            self.opts.opacity = (v.clamp(0.0, 100.0) / 100.0).clamp(0.0, 1.0);
        }
        if let Some(v) = f("enclosefill.erase") {
            self.opts.erase = v != 0.0;
        }
        if let Some(v) = f("enclosefill.pass_through") {
            self.opts.clip = v == 0.0;
        }
    }
}

impl PaintApp {
    /// Нажатие/движение/отпускание для «Обводки и заливки». Во время протяжки
    /// считается только контур предпросмотра; заполнение — один раз на отпускании.
    pub(crate) fn enclose_fill_input(
        &mut self,
        at: Option<Vec2>,
        moves: &[Vec2],
        pressed: bool,
        released: bool,
        cancel: bool,
        down: bool,
    ) {
        if cancel && self.sel_drag.is_some() {
            self.sel_drag = None;
            return;
        }
        if pressed {
            if let Some(c) = at {
                self.sel_drag = Some(SelDrag { points: vec![c], mode: Combine::Replace, fill: true });
            }
            return;
        }
        if let Some(d) = self.sel_drag.as_mut() {
            d.points.extend_from_slice(moves);
        }
        let _ = down;
        if released {
            if let Some(d) = self.sel_drag.take() {
                self.enclose_fill_points(&d.points);
            }
        }
    }

    /// Посчитать покрытие и записать его в текущий слой (одна запись истории).
    pub(crate) fn enclose_fill_points(&mut self, points: &[Vec2]) {
        if points.len() < 3 {
            return;
        }
        if !self.can_paint() {
            self.status = String::from(tr("Заливать можно видимый обычный слой без запрета рисования"));
            return;
        }
        let pts: Vec<[f64; 2]> = points.iter().map(|p| [p.x as f64, p.y as f64]).collect();
        let opts = self.enclosefill.opts.normalized();
        let path = self.selected.clone();
        let c = self.color();
        let keys = build_and_commit_with_data(&mut self.doc, &path, &pts, [c.r(), c.g(), c.b()], &opts, |barrier, w, h, gap| {
            if let Some(dev) = gpu_fill::current() {
                if let Some(out) = dev.close_bits(barrier, w, h, gap) {
                    return out;
                }
            }
            paint_core::enclose_fill::ClosedMask::Bytes(close_barrier_cpu(barrier, w, h, gap))
        });
        if keys.is_empty() {
            if opts.erase && self.doc.layer(&path).is_some_and(|l| l.preserve_opacity) {
                self.status = String::from(tr("Прозрачность слоя заблокирована — стирание пропущено"));
            }
            return;
        }
        self.invalidate(keys);
        self.thumbs.clear();
        self.dirty = true;
    }

    /// Панель настроек «Обводки и заливки».
    pub(crate) fn enclose_fill_panel(&mut self, ui: &mut egui::Ui, lw: f32, w: f32) {
        gpu_fill::prewarm();
        let before = self.enclosefill;
        let st = &mut self.enclosefill;
        ui.label(tr("Источник опирания:"));
        for (mode, name) in [
            (ReferMode::Reference, tr("Референсные слои")),
            (ReferMode::AllVisible, tr("Все видимые")),
            (ReferMode::Active, tr("Текущий слой")),
        ] {
            ui.radio_value(&mut st.opts.refer, mode, name);
        }
        ui.label(tr("Целевая область:"));
        for (target, name) in [
            (EncloseTarget::AllEnclosed, tr("Все замкнутые")),
            (EncloseTarget::UnfilledOnly, tr("Только пустые")),
        ] {
            ui.radio_value(&mut st.opts.target, target, name);
        }
        sai_ui::row(ui, tr("Допуск"), lw, true, |ui| {
            let mut f = st.opts.tolerance as f32;
            if sai_ui::bar(ui, &mut f, 0.0, 255.0, format!("{}", st.opts.tolerance), w, true).changed() {
                st.opts.tolerance = f.round().clamp(0.0, 255.0) as u8;
            }
        });
        sai_ui::row(ui, tr("Закрыть зазоры"), lw, true, |ui| {
            let mut f = st.opts.close_gap as f32;
            if sai_ui::bar(ui, &mut f, 0.0, MAX_GAP as f32, format!("{} px", st.opts.close_gap), w, true).changed() {
                st.opts.close_gap = f.round().clamp(0.0, MAX_GAP as f32) as u32;
            }
        });
        sai_ui::row(ui, tr("Масштаб площади"), lw, true, |ui| {
            let mut f = st.opts.area_scale as f32;
            let text = if st.opts.area_scale > 0 {
                format!("+{} px", st.opts.area_scale)
            } else {
                format!("{} px", st.opts.area_scale)
            };
            if sai_ui::bar(ui, &mut f, -MAX_SCALE as f32, MAX_SCALE as f32, text, w, true).changed() {
                st.opts.area_scale = f.round().clamp(-MAX_SCALE as f32, MAX_SCALE as f32) as i32;
            }
        });
        ui.checkbox(&mut st.opts.anti_alias, tr("Сглаживание края"));
        ui.add_enabled_ui(!st.opts.erase, |ui| {
            sai_ui::row(ui, tr("Непрозрачность"), lw, true, |ui| {
                let pct = (st.opts.opacity * 100.0).round().clamp(1.0, 100.0) as u32;
                let mut f = pct as f32;
                if sai_ui::bar(ui, &mut f, 1.0, 100.0, format!("{pct}%"), w, true).changed() {
                    st.opts.opacity = (f.round().clamp(1.0, 100.0) / 100.0) as f32;
                }
            });
        });
        ui.checkbox(&mut st.opts.erase, tr("Прозрачная (стирание)"));
        let mut pass = !st.opts.clip;
        if ui.checkbox(&mut pass, tr("Не ограничиваться выделением")).changed() {
            st.opts.clip = !pass;
        }
        if self.enclosefill != before {
            self.save_settings();
        }
    }
}