//! Окно нового холста: карточки заготовок C3, бумага и копия восстановления.
//!
//! По мотивам C3: при запуске без файла сразу предлагается выбрать холст, а не
//! создавать A3 по умолчанию. Карточки рисуются в стиле `sai_ui` (плоские панели,
//! сиреневое выделение, тонкая рамка), без копирования чужих скриншотов.

use crate::i18n::tr;
use crate::sai_ui;
use crate::{PaintApp, MAX_SIDE};
use eframe::egui::{self, Align, Align2, Color32, FontId, Layout, Order, Rect, Rounding, Sense, Stroke, Ui, Vec2};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::SystemTime;

const CARD_W: f32 = 120.0;
const CARD_H: f32 = 184.0;
const ROTATE_SECS: f32 = 0.2;
const RECENT_PER_PAGE: usize = 4;
const RECENT_THUMB_PX: u32 = 320;
const RECOVERY_CARD_W: f32 = 170.0;
const RECOVERY_GAP: f32 = 12.0;

/// Одна копия для восстановления: файл копии, путь исходной работы и метка запуска.
#[derive(Clone)]
pub struct RecoveryEntry {
    pub file: PathBuf,
    pub original: String,
    pub size: [u32; 2],
    pub modified: Option<SystemTime>,
    pub session: String,
}

impl RecoveryEntry {
    /// Подпись под миниатюрой: имя исходного файла или «работа без имени».
    pub fn title(&self) -> String {
        if self.original.is_empty() {
            tr("Несохранённая работа").to_string()
        } else {
            Path::new(&self.original)
                .file_name()
                .map_or_else(|| self.original.clone(), |n| n.to_string_lossy().into_owned())
        }
    }
}

/// Что выбрали в полосе копий для восстановления.
pub enum RecoveryAction {
    None,
    Restore(usize),
    Delete(usize),
}

/// Нижняя полоса стартовой страницы: все копии для восстановления миниатюрами
/// в один ряд. Лента прокручивается колесом и перетаскиванием; одиночный щелчок
/// выделяет, двойной — восстанавливает, крестик при наведении удаляет копию.
pub struct RecoveryStrip {
    tx: mpsc::Sender<(PathBuf, Option<egui::ColorImage>)>,
    rx: mpsc::Receiver<(PathBuf, Option<egui::ColorImage>)>,
    thumbs: HashMap<PathBuf, Option<egui::TextureHandle>>,
    requested: HashSet<PathBuf>,
    selected: Option<PathBuf>,
    scroll: f32,
    target: f32,
    drag: Option<(f32, f32)>,
}

impl Default for RecoveryStrip {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            tx,
            rx,
            thumbs: HashMap::new(),
            requested: HashSet::new(),
            selected: None,
            scroll: 0.0,
            target: 0.0,
            drag: None,
        }
    }
}

impl RecoveryStrip {
    fn request(&mut self, path: &Path) {
        if !self.requested.insert(path.to_path_buf()) {
            return;
        }
        let tx = self.tx.clone();
        let p = path.to_path_buf();
        std::thread::spawn(move || {
            let img = std::fs::metadata(&p).ok().and_then(|m| {
                let mtime = m.modified().unwrap_or(SystemTime::UNIX_EPOCH).duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                std::panic::catch_unwind(|| crate::file_viewer::load_thumb_px(&p, mtime, m.len(), RECENT_THUMB_PX))
                    .ok()
                    .flatten()
            });
            let _ = tx.send((p, img));
        });
    }

    /// Забыть миниатюру удалённой копии.
    pub fn forget(&mut self, path: &Path) {
        self.thumbs.remove(path);
        self.requested.remove(path);
        if self.selected.as_deref() == Some(path) {
            self.selected = None;
        }
    }

