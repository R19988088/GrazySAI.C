//! Системная строка меню macOS (NSMenu) и кнопки в заголовке окна.
//! Пункты складываются в очередь, `PaintApp` забирает их в начале кадра и выполняет
//! теми же путями, что и клавиши/меню в окне.
//!
//! Состав меню повторяет меню окна (включая все флажки и переключатели). Перед каждым
//! кадром `sync` обновляет галочки и доступность пунктов, а при смене состава (язык,
//! недавние файлы, рабочие пространства, плагины, открытые холсты, запись) меню
//! пересобирается заново — поэтому в нём всегда актуальные подписи и подменю.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use objc2::rc::Retained;
use objc2::{define_class, msg_send, sel, MainThreadOnly};
use objc2_app_kit::{
    NSApplication, NSAutoresizingMaskOptions, NSButton, NSButtonType, NSCellImagePosition,
    NSColor, NSControlStateValueOff, NSControlStateValueOn, NSFont, NSImage, NSMenu, NSMenuItem,
    NSView, NSWindow, NSWindowButton,
};
use objc2_foundation::{MainThreadMarker, NSObject, NSPoint, NSRect, NSSize, NSString};

use crate::i18n::tr;
use crate::keys::{self, Action};
use crate::FilterKind;

#[derive(Clone, PartialEq)]
pub enum Cmd {
    Action(Action),
    Filter(FilterKind),
    About,
    Settings,
    Keys,
    /// «Быстрые клавиши…» — то же окно, что `Keys`, но с подписью из меню «Окно».
    Hotkeys,
    Github,
    Update,
    Quit,
    Plugins,
    PluginsFolder,
    PluginCommand(usize, usize),
    FlipView,
    Fit,
    /// Кнопки масштаба и зеркала в родной строке заголовка macOS.
    ZoomIn,
    ZoomOut,
    ZoomFit,
    ZoomPick(u8),
    NewCanvas,
    Recent(String),
    ClearRecent,
    RecStart,
    RecStop,
    RecExport,
    Actions,
    Assets,
    QuickAccess,
    WorkspaceApply(usize),
    WorkspaceSave,
    WorkspaceDelete(usize),
    RefImage,
    PixelGrid,
    WrapAround,
    FloatView,
    SwitchTab(usize),
    HsvMode(u8),
    SwatchSize(u8),
    ToolsRight,
    LayersRight,
    Dock,
    ResetDock,
    DotCursor,
    BrushCircle,
    SizeNumbers,
    SizeListBottom,
    CheckUpdates,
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
    Presets,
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
    LayerLuminance,
}

static PENDING: Mutex<Option<Cmd>> = Mutex::new(None);
/// Все встреченные команды: тег пункта — индекс сюда (одинаковые команды — один тег).
static ITEMS: Mutex<Vec<Cmd>> = Mutex::new(Vec::new());
static SNAPSHOT: Mutex<Option<Snapshot>> = Mutex::new(None);
static LAST_SIG: Mutex<Option<String>> = Mutex::new(None);
static CTX: OnceLock<eframe::egui::Context> = OnceLock::new();
static INSTALLED: AtomicBool = AtomicBool::new(false);
static TARGET_PTR: std::sync::atomic::AtomicPtr<MenuTarget> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static TITLEBAR: AtomicBool = AtomicBool::new(false);

/// Кнопки масштаба/зеркала, встроенные в строку заголовка окна, и их последнее состояние.
struct TitlebarUi {
    zoom_btn: Retained<NSButton>,
    fit_btn: Retained<NSButton>,
    flip_btn: Retained<NSButton>,
    zoom_pct: i32,
    fit: bool,
    flip: bool,
}

thread_local! {
    /// Пункты главного меню, у которых есть состояние (галочка/доступность).
    static MENU_ITEMS: RefCell<Vec<(Retained<NSMenuItem>, Cmd)>> = const { RefCell::new(Vec::new()) };
    /// Кнопки в строке заголовка (живут, пока живёт окно).
    static TITLEBAR_UI: RefCell<Option<TitlebarUi>> = const { RefCell::new(None) };
}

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

