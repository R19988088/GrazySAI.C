//! Системная строка меню macOS (NSMenu). Пункты складываются в очередь, `PaintApp`
//! забирает их в начале кадра и выполняет теми же путями, что и клавиши/меню в окне.

#![allow(unsafe_code)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use objc2::rc::Retained;
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadOnly};
use objc2_app_kit::{NSApplication, NSMenu, NSMenuItem};
use objc2_foundation::{MainThreadMarker, NSObject, NSString};

use crate::i18n::tr;
use crate::keys::{self, Action};

#[derive(Clone, Copy)]
pub enum Cmd {
    Action(Action),
    About,
    Settings,
    Keys,
    Github,
    Update,
    Quit,
    Plugins,
    PluginsFolder,
}

static PENDING: Mutex<Option<Cmd>> = Mutex::new(None);
/// Пункты в порядке добавления: тег пункта — индекс сюда.
static ITEMS: Mutex<Vec<Option<Cmd>>> = Mutex::new(Vec::new());
static CTX: OnceLock<eframe::egui::Context> = OnceLock::new();
static INSTALLED: AtomicBool = AtomicBool::new(false);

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

fn entries(menu: Menu) -> Vec<Option<Cmd>> {
    use Cmd::Action as A;
    match menu {
        Menu::App => vec![
            Some(Cmd::About),
            None,
            Some(Cmd::Settings),
            None,
            Some(Cmd::Quit),
        ],
        Menu::File => vec![
            Some(A(Action::New)),
            Some(A(Action::Open)),
            None,
            Some(A(Action::Save)),
            Some(A(Action::SaveAs)),
            None,
            Some(A(Action::FromClipboard)),
            None,
            Some(A(Action::Close)),
        ],
        Menu::Edit => vec![
            Some(A(Action::Undo)),
            Some(A(Action::Redo)),
            None,
            Some(A(Action::Cut)),
            Some(A(Action::Copy)),
            Some(A(Action::Paste)),
        ],
        Menu::Layer => vec![
            Some(A(Action::LayerAbove)),
            Some(A(Action::LayerBelow)),
            None,
            Some(A(Action::LayerFront)),
            Some(A(Action::LayerBack)),
            Some(A(Action::LayerRaise)),
            Some(A(Action::LayerLower)),
            None,
            Some(A(Action::ToggleFolder)),
            Some(A(Action::ToggleVisible)),
            Some(A(Action::ShowAlone)),
        ],
        Menu::Selection => vec![
            Some(A(Action::SelectAll)),
            Some(A(Action::Deselect)),
            Some(A(Action::InvertSelection)),
            None,
            Some(A(Action::HideSelection)),
            Some(A(Action::GrowSel1)),
            Some(A(Action::ShrinkSel1)),
        ],
        Menu::Ruler => vec![
            Some(A(Action::Ruler)),
            Some(A(Action::IgnoreRuler)),
            Some(A(Action::StraightLine)),
        ],
        Menu::Filter => vec![
            Some(A(Action::HueSaturation)),
            Some(A(Action::Transform)),
        ],
        Menu::View => vec![
            Some(A(Action::ZoomIn)),
            Some(A(Action::ZoomOut)),
            Some(A(Action::Zoom100)),
            None,
            Some(A(Action::RotateCcw)),
            Some(A(Action::RotateCw)),
            Some(A(Action::ResetRotation)),
            Some(A(Action::ResetView)),
            None,
            Some(A(Action::PrevView)),
            Some(A(Action::NextView)),
            Some(A(Action::CloseAllViews)),
            Some(A(Action::Fullscreen)),
            Some(A(Action::TogglePanels)),
        ],
        Menu::Window => vec![
            Some(A(Action::Commands)),
            Some(A(Action::QuickAccess)),
            None,
            Some(Cmd::Settings),
            Some(Cmd::Keys),
            None,
            Some(Cmd::Plugins),
            Some(Cmd::PluginsFolder),
        ],
        Menu::Help => vec![
            Some(A(Action::Commands)),
            None,
            Some(Cmd::Keys),
            Some(Cmd::Github),
            Some(Cmd::Update),
            Some(Cmd::About),
        ],
    }
}

#[derive(Clone, Copy)]
enum Menu {
    App,
    File,
    Edit,
    Layer,
    Selection,
    Ruler,
    Filter,
    View,
    Window,
    Help,
}

fn title(menu: Menu) -> String {
    match menu {
        Menu::App => String::from("GrazySAI"),
        Menu::File => bare("Файл(F)"),
        Menu::Edit => bare("Правка(E)"),
        Menu::Layer => bare("Слой(L)"),
        Menu::Selection => bare("Выделение(A)"),
        Menu::Ruler => bare("Линейка(R)"),
        Menu::Filter => bare("Фильтр(F)"),
        Menu::View => bare("Вид(V)"),
        Menu::Window => bare("Окно(W)"),
        Menu::Help => bare("Помощь(H)"),
    }
}

fn label(cmd: Cmd) -> String {
    match cmd {
        Cmd::Action(a) => tr(action_label(a)).to_string(),
        Cmd::About => tr("О программе").to_string(),
        Cmd::Settings => tr("Настройки…").to_string(),
        Cmd::Keys => tr("Клавиши…").to_string(),
        Cmd::Github => String::from("GrazySAI на GitHub"),
        Cmd::Update => tr("Проверить обновления…").to_string(),
        Cmd::Quit => tr("Завершить GrazySAI").to_string(),
        Cmd::Plugins => tr("Управление плагинами…").to_string(),
        Cmd::PluginsFolder => tr("Открыть папку плагинов").to_string(),
    }
}

fn build_menu(mtm: MainThreadMarker, target: &MenuTarget, menu: Menu) -> Retained<NSMenu> {
    // SAFETY: обычный init; заголовок не важен.
    let menu_obj = unsafe { NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str("")) };
    let mut items = match ITEMS.lock() {
        Ok(v) => v,
        Err(_) => return menu_obj,
    };
    for entry in entries(menu) {
        match entry {
            None => {
                let sep = NSMenuItem::separatorItem(mtm);
                menu_obj.addItem(&sep);
            }
            Some(cmd) => {
                let item = NSMenuItem::new(mtm);
                item.setTitle(&NSString::from_str(&label(cmd)));
                items.push(Some(cmd));
                item.setTag((items.len() - 1) as isize);
                // SAFETY: селектор существует у MenuTarget, target живёт до конца процесса.
                unsafe {
                    item.setAction(Some(sel!(menuAction:)));
                    item.setTarget(Some(target));
                }
                menu_obj.addItem(&item);
            }
        }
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
            Menu::Layer,
            Menu::Selection,
            Menu::Ruler,
            Menu::Filter,
            Menu::View,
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
        // AppKit держит target слабо — оставляем объект жить вместе с приложением.
        std::mem::forget(target);
    }
}