    pub fn ui(&mut self, ctx: &egui::Context, ui: &mut Ui, rect: Rect, entries: &[RecoveryEntry]) -> RecoveryAction {
        while let Ok((p, img)) = self.rx.try_recv() {
            if let Some(img) = img {
                let name = format!("recovery_thumb_{}", self.thumbs.len());
                let tex = ctx.load_texture(name, img, egui::TextureOptions::LINEAR);
                self.thumbs.insert(p, Some(tex));
            } else {
                self.thumbs.insert(p, None);
            }
            ctx.request_repaint();
        }
        if entries.is_empty() || rect.height() < 96.0 {
            return RecoveryAction::None;
        }

        let heading = Rect::from_min_max(rect.min, egui::pos2(rect.right(), rect.top() + 22.0));
        let area = Rect::from_min_max(
            egui::pos2(rect.left(), heading.bottom() + 4.0),
            egui::pos2(rect.right(), rect.bottom()),
        );
        let painter = ui.painter().with_clip_rect(area);
        ui.painter().with_clip_rect(rect).text(
            heading.left_top() + Vec2::new(2.0, 0.0),
            Align2::LEFT_TOP,
            tr("Копии для восстановления"),
            FontId::proportional(13.0),
            sai_ui::dim(),
        );

        let card_w = RECOVERY_CARD_W;
        let total = entries.len() as f32 * (card_w + RECOVERY_GAP) - RECOVERY_GAP;
        let max_scroll = (total - area.width()).max(0.0);
        self.target = self.target.clamp(0.0, max_scroll);
        if (self.target - self.scroll).abs() > 0.01 {
            self.scroll += (self.target - self.scroll) * 0.24;
            if (self.target - self.scroll).abs() < 0.01 {
                self.scroll = self.target;
            }
            ctx.request_repaint();
        }

        let (pressed, down, released, pointer) = ui.input(|i| {
            (
                i.pointer.primary_pressed(),
                i.pointer.primary_down(),
                i.pointer.primary_released(),
                i.pointer.interact_pos().unwrap_or(egui::Pos2::ZERO),
            )
        });
        if pressed && area.contains(pointer) {
            self.drag = Some((self.scroll, pointer.x));
        }
        if let Some((start, x0)) = self.drag {
            if down {
                self.scroll = (start - (pointer.x - x0)).clamp(0.0, max_scroll);
                self.target = self.scroll;
                ctx.request_repaint();
            } else if released {
                self.drag = None;
            }
        }
        if area.contains(pointer) && max_scroll > 0.0 {
            let delta = ui.input(|i| i.raw_scroll_delta.x + i.raw_scroll_delta.y);
            if delta.abs() > 0.5 {
                self.target = (self.target + delta * 0.6).clamp(0.0, max_scroll);
                ctx.request_repaint();
            }
        }

        let mut action = RecoveryAction::None;
        let thumb_h = (area.height() - 28.0).max(48.0);
        for (i, entry) in entries.iter().enumerate() {
            let left = area.left() + i as f32 * (card_w + RECOVERY_GAP) - self.scroll;
            if left > area.right() || left + card_w < area.left() {
                continue;
            }
            let slot = Rect::from_min_size(egui::pos2(left, area.top()), Vec2::new(card_w, area.height()));
            if !self.thumbs.contains_key(&entry.file) {
                self.request(&entry.file);
            }
            let resp = ui.interact(slot, ui.id().with(("recovery", i)), Sense::click());
            let over_close = resp.hovered() && pointer.x > slot.right() - 24.0 && pointer.y < slot.top() + 24.0;
            if resp.hovered() && !over_close {
                let path = if entry.original.is_empty() { tr("Несохранённая работа").to_string() } else { entry.original.clone() };
                resp.clone().on_hover_text(format!("{} ×2\n{}\n{}×{} px", tr("Восстановить"), path, entry.size[0], entry.size[1]));
            }
            if resp.double_clicked() && !over_close {
                action = RecoveryAction::Restore(i);
            } else if resp.clicked() && !over_close {
                self.selected = Some(entry.file.clone());
            }

            let tex = self.thumbs.get(&entry.file).and_then(|t| t.as_ref());
            let max_w = card_w - 16.0;
            let max_h = (thumb_h - 20.0).max(36.0);
            let mut w = max_h;
            let mut h = max_h;
            if let Some(tex) = tex {
                let size = tex.size_vec2();
                if size.x > 0.0 && size.y > 0.0 {
                    let s = (max_w / size.x).min(max_h / size.y);
                    w = size.x * s;
                    h = size.y * s;
                }
            }
            let paper = Rect::from_min_size(
                egui::pos2(slot.center().x - w * 0.5, area.top() + 4.0),
                Vec2::new(w, h),
            );
            for (off, alpha) in [(4.0, 18), (3.0, 24), (2.0, 32)] {
                painter.rect_filled(
                    paper.translate(Vec2::new(1.0, off)),
                    Rounding::same(2.0),
                    Color32::from_black_alpha(if sai_ui::is_dark() { alpha } else { alpha / 2 }),
                );
            }
            painter.rect_filled(paper, Rounding::same(2.0), Color32::WHITE);
            if let Some(tex) = tex {
                painter.image(tex.id(), paper.shrink(1.0), Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
            } else {
                painter.rect_filled(paper.shrink(2.0), Rounding::same(1.0), sai_ui::gray(226));
            }
            painter.rect_stroke(
                paper,
                Rounding::same(2.0),
                Stroke::new(
                    if resp.hovered() || self.selected.as_ref() == Some(&entry.file) { 2.0_f32 } else { 1.0 },
                    if resp.hovered() || self.selected.as_ref() == Some(&entry.file) { sai_ui::select_edge() } else { sai_ui::border() },
                ),
            );

            // Крестик удаления — только при наведении, чтобы не спорить с миниатюрой.
            if resp.hovered() {
                let c = slot.right_top() + Vec2::new(-11.0, 11.0);
                let close = Rect::from_center_size(c, Vec2::splat(18.0));
                let cr = ui.interact(close, ui.id().with(("recovery_del", i)), Sense::click());
                ui.painter().circle_filled(c, 7.0, Color32::from_black_alpha(150));
                let s = Stroke::new(1.2, Color32::WHITE);
                ui.painter().line_segment([c + Vec2::new(-3.0, -3.0), c + Vec2::new(3.0, 3.0)], s);
                ui.painter().line_segment([c + Vec2::new(-3.0, 3.0), c + Vec2::new(3.0, -3.0)], s);
                if cr.clicked() {
                    action = RecoveryAction::Delete(i);
                }
            }

            let room = ((card_w - 10.0) / 6.8).floor().max(3.0) as usize;
            let title = elide(&entry.title(), room);
            let text_rect = Rect::from_min_size(
                egui::pos2(slot.left() + 5.0, paper.bottom() + 5.0),
                Vec2::new(card_w - 10.0, 15.0),
            );
            ui.painter().with_clip_rect(text_rect.intersect(area)).text(
                text_rect.center_top(),
                Align2::CENTER_TOP,
                title,
                FontId::proportional(11.0),
                sai_ui::ink(),
            );
        }
        action
    }
}

/// Обрезать подпись по ширине места, сохранив расширение (как у недавних работ).
fn elide(full: &str, room: usize) -> String {
    if full.chars().count() <= room {
        return full.to_string();
    }
    let ext = Path::new(full).extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    let stem = full.strip_suffix(&format!(".{ext}")).unwrap_or(full);
    let keep = room.saturating_sub(ext.chars().count() + 2).max(1);
    let mut s: String = stem.chars().take(keep).collect();
    s.push('…');
    if !ext.is_empty() {
        s.push('.');
        s.push_str(&ext);
    }
    s
}

/// Полоса «недавние работы» под окном нового холста. Миниатюры считаются в фоне,
/// страницы листаются перетаскиванием, колесом и точками; щелчок открывает файл.
pub struct RecentWorks {
    tx: mpsc::Sender<(PathBuf, Option<egui::ColorImage>)>,
    rx: mpsc::Receiver<(PathBuf, Option<egui::ColorImage>)>,
    thumbs: HashMap<PathBuf, Option<egui::TextureHandle>>,
    requested: HashSet<PathBuf>,
    page: f32,
    target: f32,
    drag: Option<(f32, f32)>,
    selected: Option<PathBuf>,
}

impl Default for RecentWorks {
    fn default() -> Self {
        let (tx, rx) = mpsc::channel();
        Self { tx, rx, thumbs: HashMap::new(), requested: HashSet::new(), page: 0.0, target: 0.0, drag: None, selected: None }
    }
}

impl RecentWorks {
    fn request(&mut self, path: &Path) {
        if !self.requested.insert(path.to_path_buf()) {
            return;
        }
        let tx = self.tx.clone();
        let p = path.to_path_buf();
        std::thread::spawn(move || {
            let img = std::fs::metadata(&p).ok().and_then(|m| {
                let mtime = m.modified().unwrap_or(SystemTime::UNIX_EPOCH).duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                std::panic::catch_unwind(|| crate::file_viewer::load_thumb_px(&p, mtime, m.len(), RECENT_THUMB_PX))
                    .ok()
                    .flatten()
            });
            let _ = tx.send((p, img));
        });
    }

