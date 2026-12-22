//! Общий пул потоков для горячих мест рисования.
//!
//! `std::thread::scope` создаёт потоки заново на каждый вызов: на 12 ядрах это ~0,7 мс на
//! «залп», а за одно движение пера залпов несколько (покрытие, показ слоя, смешивание,
//! влажный край). Здесь потоки создаются один раз и ждут задачи; залп стоит ~10–20 мкс.
//!
//! Потокобезопасность: задача получает непересекающийся кусок `&mut [T]` и указатель на `Fn`.
//! `for_each`/`collect` не возвращаются, пока все задачи не выполнены, поэтому заимствования
//! переживают задачи (так же устроен `std::thread::scope`).

use std::collections::VecDeque;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};

type Job = Box<dyn FnOnce() + Send + 'static>;

struct Inner {
    queue: Mutex<VecDeque<Job>>,
    has_job: Condvar,
    pending: Mutex<usize>,
    done: Condvar,
}

static INNER: OnceLock<&'static Inner> = OnceLock::new();
/// Задача паниковала: после `run_each` панику поднимаем в вызывающем потоке.
static PANIC: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// Мы внутри рабочего потока пула: вложенный залп считаем на месте, иначе — клинч.
    static WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn inner() -> &'static Inner {
    INNER.get_or_init(|| {
        let n = crate::threads().clamp(1, 64);
        let inner: &'static Inner = Box::leak(Box::new(Inner {
            queue: Mutex::new(VecDeque::new()),
            has_job: Condvar::new(),
            pending: Mutex::new(0),
            done: Condvar::new(),
        }));
        for i in 0..n {
            let name = format!("paint-par-{i}");
            std::thread::Builder::new()
                .name(name)
                // запас как у scope-потоков по умолчанию: глубокие вызовы фильтров
                .stack_size(8 * 1024 * 1024)
                .spawn(move || worker(inner))
                .expect("поток пула");
        }
        inner
    })
}

fn worker(inner: &'static Inner) {
    WORKER.with(|w| w.set(true));
    loop {
        let job = {
            let mut q = inner.queue.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(j) = q.pop_front() {
                    break j;
                }
                q = inner.has_job.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        };
        if std::panic::catch_unwind(AssertUnwindSafe(job)).is_err() {
            PANIC.store(true, Ordering::SeqCst);
        }
        let mut p = inner.pending.lock().unwrap_or_else(|e| e.into_inner());
        *p -= 1;
        if *p == 0 {
            inner.done.notify_all();
        }
    }
}

/// Число потоков, доступных пулу (0 — пул не нужен: один поток или мы уже в рабочем).
fn workers_now() -> usize {
    if crate::threads() < 2 || WORKER.with(|w| w.get()) {
        return 0;
    }
    crate::threads()
}

/// Раздать индексы `0..len` рабочим пула и самому вызывающему и дождаться выполнения.
/// Вызывающий тоже считает — его ядро занято делом, а не ожиданием на `condvar`.
fn run_each(work: &(dyn Fn(usize) + Sync), len: usize) {
    let inner = inner();
    let next = std::sync::atomic::AtomicUsize::new(0);
    // SAFETY: run_each ждёт все индексы/задачи до возврата, next и work живут дольше.
    let next_ref: &'static std::sync::atomic::AtomicUsize = unsafe { std::mem::transmute(&next) };
    let wp: &'static (dyn Fn(usize) + Sync) = unsafe { std::mem::transmute(work) };
    let count = workers_now().min(len);
    let mut jobs: Vec<Job> = Vec::with_capacity(count);
    for _ in 0..count {
        jobs.push(Box::new(move || loop {
            let i = next_ref.fetch_add(1, Ordering::Relaxed);
            if i >= len {
                break;
            }
            wp(i);
        }));
    }
    if jobs.is_empty() {
        for i in 0..len {
            work(i);
        }
        return;
    }
    {
        let mut p = inner.pending.lock().unwrap_or_else(|e| e.into_inner());
        *p += jobs.len();
    }
    {
        let mut q = inner.queue.lock().unwrap_or_else(|e| e.into_inner());
        for job in jobs {
            q.push_back(job);
        }
        inner.has_job.notify_all();
    }
    // Вызывающий забирает индексы наравне с рабочими, пока они не кончатся.
    let own = std::panic::catch_unwind(AssertUnwindSafe(|| loop {
        let i = next.fetch_add(1, Ordering::Relaxed);
        if i >= len {
            break;
        }
        work(i);
    }));
    let mut p = inner.pending.lock().unwrap_or_else(|e| e.into_inner());
    while *p > 0 {
        p = inner.done.wait(p).unwrap_or_else(|e| e.into_inner());
    }
    drop(p);
    if let Err(e) = own {
        std::panic::resume_unwind(e);
    }
    if PANIC.swap(false, Ordering::SeqCst) {
        panic!("задача пула потоков завершилась паникой");
    }
}

/// Указатель на начало куска: пул требует `Send`, сырой указатель им не является.
struct Ptr<T>(*mut T);

impl<T> Clone for Ptr<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T> Copy for Ptr<T> {}
// SAFETY: куски не пересекаются, доступ к ним есть только у одной задачи за раз.
unsafe impl<T: Send> Send for Ptr<T> {}
// SAFETY: см. Send — адреса раздаются атомарно по одному на элемент.
unsafe impl<T: Send> Sync for Ptr<T> {}

impl<T> Ptr<T> {
    /// Адрес элемента i куска.
    ///
    /// SAFETY: i должен быть внутри куска, за который отвечает задача.
    unsafe fn at(&self, i: usize) -> *mut T {
        self.0.add(i)
    }
}

/// `f` для каждого элемента, куски — по потокам. Порядок вызовов не определён.
pub fn for_each<T: Send + 'static>(items: &mut [T], f: impl Fn(&mut T) + Sync) {
    let n = workers_now();
    if n < 2 || items.len() < 2 {
        items.iter_mut().for_each(f);
        return;
    }
    let base = Ptr(items.as_mut_ptr());
    // SAFETY: run_each ждёт все задачи, поэтому заимствования f переживают их;
    // индексы выдаются атомарно по одному, куски не пересекаются, T: Send.
    run_each(
        &|i| unsafe {
            f(&mut *base.at(i));
        },
        items.len(),
    );
}

/// `f(0..n)` параллельно, результаты — в порядке индексов.
pub fn collect<R: Send + 'static>(n: usize, f: impl Fn(usize) -> R + Sync) -> Vec<R> {
    if n == 0 {
        return Vec::new();
    }
    let workers = workers_now();
    if workers < 2 || n < 2 {
        return (0..n).map(f).collect();
    }
    let mut out: Vec<Option<R>> = (0..n).map(|_| None).collect();
    let base = Ptr(out.as_mut_ptr());
    // SAFETY: run_each ждёт все задачи, каждый индекс пишется одним потоком, R: Send.
    run_each(
        &|i| unsafe {
            std::ptr::write(base.at(i), Some(f(i)));
        },
        n,
    );
    out.into_iter().map(|v| v.expect("кусок не заполнен")).collect()
}