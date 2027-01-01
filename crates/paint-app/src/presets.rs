//! Пресеты инструментов: имя, вид, настройки кисти и образец мазка.
//!
//! Свои пресеты лежат отдельно от встроенных — каждый файл `<id>.gspreset` в своей папке
//! `presets`: в Windows рядом с программой (в переносном пакете — папка рядом с exe), в
//! macOS и Linux — в папке настроек (`~/.config/GrazySAI/presets`). Файл — обычный zip из
//! двух частей: `preset.json` (чистый текст: имя, вид, настройки) и `preview.png` (образец
//! мазка). Картинки внутри JSON нет — её всегда отдельный файл, поэтому пресет можно
//! переслать одним архивом и прочитать его без программы.
//!
//! Встроенные пресеты — виды инструментов по умолчанию; они не файлы и не меняются.

use paint_brush::{Brush, Kv, ToolKind};
use std::path::{Path, PathBuf};

/// Расширение файла пресета (zip: `preset.json` + `preview.png`).
pub const EXT: &str = "gspreset";
const FILE_JSON: &str = "preset.json";
const FILE_PNG: &str = "preview.png";
const FORMAT: &str = "grazysai-preset";
const VERSION: u32 = 1;
/// Размер образца мазка в файле.
pub const PREVIEW: (u32, u32) = (256, 64);

/// Один пресет: свой (файл) или встроенный.
#[derive(Clone)]
pub struct Preset {
    pub id: String,
    /// Имя своего пресета; у встроенного пустое — имя берётся из вида на языке интерфейса.
    pub name: String,
    pub brush: Brush,
    pub builtin: bool,
    /// Файл своего пресета (у встроенного — `None`).
    pub file: Option<PathBuf>,
    /// Группа (имя файла, из которого пришли кисти); пусто — группа по умолчанию.
    pub group: String,
}

/// Имя группы по умолчанию для своих пресетов.
pub fn default_group() -> String {
    crate::i18n::tr("Группа 1").to_string()
}

impl Preset {
    /// Имя для показа: своё или вид инструмента на языке интерфейса.
    pub fn title(&self) -> String {
        if self.builtin {
            crate::i18n::tr(self.brush.kind.label()).to_string()
        } else {
            self.name.clone()
        }
    }

    /// Группа для показа: пустая — группа по умолчанию.
    pub fn group_title(&self) -> String {
        if self.group.trim().is_empty() {
            default_group()
        } else {
            self.group.clone()
        }
    }
}

/// Папка своих пресетов.
pub fn dir() -> PathBuf {
    // Windows и переносной пакет: папка `presets` рядом с программой
    if cfg!(windows) {
        if let Some(base) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
            let d = base.join("presets");
            if std::fs::create_dir_all(&d).is_ok() {
                return d;
            }
        }
    }
    // macOS и Linux: своя папка данных программы
    let base = crate::settings::dir().unwrap_or_else(|| std::env::temp_dir().join("GrazySAI"));
    let d = base.join("presets");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Свои пресеты в папке; порядок — по именам файлов (новые в конце).
pub struct Store {
    pub dir: PathBuf,
    pub items: Vec<Preset>,
}

impl Store {
    pub fn open() -> Self {
        Self::at(dir())
    }

    pub fn at(dir: PathBuf) -> Self {
        let mut s = Self { dir, items: Vec::new() };
        s.reload();
        s
    }

