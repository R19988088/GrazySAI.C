//! Домашняя страница с календарём — перенос календаря Photocraft
//! (`crates/ui-egui/src/home_recent_calendar.rs`, `home_recent_ui.rs`, `canvas/start_screen.rs`).
//!
//! Слева — колонка навигации: «新建画布», «打开…», вкладки «最近» / «未保存» и лента
//! лет/месяцев. Справа — закреплённая панель поиска/формата/каталога и прокручиваемый
//! календарь: верхний ряд недавно изменённых работ, двенадцать месяцев, плавающая
//! полоса дня и большое превью по долгому нажатию. Всё оформление берёт цвета из
//! темы GrazySAI (`sai_ui`), а не из палитры Photocraft.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use eframe::egui::{
    self, Align2, Color32, ColorImage, CursorIcon, FontId, Id, Pos2, Rect, Response, Rounding, Sense, Stroke, TextureHandle, TextureOptions, Ui, Vec2, pos2, vec2,
};

use crate::i18n::tr;
use crate::sai_ui;

/// Ячейки верхнего ряда «недавно изменённых» (как в C3).
const RECENT_ROW_CELLS: usize = 7;

const CELL_GAP: f32 = 8.0;
/// Максимальный зазор между карточками на широком окне: карточки и промежутки растут,
/// но колонка контента не растягивается до самых краёв (по бокам остаются поля).
const MAX_CELL_GAP: f32 = 14.0;
const MAX_CELL: f32 = 176.0;
const MIN_CELL: f32 = 46.0;
/// Ширина сетки при исходном максимуме карточки 132 pt: с неё начинается рост карточек.
const GRID_BASE_W: f32 = 7.0 * 132.0 + 6.0 * CELL_GAP;
/// Предельная ширина колонки контента: 7 максимальных карточек и 6 максимальных зазоров.
const MAX_CONTENT_W: f32 = 7.0 * MAX_CELL + 6.0 * MAX_CELL_GAP;
const CELL_RADIUS: f32 = 10.0;
const LONG_PRESS_SECONDS: f64 = 0.45;
const CLICK_GUARD_SECONDS: f64 = 0.6;
const DATA_REFRESH: Duration = Duration::from_secs(60);
const PREVIEW_MAX_DIM: u32 = 1024;
const PREVIEW_TEXTURE_CACHE: usize = 8;
const THUMB_PX: u32 = 256;
/// Число постоянных потоков загрузки миниатюр (не больше, чем было одновременных потоков).
const MAX_CONCURRENT_THUMBS: usize = 6;
/// Очереди миниатюр: сначала обложки видимых ячеек, затем полосы стопок.
const MAX_PENDING_HIGH_THUMBS: usize = 96;
const MAX_PENDING_LOW_THUMBS: usize = 24;
/// Предел кэша текстур (256×256 RGBA ≈ 256 КБ на текстуру): лишние старые выгружаются.
const MAX_CACHED_THUMBS: usize = 256;

const RAIL_W: f32 = 170.0;
const RAIL_PAD_X: f32 = 36.0;
const RAIL_PAD_Y: f32 = 54.0;

/// Окно «Открыть» (弹窗 выбора最近的缩略图): сетка миниатюр по 4 в ряд.
const PICKER_COLS: usize = 4;
const PICKER_GAP: f32 = 12.0;
const PICKER_PAD: f32 = 18.0;
const PICKER_RAIL_W: f32 = 168.0;
const PICKER_RAIL_GAP: f32 = 22.0;
const PICKER_MAX_CELL: f32 = 196.0;
const PICKER_MIN_CELL: f32 = 48.0;

/// Плавающая полоса дня (геометрия и пружины — как в Photocraft/C3).
const STRIP_ITEM_W: f32 = 92.0;
const STRIP_ITEM_GAP: f32 = 8.0;
const STRIP_PADDING_X: f32 = 10.0;
const STRIP_HEIGHT: f32 = 148.0;
const STRIP_EDGE_INSET: f32 = 16.0;
const STRIP_ANCHOR_GAP: f32 = 8.0;
const STRIP_VISIBLE_ITEMS: usize = 8;
const STRIP_REVEAL_SCALE: f32 = 0.22;
const STRIP_REVEAL_RESPONSE: f32 = 0.34;
const STRIP_REVEAL_DAMPING: f32 = 0.82;
const STRIP_ITEM_RESPONSE: f32 = 0.30;
const STRIP_ITEM_DAMPING: f32 = 0.82;
const STRIP_ITEM_STAGGER: f64 = 0.035;
const STRIP_ITEM_SLIDE: f32 = 14.0;
const STRIP_SETTLE_SECONDS: f64 = 0.85;
const STRIP_CLOSE_RESPONSE: f32 = 0.30;
const STRIP_CLOSE_DAMPING: f32 = 0.90;
const STRIP_CLOSE_FADE_DELAY: f64 = 0.16;
const STRIP_CLOSE_FADE_SECONDS: f64 = 0.12;
const STRIP_CLOSE_SECONDS: f64 = 0.30;
const PREVIEW_OPEN_SECONDS: f64 = 0.24;

// ── Даты (локальные, без внешних крейтов) ────────────────────────────────────────────────

/// Локальная календарная дата (замена `chrono::NaiveDate` из Photocraft).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct HomeDate {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

impl HomeDate {
    pub fn new(year: i32, month: u32, day: u32) -> Option<Self> {
        if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
            return None;
        }
        Some(Self { year, month, day })
    }

    /// 0 — воскресенье, 6 — суббота.
    pub fn weekday_sun0(self) -> u32 {
        (days_from_civil(self.year, self.month, self.day).rem_euclid(7) as u32 + 4) % 7
    }
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => 0,
    }
}

/// Дней от 1970-01-01 до даты (алгоритм Говарда Хиннанта).
fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
    let y = y as i64 - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = ((m as i64) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> HomeDate {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    HomeDate { year: (y + i64::from(m <= 2)) as i32, month: m as u32, day: d as u32 }
}

fn utc_date_of(time: SystemTime) -> HomeDate {
    let secs = time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    civil_from_days(secs.div_euclid(86_400))
}

#[cfg(windows)]
fn local_date_of(time: SystemTime) -> HomeDate {
    use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows_sys::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
    use windows_sys::Win32::System::Time::FileTimeToSystemTime;
    let secs = time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let ticks = 116_444_736_000_000_000u64.saturating_add(secs.saturating_mul(10_000_000));
    let utc = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let mut local = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let mut st = SYSTEMTIME { wYear: 0, wMonth: 0, wDayOfWeek: 0, wDay: 0, wHour: 0, wMinute: 0, wSecond: 0, wMilliseconds: 0 };
    // SAFETY: обычные вызовы Win32 с указателями на локальные структуры.
    let ok = unsafe { FileTimeToLocalFileTime(&utc, &mut local) != 0 && FileTimeToSystemTime(&local, &mut st) != 0 };
    if ok && st.wYear > 0 {
        HomeDate { year: st.wYear as i32, month: st.wMonth as u32, day: st.wDay as u32 }
    } else {
        utc_date_of(time)
    }
}

#[cfg(unix)]
fn local_date_of(time: SystemTime) -> HomeDate {
    #[repr(C)]
    struct Tm {
        tm_sec: i32,
        tm_min: i32,
        tm_hour: i32,
        tm_mday: i32,
        tm_mon: i32,
        tm_year: i32,
        tm_wday: i32,
        tm_yday: i32,
        tm_isdst: i32,
        tm_gmtoff: i64,
        tm_zone: *const i8,
    }
    extern "C" {
        fn localtime_r(timep: *const i64, result: *mut Tm) -> *mut Tm;
    }
    let secs = time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    let mut tm = Tm {
        tm_sec: 0,
        tm_min: 0,
        tm_hour: 0,
        tm_mday: 0,
        tm_mon: 0,
        tm_year: 0,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: 0,
        tm_gmtoff: 0,
        tm_zone: std::ptr::null(),
    };
    // SAFETY: `localtime_r` пишет в переданную структуру `tm` (64-битные unix).
    let ok = unsafe { !localtime_r(&secs, &mut tm).is_null() };
    if ok {
        HomeDate { year: tm.tm_year + 1900, month: (tm.tm_mon + 1) as u32, day: tm.tm_mday as u32 }
    } else {
        utc_date_of(time)
    }
}

#[cfg(not(any(windows, unix)))]
fn local_date_of(time: SystemTime) -> HomeDate {
    utc_date_of(time)
}

fn local_today() -> HomeDate {
    local_date_of(SystemTime::now())
}

// ── Источник данных ────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SourceTab {
    #[default]
    Recent,
    Unsaved,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum SourceKind {
    #[default]
    Recent,
    Unsaved,
    Folder(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Removable {
    None,
    Recent,
    Unsaved,
}

/// Файлы, сгруппированные по локальному дню (свежие внутри дня — первыми), и месяцы с файлами.
pub struct CalendarData {
    days: BTreeMap<HomeDate, Vec<String>>,
    months: BTreeMap<(i32, u32), usize>,
    /// Все файлы источника в порядке источника (свежие первыми).
    paths: Vec<String>,
    /// Файлы с датой создания, свежие по созданию первыми (для поиска).
    dated: Vec<(HomeDate, String)>,
    /// Последние изменённые файлы независимо от даты создания — верхний ряд «最近».
    recent: Vec<String>,
    source: SourceKind,
    today: HomeDate,
}

impl CalendarData {
    fn build(paths: &[String], today: HomeDate, source: SourceKind) -> Self {
        let mut days: BTreeMap<HomeDate, Vec<String>> = BTreeMap::new();
        let mut months: BTreeMap<(i32, u32), usize> = BTreeMap::new();
        let mut dated: Vec<(HomeDate, String)> = Vec::new();
        let mut entries: Vec<(HomeDate, SystemTime, String)> = Vec::new();
        let mut missing: Vec<String> = Vec::new();
        for path in paths {
            let Some((created, modified)) = file_dates(path) else {
                missing.push(path.clone());
                continue;
            };
            entries.push((created, modified, path.clone()));
        }
        // Внутри дня обложка — самая свежая правка; верхний ряд тоже про правки.
        entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
        for (created, _, path) in &entries {
            dated.push((*created, path.clone()));
            days.entry(*created).or_default().push(path.clone());
            *months.entry((created.year, created.month)).or_default() += 1;
        }
        // Пропавшие файлы ещё занимают место в верхнем ряду (и своё меню), но без даты.
        let mut recent: Vec<String> = entries.iter().take(RECENT_ROW_CELLS).map(|(_, _, path)| path.clone()).collect();
        recent.extend(missing.into_iter().take(RECENT_ROW_CELLS.saturating_sub(recent.len())));
        dated.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        Self { days, months, paths: paths.to_vec(), dated, recent, source, today }
    }

    fn empty_message(&self) -> &'static str {
        match self.source {
            SourceKind::Folder(_) => "此文件夹中没有作品",
            SourceKind::Unsaved => "没有未保存的作品",
            SourceKind::Recent => "没有最近编辑的作品",
        }
    }

    fn removable(&self) -> Removable {
        match self.source {
            SourceKind::Recent => Removable::Recent,
            SourceKind::Unsaved => Removable::Unsaved,
            SourceKind::Folder(_) => Removable::None,
        }
    }

    /// Месяцы, которые попадают в ленту слева и в календарь, свежие первыми: все месяцы
    /// с работами плюс текущий месяц (чтобы ячейка «сегодня» и её «+» были доступны ещё
    /// до первой работы месяца). Пустые месяцы, особенно будущие, не выдумываются.
    fn feed_months(&self) -> Vec<(i32, u32)> {
        let mut months: Vec<(i32, u32)> = self.months.keys().copied().collect();
        let current = (self.today.year, self.today.month);
        if !self.months.contains_key(&current) {
            months.push(current);
        }
        months.sort_unstable_by(|a, b| b.cmp(a));
        months
    }

    /// Самый свежий месяц с настоящими работами, если он есть.
    fn newest_month_with_artwork(&self) -> Option<(i32, u32)> {
        self.months.keys().next_back().copied()
    }
}

/// Файлы, лежащие прямо в `folder` и понятные GrazySAI, свежие по изменению первыми.
/// В подпапки не заходим: календарь на целый диск слишком долго читал бы и декодировал.
fn scan_folder(folder: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut files: Vec<(SystemTime, String)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(metadata) = entry.metadata() else { continue };
        if !metadata.is_file() {
            continue;
        }
        let path = entry.path();
        let Some(extension) = path.extension().and_then(|e| e.to_str()) else { continue };
        let extension = extension.to_ascii_lowercase();
        if !is_calendar_file(&extension) {
            continue;
        }
        let Some(path) = path.to_str().map(str::to_owned) else { continue };
        files.push((metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH), path));
    }
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    files.into_iter().map(|(_, path)| path).collect()
}

/// Форматы, которые GrazySAI умеет открыть и показать миниатюрой.
fn is_calendar_file(extension: &str) -> bool {
    matches!(
        extension,
        "sai" | "sai2" | "sssp" | "psd" | "psb" | "ora" | "png" | "jpg" | "jpeg" | "bmp" | "tga" | "tif" | "tiff" | "webp" | "qoi"
    )
}

fn recent_signature(recent: &[String]) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    recent.len().hash(&mut h);
    for path in recent {
        path.hash(&mut h);
    }
    h.finish()
}

fn file_dates(path: &str) -> Option<(HomeDate, SystemTime)> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    // Календарь — архив по созданию: поздняя правка не переносит работу в новый месяц.
    // Копия может получить свежее время рождения при старом времени правки — берём
    // более раннее из двух, чтобы копия осталась в исходном месяце.
    let created = meta.created().ok().filter(|created| *created <= modified).unwrap_or(modified);
    Some((local_date_of(created), modified))
}

/// Размер карточки и зазор между карточками для доступной ширины колонки: на обычном
/// окне остаются прежние 132/8, на широком — плавно растут до 176/14 и дальше не тянутся.
fn grid_metrics(width: f32) -> (f32, f32) {
    let w = width.min(MAX_CONTENT_W);
    let t = ((w - GRID_BASE_W) / (MAX_CONTENT_W - GRID_BASE_W)).clamp(0.0, 1.0);
    let gap = CELL_GAP + (MAX_CELL_GAP - CELL_GAP) * t;
    let cell = ((w - gap * 6.0) / 7.0).clamp(MIN_CELL, MAX_CELL);
    (cell, gap)
}

/// Файлы по месяцам (свежий месяц первым, внутри месяца — свежие правки первыми).
fn picker_months(data: &CalendarData) -> Vec<((i32, u32), Vec<String>)> {
    let mut out: Vec<((i32, u32), Vec<String>)> = Vec::new();
    for (date, files) in data.days.iter().rev() {
        let key = (date.year, date.month);
        if let Some((last_key, list)) = out.last_mut() {
            if *last_key == key {
                list.extend(files.iter().cloned());
                continue;
            }
        }
        out.push((key, files.clone()));
    }
    out
}

/// Геометрия сетки окна «Открыть»: ровно 4 колонки, квадратные ячейки, блок по центру.
#[derive(Clone, Copy)]
struct PickerGrid {
    dx: f32,
    width: f32,
    cell: f32,
    gap: f32,
}

impl PickerGrid {
    fn new(width: f32) -> Self {
        let gap = PICKER_GAP;
        let cell = ((width - gap * (PICKER_COLS - 1) as f32) / PICKER_COLS as f32).clamp(PICKER_MIN_CELL, PICKER_MAX_CELL);
        let total = PICKER_COLS as f32 * cell + (PICKER_COLS - 1) as f32 * gap;
        Self { dx: ((width - total) * 0.5).max(0.0), width, cell, gap }
    }

    /// Заголовок раздела («最近» / «2026年12月»), выровненный по левому краю сетки.
    fn heading(&self, ui: &mut Ui, title: &str, t: &Tokens) {
        let (rect, _) = ui.allocate_exact_size(vec2(self.width, 30.0), Sense::hover());
        ui.painter().text(pos2(rect.left() + self.dx, rect.center().y), Align2::LEFT_CENTER, title, text_font(16.0), t.text);
    }
}

/// Общие ссылки для отрисовки сетки: данные календаря, тема и выходной выбор пользователя.
struct PickerList<'a> {
    data: &'a CalendarData,
    t: &'a Tokens,
    action: &'a mut Option<HomeAction>,
}