    pub fn ui(&mut self, ctx: &egui::Context, ui: &mut Ui, rect: Rect, paths: &[PathBuf]) -> Option<PathBuf> {
        while let Ok((p, img)) = self.rx.try_recv() {
            if let Some(img) = img {
                let name = format!("recent_thumb_{}", self.thumbs.len());
                let tex = ctx.load_texture(name, img, egui::TextureOptions::LINEAR);
                self.thumbs.insert(p, Some(tex));
            } else {
                self.thumbs.insert(p, None);
            }
            ctx.request_repaint();
        }
        let list: Vec<PathBuf> = paths.iter().filter(|p| p.exists()).cloned().take(24).collect();
        if list.is_empty() || rect.height() < 150.0 {
            return None;
        }
        let pages = list.len().div_ceil(RECENT_PER_PAGE).max(1);
        self.target = self.target.clamp(0.0, (pages - 1) as f32);
        if (self.target - self.page).abs() > 0.001 {
            self.page += (self.target - self.page) * 0.22;
            if (self.target - self.page).abs() < 0.001 {
                self.page = self.target;
            }
            ctx.request_repaint();
        }
        let heading = Rect::from_min_max(rect.min, egui::pos2(rect.right(), rect.top() + 22.0));
        let area = Rect::from_min_max(egui::pos2(rect.left(), heading.bottom() + 4.0), egui::pos2(rect.right(), rect.bottom() - 18.0));
        let painter = ui.painter().with_clip_rect(area);
        let chrome = ui.painter().with_clip_rect(rect);
        chrome.text(
            heading.left_top() + Vec2::new(2.0, 0.0),
            Align2::LEFT_TOP,
            tr("最近编辑"),
            FontId::proportional(13.0),
            sai_ui::dim(),
        );
        let page_w = area.width();
        let slot_w = page_w / RECENT_PER_PAGE as f32;
        let thumb_h = (area.height() * 0.96).clamp(100.0, 340.0);
        let mut picked = None;
        let mut hovered_any = false;

        // Перетаскивание: страница следует за пальцем/мышью без рывка, отпускание — доводка.
        let (pressed, down, released, pointer) = ui.input(|i| {
            (
                i.pointer.primary_pressed(),
                i.pointer.primary_down(),
                i.pointer.primary_released(),
                i.pointer.interact_pos().unwrap_or(egui::Pos2::ZERO),
            )
        });
        if pressed && area.contains(pointer) {
            self.drag = Some((self.page, pointer.x));
        }
        if let Some((start, x0)) = self.drag {
            if down {
                self.page = (start - (pointer.x - x0) / page_w).clamp(0.0, (pages - 1) as f32);
                self.target = self.page;
                ctx.request_repaint();
            } else if released {
                self.target = self.page.round().clamp(0.0, (pages - 1) as f32);
                self.drag = None;
            }
        }
        if area.contains(pointer) && pages > 1 {
            let dx = ui.input(|i| i.raw_scroll_delta.x + i.smooth_scroll_delta.x);
            if dx.abs() > 1.0 {
                self.target = (self.target + dx.signum()).clamp(0.0, (pages - 1) as f32);
                ctx.request_repaint();
            }
        }

        for page in 0..pages {
            for i in 0..RECENT_PER_PAGE {
                let Some(path) = list.get(page * RECENT_PER_PAGE + i) else { break };
                let slot = Rect::from_min_size(
                    egui::pos2(area.left() + page as f32 * page_w + i as f32 * slot_w, area.top()),
                    Vec2::new(slot_w, area.height()),
                );
                if !slot.intersects(area) || slot.left() >= area.right() - 1.0 {
                    continue;
                }
                if !self.thumbs.contains_key(path) {
                    self.request(path);
                }
                let resp = ui.interact(slot, ui.id().with(("recent", page, i)), Sense::click());
                if resp.hovered() {
                    hovered_any = true;
                }
                let label = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
                let resp = resp.on_hover_text(label.clone());
                if resp.clicked() {
                    self.selected = Some(path.clone());
                }
                if resp.double_clicked() {
                    picked = Some(path.clone());
                }
                let tex = self.thumbs.get(path).and_then(|t| t.as_ref());
                let max_w = slot.width() - 18.0;
                let max_h = (thumb_h - 24.0).max(40.0);
                let mut w = max_h;
                let mut h = max_h;
                if let Some(tex) = tex {
                    let size = tex.size_vec2();
                    if size.x > 0.0 && size.y > 0.0 {
                        let s = (max_w / size.x).min(max_h / size.y);
                        w = size.x * s;
                        h = size.y * s;
                    }
                }
                let paper = Rect::from_min_size(
                    egui::pos2(slot.center().x - w * 0.5, area.top() + 8.0),
                    Vec2::new(w, h),
                );
                // Мягкая тень под миниатюрой: несколько смещённых слоёв, без размытия кадра.
                for (off, alpha) in [(4.0, 18), (3.0, 24), (2.0, 32)] {
                    painter.rect_filled(
                        paper.translate(Vec2::new(1.0, off)),
                        Rounding::same(2.0),
                        Color32::from_black_alpha(if sai_ui::is_dark() { alpha } else { alpha / 2 }),
                    );
                }
                painter.rect_filled(paper, Rounding::same(2.0), Color32::WHITE);
                if let Some(tex) = tex {
                    painter.image(tex.id(), paper.shrink(1.0), Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                } else {
                    painter.rect_filled(paper.shrink(2.0), Rounding::same(1.0), sai_ui::gray(226));
                }
                let selected = self.selected.as_ref().is_some_and(|p| p == path);
                painter.rect_stroke(
                    paper,
                    Rounding::same(2.0),
                    Stroke::new(
                        if selected || resp.hovered() { 2.0_f32 } else { 1.0 },
                        if selected {
                            sai_ui::select_edge()
                        } else if resp.hovered() {
                            sai_ui::border()
                        } else {
                            sai_ui::border()
                        },
                    ),
                );

                // Подпись — имя документа с расширением, по центру под миниатюрой.
                let full = path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
                let room = ((slot.width() - 10.0) / 6.8).floor().max(3.0) as usize;
                let title = if full.chars().count() <= room {
                    full
                } else {
                    let ext = path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
                    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                    let keep = room.saturating_sub(ext.chars().count() + 2).max(1);
                    let mut s: String = stem.chars().take(keep).collect();
                    s.push('…');
                    if !ext.is_empty() {
                        s.push('.');
                        s.push_str(&ext);
                    }
                    s
                };
                let text_rect = Rect::from_min_size(
                    egui::pos2(slot.left() + 5.0, paper.bottom() + 5.0),
                    Vec2::new(slot.width() - 10.0, 15.0),
                );
                ui.painter().with_clip_rect(text_rect.intersect(area)).text(
                    text_rect.center_top(),
                    Align2::CENTER_TOP,
                    title,
                    FontId::proportional(11.0),
                    sai_ui::ink(),
                );
            }
        }
        let _ = hovered_any;

        if pages > 1 {
            let dots_y = rect.bottom() - 6.0;
            let total_w = pages as f32 * 18.0;
            for p in 0..pages {
                let active = (self.target.round() as usize) == p;
                let w = if active { 18.0 } else { 7.0 };
                let center = egui::pos2(rect.center().x - total_w * 0.5 + p as f32 * 18.0 + 9.0, dots_y);
                let dot = Rect::from_center_size(center, Vec2::new(w, 7.0));
                let r = ui.interact(dot.expand(4.0), ui.id().with(("recent_dot", p)), Sense::click());
                chrome.rect_filled(
                    dot,
                    Rounding::same(3.5),
                    if active { sai_ui::select_edge() } else { sai_ui::dim() },
                );
                if r.clicked() {
                    self.target = p as f32;
                    ctx.request_repaint();
                }
            }
        }
        picked
    }
}

impl PaintApp {
    /// Модальное окно «Новый холст». При `startup_new` его нельзя закрыть:
    /// пока холст не выбран, документа нет.
    pub(crate) fn new_canvas_window(&mut self, ctx: &egui::Context) {
        if !self.show_new {
            return;
        }
        if !self.startup_new && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.show_new = false;
            return;
        }