    /// Прочитать папку заново (после записи, импорта или правки в проводнике).
    pub fn reload(&mut self) {
        self.items.clear();
        let Ok(rd) = std::fs::read_dir(&self.dir) else { return };
        let mut files: Vec<PathBuf> = rd
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|e| e.eq_ignore_ascii_case(EXT)))
            .collect();
        files.sort();
        for f in files {
            let Some(id) = f.file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).map(str::to_string) else { continue };
            let Some((name, brush, group)) = read_file_group(&f) else { continue };
            self.items.push(Preset { id, name, brush, builtin: false, file: Some(f), group });
        }
    }

    pub fn get(&self, id: &str) -> Option<&Preset> {
        self.items.iter().find(|p| p.id == id)
    }

    /// Группы своих пресетов в порядке появления; пустой список всё равно содержит
    /// группу по умолчанию, чтобы переключатель групп не был пустым.
    pub fn groups(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for p in &self.items {
            let g = p.group_title();
            if !out.contains(&g) {
                out.push(g);
            }
        }
        if out.is_empty() {
            out.push(default_group());
        }
        out
    }

    fn fresh_id(&self) -> String {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_micros());
        let mut n = 0u32;
        loop {
            let id = format!("p{t:x}{n}");
            if !self.items.iter().any(|p| p.id == id) && !self.dir.join(format!("{id}.{EXT}")).exists() {
                return id;
            }
            n += 1;
        }
    }

    /// Новый пресет из настроек кисти; возвращает его id.
    pub fn create(&mut self, name: &str, b: &Brush) -> Result<String, String> {
        self.save_new(name, b)
    }

    /// Новый пресет в заданной группе (файл кисти, из которого он импортирован).
    /// `save_new_in` already appends to `items`, so no full disk reload per brush here —
    /// reloading every existing preset for each imported brush made large imports quadratic.
    pub fn create_in_group(&mut self, name: &str, b: &Brush, group: &str) -> Result<String, String> {
        self.save_new_in(name, b, group)
    }

    /// Записать новый файл без перечитывания папки (для пакетного импорта архива).
    fn save_new(&mut self, name: &str, b: &Brush) -> Result<String, String> {
        self.save_new_in(name, b, "")
    }

    fn save_new_in(&mut self, name: &str, b: &Brush, group: &str) -> Result<String, String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let id = self.fresh_id();
        let path = self.dir.join(format!("{id}.{EXT}"));
        let mut brush = b.clone();
        brush.custom = Some(name.to_string());
        let group = group.trim().to_string();
        save_at_group(&path, name, &brush, &group)?;
        self.items.push(Preset { id: id.clone(), name: name.to_string(), brush, builtin: false, file: Some(path), group });
        Ok(id)
    }

    /// Записать текущие настройки в свой пресет (имя и файл — прежние).
    pub fn update(&mut self, id: &str, b: &Brush) -> Result<String, String> {
        let p = self.get(id).cloned().ok_or("no preset")?;
        let path = p.file.clone().ok_or("builtin preset")?;
        let mut brush = b.clone();
        brush.custom = Some(p.name.clone());
        save_at_group(&path, &p.name, &brush, &p.group)?;
        self.reload();
        Ok(p.name)
    }

    /// Переименовать свой пресет (файл остаётся на месте).
    pub fn rename(&mut self, id: &str, name: &str) -> Result<(), String> {
        let p = self.get(id).cloned().ok_or("no preset")?;
        let path = p.file.clone().ok_or("builtin preset")?;
        let mut files = paint_formats::pack::read(&path).map_err(|e| e.to_string())?;
        let at = files.iter().position(|(n, _)| n.eq_ignore_ascii_case(FILE_JSON)).ok_or("no json")?;
        let mut v: serde_json::Value = serde_json::from_slice(&files[at].1).map_err(|e| e.to_string())?;
        v["name"] = serde_json::Value::String(name.to_string());
        files[at].1 = serde_json::to_vec_pretty(&v).map_err(|e| e.to_string())?;
        paint_formats::pack::write(&path, &files).map_err(|e| e.to_string())?;
        self.reload();
        Ok(())
    }

    /// Правка карточки пресета из окна двойного щелчка: новое имя и (необязательно)
    /// форма отпечатка. `tip`: `None` — не трогать, `Some(None)` — круг, `Some(Some(имя))` —
    /// картинка из `tip_shapes`/`tips`. Превью мазка пересобирается вместе с файлом.
    pub fn edit_meta(&mut self, id: &str, name: &str, tip: Option<Option<&str>>) -> Result<(), String> {
        let p = self.get(id).cloned().ok_or("no preset")?;
        let path = p.file.clone().ok_or("builtin preset")?;
        let (_, mut b, group) = read_file_group(&path).ok_or("bad preset")?;
        if let Some(t) = tip {
            b.grain.tip = t.map(str::to_string);
        }
        b.custom = Some(name.to_string());
        save_at_group(&path, name, &b, &group)?;
        self.reload();
        Ok(())
    }

    /// Переименовать группу: обновляет поле `group` в файлах всех её пресетов,
    /// не перекодируя `preview.png`. Возвращает число затронутых пресетов.
    pub fn rename_group(&mut self, old: &str, new: &str) -> Result<usize, String> {
        let new: String = new.trim().chars().take(64).collect();
        if new.is_empty() {
            return Err("empty group".to_string());
        }
        if old == new {
            return Ok(0);
        }
        let paths: Vec<PathBuf> = self
            .items
            .iter()
            .filter(|p| p.group_title() == old)
            .filter_map(|p| p.file.clone())
            .collect();
        for path in &paths {
            let mut files = paint_formats::pack::read(path).map_err(|e| e.to_string())?;
            let at = files.iter().position(|(n, _)| n.eq_ignore_ascii_case(FILE_JSON)).ok_or("no json")?;
            let mut v: serde_json::Value = serde_json::from_slice(&files[at].1).map_err(|e| e.to_string())?;
            v["group"] = serde_json::Value::String(new.clone());
            files[at].1 = serde_json::to_vec_pretty(&v).map_err(|e| e.to_string())?;
            paint_formats::pack::write_fast(path, &files).map_err(|e| e.to_string())?;
        }
        self.reload();
        Ok(paths.len())
    }

    /// Удалить всю группу: удаляет файлы всех её пресетов с диска.
    pub fn delete_group(&mut self, group: &str) -> Result<usize, String> {
        let paths: Vec<PathBuf> = self
            .items
            .iter()
            .filter(|p| p.group_title() == group)
            .filter_map(|p| p.file.clone())
            .collect();
        let mut removed = 0usize;
        for path in &paths {
            match std::fs::remove_file(path) {
                Ok(()) => removed += 1,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        self.reload();
        Ok(removed)
    }

    /// Добавить чужой файл пресета к себе (копией); возвращает id нового пресета.
    pub fn import(&mut self, path: &Path) -> Result<String, String> {
        read_file_group(path).ok_or("bad preset")?;
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let id = self.fresh_id();
        let dest = self.dir.join(format!("{id}.{EXT}"));
        std::fs::copy(path, &dest).map_err(|e| e.to_string())?;
        self.reload();
        Ok(id)
    }

    /// Импорт одного пресета или ZIP-архива, собранного `export_all`.
    /// Возвращает id добавленных пресетов (у одиночного файла — один).
    pub fn import_any(&mut self, path: &Path) -> Result<Vec<String>, String> {
        if let Ok(files) = paint_formats::pack::read(path) {
            // Образцы отпечатков из архива: `tips/<имя>.png` (+ кадры `<имя>.<N>.png`).
            // Файлы уже дедуплицированы при импорте кисти, здесь восстанавливаем их без
            // перекодирования (качество не меняется).
            if let Some(dir) = paint_core::paper::user_dir("tips") {
                let mut restored = false;
                for (n, raw) in &files {
                    let Some(rel) = n.strip_prefix("tips/") else { continue };
                    if rel.is_empty() || rel.contains(['/', '\\', ':']) || rel.starts_with('.') || !rel.to_ascii_lowercase().ends_with(".png") {
                        continue;
                    }
                    let target = dir.join(rel);
                    if target.exists() {
                        continue;
                    }
                    if std::fs::create_dir_all(&dir).is_ok() && std::fs::write(&target, raw).is_ok() {
                        restored = true;
                        // Одиночный кадр сразу кладём в индекс дедупликации, чтобы повторный
                        // импорт того же образца под другим именем не писал дубль.
                        if !rel.contains('/') {
                            let stem = rel.trim_end_matches(".png");
                            let is_frame = stem.rsplit_once('.').is_some_and(|(_, k)| !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()));
                            if !is_frame {
                                if let Ok((w, h, px)) = paint_core::io::decode_png(raw) {
                                    paint_core::paper::register_tip_rgba(stem, w as usize, h as usize, &px);
                                }
                            }
                        }
                    }
                }
                if restored {
                    paint_core::paper::forget_tips();
                }
            }
            // Общий список архива: `presets.json` (массив всех настроек).
            let all = files.iter().find(|(n, _)| n.eq_ignore_ascii_case("presets.json")).map(|(_, raw)| raw.clone());
            if let Some(raw) = all {
                let v: serde_json::Value = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
                let list = v.as_array().ok_or("bad preset")?;
                let mut ids = Vec::new();
                for item in list {
                    if let Some((name, brush, group)) = from_json_group(item) {
                        ids.push(self.save_new_in(&name, &brush, &group)?);
                    }
                }
                if ids.is_empty() {
                    return Err("bad preset".to_string());
                }
                self.reload();
                return Ok(ids);
            }
            // Архив без общего списка: берём отдельные `<NN>.json` рядом с картинками.
            let mut ids = Vec::new();
            for (n, raw) in &files {
                let lower = n.to_ascii_lowercase();
                if !lower.ends_with(".json") || lower == FILE_JSON || lower == "presets.json" {
                    continue;
                }
                if let Ok(v) = serde_json::from_slice::<serde_json::Value>(raw) {
                    if let Some((name, brush, group)) = from_json_group(&v) {
                        ids.push(self.save_new_in(&name, &brush, &group)?);
                    }
                }
            }
            if !ids.is_empty() {
                self.reload();
                return Ok(ids);
            }
        }
        // Обычный одиночный `.gspreset` — копией файла.
        let id = self.import(path)?;
        Ok(vec![id])
    }

    /// Это ZIP-архив всех пресетов (для перетаскивания в окно)?
    pub fn is_preset_archive(path: &Path) -> bool {
        if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) {
            return false;
        }
        paint_formats::pack::read(path)
            .ok()
            .is_some_and(|f| f.iter().any(|(n, _)| n.eq_ignore_ascii_case("presets.json")))
    }

    /// Сохранить пресет отдельным файлом для пересылки (встроенный тоже можно).
    pub fn export(&self, p: &Preset, dest: &Path) -> Result<(), String> {
        if let Some(f) = &p.file {
            if let Some(d) = dest.parent() {
                std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
            }
            std::fs::copy(f, dest).map_err(|e| e.to_string())?;
            Ok(())
        } else {
            save_at(dest, &p.title(), &p.brush)
        }
    }

    /// Выгрузить все свои пресеты одним архивом: общий `presets.json` со всеми настройками
    /// текстом, рядом — `<NN>-<имя>.json` и образец `<NN>-<имя>.png` на каждый пресет.
    pub fn export_all(&self, dest: &Path) -> Result<usize, String> {
        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        let mut all = Vec::new();
        let mut tip_names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        let mut gather = |b: &paint_brush::Brush, set: &mut std::collections::BTreeSet<String>| {
            if let Some(t) = b.grain.tip.as_ref() {
                set.insert(t.clone());
            }
            if let Some(sec) = b.dual.secondary.as_deref() {
                if let Some(t) = sec.grain.tip.as_ref() {
                    set.insert(t.clone());
                }
            }
        };
        for (n, p) in self.items.iter().enumerate() {
            let json = to_json(&p.name, &p.brush, &p.group);
            let stem = format!("{:02}-{}", n + 1, crate::safe_file_stem(&p.title()));
            files.push((format!("{stem}.json"), serde_json::to_vec_pretty(&json).map_err(|e| e.to_string())?));
            let (w, h) = PREVIEW;
            if let Ok(png) = paint_core::io::encode_png(w, h, &p.brush.preview_layer_rgba(w, h)) {
                files.push((format!("{stem}.png"), png));
            }
            gather(&p.brush, &mut tip_names);
            all.push(json);
        }
        // Вкладываем уникальные отпечатки из папки tips; одинаковые имена (общий файл для
        // дубликатов) попадают в архив один раз.
        if let Some(tdir) = paint_core::paper::user_dir("tips") {
            let entries: Vec<String> = std::fs::read_dir(&tdir)
                .map(|rd| rd.filter_map(|e| e.ok().map(|e| e.file_name().to_string_lossy().into_owned())).collect())
                .unwrap_or_default();
            for name in &tip_names {
                let base = format!("{name}.png");
                let prefix = format!("{name}.");
                for file in &entries {
                    let is_frame = file.starts_with(&prefix)
                        && file.to_ascii_lowercase().ends_with(".png")
                        && file[prefix.len()..file.len() - 4].chars().all(|c| c.is_ascii_digit());
                    if file == &base || is_frame {
                        if let Ok(bytes) = std::fs::read(tdir.join(file)) {
                            files.push((format!("tips/{file}"), bytes));
                        }
                    }
                }
            }
        }
        let all = serde_json::Value::Array(all);
        files.push(("presets.json".to_string(), serde_json::to_vec_pretty(&all).map_err(|e| e.to_string())?));
        if let Some(d) = dest.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        paint_formats::pack::write(dest, &files).map_err(|e| e.to_string())?;
        Ok(self.items.len())
    }

    /// Образец мазка для показа: RGBA и размер.
    pub fn preview(&self, p: &Preset) -> Option<(u32, u32, Vec<u8>)> {
        match &p.file {
            Some(f) => {
                let files = paint_formats::pack::read(f).ok()?;
                let (_, png) = files.iter().find(|(n, _)| n.eq_ignore_ascii_case(FILE_PNG))?;
                paint_core::io::decode_png(png).ok()
            }
            None => Some((PREVIEW.0, PREVIEW.1, p.brush.preview_layer_rgba(PREVIEW.0, PREVIEW.1))),
        }
    }
}

