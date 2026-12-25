//! Диагностический вывод без блокировки кадра.
//!
//! На Windows запись в перенаправленный stderr (файл/канал, который никто не читает
//! вовремя) может заблокировать поток на десятки миллисекунд, а первая запись за процесс —
//! более чем на секунду. Для замеров производительности такие паузы недопустимы: они
//! искажают и границы кадров, и расписание виртуального пера. Поэтому при заданном
//! `PAINT_LOG_FILE` строки копятся в памяти и пишутся одним файлом при выходе; без
//! переменной поведение прежнее — сразу в stderr.

use std::sync::Mutex;

static BUF: Mutex<Option<String>> = Mutex::new(None);

/// Добавить строку в буфер (или сразу в stderr, если `PAINT_LOG_FILE` не задан).
pub fn line(s: String) {
    if std::env::var_os("PAINT_LOG_FILE").is_none() {
        eprintln!("{s}");
        return;
    }
    if let Ok(mut g) = BUF.lock() {
        g.get_or_insert_with(String::new).push_str(&s);
        if let Some(b) = g.as_mut() {
            b.push('\n');
        }
    }
}

/// Сбросить накопленные строки в файл `PAINT_LOG_FILE` (вызывается при выходе).
pub fn flush() {
    let path = std::env::var("PAINT_LOG_FILE").ok();
    let Some(path) = path else { return };
    let data = BUF.lock().ok().and_then(|mut g| g.take());
    if let Some(d) = data {
        let _ = std::fs::write(path, d);
    }
}