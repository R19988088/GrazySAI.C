//! Системные окна «Открыть» и «Сохранить»: в Windows — проводник, в Linux — окно рабочего стола
//! через xdg-desktop-portal (KDE, GNOME и другие). Окно ждёт ответа в своём потоке, программа
//! тем временем рисует кадры; ответ забирается в `poll`.
//!
//! Если системного окна нет (в Linux не запущен portal) — ответ приходит сразу пустым, тогда
//! показывается встроенное окно с путём. `PAINT_NATIVE_DIALOGS=off` — всегда встроенное (так
//! устроены проверки на скрытом экране).

use crate::i18n::tr;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

/// Что спрашиваем.
#[derive(Clone, Debug, PartialEq)]
pub enum Ask {
    Open,
    SaveAs,
    /// Экспорт: расширение `png`, `jpg` или `psd`.
    Export(&'static str),
    /// Опорная картинка поверх холста.
    Reference,
    /// Картинка — отпечаток кисти.
    Tip,
    /// Картинка — узор «渗化» (`blotmap`).
    Blot,
    /// Сохранить инструмент сетки `n` в файл кисти `.gsbrush`.
    SaveBrush(usize),
    /// Сохранить все инструменты сетки набором `.gsbrushes`.
    SaveBrushSet,
    /// Сохранить пакет плагина `.gsplugin` (только мастерская).
    #[allow(dead_code, reason = "используется только мастерской")]
    SavePlugin,
    /// Модуль WebAssembly для плагина (только мастерская).
    #[allow(dead_code, reason = "используется только мастерской")]
    OpenWasm,
    /// Модель для слоя 3D (`true` — добавить в сцену выбранного слоя 3D).
    Model3d(bool),
    /// Вывод анимации: 0 — GIF, 1 — APNG, 2 — PNG-кадры, 3 — видео MP4.
    AnimExport(u8),
    /// Выгрузка записи процесса: `true` — zip с паролем, иначе анимированный PNG.
    RecordExport(bool),
    /// Картинка водяного знака.
    #[allow(dead_code, reason = "модуль общий с мастерской, там не используется")]
    Watermark,
    /// Сторонние кисти — в библиотеку.
    LibraryAdd,
    /// Пресет инструмента: выгрузить отдельным файлом.
    SavePreset,
    /// Пресет инструмента: взять чужой файл.
    ImportPreset,
    /// Пресет холста: выгрузить выбранный пресет (id) отдельным файлом `.gscanvas`.
    SaveCanvasPreset(String),
    /// Пресеты холста: выгрузить все своим архивом ZIP.
    SaveCanvasPresets,
    /// Пресет холста: взять чужой файл `.gscanvas` или ZIP-архив.
    ImportCanvasPreset,
}

pub struct Pending {
    pub ask: Ask,
    rx: Receiver<Option<Vec<PathBuf>>>,
    started: Instant,
}

/// Ответ системного окна.
pub enum Answer {
    Path(PathBuf),
    /// Несколько файлов (добавление кистей в библиотеку пачкой).
    Many(Vec<PathBuf>),
    Cancelled,
    /// Системного окна нет — нужно встроенное.
    Unavailable,
}

pub fn native() -> bool {
    std::env::var("PAINT_NATIVE_DIALOGS").map_or(true, |v| v != "off")
}

/// Открыть системное окно; `suggested` — папка и имя по умолчанию.
pub fn ask(ask: Ask, suggested: &Path, ctx: &eframe::egui::Context) -> Pending {
    let (tx, rx) = channel();
    let dir = suggested.parent().map(Path::to_path_buf).filter(|d| d.is_dir());
    let name = suggested.file_name().map(|n| n.to_string_lossy().into_owned());
    let (title, filters): (&str, Vec<(String, Vec<&'static str>)>) = match &ask {
        Ask::Open => (
            tr("Открыть"),
            vec![
                (tr("Рисунки").to_string(), vec!["sai", "sai2", "sssp", "psd", "psb", "ora", "png", "jpg", "jpeg", "bmp", "tga", "tif", "tiff", "webp", "qoi"]),
                (tr("Модели 3D (glTF, VRM, OBJ, FBX, PMX, DAE)").to_string(), vec!["glb", "gltf", "vrm", "obj", "fbx", "pmx", "dae"] /* = paint_3d::MODEL_EXTS (Studio без paint-3d) */),
                (tr("Палитры (GIMP, Krita)").to_string(), vec!["gpl", "kpl"]),
                (tr("Кисти GrazySAI").to_string(), vec!["gsbrush", "gsbrushes"]),
                (tr("Плагины GrazySAI").to_string(), vec!["gsplugin"]),
                (tr("Кисти Clip Studio Paint").to_string(), vec!["sut", "bfps"]),
                (tr("Кисти Krita и GIMP").to_string(), vec!["kpp", "bundle", "gbr", "gih", "abr"]),
                (tr("Все файлы").to_string(), vec!["*"]),
            ],
        ),
        Ask::LibraryAdd => (
            tr("Добавить кисти в библиотеку"),
            vec![(tr("Кисти (SAI 2, Clip Studio, Krita, Photoshop, Procreate, MyPaint, GIMP, 天生会画, MediBang, Corel Painter, GrazySAI)").to_string(), vec!["saitdat", "saitgrp", "sut", "bfps", "kpp", "bundle", "abr", "tpl", "gbr", "gih", "myb", "brush", "brushset", "gobrush", "gobrushes", "mdp", "ini", "gsbrush", "gsbrushes"])],
        ),
        Ask::Tip => (
            tr("Отпечаток кисти"),
            vec![(tr("Картинки и кисти GIMP").to_string(), vec!["png", "jpg", "jpeg", "bmp", "tga", "tif", "tiff", "webp", "qoi", "svg", "gbr", "gih", "abr"])],
        ),
        Ask::Blot => (
            tr("渗化图案"),
            vec![(tr("Картинки").to_string(), vec!["png", "jpg", "jpeg", "bmp", "tga", "tif", "tiff", "webp", "qoi"])],
        ),
        Ask::Reference => (
            tr("Опорная картинка"),
            vec![(tr("Картинки").to_string(), vec!["png", "jpg", "jpeg", "bmp", "tga", "tif", "tiff", "webp", "qoi"])],
        ),
        Ask::SaveBrush(_) => (tr("Сохранить кисть"), vec![(tr("Кисть GrazySAI").to_string(), vec!["gsbrush"])]),
        Ask::SaveBrushSet => (tr("Сохранить набор кистей"), vec![(tr("Набор кистей GrazySAI").to_string(), vec!["gsbrushes"])]),
        Ask::SavePlugin => (tr("Сохранить плагин"), vec![(tr("Плагины GrazySAI").to_string(), vec!["gsplugin"])]),
        Ask::SavePreset => (tr("Экспорт всех пресетов в ZIP…"), vec![(tr("Архив ZIP").to_string(), vec!["zip"])]),
        Ask::ImportPreset => (
            tr("Импорт пресета…"),
            vec![
                (tr("Пресеты GrazySAI и кисти").to_string(), vec![crate::presets::EXT, "zip", "saitdat", "saitgrp", "sut", "bfps", "kpp", "bundle", "abr", "tpl", "gbr", "gih", "myb", "brush", "brushset", "gobrush", "gobrushes", "mdp", "ini", "gsbrush", "gsbrushes"]),
            ],
        ),
        Ask::SaveCanvasPreset(_) => (tr("Экспорт пресета холста…"), vec![(tr("Пресеты холста GrazySAI").to_string(), vec![crate::canvas_presets::EXT])]),
        Ask::SaveCanvasPresets => (tr("Экспорт всех пресетов холста в ZIP…"), vec![(tr("Архив ZIP").to_string(), vec!["zip"])]),
        Ask::ImportCanvasPreset => (tr("Импорт пресета холста…"), vec![(tr("Пресеты холста GrazySAI").to_string(), vec![crate::canvas_presets::EXT, "zip"])]),
        Ask::OpenWasm => (tr("Модуль WebAssembly"), vec![("WebAssembly (.wasm)".to_string(), vec!["wasm"])]),
        Ask::Watermark => (tr("Водяной знак"), vec![(tr("Картинки").to_string(), vec!["png", "webp", "bmp", "tga", "tif", "tiff", "qoi", "jpg", "jpeg"])]),
        Ask::Model3d(_) => (tr("Модель 3D"), vec![(tr("Модели 3D (glTF, VRM, OBJ, FBX, PMX, DAE)").to_string(), vec!["glb", "gltf", "vrm", "obj", "fbx", "pmx", "dae"])]),
        Ask::AnimExport(k) => (
            tr("Вывод анимации"),
            vec![match k {
                0 => ("GIF".to_string(), vec!["gif"]),
                3 => ("MP4".to_string(), vec!["mp4"]),
                _ => ("PNG".to_string(), vec!["png"]),
            }],
        ),
        Ask::RecordExport(zip) => (
            tr("Выгрузить запись процесса"),
            vec![if *zip { (tr("Zip с паролем").to_string(), vec!["zip"]) } else { (tr("Анимированный PNG").to_string(), vec!["png"]) }],
        ),
        Ask::SaveAs => (
            tr("Сохранить как"),
            vec![
                ("SAI 2 (.sai2)".to_string(), vec!["sai2"]),
                (tr("Проект C3 (.sssp)").to_string(), vec!["sssp"]),
                ("Photoshop (.psd)".to_string(), vec!["psd"]),
                ("Photoshop PSB (.psb)".to_string(), vec!["psb"]),
                ("OpenRaster (.ora)".to_string(), vec!["ora"]),
                (tr("TIFF со слоями (.tif)").to_string(), vec!["tif", "tiff"]),
            ],
        ),
        Ask::Export(ext) => (
            tr("Экспорт"),
            vec![(
                match *ext {
                    "jpg" => "JPEG (.jpg)".to_string(),
                    "psd" => "Photoshop (.psd)".to_string(),
                    "psb" => "Photoshop (.psb)".to_string(),
                    "ora" => "OpenRaster (.ora)".to_string(),
                    e => format!("{} (.{e})", e.to_ascii_uppercase()),
                },
                vec![*ext],
            )],
        ),
    };
    let kind = ask.clone();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let mut d = rfd::FileDialog::new().set_title(title);
        for (label, exts) in &filters {
            d = d.add_filter(label, exts);
        }
        if let Some(dir) = dir {
            d = d.set_directory(dir);
        }
        let picked = match kind {
            Ask::LibraryAdd => d.pick_files(),
            Ask::Open | Ask::Reference | Ask::Tip | Ask::Blot | Ask::OpenWasm | Ask::Watermark | Ask::Model3d(_) | Ask::ImportPreset | Ask::ImportCanvasPreset => d.pick_file().map(|p| vec![p]),
            _ => {
                if let Some(n) = name {
                    d = d.set_file_name(n);
                }
                d.save_file().map(|p| vec![p])
            }
        };
        let _ = tx.send(picked);
        ctx.request_repaint();
    });
    Pending { ask, rx, started: Instant::now() }
}

impl Pending {
    /// Ответ, если он уже есть.
    pub fn poll(&self) -> Option<Answer> {
        let picked = self.rx.try_recv().ok()?;
        Some(match picked {
            Some(v) if self.ask == Ask::LibraryAdd => Answer::Many(v),
            Some(mut v) if !v.is_empty() => Answer::Path(v.swap_remove(0)),
            Some(_) => Answer::Cancelled,
            // мгновенный пустой ответ — окна не было (portal не отвечает)
            None if cfg!(xdg) && self.started.elapsed() < Duration::from_millis(250) => Answer::Unavailable,
            None => Answer::Cancelled,
        })
    }
}

/// Путь с нужным расширением (системные окна Linux его не всегда добавляют).
pub fn with_ext(path: PathBuf, ext: &str) -> PathBuf {
    let has = path.extension().is_some_and(|e| {
        let e = e.to_string_lossy().to_lowercase();
        e == ext || (ext == "jpg" && e == "jpeg")
    });
    if has {
        path
    } else {
        let mut s = path.into_os_string();
        s.push(format!(".{ext}"));
        PathBuf::from(s)
    }
}
