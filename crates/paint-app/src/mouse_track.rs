//! Восстановление позиций курсора между кадрами (Windows).
//!
//! Windows склеивает `WM_MOUSEMOVE`: быстрый круг приходит в окно несколькими точками,
//! и обводка листка превращается в длинные хорды. Отдельный поток читает курсор с частотой
//! 1 мс, пока нажата левая кнопка, и складывает позиции в очередь. Листок забирает их
//! раз в кадр и строит путь по этим точкам — шаг 4 документальных пикселя остаётся
//! привязанным к расстоянию, а не к частоте событий окна.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

static ACTIVE: AtomicBool = AtomicBool::new(false);

fn queue() -> &'static Arc<Mutex<Vec<(f32, f32)>>> {
    static QUEUE: OnceLock<Arc<Mutex<Vec<(f32, f32)>>>> = OnceLock::new();
    QUEUE.get_or_init(|| Arc::new(Mutex::new(Vec::new())))
}

/// Включить сбор на время штриха: мышь и перо двигают системный курсор одинаково,
/// поэтому опрашивать его нужно независимо от того, каким устройством рисуют.
pub fn set_active(active: bool) {
    ACTIVE.store(active, Ordering::Relaxed);
}

fn active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

/// Запустить фоновый сбор позиций курсора (на других системах — ничего).
pub fn start() {
    #[cfg(any(windows, target_os = "macos"))]
    imp::start();
}

/// Очистить очередь перед новым штрихом.
pub fn clear() {
    if let Ok(mut q) = queue().lock() {
        q.clear();
    }
}

/// Позиции, собранные с прошлого вызова: физические пиксели экрана, старые первыми.
pub fn drain() -> Vec<(f32, f32)> {
    match queue().lock() {
        Ok(mut q) => std::mem::take(&mut *q),
        Err(_) => Vec::new(),
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{active, queue};
    use objc2_app_kit::NSEvent;
    use std::sync::Once;
    use std::time::Duration;

    const QUEUE_LIMIT: usize = 1024;

    pub(super) fn start() {
        static START: Once = Once::new();
        START.call_once(|| {
            let spawned = std::thread::Builder::new().name("mouse-track".into()).spawn(|| loop {
                // SAFETY: both are class properties that only read global AppKit state.
                let down = unsafe { NSEvent::pressedMouseButtons() & 1 } != 0;
                if active() || down {
                    // SAFETY: class property, no pointers involved; screen coordinates in points.
                    let point = unsafe { NSEvent::mouseLocation() };
                    if let Ok(mut q) = queue().lock() {
                        if q.len() >= QUEUE_LIMIT {
                            q.remove(0);
                        }
                        q.push((point.x as f32, point.y as f32));
                    }
                    std::thread::sleep(Duration::from_millis(1));
                } else {
                    std::thread::sleep(Duration::from_millis(4));
                }
            });
            if let Err(e) = spawned {
                eprintln!("mouse-track thread: {e}");
            }
        });
    }
}

#[cfg(windows)]
mod imp {
    use super::{active, queue};
    use std::sync::Once;
    use std::time::Duration;

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetCursorPos(point: *mut Point) -> i32;
        fn GetAsyncKeyState(key: i32) -> i16;
    }

    const VK_LBUTTON: i32 = 0x01;
    const QUEUE_LIMIT: usize = 1024;

    pub(super) fn start() {
        static START: Once = Once::new();
        START.call_once(|| {
            let spawned = std::thread::Builder::new().name("mouse-track".into()).spawn(|| loop {
                // SAFETY: GetAsyncKeyState only reads the global key state and takes no pointers.
                let down = (unsafe { GetAsyncKeyState(VK_LBUTTON) } as u16 & 0x8000) != 0;
                if active() || down {
                    let mut point = Point { x: 0, y: 0 };
                    // SAFETY: `point` is a valid, writable Point for the duration of the call.
                    if unsafe { GetCursorPos(&mut point) } != 0 {
                        if let Ok(mut q) = queue().lock() {
                            if q.len() >= QUEUE_LIMIT {
                                q.remove(0);
                            }
                            q.push((point.x as f32, point.y as f32));
                        }
                    }
                    std::thread::sleep(Duration::from_millis(1));
                } else {
                    std::thread::sleep(Duration::from_millis(4));
                }
            });
            if let Err(e) = spawned {
                eprintln!("mouse-track thread: {e}");
            }
        });
    }
}
