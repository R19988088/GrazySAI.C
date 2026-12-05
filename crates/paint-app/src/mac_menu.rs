//! Системная строка меню macOS (NSMenu) и кнопки в заголовке окна.
//! Пункты складываются в очередь, `PaintApp` забирает их в начале кадра и выполняет
//! теми же путями, что и клавиши/меню в окне.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use objc2::rc::Retained;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSButton, NSButtonType, NSMenu, NSMenuItem,
    NSView, NSWindow, NSWindowButton,
};
use objc2_foundation::{MainThreadMarker, NSObject, NSPoint, NSRect, NSSize, NSString};

use crate::i18n::tr;
use crate::keys::{self, Action};
use crate::FilterKind;

#[derive(Clone, Copy)]
pub enum Cmd {
    Action(Action),
    Filter(FilterKind),
    About,
    Settings,
    Keys,
    Github,
    Update,
    Quit,
    Plugins,
    PluginsFolder,
    FlipView,
    Fit,
    CanvasResize(bool),
    CanvasGray,
    CanvasFlip(u8),
    CanvasTrim,
    CanvasBgColor,
    CanvasBgMode(u8),
    CanvasFxColor(u8),
    AnimFolder,
    AnimCel,
    AnimTimeline,
    AnimWindow,
    AnimOnion,
    AnimOnionSettings,
    Lang(&'static str),
    Dark,
    Scale(u8),
    TogglePanel(usize),
    SeparatePanel(usize),
    History,
    Hints,
    Library,
    SaveNumbered,
    SaveBrushes,
    Watermark,
    Export(&'static str),
    ViewerOpen,
    ViewerSave,
    ToggleViewer,
    CopyBounds,
    LayerNew(u8),
    Layer3D,
    Layer3DWindow,
    LayerAdjust(u8),
    LayerPuppet,
    LayerStyle,
    LayerAction(u8),
    LayerTurn(u8),
    LayerMask(u8),
    LayerColorize,
    LayerRasterize,
    LayerOutline,
    LayerLuminance,
}

static PENDING: Mutex<Option<Cmd>> = Mutex::new(None);
/// Пункты в порядке добавления: тег пункта — индекс сюда.
static ITEMS: Mutex<Vec<Option<Cmd>>> = Mutex::new(Vec::new());
static CTX: OnceLock<eframe::egui::Context> = OnceLock::new();
static INSTALLED: AtomicBool = AtomicBool::new(false);
static TITLEBAR: AtomicBool = AtomicBool::new(false);
static TARGET_PTR: std::sync::atomic::AtomicPtr<MenuTarget> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

pub fn take() -> Option<Cmd> {
    PENDING.lock().ok().and_then(|mut p| p.take())
}

fn push(cmd: Cmd) {
    if let Ok(mut p) = PENDING.lock() {
        *p = Some(cmd);
    }
    if let Some(ctx) = CTX.get() {
        ctx.request_repaint();
    }
}

define_class!(
    // SAFETY: NSObject не требует ничего от подкласса, своих ivar нет.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = ()]
    struct MenuTarget;
    impl MenuTarget {
        // SAFETY: сигнатура совпадает с target/action AppKit.
        #[unsafe(method(menuAction:))]
        fn menu_action(&self, sender: &NSMenuItem) {
            let idx = sender.tag();
            if idx < 0 {
                return;
            }
            let cmd = ITEMS.lock().ok().and_then(|v| v.get(idx as usize).copied().flatten());
            if let Some(cmd) = cmd {
                push(cmd);
            }
        }

        // SAFETY: сигнатуры совпадают с target/action AppKit.
        #[unsafe(method(flipAction:))]
        fn flip_action(&self, _sender: &NSButton) {
            push(Cmd::FlipView);
        }

        // SAFETY: сигнатуры совпадают с target/action AppKit.
        #[unsafe(method(pluginsAction:))]
        fn plugins_action(&self, _sender: &NSButton) {
            push(Cmd::Plugins);
        }

        // SAFETY: сигнатуры совпадают с target/action AppKit.
        #[unsafe(method(filtersAction:))]
        fn filters_action(&self, sender: &NSButton) {
            if MainThreadMarker::new().is_none() {
                return;
            }
            let Some(mtm) = MainThreadMarker::new() else { return };
            // SAFETY: главный поток, AppKit.
            unsafe {
                let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(""));
                {
                    if let Ok(mut items) = ITEMS.lock() {
                        build_entries(mtm, self, &menu, filters_entries(), &mut items);
                    }
                }
                let _ = menu.popUpMenuPositioningItem_atLocation_inView(
                    None,
                    NSPoint::new(0.0, 0.0),
                    Some(sender),
                );
            }
        }
    }
);

impl MenuTarget {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(());
        // SAFETY: обычный init у NSObject.
        unsafe { msg_send![super(this), init] }
    }
}