/// Встроенные пресеты — инструменты по умолчанию (как первый ряд сетки SAI).
pub fn builtin() -> Vec<Preset> {
    use ToolKind::*;
    // «Основные» и «Двоичные» — обе вкладки пресетов должны быть с готовыми образцами
    [Pencil, AirBrush, Brush, Water, Marker, Eraser, SelPen, SelErs, Gradient, Liquify, Willow, Binary, PixelPen, BinEraser, BinSelPen, BinSelErs]
        .into_iter()
        .map(|k| Preset { id: format!("b:{}", k.key()), name: String::new(), brush: k.new_brush(), builtin: true, file: None, group: String::new() })
        .collect()
}

/// Настройки кисти — в JSON: `params` — те же ключи, что у файла кисти, числа числами.
fn to_json(name: &str, b: &Brush, group: &str) -> serde_json::Value {
    let mut kv = Kv::default();
    paint_brush::write(b, &mut kv, "");
    let mut params = serde_json::Map::new();
    for line in kv.to_text().lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        let v = v.trim();
        let value = match v.parse::<f64>() {
            Ok(n) if n.is_finite() => serde_json::Number::from_f64(n).map_or_else(|| serde_json::Value::String(v.to_string()), serde_json::Value::Number),
            _ => serde_json::Value::String(v.to_string()),
        };
        params.insert(k.trim().to_string(), value);
    }
    serde_json::json!({ "format": FORMAT, "version": VERSION, "name": name, "group": group, "tool": b.kind.key(), "params": params })
}