        // Затемнение нужно только поверх готового холста. На стартовом экране
        // «новый холст» и недавние работы — одна страница, затемнять нечего.
        let screen = ctx.screen_rect();
        if !self.startup_new {
            egui::Area::new(egui::Id::new("new_canvas_scrim"))
                .order(Order::Middle)
                .fixed_pos(screen.min)
                .show(ctx, |ui| {
                    ui.set_clip_rect(screen);
                    let rect = Rect::from_min_size(screen.min, screen.size());
                    let _ = ui.interact(rect, ui.id().with("block"), Sense::click_and_drag());
                    let alpha = if sai_ui::is_dark() { 130 } else { 60 };
                    ui.painter().rect_filled(rect, 0.0, Color32::from_black_alpha(alpha));
                });
        }

        let frame = if self.startup_new {
            // Стартовый экран: без панели-подложки, чтобы карточки и недавние
            // работы читались как один лист.
            egui::Frame::none().inner_margin(egui::Margin::same(16.0))
        } else {
            egui::Frame::none()
                .fill(sai_ui::panel())
                .stroke(Stroke::new(1.0_f32, sai_ui::border()))
                .rounding(Rounding::same(4.0))
                // Чёткая маленькая тень без размытия — как у панели C3.
                .shadow(egui::epaint::Shadow {
                    offset: Vec2::new(2.0, 3.0),
                    blur: 0.0,
                    spread: 0.0,
                    color: Color32::from_black_alpha(if sai_ui::is_dark() { 90 } else { 45 }),
                })
                .inner_margin(egui::Margin::same(16.0))
        };
        // Ширина по числу карточек: 4 → 510 px контента (542 px окно).
        // Больше четырёх — горизонтальная прокрутка при максимальной ширине.
        let cards = self.canvas_presets.len();
        let win_w = (CARD_W * cards as f32 + 10.0 * cards.saturating_sub(1) as f32).clamp(430.0, 648.0);
        // `screen_rect` может быть размером всего монитора; окно держим по центру
        // именно окна приложения, иначе на широком экране оно уезжает за край.
        let avail_w = ctx.available_rect().width().min(screen.width());
        let left = screen.left() + ((avail_w - win_w) * 0.5).max(0.0);
        egui::Window::new("new_canvas_card")
            .id(egui::Id::new("new_canvas_card"))
            .title_bar(false)
            .collapsible(false)
            .resizable(false)
            .order(Order::Foreground)
            .fixed_pos(egui::pos2(left, screen.top() + 44.0))
            .frame(frame)
            .max_width(win_w)
            .min_width(win_w)
            .show(ctx, |ui| self.new_canvas_body(ui, win_w));
    }