fn action_label(a: Action) -> &'static str {
    keys::ALL.iter().find(|e| e.0 == a).map(|e| e.2).unwrap_or("")
}

/// Заголовок без подсказки клавиши: «Файл(F)» → «Файл».
fn bare(key: &'static str) -> String {
    let t = tr(key);
    match t.rfind('(') {
        Some(i) if t.ends_with(')') => t[..i].trim_end().to_string(),
        _ => t.to_string(),
    }
}

#[derive(Clone)]
enum Entry {
    Sep,
    Cmd(Cmd),
    Sub(&'static str, Vec<Entry>),
}

fn entries(menu: Menu) -> Vec<Entry> {
    use Action as A;
    use Cmd::Action as C;
    match menu {
        Menu::App => vec![
            Entry::Cmd(Cmd::About),
            Entry::Sep,
            Entry::Cmd(Cmd::Settings),
            Entry::Cmd(Cmd::Keys),
            Entry::Sep,
            Entry::Cmd(Cmd::Plugins),
            Entry::Cmd(Cmd::PluginsFolder),
            Entry::Sep,
            Entry::Cmd(Cmd::Quit),
        ],
        Menu::File => vec![
            Entry::Cmd(C(A::New)),
            Entry::Cmd(C(A::Open)),
            Entry::Sep,
            Entry::Cmd(C(A::Save)),
            Entry::Cmd(C(A::SaveAs)),
            Entry::Cmd(Cmd::SaveNumbered),
            Entry::Cmd(Cmd::SaveBrushes),
            Entry::Sep,
            Entry::Sub("Экспорт", export_entries()),
            Entry::Sep,
            Entry::Cmd(Cmd::ViewerOpen),
            Entry::Cmd(Cmd::ViewerSave),
            Entry::Cmd(Cmd::ToggleViewer),
            Entry::Sep,
            Entry::Cmd(Cmd::Watermark),
            Entry::Sep,
            Entry::Cmd(C(A::FromClipboard)),
            Entry::Sep,
            Entry::Cmd(C(A::Close)),
            Entry::Sep,
            Entry::Cmd(Cmd::Quit),
        ],
        Menu::Edit => vec![
            Entry::Cmd(C(A::Undo)),
            Entry::Cmd(C(A::Redo)),
            Entry::Sep,
            Entry::Cmd(C(A::Cut)),
            Entry::Cmd(C(A::Copy)),
            Entry::Cmd(C(A::Paste)),
            Entry::Sep,
            Entry::Cmd(Cmd::CopyBounds),
        ],
        Menu::Canvas => vec![
            Entry::Cmd(Cmd::CanvasResize(true)),
            Entry::Cmd(Cmd::CanvasResize(false)),
            Entry::Cmd(Cmd::CanvasGray),
            Entry::Sep,
            Entry::Cmd(Cmd::CanvasFlip(0)),
            Entry::Cmd(Cmd::CanvasFlip(1)),
            Entry::Cmd(Cmd::CanvasFlip(2)),
            Entry::Cmd(Cmd::CanvasFlip(3)),
            Entry::Sep,
            Entry::Cmd(Cmd::CanvasTrim),
            Entry::Sep,
            Entry::Cmd(Cmd::CanvasBgColor),
            Entry::Sub("Фон холста", bg_entries()),
            Entry::Sub("Цвет эффектов слоя", fx_entries()),
        ],
        Menu::Layer => vec![
            Entry::Cmd(C(A::LayerAbove)),
            Entry::Cmd(C(A::LayerBelow)),
            Entry::Sep,
            Entry::Cmd(Cmd::LayerNew(0)),
            Entry::Cmd(Cmd::LayerNew(1)),
            Entry::Cmd(Cmd::LayerNew(2)),
            Entry::Cmd(Cmd::LayerNew(3)),
            Entry::Cmd(Cmd::Layer3D),
            Entry::Cmd(Cmd::Layer3DWindow),
            Entry::Sub("Новый слой коррекции", adjust_entries()),
            Entry::Cmd(Cmd::LayerPuppet),
            Entry::Cmd(Cmd::LayerStyle),
            Entry::Sep,
            Entry::Cmd(Cmd::LayerAction(0)),
            Entry::Cmd(Cmd::LayerAction(1)),
            Entry::Cmd(Cmd::LayerAction(2)),
            Entry::Cmd(Cmd::LayerAction(3)),
            Entry::Cmd(Cmd::LayerAction(4)),
            Entry::Cmd(Cmd::LayerAction(5)),
            Entry::Cmd(Cmd::LayerAction(6)),
            Entry::Sep,
            Entry::Cmd(C(A::LayerFront)),
            Entry::Cmd(C(A::LayerBack)),
            Entry::Cmd(C(A::ToggleFolder)),
            Entry::Cmd(C(A::ToggleVisible)),
            Entry::Cmd(C(A::ShowAlone)),
            Entry::Sep,
            Entry::Cmd(Cmd::LayerTurn(0)),
            Entry::Cmd(Cmd::LayerTurn(1)),
            Entry::Cmd(Cmd::LayerTurn(2)),
            Entry::Cmd(Cmd::LayerTurn(3)),
            Entry::Sep,
            Entry::Cmd(Cmd::LayerMask(0)),
            Entry::Cmd(Cmd::LayerMask(1)),
            Entry::Cmd(Cmd::LayerMask(2)),
            Entry::Sep,
            Entry::Cmd(Cmd::LayerColorize),
            Entry::Sep,
            Entry::Cmd(Cmd::LayerRasterize),
            Entry::Cmd(Cmd::LayerOutline),
            Entry::Cmd(Cmd::LayerLuminance),
        ],
        Menu::View => view_entries(),
        Menu::Filter => filters_entries(),
        Menu::Animation => vec![
            Entry::Cmd(Cmd::AnimFolder),
            Entry::Cmd(Cmd::AnimCel),
            Entry::Sep,
            Entry::Cmd(Cmd::AnimTimeline),
            Entry::Cmd(Cmd::AnimWindow),
            Entry::Cmd(Cmd::AnimOnion),
            Entry::Cmd(Cmd::AnimOnionSettings),
        ],
        Menu::Selection => vec![
            Entry::Cmd(C(A::SelectAll)),
            Entry::Cmd(C(A::Deselect)),
            Entry::Cmd(C(A::InvertSelection)),
            Entry::Sep,
            Entry::Cmd(C(A::HideSelection)),
            Entry::Cmd(C(A::GrowSel1)),
            Entry::Cmd(C(A::ShrinkSel1)),
        ],
        Menu::Ruler => vec![
            Entry::Cmd(C(A::Ruler)),
            Entry::Cmd(C(A::IgnoreRuler)),
            Entry::Cmd(C(A::StraightLine)),
        ],
        Menu::Window => vec![
            Entry::Sub("Вид", view_entries()),
            Entry::Sep,
            Entry::Cmd(C(A::Commands)),
            Entry::Cmd(C(A::QuickAccess)),
            Entry::Sep,
            Entry::Cmd(Cmd::Settings),
            Entry::Cmd(Cmd::Keys),
            Entry::Sep,
            Entry::Cmd(Cmd::Plugins),
            Entry::Cmd(Cmd::PluginsFolder),
            Entry::Sep,
            Entry::Cmd(Cmd::Library),
            Entry::Sub("Показать", (0..crate::SHOW_NAMES.len()).map(|i| Entry::Cmd(Cmd::TogglePanel(i))).collect()),
            Entry::Sub("Отдельные панели", (0..4).map(|i| Entry::Cmd(Cmd::SeparatePanel(i))).collect()),
            Entry::Sub("Язык", i18n_langs()), // не перевод
            Entry::Sep,
            Entry::Cmd(Cmd::History),
            Entry::Cmd(Cmd::Dark),
            Entry::Sub("Масштаб интерфейса", vec![
                Entry::Cmd(Cmd::Scale(0)),
                Entry::Cmd(Cmd::Scale(1)),
                Entry::Cmd(Cmd::Scale(2)),
                Entry::Cmd(Cmd::Scale(3)),
            ]),
            Entry::Cmd(Cmd::Hints),
        ],
        Menu::Help => vec![
            Entry::Cmd(C(A::Commands)),
            Entry::Sep,
            Entry::Cmd(Cmd::Keys),
            Entry::Cmd(Cmd::Github),
            Entry::Cmd(Cmd::Update),
            Entry::Cmd(Cmd::About),
        ],
    }
}

fn i18n_langs() -> Vec<Entry> {
    crate::i18n::LANGS.iter().map(|(code, _, _)| Entry::Cmd(Cmd::Lang(code))).collect()
}

fn view_entries() -> Vec<Entry> {
    use Action as A;
    use Cmd::Action as C;
    vec![
        Entry::Cmd(C(A::ZoomIn)),
        Entry::Cmd(C(A::ZoomOut)),
        Entry::Cmd(C(A::Zoom100)),
        Entry::Cmd(Cmd::Fit),
        Entry::Sep,
        Entry::Cmd(C(A::RotateCcw)),
        Entry::Cmd(C(A::RotateCw)),
        Entry::Cmd(C(A::ResetRotation)),
        Entry::Cmd(C(A::ResetView)),
        Entry::Sep,
        Entry::Cmd(Cmd::FlipView),
        Entry::Cmd(C(A::PrevView)),
        Entry::Cmd(C(A::NextView)),
        Entry::Cmd(C(A::CloseAllViews)),
        Entry::Sep,
        Entry::Cmd(C(A::Fullscreen)),
        Entry::Cmd(C(A::TogglePanels)),
    ]
}

fn filters_entries() -> Vec<Entry> {
    use FilterKind as F;
    use paint_core::filters::DistortKind as D;
    let main = vec![
        Entry::Cmd(Cmd::Filter(F::HueSaturation)),
        Entry::Cmd(Cmd::Filter(F::BrightnessContrast)),
        Entry::Cmd(Cmd::Filter(F::Levels)),
        Entry::Cmd(Cmd::Filter(F::Curves)),
        Entry::Sub("Размытие", vec![
            Entry::Cmd(Cmd::Filter(F::Average)),
            Entry::Cmd(Cmd::Filter(F::Blur)),
            Entry::Cmd(Cmd::Filter(F::BlurStrong)),
            Entry::Cmd(Cmd::Filter(F::GaussianBlur)),
            Entry::Cmd(Cmd::Filter(F::Lens)),
            Entry::Cmd(Cmd::Filter(F::Motion)),
            Entry::Cmd(Cmd::Filter(F::Radial)),
            Entry::Cmd(Cmd::Filter(F::Spin)),
            Entry::Cmd(Cmd::Filter(F::Smoothing)),
        ]),
        Entry::Sub("Эффекты", vec![
            Entry::Cmd(Cmd::Filter(F::Aberration)),
            Entry::Cmd(Cmd::Filter(F::Noise)),
            Entry::Cmd(Cmd::Filter(F::Mosaic)),
            Entry::Cmd(Cmd::Filter(F::Crystallize)),
            Entry::Cmd(Cmd::Filter(F::RetroFilm)),
            Entry::Cmd(Cmd::Filter(F::Pencil)),
            Entry::Cmd(Cmd::Filter(F::Artistic)),
        ]),
        Entry::Sub("Искажение", vec![
            Entry::Cmd(Cmd::Filter(F::Distort(D::Pinch))),
            Entry::Cmd(Cmd::Filter(F::Distort(D::Ripple))),
            Entry::Cmd(Cmd::Filter(F::Distort(D::Fisheye))),
            Entry::Cmd(Cmd::Filter(F::Distort(D::Polar))),
            Entry::Cmd(Cmd::Filter(F::Distort(D::Wave))),
            Entry::Cmd(Cmd::Filter(F::Distort(D::Twirl))),
        ]),
        Entry::Sub("Отрисовка", vec![Entry::Cmd(Cmd::Filter(F::Perlin))]),
        Entry::Sub("Коррекция", vec![
            Entry::Cmd(Cmd::Filter(F::Dust)),
            Entry::Cmd(Cmd::Filter(F::LineWidth)),
            Entry::Cmd(Cmd::Filter(F::Median)),
        ]),
        Entry::Sub("Резкость", vec![
            Entry::Cmd(Cmd::Filter(F::Sharpen)),
            Entry::Cmd(Cmd::Filter(F::SharpenMore)),
            Entry::Cmd(Cmd::Filter(F::Unsharp)),
        ]),
    ];
    main
}

fn export_entries() -> Vec<Entry> {
    [
        "png", "jpg", "bmp", "tga", "tiff", "webp", "qoi", "psd", "psb", "ora",
    ]
    .into_iter()
    .map(|ext| Entry::Cmd(Cmd::Export(ext)))
    .collect()
}

fn bg_entries() -> Vec<Entry> {
    (0..8).map(|i| Entry::Cmd(Cmd::CanvasBgMode(i))).collect()
}

fn fx_entries() -> Vec<Entry> {
    (0..5).map(|i| Entry::Cmd(Cmd::CanvasFxColor(i))).collect()
}

fn adjust_entries() -> Vec<Entry> {
    (0..crate::layer_style::kinds().len())
        .map(|i| Entry::Cmd(Cmd::LayerAdjust(i as u8)))
        .collect()
}

#[derive(Clone, Copy)]
enum Menu {
    App,
    File,
    Edit,
    View,
    Canvas,
    Layer,
    Filter,
    Animation,
    Selection,
    Ruler,
    Window,
    Help,
}

fn title(menu: Menu) -> String {
    match menu {
        Menu::App => String::from("GrazySAI"),
        Menu::File => bare("Файл(F)"),
        Menu::Edit => bare("Правка(E)"),
        Menu::View => bare("Вид(V)"),
        Menu::Canvas => bare("Холст(C)"),
        Menu::Layer => bare("Слой(L)"),
        Menu::Filter => bare("Фильтр(T)"),
        Menu::Animation => tr("Анимация").to_string(),
        Menu::Selection => tr("Выделение").to_string(),
        Menu::Ruler => bare("Линейка(R)"),
        Menu::Window => bare("Окно(W)"),
        Menu::Help => bare("Помощь(H)"),
    }
}

fn label(cmd: Cmd) -> String {
    match cmd {
        Cmd::Action(a) => tr(action_label(a)).to_string(),
        Cmd::Filter(k) => tr(crate::filter_title(k)).to_string(),
        Cmd::About => tr("О программе").to_string(),
        Cmd::Settings => tr("Настройки…").to_string(),
        Cmd::Keys => tr("Клавиши…").to_string(),
        Cmd::Github => tr("GrazySAI на GitHub").to_string(),
        Cmd::Update => tr("Проверить обновления…").to_string(),
        Cmd::Quit => tr("Завершить GrazySAI").to_string(),
        Cmd::Plugins => tr("Управление плагинами…").to_string(),
        Cmd::PluginsFolder => tr("Открыть папку плагинов").to_string(),
        Cmd::FlipView => tr("Зеркало вида").to_string(),
        Cmd::Fit => tr("Вписать в окно").to_string(),
        Cmd::CanvasResize(true) => tr("Изменить разрешение…").to_string(),
        Cmd::CanvasResize(false) => tr("Изменить размер…").to_string(),
        Cmd::CanvasGray => tr("Перевести в оттенки серого…").to_string(),
        Cmd::CanvasFlip(0) => tr("Отразить по горизонтали").to_string(),
        Cmd::CanvasFlip(1) => tr("Отразить по вертикали").to_string(),
        Cmd::CanvasFlip(2) => tr("Повернуть на 90° против часовой").to_string(),
        Cmd::CanvasFlip(3) => tr("Повернуть на 90° по часовой").to_string(),
        Cmd::CanvasFlip(_) => String::new(),
        Cmd::CanvasTrim => tr("Обрезать по выделению").to_string(),
        Cmd::CanvasBgColor => tr("Цвет фона холста…").to_string(),
        Cmd::AnimFolder => tr("Новая папка анимации").to_string(),
        Cmd::AnimCel => tr("Новый кадр (cel)").to_string(),
        Cmd::AnimTimeline => tr("Включить таймлайн").to_string(),
        Cmd::AnimWindow => tr("Окно «Таймлайн»").to_string(),
        Cmd::AnimOnion => String::from("Onion skin"),
        Cmd::AnimOnionSettings => tr("Настройки Onion skin…").to_string(),
        Cmd::Lang(code) => crate::i18n::LANGS.iter().find(|e| e.0 == code).map(|e| e.1.to_string()).unwrap_or_default(),
        Cmd::Dark => tr("Тёмная тема").to_string(),
        Cmd::Scale(0) => String::from("100%"),
        Cmd::Scale(1) => String::from("125%"),
        Cmd::Scale(2) => String::from("150%"),
        Cmd::Scale(3) => String::from("200%"),
        Cmd::Scale(_) => String::new(),
        Cmd::TogglePanel(i) => tr(crate::SHOW_NAMES.get(i).copied().unwrap_or("")).to_string(),
        Cmd::SeparatePanel(i) => tr(crate::SHOW_NAMES.get(i).copied().unwrap_or("")).to_string(),
        Cmd::History => tr("История").to_string(),
        Cmd::Hints => tr("Показывать быстрые клавиши").to_string(),
        Cmd::Library => tr("Библиотека кистей…").to_string(),
        Cmd::SaveNumbered => tr("Сохранить с номером").to_string(),
        Cmd::SaveBrushes => tr("Сохранить набор кистей…").to_string(),
        Cmd::Watermark => tr("Водяной знак…").to_string(),
        Cmd::Export(ext) => tr(export_label(ext)).to_string(),
        Cmd::ViewerOpen => tr("Открыть через обозреватель…").to_string(),
        Cmd::ViewerSave => tr("Сохранить через обозреватель…").to_string(),
        Cmd::ToggleViewer => tr("Всегда использовать обозреватель файлов").to_string(),
        Cmd::CopyBounds => tr("Копировать по границам выделения").to_string(),
        Cmd::CanvasBgMode(i) => tr(bg_label(i)).to_string(),
        Cmd::CanvasFxColor(i) => tr(fx_label(i)).to_string(),
        Cmd::LayerNew(0) => tr("Новый слой").to_string(),
        Cmd::LayerNew(1) => tr("Новый слой контура").to_string(),
        Cmd::LayerNew(2) => tr("Новый слой фигур").to_string(),
        Cmd::LayerNew(_) => tr("Новая папка").to_string(),
        Cmd::Layer3D => tr("Новый слой 3D…").to_string(),
        Cmd::Layer3DWindow => tr("Окно 3D").to_string(),
        Cmd::LayerAdjust(i) => crate::layer_style::kinds()
            .get(i as usize)
            .map(|a| crate::layer_style::adjust_name(a).to_string())
            .unwrap_or_default(),
        Cmd::LayerPuppet => tr("Марионетка (Puppet)…").to_string(),
        Cmd::LayerStyle => tr("Стиль и коррекция слоя…").to_string(),
        Cmd::LayerAction(i) => tr(layer_action_label(i)).to_string(),
        Cmd::LayerTurn(0) => tr("Повернуть слой на 90° против часовой").to_string(),
        Cmd::LayerTurn(1) => tr("Повернуть слой на 90° по часовой").to_string(),
        Cmd::LayerTurn(2) => tr("Отразить слой по горизонтали").to_string(),
        Cmd::LayerTurn(_) => tr("Отразить слой по вертикали").to_string(),
        Cmd::LayerMask(0) => tr("Новая маска слоя").to_string(),
        Cmd::LayerMask(1) => tr("Применить маску").to_string(),
        Cmd::LayerMask(_) => tr("Удалить маску").to_string(),
        Cmd::LayerColorize => tr("Раскрасить по контуру").to_string(),
        Cmd::LayerRasterize => tr("Растеризовать слой").to_string(),
        Cmd::LayerOutline => tr("Обводка…").to_string(),
        Cmd::LayerLuminance => tr("Яркость в прозрачность").to_string(),
    }
}

fn export_label(ext: &str) -> &'static str {
    match ext {
        "png" => "PNG (сведённая картинка)",
        "jpg" => "JPEG (качество 92)",
        "bmp" => "BMP",
        "tga" => "TGA",
        "tiff" => "TIFF",
        "webp" => "WebP (без потерь)",
        "qoi" => "QOI",
        "psd" => "PSD (со слоями)",
        "psb" => "PSB (большой PSD, со слоями)",
        _ => "OpenRaster (.ora, со слоями)",
    }
}