fn tag_for(items: &mut Vec<Cmd>, cmd: &Cmd) -> isize {
    if let Some(i) = items.iter().position(|c| c == cmd) {
        return i as isize;
    }
    items.push(cmd.clone());
    (items.len() - 1) as isize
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
            let cmd = ITEMS.lock().ok().and_then(|v| v.get(idx as usize).cloned());
            if let Some(cmd) = cmd {
                push(cmd);
            }
        }

        // SAFETY: сигнатура совпадает с target/action AppKit.
        #[unsafe(method(flipAction:))]
        fn flip_action(&self, _sender: &NSButton) {
            push(Cmd::FlipView);
        }

        // SAFETY: сигнатура совпадает с target/action AppKit.
        #[unsafe(method(zoomInAction:))]
        fn zoom_in_action(&self, _sender: &NSButton) {
            push(Cmd::ZoomIn);
        }

        // SAFETY: сигнатура совпадает с target/action AppKit.
        #[unsafe(method(zoomOutAction:))]
        fn zoom_out_action(&self, _sender: &NSButton) {
            push(Cmd::ZoomOut);
        }

        // SAFETY: сигнатура совпадает с target/action AppKit.
        #[unsafe(method(zoomFitAction:))]
        fn zoom_fit_action(&self, _sender: &NSButton) {
            push(Cmd::ZoomFit);
        }

        // SAFETY: сигнатура совпадает с target/action AppKit.
        #[unsafe(method(zoomMenuAction:))]
        fn zoom_menu_action(&self, sender: &NSButton) {
            let Some(mtm) = MainThreadMarker::new() else { return };
            // SAFETY: главный поток, AppKit.
            unsafe {
                let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(""));
                menu.setAutoenablesItems(false);
                for (i, z) in crate::ZOOMS.iter().enumerate() {
                    let item = NSMenuItem::new(mtm);
                    item.setTitle(&NSString::from_str(&format!("{z}%")));
                    item.setTag(i as isize);
                    item.setAction(Some(sel!(zoomPickAction:)));
                    item.setTarget(Some(self));
                    menu.addItem(&item);
                }
                let _ = menu.popUpMenuPositioningItem_atLocation_inView(None, NSPoint::new(0.0, 0.0), Some(sender));
            }
        }

        // SAFETY: сигнатура совпадает с target/action AppKit.
        #[unsafe(method(zoomPickAction:))]
        fn zoom_pick_action(&self, sender: &NSMenuItem) {
            let idx = sender.tag();
            if idx >= 0 {
                push(Cmd::ZoomPick(idx as u8));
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

const BG_CODES: [u8; 8] = [0x40, 0x30, 0x20, 0x10, 0x00, 0x21, 0x11, 0x01];
const FX_CODES: [u8; 5] = [4, 3, 2, 1, 0];
const SCALES: [f32; 4] = [1.0, 1.25, 1.5, 2.0];

/// Команда плагина в системном меню (номер плагина и номер команды).
#[derive(Clone)]
struct PluginItem {
    group: String,
    label: String,
    pi: usize,
    ci: usize,
}

/// Снимок состояния приложения для меню: галочки, доступность и динамические списки.
#[derive(Clone, Default)]
struct Snapshot {
    checked: Vec<(Cmd, bool)>,
    disabled: Vec<Cmd>,
    recents: Vec<(String, String)>,
    workspaces: Vec<String>,
    plugins: Vec<PluginItem>,
    tabs: Vec<(String, bool)>,
    recording: bool,
    dock: bool,
}

impl Snapshot {
    fn checked(&self, cmd: &Cmd) -> Option<bool> {
        self.checked.iter().find(|(c, _)| c == cmd).map(|(_, on)| *on)
    }

    fn is_checked(&self, cmd: &Cmd) -> Option<bool> {
        self.checked(cmd)
    }

    fn is_disabled(&self, cmd: &Cmd) -> bool {
        self.disabled.iter().any(|c| c == cmd)
    }

    /// Отпечаток состава меню: при изменении меню пересобирается целиком.
    fn signature(&self) -> String {
        let mut s = String::new();
        s.push_str(crate::i18n::code());
        s.push('|');
        for (n, p) in &self.recents {
            s.push_str(n);
            s.push('\u{1f}');
            s.push_str(p);
            s.push('\u{1e}');
        }
        s.push('|');
        for w in &self.workspaces {
            s.push_str(w);
            s.push('\u{1f}');
        }
        s.push('|');
        for p in &self.plugins {
            s.push_str(&p.group);
            s.push('\u{1f}');
            s.push_str(&p.label);
            s.push('\u{1f}');
            s.push_str(&format!("{}:{}", p.pi, p.ci));
            s.push('\u{1e}');
        }
        s.push('|');
        for (l, on) in &self.tabs {
            s.push_str(l);
            s.push(if *on { '+' } else { '-' });
            s.push('\u{1e}');
        }
        s.push('|');
        s.push(if self.recording { 'r' } else { '-' });
        s.push(if self.dock { 'd' } else { '-' });
        s
    }

    fn of(app: &crate::PaintApp) -> Self {
        use crate::keys::Action as A;
        let mut s = Snapshot::default();
        {
            let mut mark = |c: Cmd, on: bool| s.checked.push((c, on));
            for i in 0..crate::SHOW_NAMES.len() {
                mark(Cmd::TogglePanel(i), app.win.show.get(i).copied().unwrap_or(false));
            }
            for i in 0..4 {
                mark(Cmd::SeparatePanel(i), app.win.separate.get(i).copied().unwrap_or(false));
            }
            for (code, _, _) in crate::i18n::LANGS {
                mark(Cmd::Lang(code), crate::i18n::code() == code);
            }
            for (i, z) in SCALES.into_iter().enumerate() {
                mark(Cmd::Scale(i as u8), (app.win.ui_scale - z).abs() < 0.01);
            }
            for m in [2u8, 1, 0] {
                mark(Cmd::HsvMode(m), app.win.hsv_mode == m);
            }
            for m in 0..3u8 {
                mark(Cmd::SwatchSize(m), app.win.swatch_size == m);
            }
            for i in 0..8u8 {
                mark(Cmd::CanvasBgMode(i), app.doc.bg_code == BG_CODES[i as usize]);
            }
            let fx = app.doc.fx();
            for i in 0..5u8 {
                mark(Cmd::CanvasFxColor(i), fx == FX_CODES[i as usize]);
            }
            mark(Cmd::FlipView, app.view_flip);
            mark(Cmd::ToggleViewer, app.always_viewer);
            mark(Cmd::History, app.show_history);
            mark(Cmd::Presets, app.presets_ui.open);
            mark(Cmd::Hints, keys::hints());
            mark(Cmd::Dark, app.dark_theme);
            mark(Cmd::AnimTimeline, app.doc.timeline.enabled);
            mark(Cmd::AnimWindow, app.timeline.show);
            mark(Cmd::AnimOnion, app.doc.timeline.onion_on);
            mark(Cmd::QuickAccess, app.custom.show_quick);
            mark(Cmd::ToolsRight, app.win.tools_right);
            mark(Cmd::LayersRight, app.win.layers_right);
            mark(Cmd::Dock, app.win.dock);
            mark(Cmd::DotCursor, app.win.dot_cursor);
            mark(Cmd::BrushCircle, app.win.brush_circle);
            mark(Cmd::SizeNumbers, app.win.size_numbers);
            mark(Cmd::SizeListBottom, app.win.size_list_bottom);
            mark(Cmd::PixelGrid, app.pixel_grid);
            mark(Cmd::WrapAround, app.wrap_around);
            mark(Cmd::CheckUpdates, app.check_updates);
            mark(Cmd::Action(A::FlipView), app.view_flip);
            mark(Cmd::Action(A::Fullscreen), app.win.fullscreen);
            mark(Cmd::Action(A::TogglePanels), !app.win.panels_hidden);
            mark(Cmd::Action(A::ShowAlone), app.solo.is_some());
            mark(Cmd::Action(A::Ruler), app.ruler.visible);
            mark(Cmd::Action(A::IgnoreRuler), app.ruler.ignore);
            mark(Cmd::Action(A::StraightLine), app.straight);
        }
        s.workspaces = app.custom.workspaces.iter().map(|(n, _)| n.clone()).collect();
        s.recording = app.rec.is_some();
        s.dock = app.win.dock;
        for p in &app.recent {
            let name = p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned());
            s.recents.push((name, p.to_string_lossy().into_owned()));
        }
        for (pi, inst) in app.plugins.iter().enumerate() {
            for (ci, c) in inst.plugin.commands.iter().enumerate() {
                let parts: Vec<&str> = c.menu.split('/').map(str::trim).filter(|p| !p.is_empty()).collect();
                let (group, label) = match parts.as_slice() {
                    [] => (String::new(), c.menu.clone()),
                    [one] => (String::new(), one.to_string()),
                    [g, rest @ ..] => (g.to_string(), rest.join(" / ")),
                };
                let label = if inst.dev { format!("{label} ✱") } else { label };
                s.plugins.push(PluginItem { group, label, pi, ci });
            }
        }
        for i in 0..app.tabs.len() {
            let label = match app.tabs.get(i) {
                Some(Some(t)) => format!("{} {}", i + 1, t.title()),
                _ => format!("{} {}", i + 1, app.file_name()),
            };
            let on = i == app.active_tab;
            s.tabs.push((label, on));
            s.checked.push((Cmd::SwitchTab(i), on));
        }
        // недоступные команды — как в меню окна
        if !app.doc.can_undo() {
            s.disabled.push(Cmd::Action(A::Undo));
        }
        if !app.doc.can_redo() {
            s.disabled.push(Cmd::Action(A::Redo));
        }
        let sel_empty = app.doc.selection.is_empty();
        if sel_empty {
            s.disabled.push(Cmd::CopyBounds);
            s.disabled.push(Cmd::CanvasTrim);
        }
        if !app.lib.as_ref().is_some_and(|l| !l.entries.is_empty()) {
            s.disabled.push(Cmd::Library);
        }
        if app.s3d.is_none() {
            s.disabled.push(Cmd::Layer3DWindow);
        }
        let masked = app.doc.layer(&app.selected).is_some_and(|l| l.mask.is_some());
        let raster = app.doc.layer(&app.selected).is_some_and(|l| l.children.is_none());
        let is_vec = app.doc.layer(&app.selected).is_some_and(|l| l.vector.is_some() || l.scene3d.is_some());
        if masked {
            s.disabled.push(Cmd::LayerMask(0));
        }
        if !(masked && raster) {
            s.disabled.push(Cmd::LayerMask(1));
        }
        if !masked {
            s.disabled.push(Cmd::LayerMask(2));
        }
        if !raster {
            s.disabled.push(Cmd::LayerColorize);
        }
        if !is_vec {
            s.disabled.push(Cmd::LayerRasterize);
        }
        if app.views.len() <= 1 {
            s.disabled.push(Cmd::Action(A::PrevView));
            s.disabled.push(Cmd::Action(A::NextView));
            s.disabled.push(Cmd::Action(A::CloseAllViews));
        }
        if app.recent.is_empty() {
            s.disabled.push(Cmd::ClearRecent);
        }
        s
    }
}

fn current_snapshot() -> Snapshot {
    SNAPSHOT.lock().ok().and_then(|g| g.clone()).unwrap_or_default()
}

/// Обновить состояние меню из приложения. Вызывать каждый кадр на главном потоке.
pub fn sync(app: &crate::PaintApp) {
    sync_titlebar(app);
    let snap = Snapshot::of(app);
    if let Ok(mut g) = SNAPSHOT.lock() {
        *g = Some(snap.clone());
    }
    let sig = snap.signature();
    let rebuild = LAST_SIG
        .lock()
        .map(|mut g| {
            if g.as_deref() == Some(sig.as_str()) {
                false
            } else {
                *g = Some(sig);
                true
            }
        })
        .unwrap_or(false);
    if rebuild {
        let ptr = TARGET_PTR.load(Ordering::SeqCst);
        if ptr.is_null() {
            return;
        }
        // SAFETY: главный поток, target живёт до конца процесса.
        unsafe { install_main(&*ptr, &snap) };
        return;
    }
    MENU_ITEMS.with(|v| {
        for (item, cmd) in v.borrow().iter() {
            let want = if snap.checked(cmd).unwrap_or(false) { NSControlStateValueOn } else { NSControlStateValueOff };
            if item.state() != want {
                item.setState(want);
            }
            let on = !snap.is_disabled(cmd);
            if item.isEnabled() != on {
                item.setEnabled(on);
            }
        }
    });
}

#[derive(Clone)]
enum Entry {
    Sep,
    Cmd(Cmd),
    /// Пункт с готовой подписью (недавние файлы, рабочие пространства, команды плагинов, холсты).
    Titled(Cmd, String),
    /// Подменю с готовым заголовком.
    Sub(String, Vec<Entry>),
}

fn sub(name: &str, children: Vec<Entry>) -> Entry {
    Entry::Sub(tr_sub(name), children)
}

fn entries(menu: Menu, snap: &Snapshot) -> Vec<Entry> {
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
            Entry::Cmd(Cmd::NewCanvas),
            Entry::Cmd(C(A::Open)),
            Entry::Sep,
            Entry::Cmd(C(A::Save)),
            Entry::Cmd(C(A::SaveAs)),
            Entry::Cmd(C(A::Close)),
            Entry::Cmd(Cmd::SaveNumbered),
            Entry::Cmd(Cmd::SaveBrushes),
            sub("Запись процесса", recording_entries(snap)),
            Entry::Cmd(Cmd::Watermark),
            Entry::Sep,
            Entry::Cmd(Cmd::ToggleViewer),
            Entry::Cmd(Cmd::ViewerOpen),
            Entry::Cmd(Cmd::ViewerSave),
            Entry::Sep,
            sub("Экспорт", export_entries()),
            sub("Недавние", recent_entries(snap)),
            Entry::Sep,
            Entry::Cmd(C(A::FromClipboard)),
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
            sub("Фон холста", bg_entries()),
            sub("Цвет эффектов слоя", fx_entries()),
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
            sub("Новый слой коррекции", adjust_entries()),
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
            Entry::Sep,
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
            Entry::Cmd(Cmd::LayerLuminance),
        ],
        Menu::View => view_entries(snap),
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
        Menu::Window => {
            let mut v = vec![
                sub("Вид", view_entries(snap)),
                Entry::Sep,
                Entry::Cmd(Cmd::Library),
                Entry::Cmd(Cmd::Actions),
                sub("Плагины", plugins_entries(snap)),
                Entry::Cmd(C(A::Commands)),
                Entry::Cmd(Cmd::QuickAccess),
                sub("Рабочее пространство", workspace_entries(snap)),
                Entry::Cmd(Cmd::Assets),
                sub("Показать", (0..crate::SHOW_NAMES.len()).map(|i| Entry::Cmd(Cmd::TogglePanel(i))).collect()),
                sub("Отдельные панели", (0..4).map(|i| Entry::Cmd(Cmd::SeparatePanel(i))).collect()),
                sub("Язык", i18n_langs()), // не перевод
                Entry::Sep,
                Entry::Cmd(Cmd::Hints),
                Entry::Sep,
                Entry::Cmd(Cmd::Settings),
                Entry::Cmd(Cmd::History),
                Entry::Cmd(Cmd::Presets),
                Entry::Cmd(Cmd::RefImage),
                Entry::Cmd(Cmd::Dark),
                sub("Масштаб интерфейса", vec![
                    Entry::Cmd(Cmd::Scale(0)),
                    Entry::Cmd(Cmd::Scale(1)),
                    Entry::Cmd(Cmd::Scale(2)),
                    Entry::Cmd(Cmd::Scale(3)),
                ]),
                Entry::Cmd(Cmd::Hotkeys),
                sub("Режим ползунков HSV", vec![
                    Entry::Cmd(Cmd::HsvMode(2)),
                    Entry::Cmd(Cmd::HsvMode(1)),
                    Entry::Cmd(Cmd::HsvMode(0)),
                ]),
                sub("Размер образцов", vec![
                    Entry::Cmd(Cmd::SwatchSize(0)),
                    Entry::Cmd(Cmd::SwatchSize(1)),
                    Entry::Cmd(Cmd::SwatchSize(2)),
                ]),
                Entry::Cmd(Cmd::ToolsRight),
                Entry::Cmd(Cmd::LayersRight),
                Entry::Cmd(Cmd::Dock),
            ];
            if snap.dock {
                v.push(Entry::Cmd(Cmd::ResetDock));
            }
            v.extend([
                Entry::Sep,
                Entry::Cmd(C(A::Fullscreen)),
                Entry::Cmd(C(A::TogglePanels)),
                Entry::Cmd(Cmd::DotCursor),
                Entry::Cmd(Cmd::BrushCircle),
                Entry::Cmd(Cmd::SizeNumbers),
                Entry::Cmd(Cmd::SizeListBottom),
            ]);
            v
        }
        Menu::Help => vec![
            Entry::Cmd(C(A::Commands)),
            Entry::Sep,
            Entry::Cmd(Cmd::Keys),
            Entry::Cmd(Cmd::Settings),
            Entry::Sep,
            Entry::Cmd(Cmd::Github),
            Entry::Cmd(Cmd::Update),
            Entry::Cmd(Cmd::CheckUpdates),
            Entry::Sep,
            Entry::Cmd(Cmd::About),
        ],
    }
}