fn alpha(color: Color32, a: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), a)
}

// ── Тема и мелкие помощники рисования ──────────────────────────────────────────────────

struct Tokens {
    card: Color32,
    card_border: Color32,
    field: Color32,
    field_border: Color32,
    hover: Color32,
    text: Color32,
    text_dim: Color32,
    accent: Color32,
    accent_soft: Color32,
    separator: Color32,
}

impl Tokens {
    fn get() -> Self {
        Self {
            card: sai_ui::panel(),
            card_border: sai_ui::border(),
            field: sai_ui::gray(255),
            field_border: sai_ui::border(),
            hover: sai_ui::gray(232),
            text: sai_ui::ink(),
            text_dim: sai_ui::dim(),
            accent: sai_ui::select_edge(),
            accent_soft: sai_ui::select_bg(),
            separator: sai_ui::border(),
        }
    }
}

fn text_font(size: f32) -> FontId {
    FontId::proportional(size)
}

/// Обрезает строку многоточием по ширине `max_w` (аналог `tab_strip::elided` из Photocraft).
fn elided(painter: &egui::Painter, text: &str, size: f32, color: Color32, max_w: f32) -> Arc<egui::Galley> {
    let font = text_font(size);
    let full = painter.layout_no_wrap(text.to_owned(), font.clone(), color);
    if full.size().x <= max_w {
        return full;
    }
    let mut chars: Vec<char> = text.chars().collect();
    while !chars.is_empty() {
        chars.pop();
        let candidate = if chars.is_empty() { "…".to_owned() } else { format!("{}…", chars.iter().collect::<String>()) };
        let g = painter.layout_no_wrap(candidate, font.clone(), color);
        if g.size().x <= max_w {
            return g;
        }
    }
    painter.layout_no_wrap("…".to_owned(), font, color)
}

/// Простые векторные значки (замена lucide-иконок Photocraft), рисуются штрихами темы.
fn paint_icon(ui: &Ui, rect: Rect, name: &str, size: f32, color: Color32) {
    let p = ui.painter();
    let c = rect.center();
    let k = size / 2.0;
    let s = Stroke::new((size * 0.09).clamp(1.0, 1.7), color);
    match name {
        "clock" => {
            p.circle_stroke(c, k * 0.82, s);
            p.line_segment([c, pos2(c.x, c.y - k * 0.45)], s);
            p.line_segment([c, pos2(c.x + k * 0.34, c.y + k * 0.12)], s);
        }
        "search" => {
            p.circle_stroke(pos2(c.x - k * 0.15, c.y - k * 0.15), k * 0.55, s);
            p.line_segment([pos2(c.x + k * 0.28, c.y + k * 0.28), pos2(c.x + k * 0.8, c.y + k * 0.8)], s);
        }
        "x" => {
            p.line_segment([pos2(c.x - k * 0.55, c.y - k * 0.55), pos2(c.x + k * 0.55, c.y + k * 0.55)], s);
            p.line_segment([pos2(c.x + k * 0.55, c.y - k * 0.55), pos2(c.x - k * 0.55, c.y + k * 0.55)], s);
        }
        "file" => {
            let r = Rect::from_center_size(c, vec2(size * 0.62, size * 0.78));
            p.rect_stroke(r, Rounding::same(size * 0.1), s);
            p.line_segment([pos2(r.left() + r.width() * 0.25, r.center().y), pos2(r.right() - r.width() * 0.25, r.center().y)], s);
        }
        "folder" => {
            let r = Rect::from_center_size(pos2(c.x, c.y + k * 0.08), vec2(size * 0.9, size * 0.62));
            p.rect_stroke(r, Rounding::same(size * 0.08), s);
            p.line_segment([pos2(r.left(), r.top()), pos2(r.left() + size * 0.3, r.top())], s);
            p.line_segment([pos2(r.left() + size * 0.3, r.top()), pos2(r.left() + size * 0.42, r.top() - k * 0.22)], s);
            p.line_segment([pos2(r.left() + size * 0.42, r.top() - k * 0.22), pos2(r.left() + size * 0.72, r.top() - k * 0.22)], s);
        }
        "folder-open" => {
            paint_icon(ui, rect, "folder", size, color);
            p.line_segment([pos2(c.x - k * 0.66, c.y + k * 0.34), pos2(c.x - k * 0.44, c.y - k * 0.02)], s);
        }
        "chevron-down" => {
            p.line_segment([pos2(c.x - k * 0.55, c.y - k * 0.25), pos2(c.x, c.y + k * 0.3)], s);
            p.line_segment([pos2(c.x, c.y + k * 0.3), pos2(c.x + k * 0.55, c.y - k * 0.25)], s);
        }
        "chevron-left" => {
            p.line_segment([pos2(c.x + k * 0.25, c.y - k * 0.6), pos2(c.x - k * 0.3, c.y)], s);
            p.line_segment([pos2(c.x - k * 0.3, c.y), pos2(c.x + k * 0.25, c.y + k * 0.6)], s);
        }
        "chevron-right" => {
            p.line_segment([pos2(c.x - k * 0.25, c.y - k * 0.6), pos2(c.x + k * 0.3, c.y)], s);
            p.line_segment([pos2(c.x + k * 0.3, c.y), pos2(c.x - k * 0.25, c.y + k * 0.6)], s);
        }
        _ => {}
    }
}

/// Заливка прямоугольника текстурой со скруглением (egui 0.29: поля `RectShape` напрямую).
fn textured_rect(painter: &egui::Painter, rect: Rect, rounding: f32, tint: Color32, tex: &TextureHandle, uv: Rect) {
    let mut shape = egui::epaint::RectShape::new(rect, Rounding::same(rounding), tint, Stroke::NONE);
    shape.fill_texture_id = tex.id();
    shape.uv = uv;
    painter.add(shape);
}

// ── Форматы, поиск, подписи ─────────────────────────────────────────────────────────────

fn file_format_label(path: &str) -> &'static str {
    let extension = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    match extension.as_str() {
        "sai2" => "SAI2",
        "sai" => "SAI",
        "sssp" => "SSSP",
        "psd" | "psb" => "PSD",
        "ora" => "ORA",
        "tif" | "tiff" => "TIFF",
        "png" => "PNG",
        "jpg" | "jpeg" => "JPG",
        "webp" => "WEBP",
        "bmp" => "BMP",
        "tga" => "TGA",
        "qoi" => "QOI",
        _ => "FILE",
    }
}

/// Форматы для фильтра в панели поиска (имя и расширения).
fn supported_formats() -> Vec<(&'static str, &'static str)> {
    vec![
        ("SAI2", "sai2"),
        ("SAI", "sai"),
        ("SSSP", "sssp"),
        ("PSD", "psd, psb"),
        ("ORA", "ora"),
        ("TIFF", "tif, tiff"),
        ("PNG", "png"),
        ("JPG", "jpg, jpeg"),
        ("WEBP", "webp"),
        ("BMP", "bmp"),
        ("TGA", "tga"),
        ("QOI", "qoi"),
    ]
}

fn search_matches(path: &str, date: HomeDate, query: &str, format: Option<&str>, title: &str) -> bool {
    if let Some(format) = format {
        if !file_format_label(path).eq_ignore_ascii_case(format) {
            return false;
        }
    }
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    let name = title.to_lowercase();
    let extension = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or_default().to_ascii_lowercase();
    let format_label = file_format_label(path).to_lowercase();
    if name.contains(&query) || extension.contains(&query) || format_label.contains(&query) {
        return true;
    }
    let (year, month, day) = (date.year, date.month, date.day);
    let dates = [
        format!("{year:04}-{month:02}-{day:02}"),
        format!("{year:04}/{month:02}/{day:02}"),
        format!("{year}年{month}月{day}日"),
        format!("{month}月{day}日"),
        format!("{year:04}-{month:02}"),
        format!("{year}年{month}月"),
        format!("{year:04}/{month:02}"),
    ];
    dates.iter().any(|text| text.contains(&query))
}

const WEEKDAYS: [&str; 7] = ["日", "一", "二", "三", "四", "五", "六"];

fn month_title(year: i32, month: u32) -> String {
    format!("{year}年{month}月")
}

pub fn day_caption(date: HomeDate) -> String {
    format!("{}年{}月{}日", date.year, date.month, date.day)
}

/// Результат действия на домашней странице; main.rs выполняет его после отрисовки.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HomeAction {
    Open(String),
    Restore(String),
    RemoveRecent(String),
    ClearRecent,
    RemoveRecovery(String),
    NewCanvas,
    OpenDialog,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum RailSelection {
    #[default]
    Auto,
    Month(i32, u32),
}

#[derive(Clone, Copy)]
struct Press {
    id: Id,
    start: f64,
    pos: Pos2,
    fired: bool,
}

struct Strip {
    date: HomeDate,
    entries: Vec<String>,
    anchor: Rect,
    opened_at: f64,
    closing_at: Option<f64>,
}

fn texture_options() -> TextureOptions {
    TextureOptions {
        magnification: egui::TextureFilter::Linear,
        minification: egui::TextureFilter::Linear,
        wrap_mode: egui::TextureWrapMode::ClampToEdge,
        mipmap_mode: Some(egui::TextureFilter::Linear),
    }
}

struct ThumbJob {
    path: String,
    mtime: u64,
    len: u64,
    generation: u64,
    ctx: egui::Context,
}

struct ThumbQueueState {
    high: VecDeque<ThumbJob>,
    low: VecDeque<ThumbJob>,
    alive: bool,
}

/// Постоянный пул потоков для миниатюр: поток создаётся один раз на воркер, а не на
/// каждую картинку. Обложки идут в приоритетную очередь, стопки — в фоновую.
struct ThumbPool {
    state: Mutex<ThumbQueueState>,
    wake: Condvar,
    tx: Sender<(String, Option<ColorImage>, u64)>,
}

impl ThumbPool {
    fn new(tx: Sender<(String, Option<ColorImage>, u64)>) -> Arc<Self> {
        let pool = Arc::new(Self {
            state: Mutex::new(ThumbQueueState { high: VecDeque::new(), low: VecDeque::new(), alive: true }),
            wake: Condvar::new(),
            tx,
        });
        let workers = paint_core::threads().clamp(2, MAX_CONCURRENT_THUMBS);
        for i in 0..workers {
            let pool = Arc::clone(&pool);
            let _ = std::thread::Builder::new().name(format!("home-thumb-{i}")).spawn(move || loop {
                let job = {
                    let mut guard = pool.state.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if !guard.alive {
                            return;
                        }
                        if let Some(job) = guard.high.pop_front() {
                            break job;
                        }
                        if let Some(job) = guard.low.pop_front() {
                            break job;
                        }
                        guard = pool.wake.wait(guard).unwrap_or_else(|e| e.into_inner());
                    }
                };
                let image = std::panic::catch_unwind(|| crate::file_viewer::load_thumb_px(Path::new(&job.path), job.mtime, job.len, THUMB_PX)).ok().flatten();
                let _ = pool.tx.send((job.path, image, job.generation));
                job.ctx.request_repaint();
            });
        }
        pool
    }

    /// `true`, если задача поставлена в очередь; при переполнении вызывающий повторит её позже.
    fn enqueue(&self, job: ThumbJob, high_priority: bool) -> bool {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.alive {
            return false;
        }
        let queue = if high_priority { &mut guard.high } else { &mut guard.low };
        let limit = if high_priority { MAX_PENDING_HIGH_THUMBS } else { MAX_PENDING_LOW_THUMBS };
        if queue.len() >= limit {
            return false;
        }
        queue.push_back(job);
        drop(guard);
        self.wake.notify_one();
        true
    }

    fn cancel_pending(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.high.clear();
        guard.low.clear();
    }

    fn shutdown(&self) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard.alive = false;
        guard.high.clear();
        guard.low.clear();
        drop(guard);
        self.wake.notify_all();
    }
}

/// Состояние домашней страницы: вкладка «最近/未保存», каталог, поиск, полоса дня и превью.
pub struct HomeCalendar {
    folder: String,
    /// Окно «Открыть» поверх холста: источник — только вкладки «最近/未保存», без каталога.
    picker: bool,
    folder_dirty: bool,
    folder_picking: bool,
    folder_tx: Sender<Option<String>>,
    folder_rx: Receiver<Option<String>>,
    last_dir: Option<String>,
    pub tab: SourceTab,
    data: Option<Arc<CalendarData>>,
    source: Option<SourceKind>,
    signature: Option<u64>,
    built_at: Option<Instant>,
    built_today: Option<HomeDate>,
    unsaved_titles: HashMap<String, String>,
    pub query: String,
    pub format: Option<String>,
    selected_day: Option<HomeDate>,
    press: Option<Press>,
    suppress_click_until: f64,
    preview: Option<Preview>,
    strip: Option<Strip>,
    scroll_top: bool,
    rail_selected: RailSelection,
    rail_jump: Option<RailSelection>,
    thumbs: HashMap<String, Option<TextureHandle>>,
    /// Номер последнего кадра, в котором текстура использовалась (для вытеснения из кэша).
    thumb_used: HashMap<String, u64>,
    thumb_tick: u64,
    requested: HashSet<String>,
    thumb_generation: u64,
    thumb_pool: Arc<ThumbPool>,
    thumb_rx: Receiver<(String, Option<ColorImage>, u64)>,
}

impl Drop for HomeCalendar {
    fn drop(&mut self) {
        self.thumb_pool.shutdown();
    }
}

impl Default for HomeCalendar {
    fn default() -> Self {
        let (thumb_tx, thumb_rx) = mpsc::channel();
        let thumb_pool = ThumbPool::new(thumb_tx);
        let (folder_tx, folder_rx) = mpsc::channel();
        Self {
            folder: String::new(),
            picker: false,
            folder_dirty: false,
            folder_picking: false,
            folder_tx,
            folder_rx,
            last_dir: None,
            tab: SourceTab::Recent,
            data: None,
            source: None,
            signature: None,
            built_at: None,
            built_today: None,
            unsaved_titles: HashMap::new(),
            query: String::new(),
            format: None,
            selected_day: None,
            press: None,
            suppress_click_until: 0.0,
            preview: None,
            strip: None,
            scroll_top: true,
            rail_selected: RailSelection::Auto,
            rail_jump: None,
            thumbs: HashMap::new(),
            thumb_used: HashMap::new(),
            thumb_tick: 0,
            requested: HashSet::new(),
            thumb_generation: 0,
            thumb_pool,
            thumb_rx,
        }
    }
}

impl HomeCalendar {
    pub fn folder(&self) -> &str {
        &self.folder
    }

    pub fn set_loaded_folder(&mut self, folder: String) {
        self.folder = folder;
    }

    pub fn take_folder_dirty(&mut self) -> bool {
        std::mem::take(&mut self.folder_dirty)
    }

    /// Возврат на стартовую страницу: сбросить поиск, превью и кэш миниатюр.
    pub fn reset_for_home(&mut self) {
        self.picker = false;
        self.query.clear();
        self.format = None;
        self.close_day_strip();
        self.preview = None;
        self.press = None;
        self.scroll_top = true;
        self.rail_selected = RailSelection::Auto;
        self.rail_jump = None;
        self.thumbs.clear();
        self.thumb_used.clear();
        self.requested.clear();
        self.thumb_generation = self.thumb_generation.wrapping_add(1);
        self.thumb_pool.cancel_pending();
        self.source = None;
        self.data = None;
    }

    pub fn close_overlays(&mut self) {
        self.close_day_strip();
        self.preview = None;
        self.press = None;
    }

    fn close_day_strip(&mut self) {
        self.selected_day = None;
        self.strip = None;
    }

    fn reset_source_view(&mut self) {
        self.close_day_strip();
        self.preview = None;
        self.press = None;
        self.scroll_top = true;
        self.rail_selected = RailSelection::Auto;
        self.rail_jump = None;
    }

    fn choose_tab(&mut self, tab: SourceTab) {
        let had_folder = !self.picker && !self.folder.trim().is_empty();
        if self.tab == tab && !had_folder {
            // В окне «Открыть» повторный щелчок по активной вкладке возвращает к началу списка.
            if self.picker {
                self.reset_source_view();
            }
            return;
        }
        if had_folder {
            self.folder.clear();
            self.folder_dirty = true;
        }
        self.tab = tab;
        self.reset_source_view();
    }