fn bg_label(i: u8) -> &'static str {
    match i {
        0 => "Прозрачный (цвет)",
        1 => "Прозрачный (чёрный)",
        2 => "Прозрачный (белый)",
        3 => "Прозрачный (тёмная шашка)",
        4 => "Прозрачный (светлая шашка)",
        5 => "Цвет",
        6 => "Чёрный",
        _ => "Белый",
    }
}

fn fx_label(i: u8) -> &'static str {
    match i {
        0 => "Как в версии 1",
        1 => "Умножение",
        2 => "Глубокий",
        3 => "Яркий",
        _ => "Обычный",
    }
}

fn layer_action_label(i: u8) -> &'static str {
    match i {
        0 => "Копировать слой",
        1 => "Удалить слой",
        2 => "Очистить слой",
        3 => "Перенести на нижний",
        4 => "Слить с нижним",
        5 => "Поднять слой",
        _ => "Опустить слой",
    }
}

fn build_entries(
    mtm: MainThreadMarker,
    target: &MenuTarget,
    menu: &NSMenu,
    list: Vec<Entry>,
    items: &mut Vec<Option<Cmd>>,
) {
    for entry in list {
        match entry {
            Entry::Sep => {
                let sep = NSMenuItem::separatorItem(mtm);
                menu.addItem(&sep);
            }
            Entry::Cmd(cmd) => {
                let item = NSMenuItem::new(mtm);
                item.setTitle(&NSString::from_str(&label(cmd)));
                items.push(Some(cmd));
                item.setTag((items.len() - 1) as isize);
                // SAFETY: селектор существует у MenuTarget, target живёт до конца процесса.
                unsafe {
                    item.setAction(Some(sel!(menuAction:)));
                    item.setTarget(Some(target));
                }
                menu.addItem(&item);
            }
            Entry::Sub(name, children) => {
                let item = NSMenuItem::new(mtm);
                item.setTitle(&NSString::from_str(&tr_sub(name)));
                let sub = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(""));
                build_entries(mtm, target, &sub, children, items);
                item.setSubmenu(Some(&sub));
                menu.addItem(&item);
            }
        }
    }
}