fn from_json_group(v: &serde_json::Value) -> Option<(String, Brush, String)> {
    let kind = v.get("tool").and_then(|t| t.as_str()).and_then(ToolKind::from_key).unwrap_or(ToolKind::Pencil);
    let mut b = kind.new_brush();
    let mut kv = Kv::default();
    if let Some(map) = v.get("params").and_then(|p| p.as_object()) {
        for (k, val) in map {
            let text = match val {
                serde_json::Value::String(s) => {
                    // «NaN» и «inf» из чужого файла не должны попасть в настройки кисти
                    if s.parse::<f64>().is_ok_and(|n| !n.is_finite()) {
                        continue;
                    }
                    s.clone()
                }
                serde_json::Value::Number(n) => n.to_string(),
                serde_json::Value::Bool(on) => if *on { "1".to_string() } else { "0".to_string() },
                _ => continue,
            };
            kv.set(k, text);
        }
    }
    // `read` заполняет разделы `mix`/`scatter`/`effect` только у уже существующих разделов,
    // а у новой кисти их может не быть — тогда сохранённые «Смешивание», «Россыпь» и режим
    // «Эффекта» терялись. Состав разделов задаёт сам файл: есть ключи — включаем, нет — гасим.
    let has = |key: &str| kv.str(key).is_some();
    if has("blending") || has("dilution") || has("persistence") {
        b.params.mix.get_or_insert_with(|| paint_core::mix::MixParams::new(0.0, 0.0, 0.5));
    } else {
        b.params.mix = None;
    }
    b.params.scatter = (has("sc_count") || has("sc_on")).then(paint_core::scatter::ScatterParams::default);
    b.params.effect = has("effect").then_some(paint_core::blend::BlendMode::Normal);
    paint_brush::read(&mut b, &kv, "");
    let name: String = v.get("name").and_then(|n| n.as_str()).unwrap_or("").trim().chars().take(64).collect();
    let name = if name.is_empty() { b.kind.label().to_string() } else { name };
    b.custom = Some(name.clone());
    let group: String = v.get("group").and_then(|g| g.as_str()).unwrap_or("").trim().chars().take(64).collect();
    Some((name, b, group))
}