fn recording_entries(snap: &Snapshot) -> Vec<Entry> {
    let mut v = Vec::new();
    if snap.recording {
        v.push(Entry::Cmd(Cmd::RecStop));
    } else {
        v.push(Entry::Cmd(Cmd::RecStart));
    }
    v.push(Entry::Cmd(Cmd::RecExport));
    v
}

fn recent_entries(snap: &Snapshot) -> Vec<Entry> {
    let mut v: Vec<Entry> = snap
        .recents
        .iter()
        .map(|(name, path)| Entry::Titled(Cmd::Recent(path.clone()), name.clone()))
        .collect();
    if !v.is_empty() {
        v.push(Entry::Sep);
    }
    v.push(Entry::Cmd(Cmd::ClearRecent));
    v
}

fn workspace_entries(snap: &Snapshot) -> Vec<Entry> {
    let mut v: Vec<Entry> = snap
        .workspaces
        .iter()
        .enumerate()
        .map(|(i, n)| Entry::Titled(Cmd::WorkspaceApply(i), n.clone()))
        .collect();
    if !v.is_empty() {
        v.push(Entry::Sep);
    }
    v.push(Entry::Cmd(Cmd::WorkspaceSave));
    if !snap.workspaces.is_empty() {
        let del = snap
            .workspaces
            .iter()
            .enumerate()
            .map(|(i, n)| Entry::Titled(Cmd::WorkspaceDelete(i), n.clone()))
            .collect();
        v.push(sub("Удалить", del));
    }
    v
}