    fn set_folder(&mut self, folder: String) {
        if folder != self.folder {
            self.folder = folder;
            self.folder_dirty = true;
            self.folder_picking = false;
            self.reset_source_view();
        }
    }

    fn take_scroll_top(&mut self) -> bool {
        std::mem::take(&mut self.scroll_top)
    }

    /// Перестроить индекс календаря, если сменился источник/список файлов/дата или прошла минута.
    pub fn sync(&mut self, recent: &[String], recovery: &[(String, String)]) -> Arc<CalendarData> {
        while let Ok(picked) = self.folder_rx.try_recv() {
            self.folder_picking = false;
            if let Some(path) = picked {
                self.set_folder(path);
            }
        }
        self.unsaved_titles = recovery.iter().cloned().collect();
        self.last_dir = recent
            .first()
            .and_then(|p| Path::new(p).parent())
            .map(|d| d.to_string_lossy().into_owned());
        let source = if !self.picker && !self.folder.trim().is_empty() {
            SourceKind::Folder(self.folder.trim().to_owned())
        } else {
            match self.tab {
                SourceTab::Recent => SourceKind::Recent,
                SourceTab::Unsaved => SourceKind::Unsaved,
            }
        };
        let signature = Some(match &source {
            SourceKind::Recent => recent_signature(recent),
            SourceKind::Unsaved => {
                let paths: Vec<String> = recovery.iter().map(|(p, _)| p.clone()).collect();
                recent_signature(&paths)
            }
            SourceKind::Folder(_) => 0,
        });
        let today = local_today();
        let first_build = self.data.is_none();
        let source_changed = self.source.as_ref() != Some(&source);
        let stale = first_build
            || source_changed
            || self.signature != signature
            || self.built_today != Some(today)
            || self.built_at.is_none_or(|t| t.elapsed() >= DATA_REFRESH);
        if stale {
            let paths = match &source {
                SourceKind::Recent => recent.to_vec(),
                SourceKind::Unsaved => recovery.iter().map(|(p, _)| p.clone()).collect(),
                SourceKind::Folder(folder) => scan_folder(folder),
            };
            self.data = Some(Arc::new(CalendarData::build(&paths, today, source.clone())));
            self.signature = signature;
            self.built_at = Some(Instant::now());
            self.built_today = Some(today);
            self.source = Some(source);
            if source_changed || first_build {
                self.strip = None;
                self.selected_day = None;
                if source_changed && !first_build {
                    self.preview = None;
                    self.scroll_top = true;
                    self.rail_selected = RailSelection::Auto;
                    self.rail_jump = None;
                    self.press = None;
                }
            } else if let Some(strip) = self.strip.as_mut() {
                // Удаление файла из полосы дня не закрывает её: убираем только исчезнувшие
                // работы, и полоса сама становится короче под оставшееся число карточек.
                let alive: HashSet<&str> = paths.iter().map(String::as_str).collect();
                strip.entries.retain(|p| alive.contains(p.as_str()));
                if strip.entries.is_empty() {
                    self.strip = None;
                    self.selected_day = None;
                }
            }
        }
        Arc::clone(self.data.as_ref().expect("календарь построен выше"))
    }

    fn title_of(&self, path: &str) -> String {
        if let Some(title) = self.unsaved_titles.get(path) {
            if !title.is_empty() {
                return title.clone();
            }
        }
        Path::new(path).file_name().and_then(|n| n.to_str()).filter(|n| !n.is_empty()).map_or_else(|| path.to_owned(), str::to_owned)
    }

    fn pump_thumbs(&mut self, ctx: &egui::Context) {
        let opts = texture_options();
        self.thumb_tick = self.thumb_tick.wrapping_add(1);
        while let Ok((path, image, generation)) = self.thumb_rx.try_recv() {
            if generation != self.thumb_generation {
                continue;
            }
            match image {
                Some(img) => {
                    let tex = ctx.load_texture(format!("home_thumb_{path}"), img, opts);
                    self.thumbs.insert(path.clone(), Some(tex));
                }
                None => {
                    self.thumbs.insert(path.clone(), None);
                }
            }
            self.thumb_used.insert(path, self.thumb_tick);
        }
        self.trim_thumb_cache();
    }

    /// Ограничить кэш текстур: выгружаем самые давние, не использованные в текущем кадре.
    /// Видимые карточки и открытая полоса дня обновляют `thumb_used` каждый кадр и не выгружаются.
    fn trim_thumb_cache(&mut self) {
        let live = self.thumbs.values().filter(|slot| slot.is_some()).count();
        if live <= MAX_CACHED_THUMBS {
            return;
        }
        let mut stale: Vec<(u64, String)> = self
            .thumbs
            .iter()
            .filter_map(|(path, slot)| {
                if slot.is_none() {
                    return None;
                }
                let cutoff = self.thumb_tick.saturating_sub(1);
                let used = self.thumb_used.get(path).copied().unwrap_or(0);
                (used < cutoff).then(|| (used, path.clone()))
            })
            .collect();
        stale.sort_unstable_by_key(|(used, _)| *used);
        for (_, path) in stale.into_iter().take(live - MAX_CACHED_THUMBS) {
            self.thumbs.remove(&path);
            self.thumb_used.remove(&path);
            self.requested.remove(&path);
        }
    }

    fn touch_thumb(&mut self, path: &str) {
        if self.thumbs.contains_key(path) {
            self.thumb_used.insert(path.to_owned(), self.thumb_tick);
        }
    }

    /// Уже готовая текстура без постановки задачи в очередь (для полос стопки).
    fn thumb_cached(&mut self, path: &str) -> Option<TextureHandle> {
        self.touch_thumb(path);
        self.thumbs.get(path).cloned().flatten()
    }