    /// Текущий угол бумаги: 0° или 90° с анимацией между ними.
    fn new_canvas_angle(&self) -> f32 {
        if self.new_rot >= 1.0 {
            return self.new_rot_target;
        }
        let t = smooth(self.new_rot);
        self.new_rot_start + (self.new_rot_target - self.new_rot_start) * t
    }

    /// Остановить поворот в конечном положении (без продолжения анимации).
    fn finish_new_rotation(&mut self) {
        self.new_rot = 1.0;
        self.new_rot_start = self.new_rot_target;
        self.new_rot_from = self.new_size;
    }

    fn new_canvas_body(&mut self, ui: &mut Ui, win_w: f32) {
        // Фиксируем ширину до раскладки: иначе окно с горизонтальной прокруткой
        // сначала считается нулевой ширины и «CENTER_TOP» ставит его вправо.
        ui.set_width(win_w);
        if self.new_rot < 1.0 {
            let dt = ui.input(|i| i.unstable_dt).clamp(0.0, 0.05);
            self.new_rot = (self.new_rot + dt / ROTATE_SECS).min(1.0);
            if self.new_rot >= 1.0 {
                self.finish_new_rotation();
            }
            ui.ctx().request_repaint();
        }

        let animating = self.new_rot < 1.0;
        let angle = self.new_canvas_angle();

        ui.horizontal(|ui| {
            ui.label(
                egui::RichText::new(tr("Новый холст"))
                    .font(FontId::proportional(15.0))
                    .strong()
                    .color(sai_ui::ink()),
            );
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                // Шеврон C3: панель параметров выезжает слева от кнопки.
                let chevron = if self.new_opts_open { "›" } else { "‹" };
                if ui
                    .add(egui::Button::new(egui::RichText::new(chevron).size(17.0)).frame(false).min_size(Vec2::new(26.0, 26.0)))
                    .on_hover_text(tr("Параметры холста"))
                    .clicked()
                {
                    self.new_opts_open = !self.new_opts_open;
                    if !self.new_opts_open {
                        self.new_size_open = false;
                    }
                }
                if self.new_opts_open {
                    if ui
                        .add(egui::Button::new(tr("添加尺寸")).min_size(Vec2::new(78.0, 26.0)))
                        .clicked()
                    {
                        self.new_size_open = !self.new_size_open;
                    }
                    let mut rotated = self.new_rotated;
                    if ui.checkbox(&mut rotated, tr("旋转 90°")).changed() {
                        self.rotate_new_canvas();
                    }
                }
            });
        });

