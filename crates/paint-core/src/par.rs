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
/// Задача паниковала: после `run_jobs` панику поднимаем в вызывающем потоке.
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
                match q.pop_front() {
                    Some(j) => break j,
                    None => q = inner.has_job.wait(q).unwrap_or_else(|e| e.into_inner()),
                }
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

fn run_jobs(jobs: Vec<Job>) {
    if jobs.is_empty() {
        return;
    }
    let inner = inner();
    {
        let mut p = inner.pending.lock().unwrap_or_else(|e| e.into_inner());
        *p += jobs.len();
    }
    for job in jobs {
        let mut q = inner.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.push_back(job);
        drop(q);
        inner.has_job.notify_one();
    }
    let mut p = inner.pending.lock().unwrap_or_else(|e| e.into_inner());
    while *p > 0 {
        p = inner.done.wait(p).unwrap_or_else(|e| e.into_inner());
    }
    drop(p);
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
    let len = items.len();
    let f_ref: &(dyn Fn(&mut T) + Sync) = &f;
    // SAFETY: run_jobs ниже ждёт все задачи, поэтому заимствования f переживают их;
    // трейт-объект хранит только ссылку на f и не переживает вызов.
    let fp: &'static (dyn Fn(&mut T) + Sync) = unsafe { std::mem::transmute(f_ref) };
    let base = Ptr(items.as_mut_ptr());
    // Динамическая раздача по индексу: плитки одной пачки стоят очень по-разному
    // (попадание в кэш — микросекунды, промах — сотни), и статичные куски оставляли
    // часть потоков простаивать на лёгких кусках, пока другие досчитывали тяжёлые.
    let next = std::sync::atomic::AtomicUsize::new(0);
    // SAFETY: run_jobs ждёт все задачи до возврата, next живёт дольше.
    let next_ref: &'static std::sync::atomic::AtomicUsize = unsafe { std::mem::transmute(&next) };
    let count = n.min(len);
    let mut jobs: Vec<Job> = Vec::with_capacity(count);
    for _ in 0..count {
        jobs.push(Box::new(move || loop {
            let i = next_ref.fetch_add(1, Ordering::Relaxed);
            if i >= len {
                break;
            }
            // SAFETY: индексы выдаются атомарно по одному, куски не пересекаются, items и
            // f живут дольше run_jobs, T: Send.
            unsafe {
                fp(&mut *base.at(i));
            }
        }));
    }
    run_jobs(jobs);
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
    // SAFETY: см. for_each — run_jobs ждёт выполнения всех задач до возврата.
    let f_ref: &(dyn Fn(usize) -> R + Sync) = &f;
    // SAFETY: run_jobs ниже ждёт все задачи, поэтому заимствование f переживает их;
    // трейт-объект хранит только ссылку на f и не переживает вызов.
    let fp: &'static (dyn Fn(usize) -> R + Sync) = unsafe { std::mem::transmute(f_ref) };
    let base = Ptr(out.as_mut_ptr());
    let next = std::sync::atomic::AtomicUsize::new(0);
    // SAFETY: run_jobs ждёт все задачи до возврата, next живёт дольше.
    let next_ref: &'static std::sync::atomic::AtomicUsize = unsafe { std::mem::transmute(&next) };
    let count = workers.min(n);
    let mut jobs: Vec<Job> = Vec::with_capacity(count);
    for _ in 0..count {
        jobs.push(Box::new(move || loop {
            let i = next_ref.fetch_add(1, Ordering::Relaxed);
            if i >= n {
                break;
            }
            // SAFETY: каждый индекс пишется одним потоком, out и f живут дольше run_jobs,
            // R: Send.
            unsafe {
                std::ptr::write(base.at(i), Some(fp(i)));
            }
        }));
    }
    run_jobs(jobs);
    out.into_iter().map(|v| v.expect("кусок не заполнен")).collect()
}