fn plugins_entries(snap: &Snapshot) -> Vec<Entry> {
    let mut v = Vec::new();
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (i, p) in snap.plugins.iter().enumerate() {
        if p.group.is_empty() {
            v.push(Entry::Titled(Cmd::PluginCommand(p.pi, p.ci), p.label.clone()));
        } else {
            match groups.iter_mut().find(|(g, _)| *g == p.group) {
                Some((_, list)) => list.push(i),
                None => groups.push((p.group.clone(), vec![i])),
            }
        }
    }
    for (g, list) in groups {
        let children = list
            .into_iter()
            .map(|i| {
                let p = &snap.plugins[i];
                Entry::Titled(Cmd::PluginCommand(p.pi, p.ci), p.label.clone())
            })
            .collect();
        v.push(Entry::Sub(g, children));
    }
    if !snap.plugins.is_empty() {
        v.push(Entry::Sep);
    }
    v.push(Entry::Cmd(Cmd::Plugins));
    v.push(Entry::Cmd(Cmd::PluginsFolder));
    v
}

fn i18n_langs() -> Vec<Entry> {
    crate::i18n::LANGS.iter().map(|(code, _, _)| Entry::Cmd(Cmd::Lang(code))).collect()
}

fn view_entries(snap: &Snapshot) -> Vec<Entry> {
    use Action as A;
    use Cmd::Action as C;
    let mut v = vec![
        Entry::Cmd(C(A::ZoomIn)),
        Entry::Cmd(C(A::ZoomOut)),
        Entry::Cmd(C(A::Zoom100)),
        Entry::Cmd(Cmd::Fit),
        Entry::Cmd(Cmd::PixelGrid),
        Entry::Cmd(Cmd::WrapAround),
        Entry::Sep,
        Entry::Cmd(C(A::RotateCcw)),
        Entry::Cmd(C(A::RotateCw)),
        Entry::Cmd(C(A::ResetView)),
        Entry::Cmd(C(A::ResetRotation)),
        Entry::Cmd(C(A::NewView)),
        Entry::Cmd(Cmd::FloatView),
        Entry::Cmd(C(A::PrevView)),
        Entry::Cmd(C(A::NextView)),
        Entry::Cmd(C(A::CloseAllViews)),
        Entry::Sep,
        Entry::Cmd(Cmd::FlipView),
    ];
    if !snap.tabs.is_empty() {
        v.push(Entry::Sep);
        for (i, (name, _)) in snap.tabs.iter().enumerate() {
            v.push(Entry::Titled(Cmd::SwitchTab(i), name.clone()));
        }
    }
    v
}