fn tr_sub(name: &str) -> String {
    match name {
        "Вид" => tr("Вид").to_string(),
        "Экспорт" => tr("Экспорт").to_string(),
        "Фон холста" => tr("Фон холста").to_string(),
        "Цвет эффектов слоя" => tr("Цвет эффектов слоя").to_string(),
        "Новый слой коррекции" => tr("Новый слой коррекции").to_string(),
        "Размытие" => tr("Размытие").to_string(),
        "Эффекты" => tr("Эффекты").to_string(),
        "Искажение" => tr("Искажение").to_string(),
        "Отрисовка" => tr("Отрисовка").to_string(),
        "Коррекция" => tr("Коррекция").to_string(),
        "Резкость" => tr("Резкость").to_string(),
        "Показать" => tr("Показать").to_string(),
        "Отдельные панели" => tr("Отдельные панели").to_string(),
        "Язык" => tr("Язык (Language)").to_string(), // не перевод
        "Масштаб интерфейса" => tr("Масштаб интерфейса").to_string(),
        _ => name.to_string(),
    }
}

fn build_menu(mtm: MainThreadMarker, target: &MenuTarget, menu: Menu) -> Retained<NSMenu> {
    // SAFETY: обычный init; заголовок не важен.
    let menu_obj = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(""));
    if let Ok(mut items) = ITEMS.lock() {
        build_entries(mtm, target, &menu_obj, entries(menu), &mut items);
    }
    menu_obj
}