fn from_json(v: &serde_json::Value) -> Option<(String, Brush)> {
    from_json_group(v).map(|(name, brush, _)| (name, brush))
}

fn read_file(path: &Path) -> Option<(String, Brush)> {
    read_file_group(path).map(|(name, brush, _)| (name, brush))
}

fn read_file_group(path: &Path) -> Option<(String, Brush, String)> {
    let files = paint_formats::pack::read(path).ok()?;
    let (_, json) = files.iter().find(|(n, _)| n.eq_ignore_ascii_case(FILE_JSON))?;
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    from_json_group(&v)
}

/// Записать пресет: `preset.json` чистым текстом и `preview.png` отдельным файлом.
pub fn save_at(path: &Path, name: &str, b: &Brush) -> Result<(), String> {
    save_at_group(path, name, b, "")
}

/// Собрать файл пресета в память (JSON + PNG): тяжёлая генерация превью может идти
/// параллельно в нескольких потоках, запись на диск — потом.
pub fn file_bytes(name: &str, b: &Brush, group: &str) -> Result<Vec<u8>, String> {
    let mut brush = b.clone();
    brush.custom = Some(name.to_string());
    let json = serde_json::to_vec_pretty(&to_json(name, &brush, group)).map_err(|e| e.to_string())?;
    let (w, h) = PREVIEW;
    let png = paint_core::io::encode_png(w, h, &brush.preview_layer_rgba(w, h)).map_err(|e| e.to_string())?;
    Ok(paint_formats::pack::bytes(&[(FILE_JSON.to_string(), json), (FILE_PNG.to_string(), png)]))
}

impl Store {
    /// Запас свободных id для параллельной подготовки пачки пресетов.
    pub fn reserve_ids(&self, n: usize) -> Vec<String> {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_micros());
        let mut out = Vec::with_capacity(n);
        let mut i = 0usize;
        while out.len() < n {
            let id = format!("p{t:x}{i}");
            i += 1;
            if self.items.iter().any(|p| p.id == id) || self.dir.join(format!("{id}.{EXT}")).exists() || out.contains(&id) {
                continue;
            }
            out.push(id);
        }
        out
    }

    /// Записать уже подготовленные в памяти файлы пресетов в группу (порядок сохраняется).
    pub fn create_prepared_in_group(&mut self, prepared: Vec<(String, String, Brush, Vec<u8>)>, group: &str) -> Result<Vec<String>, String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let group = group.trim().to_string();
        let mut ids = Vec::with_capacity(prepared.len());
        for (id, name, b, bytes) in prepared {
            let path = self.dir.join(format!("{id}.{EXT}"));
            std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
            let mut brush = b;
            brush.custom = Some(name.clone());
            self.items.push(Preset { id: id.clone(), name, brush, builtin: false, file: Some(path), group: group.clone() });
            ids.push(id);
        }
        Ok(ids)
    }
}

/// Переименовать ссылки на отпечатки в кисти (основной и второй).
pub fn remap_brush_tips(b: &mut Brush, map: &std::collections::HashMap<String, String>) -> bool {
    let mut changed = false;
    let mut fix = |t: &mut Option<String>| {
        if let Some(old) = t.as_ref() {
            if let Some(new) = map.get(old) {
                if new != old {
                    *t = Some(new.clone());
                    changed = true;
                }
            }
        }
    };
    fix(&mut b.grain.tip);
    if let Some(sec) = b.dual.secondary.as_deref_mut() {
        fix(&mut sec.grain.tip);
    }
    changed
}

/// Быстро переписать ссылки `tip` / `dual.b.tip` в JSON пресета, не пересоздавая превью.
fn rewrite_preset_tips(path: &Path, map: &std::collections::HashMap<String, String>) -> Result<(), String> {
    let files = paint_formats::pack::read(path).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(files.len());
    let mut changed = false;
    for (name, data) in files {
        if name.eq_ignore_ascii_case(FILE_JSON) {
            let mut v: serde_json::Value = serde_json::from_slice(&data).map_err(|e| e.to_string())?;
            if let Some(params) = v.get_mut("params").and_then(|p| p.as_object_mut()) {
                for key in ["tip", "dual.b.tip"] {
                    if let Some(val) = params.get_mut(key).and_then(|x| x.as_str()) {
                        if let Some(new) = map.get(val) {
                            if new != val {
                                *params.get_mut(key).unwrap() = serde_json::Value::String(new.clone());
                                changed = true;
                            }
                        }
                    }
                }
            }
            let json = serde_json::to_vec_pretty(&v).map_err(|e| e.to_string())?;
            out.push((name, json));
        } else {
            out.push((name, data));
        }
    }
    if changed {
        paint_formats::pack::write_fast(path, &out).map_err(|e| e.to_string())?;
    }
    Ok(())
}

impl Store {
    /// Заменить в своих пресетах ссылки на удалённые дубликаты отпечатков.
    pub fn remap_tips(&mut self, map: &std::collections::HashMap<String, String>) -> usize {
        if map.is_empty() {
            return 0;
        }
        let mut n = 0usize;
        for p in &mut self.items {
            let changed = remap_brush_tips(&mut p.brush, map);
            if changed {
                if let Some(f) = &p.file {
                    if rewrite_preset_tips(f, map).is_ok() {
                        n += 1;
                    }
                }
            }
        }
        n
    }
}