    /// Поставить загрузку миниатюры в очередь. `high_priority` — обложки и поиск;
    /// полосы стопок идут в фоновую очередь, чтобы не задерживать основные карточки.
    fn request_thumb(&mut self, ctx: &egui::Context, path: &str, high_priority: bool) {
        if self.thumbs.contains_key(path) || self.requested.contains(path) {
            return;
        }
        let meta = match std::fs::metadata(path) {
            Ok(m) => m,
            Err(_) => {
                self.requested.insert(path.to_owned());
                self.thumbs.insert(path.to_owned(), None);
                return;
            }
        };
        let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH).duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let len = meta.len();
        let job = ThumbJob { path: path.to_owned(), mtime, len, generation: self.thumb_generation, ctx: ctx.clone() };
        if self.thumb_pool.enqueue(job, high_priority) {
            self.requested.insert(path.to_owned());
        }
    }

    /// Миниатюра для ячейки/строки: из кэша, из потока-загрузчика или запрос в фоне.
    fn thumb(&mut self, ctx: &egui::Context, path: &str) -> Option<TextureHandle> {
        if self.thumbs.contains_key(path) {
            let slot = self.thumbs.get(path).cloned().flatten();
            self.touch_thumb(path);
            return slot;
        }
        self.request_thumb(ctx, path, true);
        None
    }

    /// Фоновая загрузка полос стопки (второй и третий файлы дня).
    fn thumb_low(&mut self, ctx: &egui::Context, path: &str) {
        if self.thumbs.contains_key(path) {
            self.touch_thumb(path);
            return;
        }
        self.request_thumb(ctx, path, false);
    }

    /// Главная точка входа: рисует всю домашнюю страницу и возвращает одно действие.
    pub fn ui(&mut self, ui: &mut Ui, data: &CalendarData) -> Option<HomeAction> {
        self.pump_thumbs(ui.ctx());
        let area = ui.available_rect_before_wrap();
        ui.painter().rect_filled(area, 0.0, sai_ui::panel());
        let is_narrow = area.width() < 640.0;
        let pad_x = if is_narrow { 16.0 } else { RAIL_PAD_X };
        let pad_y = if is_narrow { 24.0 } else { RAIL_PAD_Y };
        let mut action: Option<HomeAction> = None;

        if is_narrow {
            let card_w = (area.width() - 32.0).clamp(0.0, 520.0);
            // Нижний край карточки совпадает с нижним краем окна: пустой полосы под списком нет.
            let card = Rect::from_min_max(pos2(area.center().x - card_w / 2.0, area.top() + 20.0), pos2(area.center().x + card_w / 2.0, area.bottom()));
            ui.scope_builder(egui::UiBuilder::new().max_rect(card), |ui| {
                self.actions_row(ui, card.width(), &mut action);
                ui.add_space(10.0);
                self.tabs_row(ui, card.width());
                ui.add_space(8.0);
                self.toolbar(ui, card.width(), &mut action);
                ui.add_space(12.0);
                egui::ScrollArea::vertical().id_salt("home_calendar_scroll_narrow").auto_shrink([false, false]).show(ui, |ui| {
                    self.content(ui, card.width(), data, &mut action);
                });
            });
        } else {
            // На широком окне вся композиция (колонка + контент) центрируется: по бокам
            // остаются поля, а карточки и промежутки растут, не прилипая к краям окна.
            let avail_left = area.left() + pad_x;
            let avail_right = area.right() - pad_x;
            let gap = 36.0;
            let block_w = (avail_right - avail_left).min(RAIL_W + gap + MAX_CONTENT_W);
            let block_left = avail_left + ((avail_right - avail_left) - block_w) * 0.5;
            let rail_rect = Rect::from_min_size(pos2(block_left, area.top() + pad_y), vec2(RAIL_W, (area.height() - pad_y * 2.0).max(0.0)));
            let content_rect = Rect::from_min_max(pos2(rail_rect.right() + gap, area.top() + pad_y), pos2(block_left + block_w, area.bottom()));
            ui.scope_builder(egui::UiBuilder::new().max_rect(rail_rect), |ui| {
                self.rail_ui(ui, RAIL_W, data, &mut action);
            });
            ui.scope_builder(egui::UiBuilder::new().max_rect(content_rect), |ui| {
                self.toolbar(ui, content_rect.width(), &mut action);
                ui.add_space(14.0);
                egui::ScrollArea::vertical().id_salt("home_calendar_scroll").auto_shrink([false, false]).show(ui, |ui| {
                    self.content(ui, content_rect.width(), data, &mut action);
                });
            });
        }
        action
    }

    // ── Окно «Открыть» (弹窗: недавние миниатюры, 4 в ряд, прокрутка от «最近» к месяцам) ──

    /// Подготовить состояние к показу окна «Открыть»: вкладка «最近», без поиска и каталога.
    pub fn reset_for_picker(&mut self) {
        self.picker = true;
        self.close_day_strip();
        self.preview = None;
        self.press = None;
        self.query.clear();
        self.format = None;
        self.tab = SourceTab::Recent;
        self.scroll_top = true;
        self.rail_selected = RailSelection::Auto;
        self.rail_jump = None;
    }

    /// Закрыть окно «Открыть»: вернуть домашней странице её источник (каталог/вкладку).
    pub fn leave_picker(&mut self) {
        self.picker = false;
        self.close_day_strip();
        self.preview = None;
        self.press = None;
    }

    /// Открыто ли большое превью (тогда Esc закрывает его, а не окно «Открыть»).
    pub fn preview_open(&self) -> bool {
        self.preview.is_some()
    }

    /// Содержимое окна «Открыть»: слева колонка «新建画布 / 打开… / 最近·未保存 / месяцы»,
    /// справа поиск и сетка миниатюр по 4 в ряд; прокрутка идёт от «最近» к месяцам.
    /// `size` — точный внутренний размер окна (без полей рамки): сетка всегда доходит до низа.
    pub fn picker_ui(&mut self, ui: &mut Ui, data: &CalendarData, size: Vec2) -> Option<HomeAction> {
        self.pump_thumbs(ui.ctx());
        let t = Tokens::get();
        ui.set_min_size(size);
        let area = Rect::from_min_size(ui.cursor().min, size);
        let pad = PICKER_PAD;
        // Нижнего отступа нет: прокрутка доходит до самого низа окна, без пустой полосы.
        let inner = Rect::from_min_max(pos2(area.left() + pad, area.top() + pad), pos2(area.right() - pad, area.bottom()));
        let rail_rect = Rect::from_min_size(inner.min, vec2(PICKER_RAIL_W, inner.height()));
        let content_rect = Rect::from_min_max(pos2(rail_rect.right() + PICKER_RAIL_GAP, inner.top()), inner.max);
        let mut action: Option<HomeAction> = None;
        ui.scope_builder(egui::UiBuilder::new().max_rect(rail_rect), |ui| {
            self.rail_ui(ui, PICKER_RAIL_W, data, &mut action);
        });
        ui.scope_builder(egui::UiBuilder::new().max_rect(content_rect), |ui| {
            let width = content_rect.width();
            self.home_search(ui, width, &t);
            ui.add_space(14.0);
            // Высота прокрутки — ровно до низа окна (за вычетом запаса обрезки egui):
            // тогда сетка упирается в рамку и ничего не вылезает за неё.
            let clip_margin = ui.visuals().clip_rect_margin.max(0.0);
            let top = ui.cursor().top();
            let scroll_h = (area.bottom() - top - clip_margin).max(80.0);
            egui::ScrollArea::vertical()
                .id_salt("home_picker_scroll")
                .max_height(scroll_h)
                .min_scrolled_height(scroll_h)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    self.picker_content(ui, width, data, &mut action);
                });
        });
        action
    }

    fn picker_content(&mut self, ui: &mut Ui, width: f32, data: &CalendarData, action: &mut Option<HomeAction>) {
        if self.take_scroll_top() {
            ui.scroll_to_cursor(Some(egui::Align::TOP));
        }
        // Поиск по названию/дате/формату заменяет сетку плоским списком результатов.
        if !self.query.trim().is_empty() || self.format.is_some() {
            self.show_search_results(ui, width, data, action);
            return;
        }
        let t = Tokens::get();
        if data.paths.is_empty() {
            let msg = data.empty_message();
            let hint = match data.source {
                SourceKind::Unsaved => "保存失败或崩溃前的作品会以恢复副本出现在这里",
                SourceKind::Recent | SourceKind::Folder(_) => "打开或保存作品后，最近编辑的作品会出现在这里",
            };
            ui.add_space(28.0);
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new(msg).size(14.0).color(t.text_dim));
                ui.add_space(6.0);
                ui.label(egui::RichText::new(hint).size(12.0).color(alpha(t.text_dim, 180)));
            });
            return;
        }
        let grid = PickerGrid::new(width);
        let section_id = ui.id().with("picker_body");
        let mut list = PickerList { data, t: &t, action };

        // Раздел «最近»: свежие правки (как верхний ряд календаря).
        if !data.recent.is_empty() {
            let title = match data.source {
                SourceKind::Unsaved => "未保存",
                _ => "最近",
            };
            grid.heading(ui, title, &t);
            self.picker_grid(ui, grid, section_id.with("recent"), &data.recent, &mut list);
            ui.add_space(26.0);
        }

        // Месяцы: свежие сверху; выбранный слева месяц прокручивает к своему разделу.
        for ((year, month), files) in picker_months(data) {
            let title_rect = ui.allocate_exact_size(vec2(width, 30.0), Sense::hover()).0;
            if self.rail_jump == Some(RailSelection::Month(year, month)) {
                ui.scroll_to_rect(title_rect, Some(egui::Align::TOP));
                self.rail_jump = None;
            }
            let title = month_title(year, month);
            ui.painter().text(pos2(title_rect.left() + grid.dx, title_rect.center().y), Align2::LEFT_CENTER, &title, text_font(16.0), t.text);
            self.picker_grid(ui, grid, section_id.with(("month", year, month)), &files, &mut list);
            ui.add_space(26.0);
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            self.press = None;
        }
    }

    fn picker_grid(&mut self, ui: &mut Ui, grid: PickerGrid, section_id: Id, paths: &[String], list: &mut PickerList<'_>) {
        if paths.is_empty() {
            return;
        }
        let rows = paths.len().div_ceil(PICKER_COLS);
        let grid_h = rows as f32 * grid.cell + rows.saturating_sub(1) as f32 * grid.gap;
        let (block, _) = ui.allocate_exact_size(vec2(grid.width, grid_h), Sense::hover());
        for (i, path) in paths.iter().enumerate() {
            let col = (i % PICKER_COLS) as f32;
            let row = (i / PICKER_COLS) as f32;
            let rect = Rect::from_min_size(
                pos2(block.left() + grid.dx + col * (grid.cell + grid.gap), block.top() + row * (grid.cell + grid.gap)),
                Vec2::splat(grid.cell),
            );
            let name = self.title_of(path);
            let resp = ui.interact(rect, section_id.with(i), Sense::click());
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &name));
            let resp = resp.on_hover_text(path.as_str()).on_hover_cursor(CursorIcon::PointingHand);
            self.paint_picker_cell(ui, rect, resp.hovered(), path, list.t);
            match gesture(ui, self, &resp) {
                Some(Gesture::Long) => open_preview(ui, self, paths.to_vec(), i, String::new(), list.data.removable(), rect),
                Some(Gesture::Click) => *list.action = Some(action_for_open(list.data.removable(), path)),
                None => {}
            }
            recent_context_menu(&resp, path, list.action, list.data.removable());
        }
    }

    fn paint_picker_cell(&mut self, ui: &mut Ui, rect: Rect, hovered: bool, path: &str, t: &Tokens) {
        let painter = ui.painter().clone();
        painter.rect_filled(rect, CELL_RADIUS, alpha(t.text, 10));
        let thumb = if ui.is_rect_visible(rect.expand2(vec2(0.0, rect.height()))) { self.thumb(ui.ctx(), path) } else { None };
        paint_cover(ui, rect, thumb.as_ref(), t);
        let stroke = if hovered { Stroke::new(1.5_f32, t.accent) } else { Stroke::new(1.0_f32, cell_border_color(t)) };
        painter.rect_stroke(rect, CELL_RADIUS, stroke);
    }

    /// Узкая раскладка: две кнопки в ряд над вкладками (в широкой они живут в левой колонке).
    fn actions_row(&mut self, ui: &mut Ui, avail_w: f32, action: &mut Option<HomeAction>) {
        let t = Tokens::get();
        let btn_w = ((avail_w - 12.0) / 2.0).clamp(0.0, 150.0);
        ui.horizontal(|ui| {
            let (new_rect, new_resp) = ui.allocate_exact_size(vec2(btn_w, 32.0), Sense::click());
            new_resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "新建画布"));
            let new_resp = new_resp.on_hover_cursor(CursorIcon::PointingHand);
            let fill = if new_resp.hovered() { accent_hover(&t) } else { t.accent };
            ui.painter().rect_filled(new_rect, 4.0, fill);
            ui.painter().text(new_rect.center(), Align2::CENTER_CENTER, "新建画布", text_font(13.0), Color32::WHITE);
            if new_resp.clicked() {
                *action = Some(HomeAction::NewCanvas);
            }
            ui.add_space(8.0);
            let (open_rect, open_resp) = ui.allocate_exact_size(vec2(btn_w, 32.0), Sense::click());
            open_resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "打开…"));
            let open_resp = open_resp.on_hover_cursor(CursorIcon::PointingHand);
            if open_resp.hovered() {
                ui.painter().rect_filled(open_rect, 4.0, t.hover);
            }
            ui.painter().rect_stroke(open_rect, 4.0, Stroke::new(1.0_f32, t.separator));
            ui.painter().text(open_rect.center(), Align2::CENTER_CENTER, "打开…", text_font(13.0), t.text);
            if open_resp.clicked() {
                *action = Some(HomeAction::OpenDialog);
            }
        });
    }

    fn rail_ui(&mut self, ui: &mut Ui, width: f32, data: &CalendarData, action: &mut Option<HomeAction>) {
        let t = Tokens::get();
        ui.add_space(8.0);

        // [新建画布]
        let (new_rect, new_resp) = ui.allocate_exact_size(vec2(width.min(150.0), 32.0), Sense::click());
        new_resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "新建画布"));
        let new_resp = new_resp.on_hover_cursor(CursorIcon::PointingHand);
        let fill = if new_resp.hovered() { accent_hover(&t) } else { t.accent };
        ui.painter().rect_filled(new_rect, 4.0, fill);
        ui.painter().text(new_rect.center(), Align2::CENTER_CENTER, "新建画布", text_font(13.0), Color32::WHITE);
        if new_resp.clicked() {
            *action = Some(HomeAction::NewCanvas);
        }
        ui.add_space(8.0);

        // [打开…]
        let (open_rect, open_resp) = ui.allocate_exact_size(vec2(width.min(150.0), 30.0), Sense::click());
        open_resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "打开…"));
        let open_resp = open_resp.on_hover_cursor(CursorIcon::PointingHand);
        if open_resp.hovered() {
            ui.painter().rect_filled(open_rect, 4.0, t.hover);
        }
        ui.painter().rect_stroke(open_rect, 4.0, Stroke::new(1.0_f32, t.separator));
        ui.painter().text(open_rect.center(), Align2::CENTER_CENTER, "打开…", text_font(13.0), t.text);
        if open_resp.clicked() {
            *action = Some(HomeAction::OpenDialog);
        }
        ui.add_space(14.0);

        // Разделитель
        let sep_w = width.min(150.0);
        let (sep_rect, _) = ui.allocate_exact_size(vec2(sep_w, 1.0), Sense::hover());
        ui.painter().line_segment([sep_rect.min, pos2(sep_rect.max.x, sep_rect.min.y)], Stroke::new(1.0_f32, t.separator));
        ui.add_space(12.0);

        // Вкладки источника: «最近» и «未保存» рядом.
        self.tabs_row(ui, width);
        ui.add_space(12.0);

        // Лента год/месяцы (как в C3): годы и месяцы строго по убыванию, только месяцы с
        // работами и текущий месяц; будущие пустые месяцы не показываются.
        let feed = data.feed_months();
        let current = (data.today.year, data.today.month);
        let latest = data.newest_month_with_artwork().unwrap_or(current);
        match self.rail_selected {
            RailSelection::Auto => self.rail_selected = RailSelection::Month(latest.0, latest.1),
            RailSelection::Month(year, month) if !feed.contains(&(year, month)) => self.rail_selected = RailSelection::Month(latest.0, latest.1),
            _ => {}
        }
        egui::ScrollArea::vertical()
            .id_salt("home_timeline")
            .max_height((ui.available_height() - 12.0).max(100.0))
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                let mut shown_year: Option<i32> = None;
                for (year, month) in feed {
                    if shown_year != Some(year) {
                        if shown_year.is_some() {
                            ui.add_space(14.0);
                        }
                        shown_year = Some(year);
                        let year_color = if year == data.today.year { alpha(t.text, 224) } else { alpha(t.text, 107) };
                        ui.painter().text(
                            pos2(ui.cursor().left() + 4.0, ui.cursor().top() + 11.0),
                            Align2::LEFT_CENTER,
                            year.to_string(),
                            text_font(12.0),
                            year_color,
                        );
                        ui.add_space(20.0);
                    }
                    let selected = self.rail_selected == RailSelection::Month(year, month);
                    let label = month.to_string();
                    let resp = rail_item(ui, &t, width, 26.0, &label, text_font(12.0), selected, true);
                    if resp.clicked() {
                        self.rail_selected = RailSelection::Month(year, month);
                        self.rail_jump = Some(RailSelection::Month(year, month));
                    }
                }
                ui.add_space(6.0);
            });
    }

    fn tabs_row(&mut self, ui: &mut Ui, width: f32) {
        let t = Tokens::get();
        let active_tab = if !self.picker && !self.folder.trim().is_empty() { None } else { Some(self.tab) };
        let tab_w = ((width - 6.0) / 2.0).max(40.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            for (tab, label) in [(SourceTab::Recent, "最近"), (SourceTab::Unsaved, "未保存")] {
                let selected = active_tab == Some(tab);
                let (rect, resp) = ui.allocate_exact_size(vec2(tab_w, 26.0), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, label));
                let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                if selected {
                    ui.painter().rect_filled(rect, 3.0, t.accent_soft);
                    ui.painter().rect_stroke(rect, 3.0, Stroke::new(1.0_f32, t.accent));
                } else if resp.hovered() {
                    ui.painter().rect_filled(rect, 3.0, t.hover);
                }
                let color = if selected { t.text } else { t.text_dim };
                ui.painter().text(rect.center(), Align2::CENTER_CENTER, label, text_font(12.0), color);
                if resp.clicked() {
                    self.choose_tab(tab);
                }
            }
        });
    }

    fn toolbar(&mut self, ui: &mut Ui, width: f32, action: &mut Option<HomeAction>) {
        let t = Tokens::get();
        let folder_w = (width * 0.28).clamp(120.0, 160.0);
        let format_w = (width * 0.20).clamp(88.0, 120.0);
        let gap = 8.0;
        let search_w = (width - folder_w - format_w - gap * 2.0).clamp(120.0, 560.0);
        let spacer = (width - search_w - folder_w - format_w - gap * 2.0).max(0.0);
        ui.horizontal(|ui| {
            self.home_search(ui, search_w, &t);
            if spacer > 0.0 {
                ui.add_space(spacer);
            }
            ui.add_space(gap);
            self.format_filter(ui, format_w);
            ui.add_space(gap);
            self.folder_source(ui, folder_w, &t, action);
        });
    }

    fn home_search(&mut self, ui: &mut Ui, width: f32, t: &Tokens) {
        let (rect, field_resp) = ui.allocate_exact_size(vec2(width, 30.0), Sense::click());
        let hovered = field_resp.hovered();
        ui.painter().rect_filled(rect, 4.0, if hovered { t.hover } else { t.field });
        ui.painter().rect_stroke(rect, 4.0, Stroke::new(1.0_f32, t.field_border));
        let icon_box = Rect::from_center_size(pos2(rect.left() + 17.0, rect.center().y), vec2(16.0, 16.0));
        paint_icon(ui, icon_box, "search", 14.0, t.text_dim);

        let has_query = !self.query.is_empty();
        let clear_w = if has_query { 24.0 } else { 8.0 };
        let text_rect = Rect::from_min_max(pos2(rect.left() + 32.0, rect.top() + 4.0), pos2(rect.right() - clear_w, rect.bottom() - 4.0));
        let mut text_ui = ui.new_child(egui::UiBuilder::new().max_rect(text_rect).layout(egui::Layout::left_to_right(egui::Align::Center)));
        let text_resp = text_ui.add(
            egui::TextEdit::singleline(&mut self.query)
                .frame(false)
                .desired_width(text_rect.width().max(40.0))
                .hint_text("搜索标题、日期或格式")
                .font(FontId::proportional(12.5))
                .text_color(t.text),
        );
        if field_resp.clicked() {
            text_resp.request_focus();
        }
        if has_query {
            let clear_rect = Rect::from_center_size(pos2(rect.right() - 15.0, rect.center().y), vec2(20.0, 20.0));
            let clear_resp = ui.interact(clear_rect, field_resp.id.with("clear_home_search"), Sense::click());
            clear_resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "Очистить поиск"));
            if clear_resp.hovered() {
                ui.painter().rect_filled(clear_rect, 3.0, t.hover);
            }
            paint_icon(ui, clear_rect, "x", 11.0, if clear_resp.hovered() { t.text } else { t.text_dim });
            if clear_resp.clicked() {
                self.query.clear();
                text_resp.request_focus();
            }
        }
        let _ = t;
    }

    fn format_filter(&mut self, ui: &mut Ui, width: f32) {
        let selected = self.format.clone();
        let label = selected.clone().unwrap_or_else(|| "所有格式".to_owned());
        egui::ComboBox::from_id_salt("home_format_filter")
            .width(width)
            .selected_text(label)
            .show_ui(ui, |ui| {
                ui.set_min_width(width.max(120.0));
                if ui.selectable_label(selected.is_none(), "所有格式").clicked() {
                    self.format = None;
                    ui.close_menu();
                }
                egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
                    for (name, extensions) in supported_formats() {
                        let is_selected = selected.as_deref().is_some_and(|value| value.eq_ignore_ascii_case(name));
                        if ui.selectable_label(is_selected, format!("{name}   ·   {extensions}")).clicked() {
                            self.format = Some(name.to_owned());
                            ui.close_menu();
                        }
                    }
                });
            });
    }

    fn folder_source(&mut self, ui: &mut Ui, width: f32, t: &Tokens, _action: &mut Option<HomeAction>) {
        let folder = self.folder.trim().to_owned();
        let folder_name = (!folder.is_empty()).then(|| folder_display_name(&folder));
        let label: String = folder_name.clone().unwrap_or_else(|| "选择目录".to_owned());

        let (rect, resp) = ui.allocate_exact_size(vec2(width.max(0.0), 30.0), Sense::click());
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &label));
        let hovered = ui.rect_contains_pointer(rect);
        let painter = ui.painter().clone();
        painter.rect_filled(rect, 4.0, if hovered { t.hover } else { t.field });
        painter.rect_stroke(rect, 4.0, Stroke::new(1.0_f32, t.field_border));

        let icon_box = Rect::from_center_size(pos2(rect.left() + 18.0, rect.center().y), vec2(16.0, 16.0));
        paint_icon(ui, icon_box, if folder.is_empty() { "folder" } else { "folder-open" }, 15.0, t.text_dim);
        let name_galley = elided(&painter, &label, 12.0, t.text, (rect.width() - 44.0).max(10.0));
        painter.galley(pos2(rect.left() + 32.0, rect.center().y - name_galley.size().y / 2.0), name_galley, t.text);

        let mut clear_requested = false;
        let x_resp = if folder.is_empty() {
            let chevron = Rect::from_center_size(pos2(rect.right() - 15.0, rect.center().y), vec2(18.0, 18.0));
            paint_icon(ui, chevron, "chevron-down", 12.0, t.text_dim);
            None
        } else {
            let x_rect = Rect::from_center_size(pos2(rect.right() - 15.0, rect.center().y), vec2(22.0, 22.0));
            let x_resp = ui.interact(x_rect, resp.id.with("clear_calendar_folder"), Sense::click());
            x_resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "清除目录"));
            if x_resp.hovered() {
                ui.painter().rect_filled(x_rect, 3.0, t.hover);
            }
            paint_icon(ui, x_rect, "x", 11.0, if x_resp.hovered() { t.text } else { t.text_dim });
            if x_resp.clicked() {
                clear_requested = true;
            }
            Some(x_resp)
        };
        let x_hovered = x_resp.as_ref().is_some_and(|r| r.hovered());

        let resp = resp.on_hover_cursor(CursorIcon::PointingHand);
        let resp = if folder.is_empty() { resp.on_hover_text("选择一个目录在日历中显示作品") } else { resp.on_hover_text(folder.as_str()) };
        let clicked = resp.clicked();
        if !folder.is_empty() {
            resp.context_menu(|ui| {
                if ui.button("清除目录").clicked() {
                    clear_requested = true;
                    ui.close_menu();
                }
            });
        }

        if clear_requested {
            self.set_folder(String::new());
        } else if clicked && !x_hovered {
            self.choose_folder(ui.ctx());
        }
    }

    fn choose_folder(&mut self, ctx: &egui::Context) {
        if self.folder_picking {
            return;
        }
        self.folder_picking = true;
        let initial = (!self.folder.trim().is_empty()).then(|| self.folder.clone()).or_else(|| self.last_dir.clone());
        let tx = self.folder_tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let mut dialog = rfd::FileDialog::new().set_title("选择目录");
            if let Some(dir) = initial.filter(|d| Path::new(d).is_dir()) {
                dialog = dialog.set_directory(dir);
            }
            let picked = dialog.pick_folder().map(|p| p.to_string_lossy().into_owned());
            let _ = tx.send(picked);
            ctx.request_repaint();
        });
    }

    fn content(&mut self, ui: &mut Ui, width: f32, data: &CalendarData, action: &mut Option<HomeAction>) {
        if self.take_scroll_top() {
            ui.scroll_to_cursor(Some(egui::Align::TOP));
        }
        // Поиск по названию/дате/формату заменяет календарь плоским списком результатов.
        if !self.query.trim().is_empty() || self.format.is_some() {
            self.show_search_results(ui, width, data, action);
            return;
        }
        if data.paths.is_empty() {
            let t = Tokens::get();
            let msg = data.empty_message();
            let hint = match data.source {
                SourceKind::Unsaved => "保存失败或崩溃前的作品会以恢复副本出现在这里",
                SourceKind::Folder(_) => "换一个目录，或点左侧「最近」查看最近编辑的作品",
                SourceKind::Recent => "打开或保存作品后，会按日期出现在日历里",
            };
            ui.add_space(28.0);
            ui.vertical_centered(|ui| {
                ui.label(egui::RichText::new(msg).size(14.0).color(t.text_dim));
                ui.add_space(6.0);
                ui.label(egui::RichText::new(hint).size(12.0).color(alpha(t.text_dim, 180)));
            });
            return;
        }
        self.draw_calendar(ui, width, data, action);
        ui.add_space(24.0);
    }

    fn show_search_results(&mut self, ui: &mut Ui, width: f32, data: &CalendarData, action: &mut Option<HomeAction>) {
        let t = Tokens::get();
        let query = self.query.trim().to_lowercase();
        let format = self.format.clone();
        let matches: Vec<(HomeDate, String)> = data
            .dated
            .iter()
            .filter(|(date, path)| {
                let title = self.title_of(path);
                search_matches(path, *date, &query, format.as_deref(), &title)
            })
            .cloned()
            .collect();
        ui.label(egui::RichText::new(format!("{} 个结果", matches.len())).size(12.0).color(t.text_dim));
        ui.add_space(8.0);
        if matches.is_empty() {
            ui.label(egui::RichText::new("没有匹配的文件").size(13.0).color(t.text_dim));
            return;
        }
        for (date, path) in &matches {
            let title = self.title_of(path);
            let thumb = self.thumb(ui.ctx(), path);
            if let Some(clicked_path) = render_search_row(ui, path, *date, &title, thumb.as_ref(), width, &t) {
                *action = Some(action_for_open(data.removable(), &clicked_path));
            }
        }
    }
}