        if self.new_opts_open && self.new_size_open {
            self.new_canvas_size_panel(ui);
        }

        ui.add_space(10.0);
        let presets = self.canvas_presets.clone();
        let mut pick: Option<usize> = None;
        egui::ScrollArea::horizontal()
            .id_salt("new_canvas_cards")
            .max_height(CARD_H + 8.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    for (i, (name, w, h)) in presets.iter().enumerate() {
                        let selected = self.preset_sel == Some(i);
                        let (rect, resp) = ui.allocate_exact_size(Vec2::new(CARD_W, CARD_H), Sense::click());
                        draw_card(ui, rect, *w, *h, name, selected, angle);
                        if resp
                            .on_hover_text(format!("{name} — {w}×{h} px"))
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .clicked()
                        {
                            pick = Some(i);
                        }
                    }
                });
            });
        if let Some(i) = pick {
            if let Some((_, w, h)) = self.canvas_presets.get(i).cloned() {
                self.finish_new_rotation();
                self.preset_sel = Some(i);
                self.new_size = if self.new_rotated { [h, w] } else { [w, h] };
                self.finish_new_rotation();
            }
        }

        ui.add_space(4.0);
        let [shown_w, shown_h] = if animating { self.new_rot_from } else { self.new_size };
        ui.vertical_centered(|ui| {
            ui.label(
                egui::RichText::new(format!("{shown_w} × {shown_h} px"))
                    .small()
                    .color(sai_ui::dim()),
            );
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.label(tr("画布纹理"));
            let names = self.paper_names.get_or_insert_with(paint_core::paper::names).clone();
            let shown = if self.new_paper.is_empty() {
                tr("[ Нет ]").to_string()
            } else {
                self.new_paper.clone()
            };
            egui::ComboBox::from_id_salt("new_canvas_paper")
                .selected_text(shown)
                .width(184.0)
                .show_ui(ui, |ui| {
                    if ui.selectable_label(self.new_paper.is_empty(), tr("[ Нет ]")).clicked() {
                        self.new_paper.clear();
                    }
                    for name in &names {
                        if ui.selectable_label(self.new_paper == *name, name).clicked() {
                            self.new_paper = name.clone();
                        }
                    }
                });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let button = egui::Button::new(egui::RichText::new(tr("Создать холст")).color(Color32::WHITE).size(12.0))
                    .fill(sai_ui::select_edge())
                    .min_size(Vec2::new(96.0, 26.0));
                if ui.add(button).clicked() {
                    self.create_new_canvas();
                }
                if !self.startup_new && ui.button(tr("Отмена")).clicked() {
                    self.show_new = false;
                }
            });
        });
    }

    /// Панель «添加尺寸» из правого меню C3: имя, ширина, высота, добавить.
    fn new_canvas_size_panel(&mut self, ui: &mut Ui) {
        ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
            egui::Frame::none()
                .fill(sai_ui::gray(if sai_ui::is_dark() { 58 } else { 250 }))
                .stroke(Stroke::new(1.0, sai_ui::border()))
                .rounding(Rounding::same(4.0))
                .inner_margin(egui::Margin::same(10.0))
                .show(ui, |ui| {
                    ui.set_width(280.0);
                    ui.horizontal(|ui| {
                        ui.label(tr("预设名"));
                        ui.add(egui::TextEdit::singleline(&mut self.new_preset_name).desired_width(150.0));
                    });
                    let before = self.new_size;
                    ui.horizontal(|ui| {
                        ui.label(tr("Ширина:"));
                        ui.add(
                            egui::DragValue::new(&mut self.new_size[0])
                                .range(1..=MAX_SIDE)
                                .suffix(" px")
                                .speed(1.0),
                        );
                    });
                    ui.horizontal(|ui| {
                        ui.label(tr("Высота:"));
                        ui.add(
                            egui::DragValue::new(&mut self.new_size[1])
                                .range(1..=MAX_SIDE)
                                .suffix(" px")
                                .speed(1.0),
                        );
                    });
                    if self.new_size != before {
                        self.preset_sel = None;
                        self.new_rotated = false;
                        self.new_rot = 1.0;
                        self.new_rot_start = 0.0;
                        self.new_rot_target = 0.0;
                        self.new_rot_from = self.new_size;
                    }
                    ui.horizontal(|ui| {
                        let name = if self.new_preset_name.trim().is_empty() {
                            format!("{} × {}", self.new_size[0], self.new_size[1])
                        } else {
                            self.new_preset_name.trim().to_string()
                        };
                        if ui.add(egui::Button::new(tr("添加到预设")).min_size(Vec2::new(120.0, 26.0))).clicked() {
                            let [w, h] = self.new_size;
                            self.canvas_presets.push((name, w, h));
                            self.preset_sel = Some(self.canvas_presets.len() - 1);
                            self.save_settings();
                            self.new_preset_name.clear();
                            self.new_size_open = false;
                        }
                        if ui.button(tr("Закрыть")).clicked() {
                            self.new_size_open = false;
                        }
                    });
                });
        });
    }

    /// Поворот всех карточек C3: лист крутится, размеры меняются местами.
    fn rotate_new_canvas(&mut self) {
        let current = self.new_canvas_angle();
        let old_size = self.new_size;
        self.new_rot_start = current;
        self.new_rotated = !self.new_rotated;
        self.new_rot_target = if self.new_rotated { 90.0 } else { 0.0 };
        if let Some(i) = self.preset_sel {
            if let Some((_, w, h)) = self.canvas_presets.get(i).cloned() {
                self.new_size = if self.new_rotated { [h, w] } else { [w, h] };
            }
        } else {
            self.new_size = [self.new_size[1], self.new_size[0]];
        }
        self.new_rot_from = old_size;
        self.new_rot = 0.0;
    }

    fn create_new_canvas(&mut self) {
        let [w, h] = self.new_size;
        if !self.shows(w, h) {
            return;
        }
        if self.startup_new {
            // Стартовый холст 1×1 — заглушка, а не вкладка: не тащим её в список.
            self.new_canvas_in_place(w, h);
        } else {
            self.new_canvas(w, h);
        }
        if !self.new_paper.is_empty() {
            if let Some(layer) = self.doc.layers.get_mut(0) {
                layer.paper = Some(paint_core::paper::Paper::new(&self.new_paper, 15, 100, 0));
            }
            self.invalidate_all();
        }
        self.new_size = [w, h];
        self.new_rot = 1.0;
        self.new_rot_from = self.new_size;
        self.show_new = false;
        self.startup_new = false;
        self.fit_pending = true;
        self.dirty = false;
        self.save_settings();
    }
}