/// Ставит системную строку меню. Вызывать один раз на главном потоке после старта окна.
pub fn install(ctx: &eframe::egui::Context) {
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = CTX.set(ctx.clone());
    let Some(mtm) = MainThreadMarker::new() else { return };
    // SAFETY: всё ниже — главный поток, AppKit.
    unsafe {
        let target = MenuTarget::new(mtm);
        let main = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("GrazySAI"));
        for menu in [
            Menu::App,
            Menu::File,
            Menu::Edit,
            Menu::View,
            Menu::Canvas,
            Menu::Layer,
            Menu::Filter,
            Menu::Animation,
            Menu::Selection,
            Menu::Ruler,
            Menu::Window,
            Menu::Help,
        ] {
            let item = NSMenuItem::new(mtm);
            item.setTitle(&NSString::from_str(&title(menu)));
            let sub = build_menu(mtm, &target, menu);
            item.setSubmenu(Some(&sub));
            main.addItem(&item);
        }
        let app = NSApplication::sharedApplication(mtm);
        app.setMainMenu(Some(&main));
        TARGET_PTR.store(Retained::as_ptr(&target) as *mut MenuTarget, Ordering::SeqCst);
        // AppKit держит target слабо — оставляем объект жить вместе с приложением.
        std::mem::forget(target);
    }
}