fn accent_hover(t: &Tokens) -> Color32 {
    // Чуть светлее/темнее основного акцента темы при наведении.
    if sai_ui::is_dark() {
        Color32::from_rgb(t.accent.r().saturating_add(20), t.accent.g().saturating_add(20), t.accent.b().saturating_add(20))
    } else {
        Color32::from_rgb(t.accent.r().saturating_sub(18), t.accent.g().saturating_sub(18), t.accent.b().saturating_sub(12))
    }
}

fn action_for_open(removable: Removable, path: &str) -> HomeAction {
    if removable == Removable::Unsaved {
        HomeAction::Restore(path.to_owned())
    } else {
        HomeAction::Open(path.to_owned())
    }
}

fn folder_display_name(path: &str) -> String {
    Path::new(path).file_name().and_then(|name| name.to_str()).filter(|name| !name.is_empty()).map(str::to_owned).unwrap_or_else(|| path.to_owned())
}

fn rail_item(ui: &mut Ui, t: &Tokens, width: f32, height: f32, label: &str, font: FontId, selected: bool, enabled: bool) -> Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), if enabled { Sense::click() } else { Sense::hover() });
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, label));
    if selected {
        ui.painter().rect_filled(
            Rect::from_min_size(pos2(rect.left(), rect.center().y - 9.0), vec2(6.0, 18.0)),
            3.0,
            if enabled { t.text } else { alpha(t.text_dim, 70) },
        );
    }
    let color = if !enabled {
        alpha(t.text_dim, 70)
    } else if selected {
        t.text
    } else if label == "–" {
        t.text_dim
    } else {
        t.text
    };
    ui.painter().text(pos2(rect.left() + 12.0, rect.center().y), Align2::LEFT_CENTER, label, font, color);
    if enabled {
        resp.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        resp
    }
}

/// Строка результата поиска: миниатюра, имя, дата и формат.
fn render_search_row(ui: &mut Ui, path: &str, date: HomeDate, title: &str, thumb: Option<&TextureHandle>, width: f32, t: &Tokens) -> Option<String> {
    let (row, resp) = ui.allocate_exact_size(vec2(width, 44.0), Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(row, 3.0, t.hover);
    }
    let thumb_box = Rect::from_center_size(pos2(row.left() + 22.0, row.center().y), vec2(32.0, 32.0));
    ui.painter().rect_filled(thumb_box, 3.0, t.field);
    if let Some(texture) = thumb {
        let uv = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
        ui.painter().image(texture.id(), fit_image_rect(texture.size_vec2(), thumb_box), uv, Color32::WHITE);
    } else {
        paint_icon(ui, thumb_box, "file", 16.0, t.text_dim);
    }

    let format = file_format_label(path);
    let date_label = day_caption(date);
    let format_width = 60.0;
    let date_width = 108.0;
    let format_rect = Rect::from_min_max(pos2(row.right() - format_width - 12.0, row.top() + 12.0), pos2(row.right() - 12.0, row.bottom() - 12.0));
    let date_right = format_rect.left() - 12.0;
    let name_max = (date_right - date_width - (row.left() + 46.0)).max(60.0);
    let painter = ui.painter().clone();
    let name_galley = elided(&painter, title, 12.5, t.text, name_max);
    painter.galley(pos2(row.left() + 46.0, row.center().y - name_galley.size().y / 2.0), name_galley, t.text);

    let date_galley = painter.layout_no_wrap(date_label, text_font(11.5), t.text_dim);
    painter.galley(pos2(date_right - date_galley.size().x, row.center().y - date_galley.size().y / 2.0), date_galley, t.text_dim);

    painter.rect_filled(format_rect, 3.0, t.field);
    painter.rect_stroke(format_rect, 3.0, Stroke::new(1.0_f32, t.field_border));
    let format_galley = painter.layout_no_wrap(format.to_owned(), text_font(10.5), t.text_dim);
    painter.galley(
        pos2(format_rect.center().x - format_galley.size().x / 2.0, format_rect.center().y - format_galley.size().y / 2.0),
        format_galley,
        t.text_dim,
    );

    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, title));
    let resp = resp.on_hover_text(path).on_hover_cursor(CursorIcon::PointingHand);
    if resp.clicked() {
        Some(path.to_owned())
    } else {
        None
    }
}

fn fit_image_rect(image_size: Vec2, bounds: Rect) -> Rect {
    if image_size.x > 0.0 && image_size.y > 0.0 {
        let scale = (bounds.width() / image_size.x).min(bounds.height() / image_size.y);
        Rect::from_center_size(bounds.center(), image_size * scale)
    } else {
        bounds
    }
}

// ── Календарь ────────────────────────────────────────────────────────────────────────────

impl HomeCalendar {
    fn draw_calendar(&mut self, ui: &mut Ui, width: f32, data: &CalendarData, action: &mut Option<HomeAction>) {
        let t = Tokens::get();
        let (cell, gap) = grid_metrics(width);
        let grid_w = 7.0 * cell + 6.0 * gap;
        // Полосы стопок запрашиваем после обхода всех видимых ячеек: обложки не ждут их в очереди.
        let mut deferred_stack: Vec<String> = Vec::new();

        // ── Ряд «недавно изменённых» ─────────────────────────────────────────────────────
        let (row_rect, _) = ui.allocate_exact_size(vec2(width, cell), Sense::hover());
        let row_x = row_rect.left() + ((width - grid_w) / 2.0).max(0.0);
        for (i, path) in data.recent.iter().enumerate() {
            let rect = Rect::from_min_size(pos2(row_x + i as f32 * (cell + gap), row_rect.top()), Vec2::splat(cell));
            let resp = ui.interact(rect, ui.id().with(("home_recent_cell", i)), Sense::click());
            let name = self.title_of(path);
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &name));
            let resp = resp.on_hover_text(path.as_str()).on_hover_cursor(CursorIcon::PointingHand);

            self.paint_recent_cell(ui, rect, resp.hovered(), path, &t);
            match gesture(ui, self, &resp) {
                Some(Gesture::Long) => open_preview(ui, self, vec![path.clone()], 0, String::new(), data.removable(), rect),
                Some(Gesture::Click) => *action = Some(action_for_open(data.removable(), path)),
                None => {}
            }
            recent_context_menu(&resp, path, action, data.removable());
        }

        ui.add_space(26.0);

        // ── Месяцы с работами и текущий месяц, свежие сверху ──────────────────────────
        let mut first_month = true;
        for (year, month_no) in data.feed_months() {
            let Some(first) = HomeDate::new(year, month_no, 1) else { continue };

            if !first_month {
                ui.add_space(30.0);
            }
            first_month = false;

            let has_files = data.months.contains_key(&(year, month_no));
            let title = month_title(year, month_no);

            // Заголовок месяца по левому краю сетки.
            let (title_rect, _) = ui.allocate_exact_size(vec2(width, 28.0), Sense::hover());
            if self.rail_jump == Some(RailSelection::Month(year, month_no)) {
                ui.scroll_to_rect(title_rect, Some(egui::Align::TOP));
                self.rail_jump = None;
            }
            let title_color = if has_files { t.text } else { t.text_dim };
            ui.painter().text(pos2(row_x, title_rect.center().y), Align2::LEFT_CENTER, &title, text_font(18.0), title_color);

            // Дни недели (воскресенье первым).
            let (week_rect, _) = ui.allocate_exact_size(vec2(width, 22.0), Sense::hover());
            let weekday_color = if has_files { t.text_dim } else { alpha(t.text_dim, 80) };
            for (i, symbol) in WEEKDAYS.iter().enumerate() {
                let cx = row_x + i as f32 * (cell + gap) + cell / 2.0;
                ui.painter().text(pos2(cx, week_rect.center().y), Align2::CENTER_CENTER, *symbol, text_font(11.0), weekday_color);
            }
            ui.add_space(6.0);

            // Сетка дней.
            let leading = first.weekday_sun0() as usize;
            let days = days_in_month(year, month_no);
            let rows = (leading + days as usize).div_ceil(7);
            let (grid_rect, _) = ui.allocate_exact_size(vec2(width, rows as f32 * cell + rows.saturating_sub(1) as f32 * gap), Sense::hover());

            for idx in 0..rows * 7 {
                let day = idx as i64 - leading as i64 + 1;
                if day < 1 || day > days as i64 {
                    continue;
                }
                let Some(date) = HomeDate::new(year, month_no, day as u32) else { continue };
                let rect = Rect::from_min_size(
                    pos2(row_x + (idx % 7) as f32 * (cell + gap), grid_rect.top() + (idx / 7) as f32 * (cell + gap)),
                    Vec2::splat(cell),
                );
                let files = data.days.get(&date);
                self.draw_day(ui, rect, date, files, data, &t, action, &mut deferred_stack);
            }
        }

        let ctx = ui.ctx().clone();
        for path in deferred_stack {
            self.thumb_low(&ctx, &path);
        }

        ui.add_space(18.0);
        if !ui.input(|i| i.pointer.primary_down()) {
            self.press = None;
        }
        self.draw_strip(ui, &t, action, data.removable());
    }

    fn paint_recent_cell(&mut self, ui: &mut Ui, rect: Rect, hovered: bool, path: &str, t: &Tokens) {
        let painter = ui.painter().clone();
        painter.rect_filled(rect, CELL_RADIUS, alpha(t.text, 10));
        let thumb = if ui.is_rect_visible(rect.expand2(vec2(0.0, rect.height()))) { self.thumb(ui.ctx(), path) } else { None };
        paint_cover(ui, rect, thumb.as_ref(), t);
        if !hovered {
            painter.rect_stroke(rect, CELL_RADIUS, Stroke::new(1.0_f32, cell_border_color(t)));
        } else {
            painter.rect_stroke(rect, CELL_RADIUS, Stroke::new(1.0_f32, t.accent));
        }
        // Значок часов помечает ряд недавно изменённых (как в календаре C3).
        let k = (rect.width() / 132.0).clamp(1.0, 1.35);
        let badge = Rect::from_min_size(rect.min + vec2(6.0, 6.0) * k, vec2(20.0, 16.0) * k);
        painter.rect_filled(badge, 4.0 * k, Color32::from_black_alpha(170));
        paint_icon(ui, badge, "clock", 10.0 * k, Color32::WHITE);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_day(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        date: HomeDate,
        files: Option<&Vec<String>>,
        data: &CalendarData,
        t: &Tokens,
        action: &mut Option<HomeAction>,
        deferred_stack: &mut Vec<String>,
    ) {
        let is_today = date == data.today;
        let selected = self.selected_day == Some(date);
        let painter = ui.painter().clone();
        painter.rect_filled(rect, CELL_RADIUS, alpha(t.text, 10));

        let day = date.day.to_string();
        let has_files = files.is_some_and(|f| !f.is_empty());

        if let Some(files) = files.filter(|f| !f.is_empty()) {
            let visible = ui.is_rect_visible(rect.expand2(vec2(0.0, rect.height())));
            let cover = &files[0];
            let thumb = if visible { self.thumb(ui.ctx(), cover) } else { None };
            paint_cover(ui, rect, thumb.as_ref(), t);
            paint_day_number(&painter, rect, &day, has_files, t);
            if files.len() > 1 {
                // Каждая полоса стопки — настоящая миниатюра своего файла (2-й и 3-й).
                // Готовые рисуем сразу; остальные откладываем в фоновую очередь после обложек.
                let bands = (files.len() - 1).min(2);
                let mut stack_thumbs: [Option<TextureHandle>; 2] = [None, None];
                for (slot, path) in stack_thumbs.iter_mut().take(bands).zip(files.iter().skip(1)) {
                    let cached = self.thumb_cached(path);
                    if cached.is_some() {
                        *slot = cached;
                    } else if visible && !self.thumbs.contains_key(path) && !self.requested.contains(path) {
                        deferred_stack.push(path.clone());
                    }
                }
                if thumb.is_some() {
                    paint_stack(ui, rect, thumb.as_ref(), &stack_thumbs[..bands], files.len(), t);
                }
            }

            let resp = ui.interact(rect, ui.id().with(("home_day", date)), Sense::click());
            let label = day_caption(date);
            resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &label));
            let tip = if files.len() > 1 { format!("{label} · {} · {}", files.len(), "点击展开") } else { label.clone() };
            let resp = resp.on_hover_text(tip).on_hover_cursor(CursorIcon::PointingHand);
            if !resp.hovered() && !is_today && !selected {
                painter.rect_stroke(rect, CELL_RADIUS, Stroke::new(1.0_f32, cell_border_color(t)));
            }
            if resp.hovered() && !selected {
                painter.rect_stroke(rect, CELL_RADIUS, Stroke::new(1.0_f32, t.accent));
            }
            if is_today {
                painter.rect_stroke(rect.shrink(2.0), CELL_RADIUS - 2.0, Stroke::new(1.6_f32, t.accent));
                // «+» у сегодняшнего дня всегда доступен поверх обложки: уголок снизу слева.
                let badge = Rect::from_min_size(pos2(rect.left() + 5.0, rect.bottom() - 23.0), vec2(18.0, 18.0));
                let plus = ui.interact(badge, ui.id().with(("home_new", date)), Sense::click());
                plus.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "新建画布"));
                let plus = plus.on_hover_text("新建画布").on_hover_cursor(CursorIcon::PointingHand);
                painter.rect_filled(badge, 5.0, if plus.hovered() { t.accent } else { Color32::from_black_alpha(175) });
                paint_plus(&painter, badge.center(), 4.5, Stroke::new(1.6_f32, Color32::WHITE));
                if plus.clicked() {
                    *action = Some(HomeAction::NewCanvas);
                }
            }

            match gesture(ui, self, &resp) {
                Some(Gesture::Long) => open_preview(ui, self, files.clone(), 0, label, data.removable(), rect),
                Some(Gesture::Click) => {
                    if files.len() == 1 {
                        *action = Some(action_for_open(data.removable(), &files[0]));
                    } else {
                        self.selected_day = Some(date);
                        self.strip = Some(Strip { date, entries: files.clone(), anchor: rect, opened_at: ui.input(|i| i.time), closing_at: None });
                    }
                }
                None => {}
            }
            recent_context_menu(&resp, &files[0], action, data.removable());
        } else {
            paint_day_number(&painter, rect, &day, false, t);
            if is_today {
                // Сегодня без рисунка: вся ячейка — кнопка «+», открывает окно нового холста.
                let resp = ui.interact(rect, ui.id().with(("home_new", date)), Sense::click());
                let label = day_caption(date);
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &format!("{label} · 新建画布")));
                let resp = resp.on_hover_text("新建画布").on_hover_cursor(CursorIcon::PointingHand);
                let color = if resp.hovered() { t.accent } else { alpha(t.text, 130) };
                paint_plus(&painter, rect.center(), 10.0, Stroke::new(if resp.hovered() { 2.4_f32 } else { 1.8_f32 }, color));
                painter.rect_stroke(rect.shrink(1.0), CELL_RADIUS - 1.0, Stroke::new(if resp.hovered() { 1.8_f32 } else { 1.2_f32 }, t.accent));
                if resp.clicked() {
                    *action = Some(HomeAction::NewCanvas);
                }
            } else {
                painter.rect_stroke(rect, CELL_RADIUS, Stroke::new(1.0_f32, cell_border_color(t)));
            }
        }
    }

    fn draw_strip(&mut self, ui: &mut Ui, t: &Tokens, action: &mut Option<HomeAction>, removable: Removable) {
        if self.preview.is_some() {
            self.strip = None;
            return;
        }
        let Some(mut strip) = self.strip.take() else { return };
        let ctx = ui.ctx().clone();
        let view = ui.clip_rect();
        let now = ctx.input(|i| i.time);
        let closing = strip.closing_at.map(|t| (now - t).max(0.0));
        if closing.is_some_and(|c| c >= STRIP_CLOSE_SECONDS) {
            self.selected_day = None;
            self.press = None;
            return;
        }
        let opening_elapsed = (now - strip.opened_at).max(0.0);
        let settled_open = strip.closing_at.is_none() && opening_elapsed >= STRIP_SETTLE_SECONDS;
        if settled_open && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape)) {
            strip.closing_at = Some(now);
            self.strip = Some(strip);
            return;
        }

        let final_rect = strip_panel_rect(view, strip.anchor, strip.entries.len());
        let reveal = match closing {
            Some(c) => strip_close_progress(c),
            None => strip_open_progress(opening_elapsed),
        };
        let panel_opacity = closing.map(strip_close_opacity).unwrap_or(1.0);
        let animating = closing.is_some() || opening_elapsed < STRIP_SETTLE_SECONDS;
        if animating {
            ctx.request_repaint();
        }
        let panel_rect = strip_open_frame(view, strip.anchor, final_rect, reveal);
        let x_scale = (panel_rect.width() / final_rect.width().max(1.0)).clamp(0.0, 2.0);
        let shadow_spread = 3.0 + 3.0 * reveal.clamp(0.0, 1.0);
        let shadow_alpha = ((24.0 + 36.0 * reveal.clamp(0.0, 1.0)) * panel_opacity) as u8;

        let mut close_button = false;
        let mut open: Option<String> = None;
        let mut preview: Option<(usize, Rect)> = None;

        // Клик вне полосы закрывает её, не попадая в календарь под ней.
        let mut close_requested = false;
        egui::Area::new(Id::new("home_day_strip_backdrop")).order(egui::Order::Middle).fixed_pos(view.min).show(&ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(view.size(), Sense::click());
            if resp.clicked() && !panel_rect.contains(resp.interact_pointer_pos().unwrap_or(rect.min)) {
                close_requested = true;
            }
        });
        if close_requested && settled_open {
            strip.closing_at = Some(now);
            self.strip = Some(strip);
            return;
        }

        egui::Area::new(Id::new("home_day_strip")).order(egui::Order::Foreground).fixed_pos(panel_rect.min).show(&ctx, |ui| {
            ui.set_min_size(panel_rect.size());
            ui.set_clip_rect(panel_rect.expand(shadow_spread));
            let painter = ui.painter().clone();
            painter.rect_filled(panel_rect.expand(shadow_spread), 16.0, Color32::from_black_alpha(shadow_alpha));
            painter.rect_filled(panel_rect, 12.0, alpha(t.card, (t.card.a() as f32 * panel_opacity) as u8));
            painter.rect_stroke(
                panel_rect,
                12.0,
                Stroke::new(1.0_f32, alpha(t.card_border, (t.card_border.a() as f32 * panel_opacity) as u8)),
            );

            if !animating {
                let header = day_caption(strip.date);
                painter.text(pos2(panel_rect.left() + STRIP_PADDING_X, panel_rect.top() + 14.0), Align2::LEFT_TOP, &header, text_font(11.5), t.text_dim);
                let count = strip.entries.len();
                painter.text(
                    pos2(panel_rect.left() + STRIP_PADDING_X + 150.0, panel_rect.top() + 14.0),
                    Align2::LEFT_TOP,
                    count.to_string(),
                    text_font(11.0),
                    t.text_dim,
                );

                let close_rect = Rect::from_min_size(pos2(panel_rect.right() - 26.0, panel_rect.top() + 6.0), vec2(20.0, 20.0));
                let close_resp = ui.interact(close_rect, ui.id().with("strip_close"), Sense::click());
                close_resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, "关闭"));
                if close_resp.hovered() {
                    painter.rect_filled(close_rect, 3.0, t.hover);
                }
                paint_icon(ui, close_rect, "x", 12.0, if close_resp.hovered() { t.text } else { t.text_dim });
                if close_resp.clicked() {
                    close_button = true;
                }
            }

            let items_top = final_rect.top() + 30.0;
            let row_center = final_rect.center().x;
            for (i, path) in strip.entries.iter().enumerate().take(STRIP_VISIBLE_ITEMS) {
                let final_left = final_rect.left() + STRIP_PADDING_X + i as f32 * (STRIP_ITEM_W + STRIP_ITEM_GAP);
                let final_item = Rect::from_min_size(pos2(final_left, items_top), vec2(STRIP_ITEM_W, 108.0));
                if final_item.right() > final_rect.right() - STRIP_PADDING_X {
                    break;
                }
                let p = match closing {
                    Some(c) => 1.0 - strip_item_progress(c, i),
                    None => strip_item_progress(opening_elapsed, i),
                };
                let opacity = p.clamp(0.0, 1.0) * panel_opacity;
                let slide = -STRIP_ITEM_SLIDE * (1.0 - p) * x_scale;
                let item_w = (STRIP_ITEM_W * x_scale).max(1.0);
                let center_x = panel_rect.center().x + (final_item.center().x - row_center) * x_scale + slide;
                let item = Rect::from_min_size(pos2(center_x - item_w / 2.0, items_top), vec2(item_w, 108.0));

                let name = self.title_of(path);
                if opacity > 0.01 {
                    let thumb = self.thumb(ui.ctx(), path);
                    paint_strip_cover(ui, Rect::from_min_size(item.min, vec2(item_w, 82.0)), thumb.as_ref(), t, opacity);
                    if opacity >= 0.85 {
                        let color = alpha(t.text, (opacity * 255.0) as u8);
                        let galley = elided(ui.painter(), &name, 10.5, color, item_w);
                        ui.painter().galley(pos2(item.left(), item.top() + 86.0), galley, color);
                    }
                }

                let resp = ui.interact(final_item, ui.id().with(("strip_item", i)), Sense::click());
                resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &name));
                let resp = resp.on_hover_text(path.as_str()).on_hover_cursor(CursorIcon::PointingHand);
                if !animating {
                    match gesture(ui, self, &resp) {
                        Some(Gesture::Long) => preview = Some((i, Rect::from_min_size(final_item.min, vec2(STRIP_ITEM_W, 82.0)))),
                        Some(Gesture::Click) => open = Some(path.clone()),
                        None => {}
                    }
                    recent_context_menu(&resp, path, action, removable);
                }
            }
        });

        if close_button && strip.closing_at.is_none() {
            strip.closing_at = Some(now);
            self.strip = Some(strip);
            return;
        }
        if let Some((i, anchor)) = preview {
            open_preview(ui, self, strip.entries.clone(), i, day_caption(strip.date), removable, anchor);
            self.press = None;
            return;
        }
        if let Some(path) = open {
            *action = Some(action_for_open(removable, &path));
            self.selected_day = None;
            self.press = None;
            return;
        }
        self.strip = Some(strip);
    }
}