/// Карточка заготовки C3: лист в пропорциях холста и только название (без цифр).
fn draw_card(ui: &Ui, rect: Rect, paper_w: u32, paper_h: u32, name: &str, selected: bool, angle: f32) {
    let p = ui.painter();
    let rounding = Rounding::same(3.0);
    let shadow = Color32::from_black_alpha(if sai_ui::is_dark() { 45 } else { 20 });
    p.rect_filled(rect.translate(Vec2::new(1.0, 2.0)), rounding, shadow);
    let fill = if selected { sai_ui::select_bg() } else { sai_ui::gray(255) };
    p.rect_filled(rect, rounding, fill);
    p.rect_stroke(
        rect,
        rounding,
        Stroke::new(if selected { 2.0 } else { 1.0 }, if selected { sai_ui::select_edge() } else { sai_ui::border() }),
    );

    // Лист: вписываем пропорции в верхние 3/4 карточки, снизу остаётся подпись.
    let area = Rect::from_min_size(
        rect.min + Vec2::new(14.0, 10.0),
        Vec2::new(rect.width() - 28.0, rect.height() - 42.0),
    );
    draw_paper(p, area, paper_w, paper_h, angle, shadow);

    let name_size = if name.chars().count() > 8 { 10.0 } else { 12.0 };
    p.text(
        egui::pos2(rect.center().x, rect.bottom() - 18.0),
        Align2::CENTER_CENTER,
        name,
        FontId::proportional(name_size),
        sai_ui::ink(),
    );

    if selected {
        let c = rect.right_top() + Vec2::new(-12.0, 12.0);
        p.circle_filled(c, 6.0, sai_ui::select_edge());
        let stroke = Stroke::new(1.3, Color32::WHITE);
        p.line_segment([c + Vec2::new(-3.0, 0.0), c + Vec2::new(-1.0, 2.2)], stroke);
        p.line_segment([c + Vec2::new(-1.0, 2.2), c + Vec2::new(3.0, -2.8)], stroke);
    }
}