/// Кнопки в заголовке окна: окно появляется позже первого кадра, поэтому пробуем каждый кадр.
pub fn ensure_titlebar() {
    if TITLEBAR.load(Ordering::SeqCst) {
        return;
    }
    let Some(mtm) = MainThreadMarker::new() else { return };
    let ptr = TARGET_PTR.load(Ordering::SeqCst);
    if ptr.is_null() {
        return;
    }
    let app = NSApplication::sharedApplication(mtm);
    let ws = app.windows();
    let mut picked: Option<Retained<NSWindow>> = None;
    for i in 0..ws.count() {
        let w = ws.objectAtIndex(i);
        let t = w.title().to_string();
        if t.contains("GrazySAI 1.") || t.contains("—") {
            picked = Some(w);
            break;
        }
    }
    let Some(window) = picked.or_else(|| app.mainWindow()).or_else(|| app.keyWindow()) else { return };
    TITLEBAR.store(true, Ordering::SeqCst);
    // SAFETY: target живёт до конца процесса (forget выше), главный поток.
    unsafe { install_titlebar(mtm, &*ptr, &window) }
}

unsafe fn install_titlebar(mtm: MainThreadMarker, target: &MenuTarget, window: &NSWindow) {
    let width = 96.0;
    let height = 22.0;
    let container = NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(width, 28.0)));
    let mk = |symbol: &str, sel: objc2::runtime::Sel, x: f64| -> Retained<NSButton> {
        let button = NSButton::buttonWithTitle_target_action(
            &NSString::from_str(""),
            Some(target.as_ref()),
            Some(sel),
            mtm,
        );
        button.setBordered(false);
        button.setButtonType(NSButtonType::MomentaryPushIn);
        button.setTitle(&NSString::from_str(symbol));
        button.setFrame(NSRect::new(NSPoint::new(x, 0.0), NSSize::new(28.0, height)));
        button
    };
    let filter = mk("☰", sel!(filtersAction:), 2.0);
    let plugins = mk("🧩", sel!(pluginsAction:), 32.0);
    let flip = mk("⇄", sel!(flipAction:), 62.0);
    container.addSubview(&filter);
    container.addSubview(&plugins);
    container.addSubview(&flip);
    if let Some(close) = window.standardWindowButton(NSWindowButton::CloseButton) {
        if let Some(bar) = close.superview() {
            let bw = bar.frame().size.width;
            let x = (bw - width - 6.0).max(70.0);
            container.setFrame(NSRect::new(NSPoint::new(x, 2.0), NSSize::new(width, height)));
            container.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin | NSAutoresizingMaskOptions::ViewMinYMargin);
            bar.addSubview(&container);
        }
    }
}