fn cell_border_color(t: &Tokens) -> Color32 {
    alpha(t.card_border, 107)
}

/// Знак «+» с центром в `center`: два штриха длиной `arm` из середины.
fn paint_plus(painter: &egui::Painter, center: Pos2, arm: f32, stroke: Stroke) {
    painter.line_segment([pos2(center.x - arm, center.y), pos2(center.x + arm, center.y)], stroke);
    painter.line_segment([pos2(center.x, center.y - arm), pos2(center.x, center.y + arm)], stroke);
}

/// Пункты контекстного меню для файла: у «最近» можно убрать/очистить, у «未保存» — удалить копию.
fn file_context_menu(ui: &mut Ui, path: &str, removable: Removable, action: &mut Option<HomeAction>) {
    match removable {
        Removable::None => {}
        Removable::Recent => {
            if ui.button("从最近列表中移除").clicked() {
                *action = Some(HomeAction::RemoveRecent(path.to_owned()));
                ui.close_menu();
            }
            if ui.button("清空最近列表").clicked() {
                *action = Some(HomeAction::ClearRecent);
                ui.close_menu();
            }
        }
        Removable::Unsaved => {
            if ui.button("删除未保存副本").clicked() {
                *action = Some(HomeAction::RemoveRecovery(path.to_owned()));
                ui.close_menu();
            }
        }
    }
}