/// Белый лист с поворотом вокруг центра. Угол 0 — обычный прямоугольник,
/// иначе — четырёхугольник; вписываем его повёрнутую рамку в `area`.
fn draw_paper(p: &egui::Painter, area: Rect, w: u32, h: u32, angle: f32, shadow: Color32) {
    let wf = w.max(1) as f32;
    let hf = h.max(1) as f32;
    let (sin, cos) = angle.to_radians().sin_cos();
    let (ac, as_) = (cos.abs(), sin.abs());
    let scale = (area.width() / (wf * ac + hf * as_)).min(area.height() / (wf * as_ + hf * ac));
    let (pw, ph) = (wf * scale, hf * scale);
    let fill = Color32::from_gray(if sai_ui::is_dark() { 74 } else { 253 });
    let edge = sai_ui::gray(190);
    if angle.abs() < 0.01 {
        let paper = Rect::from_center_size(area.center(), Vec2::new(pw.max(8.0), ph.max(8.0)));
        p.rect_filled(paper.translate(Vec2::new(1.0, 1.0)), Rounding::same(1.0), shadow);
        p.rect_filled(paper, Rounding::same(1.0), fill);
        p.rect_stroke(paper, Rounding::same(1.0), Stroke::new(1.0, edge));
    } else {
        let rot = |v: Vec2| Vec2::new(v.x * cos - v.y * sin, v.x * sin + v.y * cos);
        let corners: Vec<egui::Pos2> = [
            Vec2::new(-pw * 0.5, -ph * 0.5),
            Vec2::new(pw * 0.5, -ph * 0.5),
            Vec2::new(pw * 0.5, ph * 0.5),
            Vec2::new(-pw * 0.5, ph * 0.5),
        ]
        .iter()
        .map(|v| area.center() + rot(*v))
        .collect();
        let shaded: Vec<egui::Pos2> = corners.iter().map(|q| *q + Vec2::new(1.0, 1.0)).collect();
        p.add(egui::Shape::convex_polygon(shaded, shadow, Stroke::NONE));
        p.add(egui::Shape::convex_polygon(corners, fill, Stroke::new(1.0, edge)));
    }
}

fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