pub fn save_at_group(path: &Path, name: &str, b: &Brush, group: &str) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(&to_json(name, b, group)).map_err(|e| e.to_string())?;
    let (w, h) = PREVIEW;
    let png = paint_core::io::encode_png(w, h, &b.preview_layer_rgba(w, h)).map_err(|e| e.to_string())?;
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    paint_formats::pack::write_fast(path, &[(FILE_JSON.to_string(), json), (FILE_PNG.to_string(), png)]).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gs-presets-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn export_all_writes_every_preset_with_image() {
        let dir = temp("allzip");
        let mut store = Store::at(dir.clone());
        let mut b = ToolKind::Brush.new_brush();
        b.params.size = 21.0;
        store.create("Первый", &b).unwrap();
        b.params.size = 64.0;
        store.create("Второй", &b).unwrap();
        let zip = dir.join("all.zip");
        assert_eq!(store.export_all(&zip).unwrap(), 2);
        let files = paint_formats::pack::read(&zip).unwrap();
        let names: Vec<String> = files.iter().map(|(n, _)| n.to_lowercase()).collect();
        assert!(names.iter().any(|n| n == "presets.json"), "{names:?}");
        assert_eq!(names.iter().filter(|n| n.ends_with(".json")).count(), 3, "{names:?}");
        assert_eq!(names.iter().filter(|n| n.ends_with(".png")).count(), 2, "{names:?}");
        let all: serde_json::Value = serde_json::from_slice(&files.iter().find(|(n, _)| n == "presets.json").unwrap().1).unwrap();
        assert_eq!(all.as_array().unwrap().len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Параметры «Текстура» и «Зерно» читаются/пишутся в файл пресета (JSON внутри zip).
    #[test]
    fn texture_and_grain_survive_preset_file() {
        use paint_core::grain::{GrainControl, ProcGrain};
        use paint_brush::TexChoice;
        let dir = temp("texgrain");
        let mut store = Store::at(dir.clone());
        let mut b = ToolKind::Brush.new_brush();
        b.grain.tex = TexChoice::File("图画纸".into());
        b.grain.tex_strength = 0.42;
        b.grain.tex_quality = 0.77;
        b.grain.tex_flip_density = true;
        b.grain.tex_flip_alpha = false;
        b.grain.tex_scale = 220;
        b.grain.tex_rotate = 31.5;
        b.grain.by_min_density = false;
        b.grain.blot = Some("Мой узор".into());
        b.grain.blot_strength = 0.65;
        b.grain.blot_scale = 180;
        b.grain.form_flip_density = true;
        b.grain.form_sharpen = true;
        b.grain.proc = Some(ProcGrain {
            on: true,
            density: 64.0,
            size: 95.0,
            size_jitter: 20.0,
            density_jitter: 30.0,
            brightness_jitter: 40.0,
            flow_jitter: 50.0,
            control: GrainControl::Tilt,
            brightness_control: GrainControl::Rotation,
            flow_control: GrainControl::Pressure,
        });
        let id = store.create("Текстура и зерно", &b).unwrap();
        assert!(dir.join(format!("{id}.{EXT}")).exists());
        let back = Store::at(dir.clone());
        let g = &back.items[0].brush.grain;
        assert!(g.tex == TexChoice::File("图画纸".into()), "файл текстуры потерян");
        assert_eq!(
            (g.tex_strength, g.tex_quality, g.tex_flip_density, g.tex_flip_alpha, g.tex_scale, g.tex_rotate, g.by_min_density),
            (0.42, 0.77, true, false, 220, 31.5, false),
            "параметры текстуры потеряны"
        );
        assert_eq!(g.proc.as_ref(), b.grain.proc.as_ref(), "параметры зерна потеряны");
        assert_eq!((g.blot.as_deref(), g.blot_strength, g.blot_scale), (Some("Мой узор"), 0.65, 180), "узор «渗化» потерян");
        assert!(g.form_flip_density && g.form_sharpen);
        // правка пресета и выгрузка всех тоже сохраняют разделы
        let mut b2 = b.clone();
        b2.grain.tex = TexChoice::Canvas;
        b2.grain.tex_rotate = 90.0;
        b2.grain.proc.as_mut().unwrap().density = 33.0;
        store.update(&id, &b2).unwrap();
        let zip = dir.join("all.zip");
        store.export_all(&zip).unwrap();
        let files = paint_formats::pack::read(&zip).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&files.iter().find(|(n, _)| n == "presets.json").unwrap().1).unwrap();
        let (_, re) = from_json(&json[0]).unwrap();
        let g = &re.grain;
        assert!(g.tex == TexChoice::Canvas);
        assert_eq!(g.tex_rotate, 90.0);
        assert_eq!(g.proc.as_ref().unwrap().density, 33.0);
        assert_eq!((g.blot.as_deref(), g.blot_strength, g.blot_scale), (Some("Мой узор"), 0.65, 180), "узор «渗化» потерян в архиве");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn create_reload_rename_update_export_import() {
        let dir = temp("round");
        let mut store = Store::at(dir.clone());
        let mut b = ToolKind::Brush.new_brush();
        b.params.size = 37.5;
        b.grain.tip_angle = 12.0;
        b.grain.tip_angle_jitter = 45.0;
        let id = store.create("Проба", &b).unwrap();
        assert!(dir.join(format!("{id}.{EXT}")).exists());

        let back = Store::at(dir.clone());
        assert_eq!(back.items.len(), 1);
        assert_eq!(back.items[0].name, "Проба");
        assert_eq!(back.items[0].brush.params.size, 37.5);
        assert_eq!(back.items[0].brush.grain.tip_angle, 12.0);
        assert_eq!(back.items[0].brush.grain.tip_angle_jitter, 45.0);
        assert_eq!(back.items[0].brush.custom.as_deref(), Some("Проба"));

        let mut again = Store::at(dir.clone());
        again.rename(&id, "Новое имя").unwrap();
        assert_eq!(Store::at(dir.clone()).items[0].name, "Новое имя");

        let mut b2 = b.clone();
        b2.params.size = 88.0;
        again.update(&id, &b2).unwrap();
        assert_eq!(Store::at(dir.clone()).items[0].brush.params.size, 88.0);

        let out = temp("export").join("share.gspreset");
        again.export(&again.items[0].clone(), &out).unwrap();
        assert!(out.exists());

        let mut other = Store::at(temp("import"));
        let new_id = other.import(&out).unwrap();
        assert_eq!(other.items.len(), 1);
        assert_eq!(other.get(&new_id).unwrap().name, "Новое имя");
        std::fs::remove_dir_all(dir).ok();
        std::fs::remove_dir_all(other.dir).ok();
        std::fs::remove_dir_all(out.parent().unwrap()).ok();
    }

    /// В архиве ровно две части, JSON — текст без картинки.
    #[test]
    fn file_is_json_and_png_only() {
        let dir = temp("files");
        let mut store = Store::at(dir.clone());
        let mut b = ToolKind::Water.new_brush();
        b.params.size = 50.0;
        let id = store.create("Проверка", &b).unwrap();
        let files = paint_formats::pack::read(&dir.join(format!("{id}.{EXT}"))).unwrap();
        let names: Vec<&str> = files.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, vec![FILE_JSON, FILE_PNG]);
        let json = String::from_utf8(files[0].1.clone()).unwrap();
        assert!(json.contains("\"format\": \"grazysai-preset\""));
        assert!(json.contains("\"tool\": \"water\""));
        assert!(!json.contains("base64") && !json.contains("data:image"));
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["params"]["size"], serde_json::json!(50.0));
        assert_eq!(files[1].1[..8], [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        std::fs::remove_dir_all(dir).ok();
    }

    /// Параметры-разделы (смешивание, россыпь, эффект, влажный край) и флаги переживают
    /// сохранение: у новой кисти этих разделов нет, и `read` раньше просто пропускал их ключи.
    #[test]
    fn sections_and_flags_survive_round_trip() {
        let dir = temp("sections");
        let mut store = Store::at(dir.clone());
        let mut b = ToolKind::Brush.new_brush();
        b.params.mix = Some(paint_core::mix::MixParams::new(0.42, 0.17, 0.33));
        let mut sc = paint_core::scatter::ScatterParams::default();
        sc.count = 7;
        sc.scattering = 0.25;
        b.params.scatter = Some(sc);
        b.params.effect = Some(paint_core::blend::BlendMode::Multiply);
        b.params.wet = Some(paint_core::wetedge::WetEdge { width: 2.5, strength: 1.25, ..Default::default() });
        b.anti_hook = 12.0;
        b.argb_pick = true;
        b.line_tool = 2;
        // логические ключи раньше превращались в «1.0» и читались как ложь
        b.params.size_by_pressure = false;
        b.params.density_by_pressure = true;
        b.params.ver1_density = true;
        b.params.flat_ripple = false;
        b.params.density_fix_off = true;
        b.grain.tip_follow = true;
        b.grain.tip_random = true;
        b.grain.tex_flip_density = true;
        b.grain.by_min_density = true;
        let id = store.create("Разделы", &b).unwrap();

        let back = Store::at(dir.clone());
        let r = &back.get(&id).unwrap().brush;
        let m = r.params.mix.expect("смешивание потерялось");
        assert!((m.blending - 0.42).abs() < 1e-6 && (m.dilution - 0.17).abs() < 1e-6 && (m.persistence - 0.33).abs() < 1e-6);
        let sc = r.params.scatter.expect("россыпь потерялась");
        assert_eq!(sc.count, 7);
        assert!((sc.scattering - 0.25).abs() < 1e-6);
        assert_eq!(r.params.effect, Some(paint_core::blend::BlendMode::Multiply));
        let w = r.params.wet.expect("влажный край потерялся");
        assert!((w.width - 2.5).abs() < 1e-6 && (w.strength - 1.25).abs() < 1e-6);
        assert!((r.anti_hook - 12.0).abs() < 1e-6);
        assert!(r.argb_pick);
        assert_eq!(r.line_tool, 2);
        assert!(!r.params.size_by_pressure && r.params.density_by_pressure && r.params.ver1_density);
        assert!(!r.params.flat_ripple && r.params.density_fix_off);
        assert!(r.grain.tip_follow && r.grain.tip_random && r.grain.tex_flip_density && r.grain.by_min_density);

        // кисть сохранили с выключенным смешиванием — после загрузки оно не должно вернуться
        let mut plain = ToolKind::Brush.new_brush();
        plain.params.mix = None;
        let id2 = store.create("Без смешивания", &plain).unwrap();
        let back = Store::at(dir.clone());
        assert!(back.get(&id2).unwrap().brush.params.mix.is_none());
        std::fs::remove_dir_all(dir).ok();
    }

    /// Выключенные переключатели разделов (россыпь, цвет, зерно, текстура, влажный край,
    /// смешивание) сохраняются в пресете вместе со значениями и не попадают в штрих.
    #[test]
    fn switched_off_sections_keep_values_in_preset() {
        use paint_brush::TexChoice;
        use paint_core::grain::ProcGrain;
        use paint_core::scatter::ScatterParams;
        use paint_core::wetedge::WetEdge;
        let dir = temp("switches");
        let mut store = Store::at(dir.clone());
        let mut b = ToolKind::Brush.new_brush();
        b.params.scatter = Some(ScatterParams { on: false, color_on: false, scattering: 0.6, count: 4, hue_jitter: 0.5, ..Default::default() });
        b.params.wet = Some(WetEdge { on: false, width: 3.0, strength: 0.8, ..Default::default() });
        b.params.mix.as_mut().unwrap().on = false;
        b.params.mix.as_mut().unwrap().blending = 0.55;
        b.grain.proc = Some(ProcGrain { on: false, density: 40.0, ..Default::default() });
        b.grain.tex = TexChoice::Paper;
        b.grain.tex_on = false;
        let id = store.create("Выключено", &b).unwrap();
        let back = Store::at(dir.clone());
        let r = &back.get(&id).unwrap().brush;
        let sc = r.params.scatter.as_ref().expect("россыпь потерялась");
        assert!(!sc.on && !sc.color_on);
        assert_eq!((sc.count, sc.scattering, sc.hue_jitter), (4, 0.6, 0.5));
        let w = r.params.wet.as_ref().expect("влажный край потерялся");
        assert!(!w.on);
        assert_eq!((w.width, w.strength), (3.0, 0.8));
        let m = r.params.mix.as_ref().expect("смешивание потерялось");
        assert!(!m.on);
        assert!((m.blending - 0.55).abs() < 1e-6);
        let pg = r.grain.proc.as_ref().expect("зерно потерялось");
        assert!(!pg.on && pg.density == 40.0);
        assert!(r.grain.tex == TexChoice::Paper);
        assert!(!r.grain.tex_on);
        // выключенные разделы не попадают в штрих
        let paper = std::sync::Arc::new(paint_core::paper::PaperTexture { width: 2, height: 2, gray: vec![128, 128, 128, 128], rgb: None });
        let paper_of = || Some((paper.clone(), 100u16, 0.0f32));
        let st = r.stroke(None);
        assert!(st.params.scatter.is_none() && st.params.wet.is_none() && st.params.mix.is_none());
        let g = r.stroke_grain(paper_of());
        assert!(g.as_ref().is_none_or(|g| g.texture.is_none() && g.proc.is_none()));
        // включённые — попадают
        let mut on = r.clone();
        on.params.scatter.as_mut().unwrap().on = true;
        on.grain.tex_on = true;
        let g = on.stroke_grain(paper_of()).expect("текстура не вернулась");
        assert!(g.texture.is_some());
        let st = on.stroke(None);
        assert!(st.params.scatter.is_some());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn import_export_archive_round_trip() {
        let dir = temp("zip-round");
        let mut store = Store::at(dir.clone());
        let mut b = ToolKind::Brush.new_brush();
        b.params.size = 21.0;
        store.create("Первый", &b).unwrap();
        b.params.size = 64.0;
        store.create("Второй", &b).unwrap();
        let zip = dir.join("all.zip");
        store.export_all(&zip).unwrap();
        assert!(Store::is_preset_archive(&zip));

        let mut other = Store::at(temp("zip-import"));
        let ids = other.import_any(&zip).unwrap();
        assert_eq!(ids.len(), 2);
        assert_eq!(other.items.len(), 2);
        let mut sizes: Vec<f32> = other.items.iter().map(|p| p.brush.params.size).collect();
        sizes.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(sizes, vec![21.0, 64.0]);
        let names: Vec<&str> = other.items.iter().map(|p| p.name.as_str()).collect();
        assert!(names.contains(&"Первый") && names.contains(&"Второй"));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&other.dir);
    }

    #[test]
    fn builtin_list_is_distinct() {
        let all = builtin();
        assert_eq!(all.len(), 16);
        assert_eq!(all.iter().filter(|p| p.brush.params.binary).count(), 5);
        let mut ids: Vec<&str> = all.iter().map(|p| p.id.as_str()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), all.len());
        assert!(all.iter().all(|p| p.builtin && p.file.is_none()));
    }

    #[test]
    fn edit_meta_roundtrip_writes_name_and_tip() {
        let dir = temp("editmeta");
        let mut store = Store::at(dir.clone());
        let b = ToolKind::Brush.new_brush();
        let id = store.create("旧名", &b).unwrap();
        store.edit_meta(&id, "新名", Some(Some("圆点"))).unwrap();
        // читаем с диска заново: имя и форма отпечатка сохранились
        let mut back = Store::at(dir.clone());
        assert_eq!(back.items.len(), 1);
        assert_eq!(back.items[0].name, "新名");
        assert_eq!(back.items[0].brush.grain.tip.as_deref(), Some("圆点"));
        assert!(back.get(&id).and_then(|p| back.preview(p)).is_some());
        // без выбора формы tip не трогаем
        back.edit_meta(&id, "新名2", None).unwrap();
        assert_eq!(back.items[0].name, "新名2");
        assert_eq!(back.items[0].brush.grain.tip.as_deref(), Some("圆点"));
        // сброс на обычный круг
        back.edit_meta(&id, "新名2", Some(None)).unwrap();
        assert!(back.items[0].brush.grain.tip.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
