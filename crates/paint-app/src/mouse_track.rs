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

/// Свежее положение курсора в точках клиентской области окна (Windows); на других системах —
/// `None`, там остаётся положение из событий указателя.
pub fn cursor_in_client(hwnd: isize, ppp: f32) -> Option<(f32, f32)> {
    #[cfg(windows)]
    {
        imp::cursor_in_client(hwnd, ppp)
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, ppp);
        None
    }
}

/// Свежее положение пера по его pointer id (Windows Ink/WM_POINTER), в точках клиентской
/// области. Это нативная позиция пера, в отличие от системного курсора (мышиная совместимость).
#[cfg(windows)]
pub fn pointer_in_client(hwnd: isize, ppp: f32, pointer_id: u64) -> Option<(f32, f32)> {
    imp::pointer_in_client(hwnd, ppp, pointer_id)
}

#[cfg(not(windows))]
pub fn pointer_in_client(_hwnd: isize, _ppp: f32, _pointer_id: u64) -> Option<(f32, f32)> {
    None
}

/// Начало клиентской области в физических пикселях экрана (Windows).
pub fn client_origin(hwnd: isize) -> Option<(i32, i32)> {
    #[cfg(windows)]
    {
        imp::client_origin(hwnd)
    }
    #[cfg(not(windows))]
    {
        let _ = hwnd;
        None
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
    use std::ffi::c_void;
    use std::sync::{Once, OnceLock};
    use std::time::Duration;
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::UI::Input::Pointer::POINTER_INFO;

    #[link(name = "kernel32")]
    extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(lib: *mut c_void, name: *const u8) -> Option<unsafe extern "system" fn() -> isize>;
    }

    type GetPointerInfoFn = unsafe extern "system" fn(u32, *mut POINTER_INFO) -> i32;

    /// `GetPointerInfo` появилась в Windows 8; на Windows 7 её нет. Поэтому берём указатель
    /// через `GetProcAddress`, а не статическим импортом user32 — иначе программа не запустится.
    fn get_pointer_info() -> Option<GetPointerInfoFn> {
        static FN: OnceLock<Option<GetPointerInfoFn>> = OnceLock::new();
        *FN.get_or_init(|| unsafe {
            let name: Vec<u16> = "user32.dll\0".encode_utf16().collect();
            let lib = LoadLibraryW(name.as_ptr());
            if lib.is_null() {
                return None;
            }
            let proc = GetProcAddress(lib, b"GetPointerInfo\0".as_ptr())?;
            Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, GetPointerInfoFn>(proc))
        })
    }

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetCursorPos(point: *mut Point) -> i32;
        fn GetAsyncKeyState(key: i32) -> i16;
        fn ClientToScreen(hwnd: *mut c_void, point: *mut Point) -> i32;
        fn ScreenToClient(hwnd: *mut c_void, point: *mut POINT) -> i32;
    }

    /// Позиция пера/касания по `WM_POINTER` id — в пикселях экрана, затем в точках окна.
    /// Это не системный курсор: Windows Ink даёт положение пера до мышиного сглаживания.
    pub(super) fn pointer_in_client(hwnd: isize, ppp: f32, pointer_id: u64) -> Option<(f32, f32)> {
        if hwnd == 0 {
            return None;
        }
        let Some(get_pointer_info) = get_pointer_info() else { return None };
        let mut info: POINTER_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: info — валидная записываемая структура, id пришёл из Touch-события окна.
        if unsafe { get_pointer_info(pointer_id as u32, &mut info) } == 0 {
            return None;
        }
        let mut point = POINT { x: info.ptPixelLocation.x, y: info.ptPixelLocation.y };
        // SAFETY: point — валидная записываемая точка; hwnd создан этим приложением.
        if unsafe { ScreenToClient(hwnd as *mut c_void, &mut point) } == 0 {
            return None;
        }
        Some((point.x as f32 / ppp, point.y as f32 / ppp))
    }

    /// Положение системного курсора в точках окна: `GetCursorPos` даёт физические пиксели
    /// экрана, `ClientToScreen` — начало клиентской области. Перо двигает системный курсор
    /// чаще, чем Windows отдаёт `WM_MOUSEMOVE`, поэтому для показа кружка кисти это свежее,
    /// чем последнее событие окна.
    pub(super) fn cursor_in_client(hwnd: isize, ppp: f32) -> Option<(f32, f32)> {
        if hwnd == 0 || !ppp.is_finite() || ppp <= 0.0 {
            return None;
        }
        let mut pos = Point { x: 0, y: 0 };
        // SAFETY: `pos` is a valid, writable POINT for the duration of the call.
        if unsafe { GetCursorPos(&mut pos) } == 0 {
            return None;
        }
        let mut origin = Point { x: 0, y: 0 };
        // SAFETY: `origin` is a valid, writable POINT; `hwnd` is the window created for this app.
        if unsafe { ClientToScreen(hwnd as *mut c_void, &mut origin) } == 0 {
            return None;
        }
        Some(((pos.x - origin.x) as f32 / ppp, (pos.y - origin.y) as f32 / ppp))
    }

    /// Начало клиентской области в физических пикселях экрана.
    pub(super) fn client_origin(hwnd: isize) -> Option<(i32, i32)> {
        if hwnd == 0 {
            return None;
        }
        let mut origin = Point { x: 0, y: 0 };
        // SAFETY: `origin` is a valid, writable POINT; `hwnd` is the window created for this app.
        if unsafe { ClientToScreen(hwnd as *mut c_void, &mut origin) } == 0 {
            None
        } else {
            Some((origin.x, origin.y))
        }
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