fn recent_context_menu(resp: &Response, path: &str, action: &mut Option<HomeAction>, removable: Removable) {
    if removable == Removable::None {
        return;
    }
    let path = path.to_owned();
    resp.context_menu(|ui| file_context_menu(ui, &path, removable, action));
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Gesture {
    Click,
    Long,
}

/// Распознаёт нажатие-удержание дольше [`LONG_PRESS_SECONDS`] (или долгое касание) как
/// запрос превью, а обычный щелчок — как открытие.
fn gesture(ui: &Ui, state: &mut HomeCalendar, resp: &Response) -> Option<Gesture> {
    let now = ui.input(|i| i.time);
    if resp.hovered() && ui.input(|i| i.pointer.primary_pressed()) {
        let pos = ui.input(|i| i.pointer.interact_pos()).unwrap_or_default();
        state.press = Some(Press { id: resp.id, start: now, pos, fired: false });
        ui.ctx().request_repaint_after(Duration::from_secs_f64(LONG_PRESS_SECONDS + 0.01));
    }
    if let Some(mut press) = state.press {
        if press.id == resp.id && !press.fired {
            // Нажатие, ставшее перетаскиванием (прокрутка), не считается долгим.
            let moved = ui.input(|i| i.pointer.interact_pos()).is_some_and(|pos| pos.distance(press.pos) > 6.0);
            if moved {
                state.press = None;
                return None;
            }
            if resp.is_pointer_button_down_on() && now - press.start >= LONG_PRESS_SECONDS {
                press.fired = true;
                state.press = Some(press);
                ui.ctx().request_repaint();
                return Some(Gesture::Long);
            }
        }
    }
    if resp.long_touched() {
        return Some(Gesture::Long);
    }
    if resp.clicked() {
        if state.press.is_some_and(|p| p.id == resp.id && p.fired) || now < state.suppress_click_until {
            return None;
        }
        return Some(Gesture::Click);
    }
    None
}

fn open_preview(ui: &Ui, state: &mut HomeCalendar, paths: Vec<String>, index: usize, caption: String, removable: Removable, anchor: Rect) {
    let now = ui.input(|i| i.time);
    state.suppress_click_until = now + CLICK_GUARD_SECONDS;
    let mut preview = Preview::new(paths, index, caption, removable);
    preview.anchor = Some(anchor);
    preview.opened_at = Some(now);
    state.preview = Some(preview);
    state.strip = None;
    state.press = None;
}

fn paint_cover(ui: &mut Ui, rect: Rect, thumb: Option<&TextureHandle>, t: &Tokens) {
    let painter = ui.painter().clone();
    if let Some(tex) = thumb {
        let size = tex.size_vec2();
        if size.x > 0.0 && size.y > 0.0 {
            egui::Image::new(egui::load::SizedTexture::new(tex.id(), size)).uv(cover_uv(size, rect)).rounding(Rounding::same(CELL_RADIUS)).paint_at(ui, rect);
            return;
        }
    }
    painter.rect_filled(rect, CELL_RADIUS, alpha(t.text, 18));
    let k = (rect.width() / 132.0).clamp(1.0, 1.35);
    let box_rect = Rect::from_center_size(rect.center(), vec2(26.0, 26.0) * k);
    paint_icon(ui, box_rect, "file", 22.0 * k, alpha(t.text, 110));
}

/// Миниатюра в полосе дня с прозрачностью карточки: текстура тонируется и проявляется
/// вместе с пружиной.
fn paint_strip_cover(ui: &mut Ui, rect: Rect, thumb: Option<&TextureHandle>, t: &Tokens, opacity: f32) {
    let opacity = opacity.clamp(0.0, 1.0);
    if opacity <= 0.01 {
        return;
    }
    let a = (opacity * 255.0) as u8;
    let painter = ui.painter().clone();
    if let Some(tex) = thumb {
        let size = tex.size_vec2();
        if size.x > 0.0 && size.y > 0.0 {
            textured_rect(&painter, rect, 8.0, Color32::from_white_alpha(a), tex, cover_uv(size, rect));
            return;
        }
    }
    painter.rect_filled(rect, 8.0, alpha(t.text, (18.0 * opacity) as u8));
    if a > 150 {
        let box_rect = Rect::from_center_size(rect.center(), vec2(26.0, 26.0));
        paint_icon(ui, box_rect, "file", 22.0, alpha(t.text, (110.0 * opacity) as u8));
    }
}

fn paint_day_number(painter: &egui::Painter, rect: Rect, day: &str, on_image: bool, t: &Tokens) {
    // На крупных карточках широкого окна номер и плашка растут вместе с карточкой.
    let k = (rect.width() / 132.0).clamp(1.0, 1.35);
    if on_image {
        let galley = painter.layout_no_wrap(day.to_owned(), text_font(11.0 * k), Color32::WHITE);
        let pad = vec2(5.0, 2.0) * k;
        let bg = Rect::from_min_size(rect.min + vec2(6.0, 6.0) * k, galley.size() + pad * 2.0);
        painter.rect_filled(bg, bg.height() / 2.0, Color32::from_black_alpha(165));
        painter.galley(bg.min + pad, galley, Color32::WHITE);
    } else {
        painter.text(rect.min + vec2(9.0, 8.0) * k, Align2::LEFT_TOP, day, text_font(10.5 * k), alpha(t.text, 110));
    }
}

/// Правые полоски для дня с несколькими файлами: до двух полос, каждая из миниатюры
/// своего файла (второго и третьего). Пока миниатюра грузится/недоступна — нейтральная
/// тематическая заглушка, без подмены обложкой.
fn paint_stack(ui: &mut Ui, rect: Rect, cover: Option<&TextureHandle>, thumbs: &[Option<TextureHandle>], count: usize, t: &Tokens) {
    if cover.is_none() {
        return;
    }
    let painter = ui.painter().clone();
    let bands = (count - 1).min(2);
    let band_w = rect.width() * 0.30;
    let weights: &[f32] = if bands == 1 { &[1.0] } else { &[0.56, 0.44] };
    let mut x = rect.right() - band_w;
    for (i, weight) in weights.iter().enumerate().take(bands) {
        let w = band_w * weight;
        let band = Rect::from_min_size(pos2(x, rect.top()), vec2(w, rect.height()));
        let last = i + 1 == bands;
        let rounding = Rounding {
            nw: 0.0,
            ne: if last { CELL_RADIUS } else { 0.0 },
            sw: 0.0,
            se: if last { CELL_RADIUS } else { 0.0 },
        };
        match thumbs.get(i).and_then(Option::as_ref) {
            Some(tex) => {
                // Своя миниатюра полосы, вписанная по центру в её узкий прямоугольник.
                let uv = cover_uv(tex.size_vec2(), band);
                let mut shape = egui::epaint::RectShape::new(band, rounding, Color32::WHITE, Stroke::NONE);
                shape.fill_texture_id = tex.id();
                shape.uv = uv;
                painter.add(shape);
            }
            None => {
                // Заглушка в цветах темы (светлая/тёмная различаются через Tokens).
                painter.add(egui::epaint::RectShape::new(band, rounding, alpha(t.text, 20), Stroke::NONE));
            }
        }
        painter.line_segment([pos2(band.left(), rect.top()), pos2(band.left(), rect.bottom())], Stroke::new(1.0_f32, Color32::from_black_alpha(70)));
        x += w;
    }
    if count > 1 {
        // Значок раскрытия: число файлов и шеврон вниз (масштабируется с крупной карточкой).
        let k = (rect.width() / 132.0).clamp(1.0, 1.35);
        let label = count.to_string();
        let galley = painter.layout_no_wrap(label.clone(), text_font(10.0 * k), Color32::WHITE);
        let pill_w = galley.size().x + 24.0 * k;
        let bg = Rect::from_min_size(
            pos2(rect.right() - pill_w - 5.0 * k, rect.bottom() - galley.size().y - 9.0 * k),
            vec2(pill_w, galley.size().y + 6.0 * k),
        );
        painter.rect_filled(bg, bg.height() / 2.0, Color32::from_black_alpha(180));
        painter.galley(pos2(bg.left() + 5.0 * k, bg.center().y - galley.size().y / 2.0), galley, Color32::WHITE);
        let chevron = Rect::from_center_size(pos2(bg.right() - 8.0 * k, bg.center().y), vec2(10.0, 10.0) * k);
        paint_icon(ui, chevron, "chevron-down", 8.0 * k, Color32::WHITE);
    }
}

fn cover_uv(size: Vec2, rect: Rect) -> Rect {
    if size.x <= 0.0 || size.y <= 0.0 {
        return Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
    }
    let tex_aspect = size.x / size.y;
    let box_aspect = rect.width() / rect.height().max(1.0);
    if tex_aspect > box_aspect {
        let visible = (box_aspect / tex_aspect).clamp(0.0, 1.0);
        let x0 = (1.0 - visible) / 2.0;
        Rect::from_min_max(pos2(x0, 0.0), pos2(x0 + visible, 1.0))
    } else {
        let visible = (tex_aspect / box_aspect).clamp(0.0, 1.0);
        let y0 = (1.0 - visible) / 2.0;
        Rect::from_min_max(pos2(0.0, y0), pos2(1.0, y0 + visible))
    }
}

// ── Плавающая полоса дня ────────────────────────────────────────────────────────────────

/// Правило размещения полосы дня из C3: ячейка у левого края растёт вправо, у правого —
/// влево, а ячейка с местом с обеих сторон остаётся по центру под ней; панель всегда
/// держит `STRIP_EDGE_INSET` от краёв окна.
fn strip_panel_rect(view: Rect, anchor: Rect, count: usize) -> Rect {
    let visible = count.clamp(1, STRIP_VISIBLE_ITEMS);
    let panel_w = (visible as f32 * STRIP_ITEM_W + visible.saturating_sub(1) as f32 * STRIP_ITEM_GAP + STRIP_PADDING_X * 2.0)
        .min((view.width() - STRIP_EDGE_INSET * 2.0).max(1.0));
    let panel_h = STRIP_HEIGHT.min((view.height() - STRIP_EDGE_INSET * 2.0).max(1.0));

    let centered = anchor.center().x - panel_w / 2.0;
    let left_zone = view.left() + STRIP_EDGE_INSET + panel_w / 2.0;
    let right_zone = view.right() - STRIP_EDGE_INSET - panel_w / 2.0;
    let preferred_left = if anchor.center().x < left_zone {
        anchor.left()
    } else if anchor.center().x > right_zone {
        anchor.right() - panel_w
    } else {
        centered
    };
    let min_left = view.left() + STRIP_EDGE_INSET;
    let max_left = (view.right() - STRIP_EDGE_INSET - panel_w).max(min_left);
    let x = preferred_left.clamp(min_left, max_left);

    let min_top = view.top() + STRIP_EDGE_INSET;
    let max_top = (view.bottom() - STRIP_EDGE_INSET - panel_h).max(min_top);
    let below = anchor.bottom() + STRIP_ANCHOR_GAP;
    let above = anchor.top() - STRIP_ANCHOR_GAP - panel_h;
    let preferred_top = if below + panel_h <= view.bottom() - STRIP_EDGE_INSET { below } else { above };
    let y = preferred_top.clamp(min_top, max_top);

    Rect::from_min_size(pos2(x, y), vec2(panel_w, panel_h))
}

// ── Большое превью ──────────────────────────────────────────────────────────────────────

struct PreviewTexture {
    key: PreviewKey,
    texture: TextureHandle,
    used: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PreviewKey {
    Disk(Option<SystemTime>, u64),
}

struct PendingPreview {
    path: String,
    key: PreviewKey,
    slot: Arc<Mutex<PendingResult>>,
}

struct PendingResult {
    done: bool,
    image: Option<ColorImage>,
}

struct Preview {
    paths: Vec<String>,
    index: usize,
    caption: String,
    removable: Removable,
    textures: HashMap<String, PreviewTexture>,
    keys: HashMap<String, PreviewKey>,
    failed: HashMap<String, PreviewKey>,
    pending: Option<PendingPreview>,
    anchor: Option<Rect>,
    opened_at: Option<f64>,
}

impl Preview {
    fn new(paths: Vec<String>, index: usize, caption: String, removable: Removable) -> Self {
        let index = index.min(paths.len().saturating_sub(1));
        Self {
            paths,
            index,
            caption,
            removable,
            textures: HashMap::new(),
            keys: HashMap::new(),
            failed: HashMap::new(),
            pending: None,
            anchor: None,
            opened_at: None,
        }
    }

    /// 0 у нажатой миниатюры, 1 — когда просмотрщик раскрылся. Без якоря (тесты) — уже 1.
    fn open_progress(&self, now: f64) -> f32 {
        if self.anchor.is_none() {
            return 1.0;
        }
        self.opened_at.map_or(1.0, |opened| (((now - opened) / PREVIEW_OPEN_SECONDS) as f32).clamp(0.0, 1.0))
    }
}

fn trim_preview_textures(preview: &mut Preview) {
    while preview.textures.len() > PREVIEW_TEXTURE_CACHE {
        let Some(oldest) = preview.textures.iter().min_by_key(|(_, e)| e.used).map(|(p, _)| p.clone()) else { break };
        preview.textures.remove(&oldest);
    }
}

impl HomeCalendar {
    fn preview_texture(&mut self, ctx: &egui::Context, preview: &mut Preview, path: &str) -> Option<TextureHandle> {
        let opts = texture_options();
        let meta = std::fs::metadata(path).ok()?;
        let modified = meta.modified().ok();
        let len = meta.len();
        let key = PreviewKey::Disk(modified, len);
        preview.keys.insert(path.to_owned(), key);
        if preview.failed.get(path).is_some_and(|k| *k != key) {
            preview.failed.remove(path);
        }
        if let Some(entry) = preview.textures.get_mut(path) {
            if entry.key == key {
                entry.used = Instant::now();
                return Some(entry.texture.clone());
            }
            preview.textures.remove(path);
        }
        if preview.failed.get(path) == Some(&key) {
            return None;
        }

        // Сначала забираем готовый результат единственного фонового декодера.
        if let Some(pending) = preview.pending.take() {
            let (done, image) = {
                let mut slot = pending.slot.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                (slot.done, if slot.done { slot.image.take() } else { None })
            };
            if done {
                if let Some(image) = image {
                    let texture = ctx.load_texture(format!("home_preview_{}", pending.path), image, opts);
                    preview.textures.insert(pending.path.clone(), PreviewTexture { key: pending.key, texture, used: Instant::now() });
                } else {
                    preview.failed.insert(pending.path.clone(), pending.key);
                }
                trim_preview_textures(preview);
            } else {
                preview.pending = Some(pending);
            }
        }
        if let Some(entry) = preview.textures.get_mut(path) {
            if entry.key == key {
                entry.used = Instant::now();
                return Some(entry.texture.clone());
            }
        }
        if preview.failed.get(path) == Some(&key) {
            return None;
        }

        // Один ограниченный фоновый декод за раз: быстрый перебор стрелками не породит
        // поток декодеров. Пока он идёт, показывается миниатюра 256px.
        if preview.pending.is_none() {
            let slot = Arc::new(Mutex::new(PendingResult { done: false, image: None }));
            let worker_slot = Arc::clone(&slot);
            let path_owned = path.to_owned();
            let ctx_worker = ctx.clone();
            let mtime = modified.unwrap_or(SystemTime::UNIX_EPOCH).duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            std::thread::spawn(move || {
                let image = std::panic::catch_unwind(|| crate::file_viewer::load_thumb_px(Path::new(&path_owned), mtime, len, PREVIEW_MAX_DIM)).ok().flatten();
                if let Ok(mut slot) = worker_slot.lock() {
                    slot.image = image;
                    slot.done = true;
                }
                ctx_worker.request_repaint();
            });
            preview.pending = Some(PendingPreview { path: path.to_owned(), key, slot });
        }
        None
    }

    /// Большое превью поверх всего окна: клик по картинке открывает файл, стрелки листают
    /// файлы дня, Esc закрывает.
    pub fn show_preview(&mut self, ctx: &egui::Context) -> Option<HomeAction> {
        let Some(mut preview) = self.preview.take() else { return None };
        let progress = preview.open_progress(ctx.input(|i| i.time));
        let animating = progress < 1.0;
        if animating {
            ctx.request_repaint();
        }
        let mut step = 0i32;
        let mut close = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape));
        let mut open = false;
        let mut remove = false;
        let mut clear = false;

        // Шаг во время анимации открытия сменил бы картинку на лету — ждём её конца.
        if preview.paths.len() > 1 && !animating {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowRight)) {
                step = 1;
            }
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::ArrowLeft)) {
                step = -1;
            }
        }

        let path = preview.paths.get(preview.index).cloned().unwrap_or_default();
        let high_res = self.preview_texture(ctx, &mut preview, &path);
        let thumb = self.thumb(ctx, &path);
        let texture = high_res.or(thumb);
        let index = preview.index;
        let total = preview.paths.len();
        let caption = preview.caption.clone();
        let removable = preview.removable;
        let file_name = self.title_of(&path);

        if !close {
            let screen = ctx.screen_rect();
            egui::Area::new(Id::new("home_large_preview")).order(egui::Order::Foreground).fixed_pos(screen.min).show(ctx, |ui| {
                let (bg_rect, bg_resp) = ui.allocate_exact_size(screen.size(), Sense::click());
                let painter = ui.painter().clone();
                let ease = preview_open_ease(progress);
                painter.rect_filled(bg_rect, 0.0, Color32::from_black_alpha((198.0 * ease) as u8));

                let tex_size = texture.as_ref().map(|t| t.size_vec2()).filter(|s| s.x > 0.0 && s.y > 0.0).unwrap_or(vec2(320.0, 220.0));
                let fitted = fit_size(tex_size, vec2(screen.width() * 0.72, screen.height() * 0.62));
                let image_rect = Rect::from_center_size(screen.center() + vec2(0.0, -6.0), fitted);
                let tray = image_rect.expand(10.0);
                let anchor = preview.anchor.unwrap_or(image_rect);
                let frame_inner = preview_frame(anchor, image_rect, progress);
                let frame_tray = preview_frame(anchor, tray, progress);
                painter.rect_filled(frame_tray.expand(10.0), 22.0, Color32::from_black_alpha((42.0 * ease) as u8));
                painter.rect_filled(frame_tray, 16.0, Color32::from_black_alpha((235.0 * ease) as u8));
                painter.rect_stroke(frame_tray, 16.0, Stroke::new(1.0_f32, Color32::from_white_alpha((18.0 * ease) as u8)));

                if let Some(tex) = &texture {
                    let uv = cover_uv(tex.size_vec2(), frame_inner);
                    let radius = CELL_RADIUS * (1.0 - ease);
                    textured_rect(&painter, frame_inner, radius, Color32::WHITE, tex, uv);
                } else {
                    let icon_box = Rect::from_center_size(frame_inner.center(), vec2(44.0, 44.0));
                    paint_icon(ui, icon_box, "file", 36.0, Color32::from_white_alpha((120.0 * ease) as u8));
                }

                let image_resp = ui.interact(image_rect, ui.id().with("preview_image"), Sense::click());
                image_resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &file_name));
                let image_resp = image_resp.on_hover_cursor(CursorIcon::PointingHand).on_hover_text(path.as_str());
                if !animating {
                    if image_resp.clicked() {
                        open = true;
                    }
                    if removable != Removable::None {
                        image_resp.context_menu(|ui| match removable {
                            Removable::Recent => {
                                if ui.button("从最近列表中移除").clicked() {
                                    remove = true;
                                    ui.close_menu();
                                }
                                if ui.button("清空最近列表").clicked() {
                                    clear = true;
                                    ui.close_menu();
                                }
                            }
                            Removable::Unsaved => {
                                if ui.button("删除未保存副本").clicked() {
                                    remove = true;
                                    ui.close_menu();
                                }
                            }
                            Removable::None => {}
                        });
                    }
                }

                // Подписи и стрелки появляются в последней трети раскрытия.
                let controls = ((progress - 0.62) / 0.38).clamp(0.0, 1.0);
                if total > 1 && controls > 0.0 {
                    for side in [-1i32, 1] {
                        let center = pos2(image_rect.center().x + side as f32 * (image_rect.width() / 2.0 + 34.0), image_rect.center().y);
                        let circle_rect = Rect::from_center_size(center, vec2(34.0, 34.0));
                        let resp = ui.interact(circle_rect, ui.id().with(("preview_step", side)), Sense::click());
                        let fill = if resp.hovered() { Color32::from_white_alpha((70.0 * controls) as u8) } else { Color32::from_black_alpha((150.0 * controls) as u8) };
                        painter.circle_filled(center, 17.0, fill);
                        paint_icon(ui, circle_rect, if side < 0 { "chevron-left" } else { "chevron-right" }, 16.0, Color32::from_white_alpha((255.0 * controls) as u8));
                        if resp.clicked() && !animating {
                            step = side;
                        }
                    }
                }

                let date_line = if total > 1 { format!("{caption} · {} / {total}", index + 1) } else { caption.clone() };
                if !date_line.is_empty() {
                    painter.text(
                        pos2(image_rect.center().x, image_rect.top() - 34.0),
                        Align2::CENTER_CENTER,
                        date_line,
                        text_font(12.5),
                        Color32::from_white_alpha((190.0 * controls) as u8),
                    );
                }
                painter.text(
                    pos2(image_rect.center().x, image_rect.bottom() + 22.0),
                    Align2::CENTER_CENTER,
                    &file_name,
                    text_font(15.0),
                    Color32::from_white_alpha((255.0 * controls) as u8),
                );
                painter.text(
                    pos2(screen.center().x, screen.bottom() - 24.0),
                    Align2::CENTER_CENTER,
                    "Esc 或点击空白处关闭",
                    text_font(11.0),
                    Color32::from_white_alpha((120.0 * controls) as u8),
                );

                if close || bg_resp.clicked() {
                    close = true;
                }
            });
        }

        if step != 0 && total > 1 {
            preview.index = ((preview.index as i32 + step).rem_euclid(total as i32)) as usize;
            ctx.request_repaint();
            close = false;
        }
        if open {
            return Some(action_for_open(preview.removable, &path));
        }
        if remove {
            return Some(match preview.removable {
                Removable::Unsaved => HomeAction::RemoveRecovery(path.clone()),
                _ => HomeAction::RemoveRecent(path.clone()),
            });
        }
        if clear {
            return Some(HomeAction::ClearRecent);
        }
        if !close {
            self.preview = Some(preview);
        }
        None
    }
}

fn fit_size(size: Vec2, bounds: Vec2) -> Vec2 {
    if size.x <= 0.0 || size.y <= 0.0 {
        return bounds;
    }
    let scale = (bounds.x / size.x).min(bounds.y / size.y);
    size * scale.max(0.0)
}

/// Кубическое ease-out: рамка быстро покидает миниатюру и плавно встаёт в просмотрщик.
fn preview_open_ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

/// Промежуточная рамка между нажатой миниатюрой и раскрытым просмотрщиком.
fn preview_frame(anchor: Rect, target: Rect, progress: f32) -> Rect {
    let e = preview_open_ease(progress);
    Rect::from_min_max(anchor.min + (target.min - anchor.min) * e, anchor.max + (target.max - anchor.max) * e)
}