fn filters_entries() -> Vec<Entry> {
    use FilterKind as F;
    use paint_core::filters::DistortKind as D;
    let main = vec![
        Entry::Cmd(Cmd::Filter(F::HueSaturation)),
        Entry::Cmd(Cmd::Filter(F::BrightnessContrast)),
        Entry::Cmd(Cmd::Filter(F::Levels)),
        Entry::Cmd(Cmd::Filter(F::Curves)),
        Entry::Cmd(Cmd::Filter(F::ReplaceColor)),
        sub("Размытие", vec![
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
        sub("Эффекты", vec![
            Entry::Cmd(Cmd::Filter(F::Aberration)),
            Entry::Cmd(Cmd::Filter(F::Noise)),
            Entry::Cmd(Cmd::Filter(F::Mosaic)),
            Entry::Cmd(Cmd::Filter(F::Crystallize)),
            Entry::Cmd(Cmd::Filter(F::RetroFilm)),
            Entry::Cmd(Cmd::Filter(F::Pencil)),
            Entry::Cmd(Cmd::Filter(F::Artistic)),
        ]),
        sub("Искажение", vec![
            Entry::Cmd(Cmd::Filter(F::Distort(D::Pinch))),
            Entry::Cmd(Cmd::Filter(F::Distort(D::Ripple))),
            Entry::Cmd(Cmd::Filter(F::Distort(D::Fisheye))),
            Entry::Cmd(Cmd::Filter(F::Distort(D::Polar))),
            Entry::Cmd(Cmd::Filter(F::Distort(D::Wave))),
            Entry::Cmd(Cmd::Filter(F::Distort(D::Twirl))),
        ]),
        sub("Отрисовка", vec![Entry::Cmd(Cmd::Filter(F::Perlin))]),
        sub("Коррекция", vec![
            Entry::Cmd(Cmd::Filter(F::Dust)),
            Entry::Cmd(Cmd::Filter(F::LineWidth)),
            Entry::Cmd(Cmd::Filter(F::Median)),
        ]),
        sub("Резкость", vec![
            Entry::Cmd(Cmd::Filter(F::Sharpen)),
            Entry::Cmd(Cmd::Filter(F::SharpenMore)),
            Entry::Cmd(Cmd::Filter(F::Unsharp)),
        ]),
    ];
    main
}

fn export_entries() -> Vec<Entry> {
    let mut v = Vec::new();
    for (label, ext) in crate::EXPORTS {
        if ext == "psd" {
            v.push(Entry::Sep);
        }
        v.push(Entry::Titled(Cmd::Export(ext), tr(label).to_string()));
    }
    v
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

const MENUS: [Menu; 12] = [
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
];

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

fn label(cmd: &Cmd) -> String {
    match cmd {
        Cmd::Action(a) => tr(action_label(*a)).to_string(),
        Cmd::Filter(k) => tr(crate::filter_title(*k)).to_string(),
        Cmd::About => tr("О программе").to_string(),
        Cmd::Settings => tr("Настройки…").to_string(),
        Cmd::Keys => tr("Клавиши…").to_string(),
        Cmd::Hotkeys => tr("Быстрые клавиши…").to_string(),
        Cmd::Github => tr("GrazySAI на GitHub").to_string(),
        Cmd::Update => tr("Проверить обновления…").to_string(),
        Cmd::Quit => tr("Завершить GrazySAI").to_string(),
        Cmd::Plugins => tr("Управление плагинами…").to_string(),
        Cmd::PluginsFolder => tr("Открыть папку плагинов").to_string(),
        Cmd::PluginCommand(..) => String::new(),
        Cmd::FlipView => tr("Зеркало вида").to_string(),
        Cmd::Fit => tr("Вписать в окно").to_string(),
        Cmd::ZoomIn | Cmd::ZoomOut | Cmd::ZoomFit | Cmd::ZoomPick(_) => String::new(),
        Cmd::NewCanvas => tr("Создать холст…").to_string(),
        Cmd::Recent(_) => String::new(),
        Cmd::ClearRecent => tr("Очистить список").to_string(),
        Cmd::RecStart => tr("Начать запись").to_string(),
        Cmd::RecStop => tr("Остановить запись").to_string(),
        Cmd::RecExport => tr("Выгрузить видео…").to_string(),
        Cmd::Actions => tr("Автодействия…").to_string(),
        Cmd::Assets => tr("Менеджер ресурсов…").to_string(),
        Cmd::QuickAccess => tr("Быстрый доступ").to_string(),
        Cmd::WorkspaceApply(_) | Cmd::WorkspaceDelete(_) => String::new(),
        Cmd::WorkspaceSave => tr("Сохранить текущее…").to_string(),
        Cmd::RefImage => tr("Опорная картинка…").to_string(),
        Cmd::PixelGrid => tr("Пиксельная сетка (от 800 %)").to_string(),
        Cmd::WrapAround => tr("Бесшовный режим (холст повторяется)").to_string(),
        Cmd::FloatView => tr("Новый плавающий вид").to_string(),
        Cmd::SwitchTab(_) => String::new(),
        Cmd::HsvMode(2) => String::from("HSV"),
        Cmd::HsvMode(1) => String::from("HSL"),
        Cmd::HsvMode(_) => String::from("V-HSV"),
        Cmd::SwatchSize(0) => tr("Маленький").to_string(),
        Cmd::SwatchSize(1) => tr("Средний").to_string(),
        Cmd::SwatchSize(_) => tr("Большой").to_string(),
        Cmd::ToolsRight => tr("Панель цвета и инструментов справа").to_string(),
        Cmd::LayersRight => tr("Панель навигатора и слоёв справа").to_string(),
        Cmd::Dock => tr("Стыкуемые панели").to_string(),
        Cmd::ResetDock => tr("Сбросить раскладку панелей").to_string(),
        Cmd::DotCursor => tr("Курсор-точка у кистей").to_string(),
        Cmd::BrushCircle => tr("Кружок размера кисти").to_string(),
        Cmd::SizeNumbers => tr("Список размеров — только числа").to_string(),
        Cmd::SizeListBottom => tr("Список размеров — под настройками кисти").to_string(),
        Cmd::CheckUpdates => tr("Проверять обновления при запуске").to_string(),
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
        Cmd::Lang(code) => crate::i18n::LANGS.iter().find(|e| e.0 == *code).map(|e| e.1.to_string()).unwrap_or_default(),
        Cmd::Dark => tr("Тёмная тема").to_string(),
        Cmd::Scale(0) => String::from("100%"),
        Cmd::Scale(1) => String::from("125%"),
        Cmd::Scale(2) => String::from("150%"),
        Cmd::Scale(3) => String::from("200%"),
        Cmd::Scale(_) => String::new(),
        Cmd::TogglePanel(i) => tr(crate::SHOW_NAMES.get(*i).copied().unwrap_or("")).to_string(),
        Cmd::SeparatePanel(i) => tr(crate::SHOW_NAMES.get(*i).copied().unwrap_or("")).to_string(),
        Cmd::History => tr("История").to_string(),
        Cmd::Presets => tr("Пресеты").to_string(),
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
        Cmd::CanvasBgMode(i) => tr(bg_label(*i)).to_string(),
        Cmd::CanvasFxColor(i) => tr(fx_label(*i)).to_string(),
        Cmd::LayerNew(0) => tr("Новый слой").to_string(),
        Cmd::LayerNew(1) => tr("Новый слой контура").to_string(),
        Cmd::LayerNew(2) => tr("Новый слой фигур").to_string(),
        Cmd::LayerNew(_) => tr("Новая папка").to_string(),
        Cmd::Layer3D => tr("Новый слой 3D…").to_string(),
        Cmd::Layer3DWindow => tr("Окно 3D").to_string(),
        Cmd::LayerAdjust(i) => crate::layer_style::kinds()
            .get(*i as usize)
            .map(|a| crate::layer_style::adjust_name(a).to_string())
            .unwrap_or_default(),
        Cmd::LayerPuppet => tr("Марионетка (Puppet)…").to_string(),
        Cmd::LayerStyle => tr("Стиль и коррекция слоя…").to_string(),
        Cmd::LayerAction(i) => tr(layer_action_label(*i)).to_string(),
        Cmd::LayerTurn(0) => tr("Повернуть слой на 90° против часовой").to_string(),
        Cmd::LayerTurn(1) => tr("Повернуть слой на 90° по часовой").to_string(),
        Cmd::LayerTurn(2) => tr("Отразить слой по горизонтали").to_string(),
        Cmd::LayerTurn(_) => tr("Отразить слой по вертикали").to_string(),
        Cmd::LayerMask(0) => tr("Новая маска слоя").to_string(),
        Cmd::LayerMask(1) => tr("Применить маску").to_string(),
        Cmd::LayerMask(_) => tr("Удалить маску").to_string(),
        Cmd::LayerColorize => tr("Раскрасить по контуру").to_string(),
        Cmd::LayerRasterize => tr("Растеризовать слой").to_string(),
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

#[allow(clippy::too_many_arguments)]
fn add_cmd(
    mtm: MainThreadMarker,
    target: &MenuTarget,
    menu: &NSMenu,
    cmd: Cmd,
    title: Option<String>,
    snap: &Snapshot,
    track: bool,
) {
    let item = NSMenuItem::new(mtm);
    let text = title.unwrap_or_else(|| label(&cmd));
    item.setTitle(&NSString::from_str(&text));
    let tag = ITEMS.lock().map(|mut items| tag_for(&mut items, &cmd)).unwrap_or(0);
    item.setTag(tag);
    // SAFETY: селектор существует у MenuTarget, target живёт до конца процесса.
    unsafe {
        item.setAction(Some(sel!(menuAction:)));
        item.setTarget(Some(target));
    }
    if let Some(on) = snap.is_checked(&cmd) {
        item.setState(if on { NSControlStateValueOn } else { NSControlStateValueOff });
    }
    if snap.is_disabled(&cmd) {
        item.setEnabled(false);
    }
    menu.addItem(&item);
    if track {
        MENU_ITEMS.with(|v| v.borrow_mut().push((item, cmd)));
    }
}

fn build_entries(
    mtm: MainThreadMarker,
    target: &MenuTarget,
    menu: &NSMenu,
    list: Vec<Entry>,
    snap: &Snapshot,
    track: bool,
) {
    menu.setAutoenablesItems(false);
    for entry in list {
        match entry {
            Entry::Sep => {
                let sep = NSMenuItem::separatorItem(mtm);
                menu.addItem(&sep);
            }
            Entry::Cmd(cmd) => add_cmd(mtm, target, menu, cmd, None, snap, track),
            Entry::Titled(cmd, title) => add_cmd(mtm, target, menu, cmd, Some(title), snap, track),
            Entry::Sub(name, children) => {
                let item = NSMenuItem::new(mtm);
                item.setTitle(&NSString::from_str(&name));
                let sub = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(""));
                build_entries(mtm, target, &sub, children, snap, track);
                item.setSubmenu(Some(&sub));
                menu.addItem(&item);
            }
        }
    }
}

fn tr_sub(name: &str) -> String {
    match name {
        "Запись процесса" => tr("Запись процесса").to_string(),
        "Недавние" => tr("Недавние").to_string(),
        "Удалить" => tr("Удалить").to_string(),
        "Плагины" => tr("Плагины").to_string(),
        "Рабочее пространство" => tr("Рабочее пространство").to_string(),
        "Режим ползунков HSV" => tr("Режим ползунков HSV").to_string(),
        "Размер образцов" => tr("Размер образцов").to_string(),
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

fn install_main(target: &MenuTarget, snap: &Snapshot) {
    let Some(mtm) = MainThreadMarker::new() else { return };
    // SAFETY: главный поток, AppKit.
    unsafe {
        let main = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("GrazySAI"));
        main.setAutoenablesItems(false);
        MENU_ITEMS.with(|v| v.borrow_mut().clear());
        for menu in MENUS {
            let item = NSMenuItem::new(mtm);
            item.setTitle(&NSString::from_str(&title(menu)));
            let sub = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(""));
            build_entries(mtm, target, &sub, entries(menu, snap), snap, true);
            item.setSubmenu(Some(&sub));
            main.addItem(&item);
        }
        let app = NSApplication::sharedApplication(mtm);
        app.setMainMenu(Some(&main));
    }
}

/// Ставит системную строку меню. Вызывать один раз на главном потоке после старта окна.
pub fn install(ctx: &eframe::egui::Context) {
    if INSTALLED.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = CTX.set(ctx.clone());
    let Some(mtm) = MainThreadMarker::new() else { return };
    let snap = current_snapshot();
    let target = MenuTarget::new(mtm);
    let ptr = Retained::as_ptr(&target) as *mut MenuTarget;
    TARGET_PTR.store(ptr, Ordering::SeqCst);
    // AppKit держит target слабо — оставляем объект жить вместе с приложением.
    std::mem::forget(target);
    if let Ok(mut g) = LAST_SIG.lock() {
        *g = Some(snap.signature());
    }
    // SAFETY: target живёт до конца процесса (forget выше), главный поток.
    unsafe { install_main(&*ptr, &snap) };
}

/// Встраивает кнопки масштаба и зеркала в родную строку заголовка окна.
/// Вызывать каждый кадр: пока окно/заголовок не готовы, пробует снова.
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
    // SAFETY: target живёт до конца процесса (forget в install), главный поток.
    if unsafe { install_titlebar(mtm, &*ptr, &window) } {
        TITLEBAR.store(true, Ordering::SeqCst);
    }
}

/// Значок SF Symbol (а если системы символов недоступна — текстовый запасной глиф).
fn set_symbol(btn: &NSButton, name: &str, fallback: &str) {
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        Some(&NSString::from_str(name)),
    );
    match image {
        Some(img) => {
            btn.setImage(Some(&img));
            btn.setImagePosition(NSCellImagePosition::ImageOnly);
            btn.setTitle(&NSString::from_str(""));
        }
        None => btn.setTitle(&NSString::from_str(fallback)),
    }
}

fn apply_fit(btn: &NSButton, fit: bool) {
    if fit {
        set_symbol(btn, "square.fill", "■");
        btn.setToolTip(Some(&NSString::from_str(tr("Масштаб 100%"))));
    } else {
        set_symbol(btn, "arrow.up.left.and.arrow.down.right", "⤢");
        btn.setToolTip(Some(&NSString::from_str(&format!("{} / 100%", tr("По окну")))));
    }
}

fn apply_flip(btn: &NSButton, flip: bool) {
    if flip {
        btn.setContentTintColor(Some(&NSColor::controlAccentColor()));
    } else {
        btn.setContentTintColor(None);
    }
}

/// Синхронизирует подписи/состояние кнопок в заголовке с приложением.
fn sync_titlebar(app: &crate::PaintApp) {
    let pct = (app.zoom * app.ppp * 100.0).round() as i32;
    let fit = app.zoom_is_fit();
    let flip = app.view_flip;
    TITLEBAR_UI.with(|cell| {
        let mut g = cell.borrow_mut();
        let Some(ui) = g.as_mut() else { return };
        if ui.zoom_pct != pct {
            ui.zoom_pct = pct;
            ui.zoom_btn.setTitle(&NSString::from_str(&format!("{pct}% ▾")));
        }
        if ui.fit != fit {
            ui.fit = fit;
            apply_fit(&ui.fit_btn, fit);
        }
        if ui.flip != flip {
            ui.flip = flip;
            apply_flip(&ui.flip_btn, flip);
        }
    });
}

/// Создаёт кнопки в строке заголовка. Возвращает false, если заголовок ещё не готов.
unsafe fn install_titlebar(mtm: MainThreadMarker, target: &MenuTarget, window: &NSWindow) -> bool {
    let Some(Some(bar)) = window.standardWindowButton(NSWindowButton::CloseButton).map(|b| b.superview()) else {
        return false;
    };
    let height = 22.0;
    let w_zoom = 54.0;
    let w_btn = 26.0;
    let width = w_zoom + 2.0 + 4.0 * w_btn + 3.0;
    let container =
        NSView::initWithFrame(NSView::alloc(mtm), NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(width, 28.0)));
    let mk = |sel: objc2::runtime::Sel, x: f64, w: f64| -> Retained<NSButton> {
        let button = NSButton::buttonWithTitle_target_action(
            &NSString::from_str(""),
            Some(target.as_ref()),
            Some(sel),
            mtm,
        );
        button.setBordered(false);
        button.setButtonType(NSButtonType::MomentaryPushIn);
        button.setFrame(NSRect::new(NSPoint::new(x, 0.0), NSSize::new(w, height)));
        button
    };
    let mut x = 0.0;
    let zoom_btn = mk(sel!(zoomMenuAction:), x, w_zoom);
    x += w_zoom + 2.0;
    let minus_btn = mk(sel!(zoomOutAction:), x, w_btn);
    x += w_btn + 1.0;
    let plus_btn = mk(sel!(zoomInAction:), x, w_btn);
    x += w_btn + 1.0;
    let fit_btn = mk(sel!(zoomFitAction:), x, w_btn);
    x += w_btn + 1.0;
    let flip_btn = mk(sel!(flipAction:), x, w_btn);

    zoom_btn.setFont(Some(&NSFont::systemFontOfSize(12.0)));
    zoom_btn.setTitle(&NSString::from_str("100% ▾"));
    zoom_btn.setToolTip(Some(&NSString::from_str(tr("Масштаб"))));
    set_symbol(&minus_btn, "minus", "−");
    minus_btn.setToolTip(Some(&NSString::from_str(tr("Уменьшить"))));
    set_symbol(&plus_btn, "plus", "+");
    plus_btn.setToolTip(Some(&NSString::from_str(tr("Увеличить"))));
    apply_fit(&fit_btn, false);
    flip_btn.setTitle(&NSString::from_str("⇄"));
    flip_btn.setFont(Some(&NSFont::systemFontOfSize(14.0)));
    flip_btn.setToolTip(Some(&NSString::from_str(tr("Зеркало вида (H)"))));

    container.addSubview(&zoom_btn);
    container.addSubview(&minus_btn);
    container.addSubview(&plus_btn);
    container.addSubview(&fit_btn);
    container.addSubview(&flip_btn);
    let bw = bar.frame().size.width;
    let x = (bw - width - 6.0).max(70.0);
    container.setFrame(NSRect::new(NSPoint::new(x, 2.0), NSSize::new(width, height)));
    container.setAutoresizingMask(NSAutoresizingMaskOptions::ViewMinXMargin | NSAutoresizingMaskOptions::ViewMinYMargin);
    bar.addSubview(&container);

    TITLEBAR_UI.with(|cell| {
        *cell.borrow_mut() = Some(TitlebarUi {
            zoom_btn,
            fit_btn,
            flip_btn,
            zoom_pct: 100,
            fit: false,
            flip: false,
        });
    });
    true
}