/// Пружина SwiftUI `.spring(response:dampingFraction:)` как кривая 0→1.
fn spring_value(elapsed: f64, response: f32, damping: f32) -> f32 {
    if elapsed <= 0.0 {
        return 0.0;
    }
    let omega = std::f32::consts::TAU / response.max(0.001);
    let zeta = damping.clamp(0.0, 0.999);
    let damped = (omega * (1.0 - zeta * zeta).max(0.0).sqrt()).max(0.0001);
    let t = elapsed as f32;
    let decay = (-zeta * omega * t).exp();
    1.0 - decay * ((damped * t).cos() + (zeta * omega / damped) * (damped * t).sin())
}

fn strip_open_progress(elapsed: f64) -> f32 {
    if elapsed >= STRIP_SETTLE_SECONDS {
        1.0
    } else {
        spring_value(elapsed, STRIP_REVEAL_RESPONSE, STRIP_REVEAL_DAMPING)
    }
}

fn strip_item_progress(elapsed: f64, index: usize) -> f32 {
    let t = elapsed - index as f64 * STRIP_ITEM_STAGGER;
    if t <= 0.0 {
        0.0
    } else if t >= 0.60 {
        1.0
    } else {
        spring_value(t, STRIP_ITEM_RESPONSE, STRIP_ITEM_DAMPING)
    }
}

fn strip_close_progress(elapsed: f64) -> f32 {
    if elapsed >= STRIP_CLOSE_SECONDS {
        0.0
    } else {
        1.0 - spring_value(elapsed, STRIP_CLOSE_RESPONSE, STRIP_CLOSE_DAMPING)
    }
}

fn strip_close_opacity(elapsed: f64) -> f32 {
    if elapsed <= STRIP_CLOSE_FADE_DELAY {
        1.0
    } else {
        (1.0 - (elapsed - STRIP_CLOSE_FADE_DELAY) / STRIP_CLOSE_FADE_SECONDS).clamp(0.0, 1.0) as f32
    }
}

/// C3 `scaleEffect(x: 0.22→1, anchor: .center)` плюс смещение к ячейке дня.
fn strip_open_frame(view: Rect, anchor: Rect, settled: Rect, reveal: f32) -> Rect {
    let width = (settled.width() * (STRIP_REVEAL_SCALE + (1.0 - STRIP_REVEAL_SCALE) * reveal)).max(1.0);
    let center_x = settled.center().x + (anchor.center().x - settled.center().x) * (1.0 - reveal);
    let min_left = view.left() + STRIP_EDGE_INSET;
    let max_left = (view.right() - STRIP_EDGE_INSET - width).max(min_left);
    let x = (center_x - width / 2.0).clamp(min_left, max_left);
    Rect::from_min_size(pos2(x, settled.top()), vec2(width, settled.height()))
}

impl crate::PaintApp {
    /// Модальное окно «Открыть»: выбор из недавних миниатюр (4 в ряд, прокрутка от
    /// «最近» к месяцам), слева — «新建画布», «打开…», вкладки и месяцы.
    pub(crate) fn open_picker_window(&mut self, ctx: &egui::Context) {
        if !self.picker_open {
            return;
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) && !self.home_calendar.preview_open() {
            self.close_picker();
            return;
        }
        let recent: Vec<String> = self.recent.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let recovery: Vec<(String, String)> = self.recovery.iter().map(|e| (e.file.to_string_lossy().into_owned(), e.title())).collect();
        let data = self.home_calendar.sync(&recent, &recovery);

        let screen = ctx.screen_rect();
        let avail = ctx.available_rect();
        // Внутренний размер содержимого; тёмную рамку и заголовок рисует общее окно диалога.
        let content_w = (avail.width() - 90.0).clamp(740.0, 1016.0);
        let content_h = (avail.height() - 120.0).clamp(420.0, 610.0);
        // Затемнение и блокировка кликов под окном — как у окна нового холста.
        egui::Area::new(Id::new("open_picker_scrim")).order(egui::Order::Middle).fixed_pos(screen.min).show(ctx, |ui| {
            ui.set_clip_rect(screen);
            let rect = Rect::from_min_size(screen.min, screen.size());
            let _ = ui.interact(rect, ui.id().with("block"), Sense::click_and_drag());
            let a = if sai_ui::is_dark() { 130 } else { 60 };
            ui.painter().rect_filled(rect, 0.0, Color32::from_black_alpha(a));
        });
        // Центр окна приложения (первый кадр — по центру; дальше egui помнит позицию).
        let ppp = ctx.pixels_per_point();
        let dlg_frame = sai_ui::dialog_frame(ppp);
        let dlg_title = sai_ui::dialog_title_h(ppp);
        let total_w = content_w + 2.0 * dlg_frame;
        let total_h = content_h + 2.0 * dlg_frame + dlg_title;
        let left = avail.left() + ((avail.width() - total_w) * 0.5).max(0.0);
        let top = avail.top() + ((avail.height() - total_h) * 0.5).max(0.0) - 12.0;
        let mut open = true;
        let mut action: Option<HomeAction> = None;
        // Тело без полей: сетка доходит до самой рамки окна.
        crate::sai_ui::dialog(tr("Открыть"))
            .id(Id::new("open_picker_card"))
            .open(&mut open)
            .collapsible(false)
            .resizable(false)
            .order(egui::Order::Foreground)
            .padding(egui::Margin::same(0.0))
            .default_pos(pos2(left, top))
            .min_width(content_w)
            .max_width(content_w)
            .min_height(content_h + dlg_title)
            .max_height(content_h + dlg_title)
            .show(ctx, |ui| {
                action = self.home_calendar.picker_ui(ui, &data, vec2(content_w, content_h));
            });
        if !open {
            self.close_picker();
            return;
        }
        if action.is_none() {
            action = self.home_calendar.show_preview(ctx);
        }
        self.apply_picker_action(action);
    }

    /// Закрыть окно «Открыть» и вернуть домашней странице её источник.
    fn close_picker(&mut self) {
        self.picker_open = false;
        self.home_calendar.leave_picker();
    }

    fn apply_picker_action(&mut self, action: Option<HomeAction>) {
        let Some(a) = action else { return };
        match a {
            HomeAction::Open(path) => {
                self.close_picker();
                self.open(PathBuf::from(path));
            }
            HomeAction::Restore(path) => {
                if let Some(e) = self.recovery.iter().find(|e| e.file.to_string_lossy() == path).cloned() {
                    self.close_picker();
                    self.restore_recovery(&e);
                }
            }
            HomeAction::RemoveRecent(path) => {
                self.recent.retain(|p| p.to_string_lossy() != path);
                self.save_settings();
            }
            HomeAction::ClearRecent => {
                self.recent.clear();
                self.save_settings();
            }
            HomeAction::RemoveRecovery(path) => {
                if let Some(i) = self.recovery.iter().position(|e| e.file.to_string_lossy() == path) {
                    let e = self.recovery.remove(i);
                    crate::remove_recovery_entry(&e);
                    self.recovery_strip.forget(&e.file);
                }
            }
            HomeAction::NewCanvas => {
                self.close_picker();
                self.show_new = true;
            }
            HomeAction::OpenDialog => {
                self.close_picker();
                self.ask_open_native();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn month_grid_is_sunday_first_and_has_every_day() {
        assert_eq!(days_in_month(2026, 12), 31);
        assert_eq!(days_in_month(2028, 2), 29, "високосный февраль");
        assert_eq!(days_in_month(2026, 2), 28);
        let first = HomeDate::new(2026, 12, 1).unwrap();
        assert_eq!(first.weekday_sun0(), 2, "1 декабря 2026 — вторник");
    }

    #[test]
    fn civil_roundtrip_matches_epoch() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(civil_from_days(0), HomeDate { year: 1970, month: 1, day: 1 });
        let d = HomeDate::new(2026, 12, 19).unwrap();
        let back = civil_from_days(days_from_civil(d.year, d.month, d.day));
        assert_eq!(back, d);
    }

    #[test]
    fn cell_size_fits_seven_columns() {
        let (cell, gap) = grid_metrics(MAX_CONTENT_W);
        assert!((cell - MAX_CELL).abs() < 0.001);
        assert!((gap - MAX_CELL_GAP).abs() < 0.001);
        assert!((7.0 * cell + 6.0 * gap - MAX_CONTENT_W).abs() < 0.001);
        // На ширине исходной сетки карточка остаётся прежней, а на узкой — вписывается в семь колонок.
        let (base, base_gap) = grid_metrics(GRID_BASE_W);
        assert!((base - 132.0).abs() < 0.001);
        assert!((base_gap - CELL_GAP).abs() < 0.001);
        let (small, small_gap) = grid_metrics(400.0);
        assert!(7.0 * small + 6.0 * small_gap <= 400.0 + 0.001);
        // За пределом максимальной ширины метрики не растут — поля остаются по бокам.
        assert_eq!(grid_metrics(2400.0), grid_metrics(MAX_CONTENT_W));
        // На широком окне и карточки, и промежутки крупнее исходных.
        let (big, big_gap) = grid_metrics(1200.0);
        assert!(big > 132.0 && big_gap > CELL_GAP);
    }

    #[test]
    fn day_caption_is_chinese() {
        let d = HomeDate::new(2026, 3, 5).unwrap();
        assert_eq!(day_caption(d), "2026年3月5日");
        assert_eq!(month_title(2026, 12), "2026年12月");
    }

    fn calendar_with_months(today: HomeDate, months: &[(i32, u32)]) -> CalendarData {
        let map: BTreeMap<(i32, u32), usize> = months.iter().map(|&k| (k, 1)).collect();
        CalendarData {
            days: BTreeMap::new(),
            months: map,
            paths: Vec::new(),
            dated: Vec::new(),
            recent: Vec::new(),
            source: SourceKind::Recent,
            today,
        }
    }

    #[test]
    fn timeline_feed_lists_artwork_months_newest_first_without_future_placeholders() {
        let today = HomeDate::new(2027, 1, 1).unwrap();
        let data = calendar_with_months(today, &[(2026, 12), (2026, 11), (2026, 10), (2026, 8)]);
        // Текущий месяц (2027-01) нужен для клетки «сегодня», но 2026-09 и будущие
        // 2027-02..12 не выдумываются.
        assert_eq!(
            data.feed_months(),
            vec![(2027, 1), (2026, 12), (2026, 11), (2026, 10), (2026, 8)]
        );
        assert_eq!(data.newest_month_with_artwork(), Some((2026, 12)));
    }

    #[test]
    fn timeline_feed_keeps_current_month_once_and_handles_empty_history() {
        let today = HomeDate::new(2026, 12, 20).unwrap();
        let data = calendar_with_months(today, &[(2026, 12), (2026, 10)]);
        assert_eq!(data.feed_months(), vec![(2026, 12), (2026, 10)]);
        assert_eq!(data.newest_month_with_artwork(), Some((2026, 12)));

        let empty = calendar_with_months(today, &[]);
        assert_eq!(empty.feed_months(), vec![(2026, 12)]);
        assert_eq!(empty.newest_month_with_artwork(), None);
    }

    #[test]
    fn search_matches_title_and_date() {
        let d = HomeDate::new(2026, 12, 19).unwrap();
        assert!(search_matches("E:/a/花花.psd", d, "花花", None, "花花.psd"));
        assert!(search_matches("E:/a/x.sai2", d, "2026-12-19", None, "x.sai2"));
        assert!(search_matches("E:/a/x.sai2", d, "sai2", Some("SAI2"), "x.sai2"));
        assert!(!search_matches("E:/a/x.sai2", d, "", Some("PSD"), "x.sai2"));
    }

    fn test_texture(ctx: &egui::Context, name: &str, rgb: [u8; 3]) -> TextureHandle {
        let mut pixels = Vec::with_capacity(16);
        for _ in 0..4 {
            pixels.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
        ctx.load_texture(name, ColorImage::from_rgba_unmultiplied([2, 2], &pixels), TextureOptions::LINEAR)
    }

    fn capture_stack_frame(ctx: &egui::Context, area_id: &str, content: impl Fn(&mut Ui)) -> egui::FullOutput {
        let raw = || egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 400.0))), ..Default::default() };
        // Первый проход Area — измерительный (invisible), второй уже рисует shapes.
        let _ = ctx.run(raw(), |ctx| {
            egui::Area::new(Id::new(area_id)).fixed_pos(pos2(0.0, 0.0)).fade_in(false).show(ctx, |ui| content(ui));
        });
        ctx.run(raw(), |ctx| {
            egui::Area::new(Id::new(area_id)).fixed_pos(pos2(0.0, 0.0)).fade_in(false).show(ctx, |ui| content(ui));
        })
    }

    fn stack_band_shapes(output: &egui::FullOutput, cell_side: f32) -> Vec<(Rect, egui::TextureId, Color32)> {
        let mut bands: Vec<(Rect, egui::TextureId, Color32)> = output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Rect(shape) if (shape.rect.height() - cell_side).abs() < 0.01 && shape.rect.width() < cell_side * 0.5 => {
                    Some((shape.rect, shape.fill_texture_id, shape.fill))
                }
                _ => None,
            })
            .collect();
        bands.sort_by(|a, b| a.0.left().partial_cmp(&b.0.left()).unwrap_or(std::cmp::Ordering::Equal));
        bands
    }

    #[test]
    fn stack_bands_use_each_files_own_thumbnail() {
        let ctx = egui::Context::default();
        let cover = test_texture(&ctx, "cover", [255, 0, 0]);
        let second = test_texture(&ctx, "second", [0, 0, 255]);
        let third = test_texture(&ctx, "third", [0, 255, 0]);
        let thumbs = [Some(second.clone()), Some(third.clone())];
        let side = 132.0_f32;
        let output = capture_stack_frame(&ctx, "stack_bands_test", |ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(side, side), Sense::hover());
            paint_stack(ui, rect, Some(&cover), &thumbs, 4, &Tokens::get());
        });
        let bands = stack_band_shapes(&output, side);
        assert_eq!(bands.len(), 2, "две полосы для четырёх файлов");
        let band_w = side * 0.30;
        assert!((bands[0].0.width() - band_w * 0.56).abs() < 0.05);
        assert!((bands[1].0.width() - band_w * 0.44).abs() < 0.05);
        assert_eq!(bands[0].1, second.id(), "левая полоса — миниатюра 2-го файла");
        assert_eq!(bands[1].1, third.id(), "правая полоса — миниатюра 3-го файла");
        assert!(bands.iter().all(|(_, tex, _)| *tex != cover.id()), "обложка не должна подменять полосы стопки");
    }

    #[test]
    fn stack_band_missing_thumbnail_uses_theme_placeholder() {
        let ctx = egui::Context::default();
        let cover = test_texture(&ctx, "cover", [255, 0, 0]);
        let third = test_texture(&ctx, "third", [0, 255, 0]);
        let thumbs = [None, Some(third.clone())];
        let side = 132.0_f32;
        let theme_text = Tokens::get().text;
        let output = capture_stack_frame(&ctx, "stack_band_placeholder_test", |ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(side, side), Sense::hover());
            paint_stack(ui, rect, Some(&cover), &thumbs, 3, &Tokens::get());
        });
        let bands = stack_band_shapes(&output, side);
        assert_eq!(bands.len(), 2);
        assert!(bands.iter().all(|(_, tex, _)| *tex != cover.id()));
        assert_eq!(bands[0].2, alpha(theme_text, 20), "заглушка использует цвет темы");
        assert_eq!(bands[1].1, third.id(), "готовая полоса рисуется своей миниатюрой");
    }

    #[test]
    fn single_stack_band_fills_full_stack_width() {
        let ctx = egui::Context::default();
        let cover = test_texture(&ctx, "cover", [255, 0, 0]);
        let second = test_texture(&ctx, "second", [0, 0, 255]);
        let thumbs = [Some(second.clone()), None];
        let side = 132.0_f32;
        let output = capture_stack_frame(&ctx, "stack_single_band_test", |ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(side, side), Sense::hover());
            paint_stack(ui, rect, Some(&cover), &thumbs[..1], 2, &Tokens::get());
        });
        let bands = stack_band_shapes(&output, side);
        assert_eq!(bands.len(), 1);
        assert!((bands[0].0.width() - side * 0.30).abs() < 0.05);
        assert_eq!(bands[0].1, second.id());
    }
}