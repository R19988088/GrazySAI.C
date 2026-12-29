//! Пресеты окна «Настройки холста»: имя и все параметры бумаги/текстуры («小p»), а также
//! сама картинка текстуры (если она была доступна) — одним архивом `.gscanvas`.
//!
//! Свои пресеты лежат в подпапке `presets/canvas` (рядом с пресетами инструментов, в
//! переносном пакете Windows — рядом с exe). Файл — обычный zip из двух частей:
//! `preset.json` (чистый текст: имя, режимы, масштаб, поворот, кривые) и `texture.<ext>`
//! (исходные байты текстуры, без перекодирования полноразмерной картинки). Встроенный
//! пресет «Пустой холст» — не файл: он означает выключенную текстуру холста.

use paint_core::curves::{CurvePoint, Curves};
use paint_core::paper::{self, Paper, PaperColorMode, PaperTexture, TexColorMode};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Расширение файла пресета холста (zip: `preset.json` + `texture.<ext>`).
pub const EXT: &str = "gscanvas";
const FILE_JSON: &str = "preset.json";
const ARCHIVE_LIST: &str = "canvas_presets.json";
const FORMAT: &str = "grazysai-canvas-preset";
const VERSION: u32 = 1;

/// Один свой пресет холста.
#[derive(Clone)]
pub struct CanvasPreset {
    pub id: String,
    pub name: String,
    pub paper: Paper,
    pub file: PathBuf,
}

/// Папка своих пресетов холста.
pub fn dir() -> PathBuf {
    let d = crate::presets::dir().join("canvas");
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Свои пресеты холста в папке; порядок — по именам файлов (новые в конце).
pub struct Store {
    pub dir: PathBuf,
    pub items: Vec<CanvasPreset>,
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
            let Some((name, paper)) = read_file(&f) else { continue };
            self.items.push(CanvasPreset { id, name, paper, file: f });
        }
    }

    pub fn get(&self, id: &str) -> Option<&CanvasPreset> {
        self.items.iter().find(|p| p.id == id)
    }

    fn fresh_id(&self) -> String {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_micros());
        let mut n = 0u32;
        loop {
            let id = format!("c{t:x}{n}");
            if !self.items.iter().any(|p| p.id == id) && !self.dir.join(format!("{id}.{EXT}")).exists() {
                return id;
            }
            n += 1;
        }
    }

    /// Новый пресет из текущих настроек холста; возвращает его id.
    pub fn create(&mut self, name: &str, paper: &Paper) -> Result<String, String> {
        let id = self.save_new(name, paper)?;
        self.reload();
        Ok(id)
    }

    /// Записать новый файл без перечитывания папки (для пакетного импорта архива).
    fn save_new(&mut self, name: &str, paper: &Paper) -> Result<String, String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let id = self.fresh_id();
        let path = self.dir.join(format!("{id}.{EXT}"));
        save_at(&path, name, paper)?;
        Ok(id)
    }

    /// Записать текущие настройки в свой пресет (имя и файл — прежние).
    pub fn update(&mut self, id: &str, paper: &Paper) -> Result<(), String> {
        let p = self.get(id).cloned().ok_or("no preset")?;
        save_at(&p.file, &p.name, paper)?;
        self.reload();
        Ok(())
    }

    /// Переименовать свой пресет (файл остаётся на месте).
    pub fn rename(&mut self, id: &str, name: &str) -> Result<(), String> {
        let p = self.get(id).cloned().ok_or("no preset")?;
        let mut files = paint_formats::pack::read(&p.file).map_err(|e| e.to_string())?;
        let at = files.iter().position(|(n, _)| n.eq_ignore_ascii_case(FILE_JSON)).ok_or("no json")?;
        let mut v: serde_json::Value = serde_json::from_slice(&files[at].1).map_err(|e| e.to_string())?;
        v["name"] = serde_json::Value::String(clean_name(name, &p.paper.name));
        files[at].1 = serde_json::to_vec_pretty(&v).map_err(|e| e.to_string())?;
        paint_formats::pack::write(&p.file, &files).map_err(|e| e.to_string())?;
        self.reload();
        Ok(())
    }

    /// Удалить свой пресет.
    pub fn remove(&mut self, id: &str) -> Result<(), String> {
        let p = self.get(id).cloned().ok_or("no preset")?;
        std::fs::remove_file(&p.file).map_err(|e| e.to_string())?;
        self.reload();
        Ok(())
    }

    /// Импорт одного пресета (`.gscanvas`) или ZIP-архива, собранного `export_all`.
    /// Возвращает id добавленных пресетов.
    pub fn import_any(&mut self, path: &Path) -> Result<Vec<String>, String> {
        let files = paint_formats::pack::read(path).map_err(|_| "bad preset".to_string())?;
        if let Some((_, raw)) = files.iter().find(|(n, _)| n.eq_ignore_ascii_case(ARCHIVE_LIST)) {
            let v: serde_json::Value = serde_json::from_slice(raw).map_err(|e| e.to_string())?;
            let list = v.as_array().ok_or("bad preset")?;
            let mut ids = Vec::new();
            for item in list {
                let tex = item
                    .get("texture_file")
                    .and_then(|x| x.as_str())
                    .and_then(|name| files.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, b)| b.as_slice()));
                if let Some((name, paper)) = parse_paper(item, tex) {
                    ids.push(self.save_new(&name, &paper)?);
                }
            }
            if ids.is_empty() {
                return Err("bad preset".to_string());
            }
            self.reload();
            return Ok(ids);
        }
        if read_entries(&files).is_none() {
            return Err("bad preset".to_string());
        }
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let id = self.fresh_id();
        let dest = self.dir.join(format!("{id}.{EXT}"));
        std::fs::copy(path, &dest).map_err(|e| e.to_string())?;
        self.reload();
        Ok(vec![id])
    }

    /// Это ZIP-архив всех пресетов холста (для перетаскивания в окно)?
    pub fn is_preset_archive(path: &Path) -> bool {
        if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("zip")) {
            return false;
        }
        paint_formats::pack::read(path)
            .ok()
            .is_some_and(|f| f.iter().any(|(n, _)| n.eq_ignore_ascii_case(ARCHIVE_LIST)))
    }

    /// Сохранить пресет отдельным файлом для пересылки.
    pub fn export(&self, p: &CanvasPreset, dest: &Path) -> Result<(), String> {
        if let Some(d) = dest.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        std::fs::copy(&p.file, dest).map_err(|e| e.to_string())?;
        Ok(())
    }

    /// Выгрузить все свои пресеты одним архивом: `canvas_presets.json` со всеми настройками
    /// текстом, рядом — `<NN>-<имя>.json` и исходная картинка текстуры для каждого пресета.
    pub fn export_all(&self, dest: &Path) -> Result<usize, String> {
        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        let mut all = Vec::new();
        for (n, p) in self.items.iter().enumerate() {
            let (mut v, tex) = paper_json(&p.name, &p.paper);
            let stem = format!("{:02}-{}", n + 1, crate::safe_file_stem(&p.name));
            if let Some(bytes) = tex {
                let fname = format!("{stem}.{}", image_ext(&bytes));
                v["texture_file"] = serde_json::Value::String(fname.clone());
                files.push((fname, bytes));
            }
            files.push((format!("{stem}.json"), serde_json::to_vec_pretty(&v).map_err(|e| e.to_string())?));
            all.push(v);
        }
        files.push((ARCHIVE_LIST.to_string(), serde_json::to_vec_pretty(&serde_json::Value::Array(all)).map_err(|e| e.to_string())?));
        if let Some(d) = dest.parent() {
            std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
        }
        paint_formats::pack::write(dest, &files).map_err(|e| e.to_string())?;
        Ok(self.items.len())
    }
}

/// Имя пресета: без крайних пробелов, не длиннее 64 символов; пустое — запасное.
pub fn clean_name(name: &str, fallback: &str) -> String {
    let n: String = name.trim().chars().take(64).collect();
    if !n.is_empty() {
        return n;
    }
    let f: String = fallback.trim().chars().take(64).collect();
    if f.is_empty() { "preset".to_string() } else { f }
}

fn image_ext(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(b"BM") {
        "bmp"
    } else if bytes.starts_with(b"\x89PNG") {
        "png"
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        "jpg"
    } else {
        "bin"
    }
}

fn curve_to_json(c: &Curves) -> serde_json::Value {
    let pts = |v: &[CurvePoint]| -> serde_json::Value {
        serde_json::Value::Array(
            paper::sanitize_curve(v)
                .iter()
                .map(|p| serde_json::json!([p.input, p.output]))
                .collect(),
        )
    };
    serde_json::json!({
        "master": pts(&c.master),
        "r": pts(&c.per_channel[0]),
        "g": pts(&c.per_channel[1]),
        "b": pts(&c.per_channel[2]),
    })
}

fn parse_curve(v: Option<&serde_json::Value>) -> Vec<CurvePoint> {
    let Some(arr) = v.and_then(|x| x.as_array()) else { return paper::default_curve_points() };
    let mut pts = Vec::new();
    for it in arr {
        let (Some(x), Some(y)) = (
            it.get(0).and_then(|x| x.as_f64()),
            it.get(1).and_then(|y| y.as_f64()),
        ) else {
            continue;
        };
        if x.is_finite() && y.is_finite() {
            pts.push(CurvePoint::new(x as f32, y as f32));
        }
    }
    if pts.len() >= 2 { paper::sanitize_curve(&pts) } else { paper::default_curve_points() }
}

fn curves_from_json(v: Option<&serde_json::Value>) -> Curves {
    let Some(obj) = v.and_then(|x| x.as_object()) else { return paper::default_curve() };
    Curves {
        master: parse_curve(obj.get("master")),
        per_channel: [parse_curve(obj.get("r")), parse_curve(obj.get("g")), parse_curve(obj.get("b"))],
    }
}

/// Настройки пресета — в JSON, а исходная картинка текстуры — отдельными байтами (не в JSON).
fn paper_json(name: &str, p: &Paper) -> (serde_json::Value, Option<Vec<u8>>) {
    let tex_bytes = p.texture.as_ref().and_then(|tex| {
        paper::source_bytes(tex).or_else(|| {
            paint_core::io::encode_png(tex.width as u32, tex.height as u32, &tex.to_rgba()).ok()
        })
    });
    let rot = if p.rotation.is_finite() { p.rotation.clamp(-180.0, 180.0) } else { 0.0 };
    let v = serde_json::json!({
        "format": FORMAT,
        "version": VERSION,
        "name": clean_name(name, &p.name),
        "texture": p.name,
        "strength": p.strength.min(100),
        "scale": p.scale.clamp(10, 500),
        "flag": p.flag,
        "rotation": rot,
        "tex_color": match p.tex_color { TexColorMode::Mono => "mono", TexColorMode::Original => "original" },
        "color_mode": match p.color_mode { PaperColorMode::Sai => "sai", PaperColorMode::XiaoP => "xiaop" },
        "curve": curve_to_json(&p.curve),
    });
    (v, tex_bytes)
}

fn decode_texture(bytes: &[u8]) -> Option<Arc<PaperTexture>> {
    let tex = if bytes.starts_with(b"BM") {
        PaperTexture::from_bmp(bytes)
    } else {
        let (w, h, rgba) = paint_core::io::decode_image(bytes).ok()?;
        PaperTexture::from_rgba(w as usize, h as usize, &rgba)
    }?;
    let tex = Arc::new(tex);
    paper::remember_source_bytes(&tex, bytes.to_vec());
    Some(tex)
}

fn parse_paper(v: &serde_json::Value, tex_bytes: Option<&[u8]>) -> Option<(String, Paper)> {
    if v.get("format").and_then(|x| x.as_str()) != Some(FORMAT) {
        return None;
    }
    let version = v.get("version").and_then(|x| x.as_u64()).unwrap_or(1) as u32;
    if version > VERSION {
        return None;
    }
    let tex_name = v.get("texture").and_then(|x| x.as_str()).unwrap_or("").trim().to_string();
    if tex_name.is_empty() {
        return None;
    }
    let name = clean_name(v.get("name").and_then(|x| x.as_str()).unwrap_or(""), &tex_name);
    let strength = v.get("strength").and_then(|x| x.as_u64()).unwrap_or(15).min(100) as u16;
    let scale = v.get("scale").and_then(|x| x.as_u64()).unwrap_or(100).clamp(10, 500) as u16;
    let flag = u16::from(v.get("flag").and_then(|x| x.as_u64()).unwrap_or(0) != 0);
    let rotation = v
        .get("rotation")
        .and_then(|x| x.as_f64())
        .filter(|x| x.is_finite())
        .map(|x| x as f32)
        .unwrap_or(0.0)
        .clamp(-180.0, 180.0);
    let tex_color = if v.get("tex_color").and_then(|x| x.as_str()) == Some("original") {
        TexColorMode::Original
    } else {
        TexColorMode::Mono
    };
    let color_mode = if v.get("color_mode").and_then(|x| x.as_str()) == Some("xiaop") {
        PaperColorMode::XiaoP
    } else {
        PaperColorMode::Sai
    };
    let mut p = Paper::new(&tex_name, strength, scale, flag);
    p.enabled = true;
    p.rotation = rotation;
    p.tex_color = tex_color;
    p.color_mode = color_mode;
    p.curve = paper::sanitize_curves(&curves_from_json(v.get("curve")));
    if let Some(bytes) = tex_bytes {
        if let Some(tex) = decode_texture(bytes) {
            p.texture = Some(tex);
        }
    }
    Some((name, p))
}

fn read_entries(entries: &[(String, Vec<u8>)]) -> Option<(String, Paper)> {
    let (_, raw) = entries.iter().find(|(n, _)| n.eq_ignore_ascii_case(FILE_JSON))?;
    let v: serde_json::Value = serde_json::from_slice(raw).ok()?;
    let tex = v
        .get("texture_file")
        .and_then(|x| x.as_str())
        .and_then(|name| entries.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, b)| b.as_slice()))
        .or_else(|| {
            entries
                .iter()
                .find(|(n, _)| n.to_ascii_lowercase().starts_with("texture."))
                .map(|(_, b)| b.as_slice())
        });
    parse_paper(&v, tex)
}

fn read_file(path: &Path) -> Option<(String, Paper)> {
    let files = paint_formats::pack::read(path).ok()?;
    read_entries(&files)
}

/// Записать пресет: `preset.json` чистым текстом и `texture.<ext>` отдельным файлом.
pub fn save_at(path: &Path, name: &str, paper: &Paper) -> Result<(), String> {
    let (mut v, tex) = paper_json(name, paper);
    let mut files = Vec::new();
    if let Some(bytes) = tex {
        let fname = format!("texture.{}", image_ext(&bytes));
        v["texture_file"] = serde_json::Value::String(fname.clone());
        files.push((fname, bytes));
    }
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    files.insert(0, (FILE_JSON.to_string(), serde_json::to_vec_pretty(&v).map_err(|e| e.to_string())?));
    paint_formats::pack::write(path, &files).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("gs-canvas-presets-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn sample_paper() -> Paper {
        let tex = Arc::new(PaperTexture {
            width: 3,
            height: 2,
            gray: vec![10, 40, 90, 140, 200, 250],
            rgb: Some(vec![[10, 10, 10], [40, 40, 40], [90, 90, 90], [140, 140, 140], [200, 200, 200], [250, 250, 250]]),
        });
        let mut p = Paper::new("проба-текстуры", 37, 145, 0);
        p.texture = Some(tex);
        p.rotation = -33.0;
        p.tex_color = TexColorMode::Original;
        p.color_mode = PaperColorMode::XiaoP;
        p.curve = Curves {
            master: vec![
                CurvePoint::new(0.0, 0.0),
                CurvePoint::new(0.25, 0.4),
                CurvePoint::new(0.75, 0.85),
                CurvePoint::new(1.0, 1.0),
            ],
            per_channel: [
                paper::default_curve_points(),
                vec![
                    CurvePoint::new(0.0, 0.0),
                    CurvePoint::new(0.3, 0.2),
                    CurvePoint::new(0.7, 0.8),
                    CurvePoint::new(1.0, 1.0),
                ],
                paper::default_curve_points(),
            ],
        };
        p
    }

    #[test]
    fn create_reload_roundtrip_keeps_texture_and_curves() {
        let dir = temp("roundtrip");
        let mut store = Store::at(dir.join("presets"));
        let p = sample_paper();
        let id = store.create("水彩 1", &p).unwrap();
        // Файл — zip из preset.json и отдельной картинки, без base64 в JSON.
        let file = store.dir.join(format!("{id}.{EXT}"));
        let entries = paint_formats::pack::read(&file).unwrap();
        let names: Vec<_> = entries.iter().map(|(n, _)| n.as_str()).collect();
        assert!(names.contains(&"preset.json"), "{names:?}");
        assert!(names.iter().any(|n| n.starts_with("texture.")), "{names:?}");

        let again = Store::at(dir.join("presets"));
        let it = again.get(&id).unwrap();
        assert_eq!(it.name, "水彩 1");
        assert_eq!(it.paper.name, "проба-текстуры");
        assert_eq!(it.paper.strength, 37);
        assert_eq!(it.paper.scale, 145);
        assert!((it.paper.rotation + 33.0).abs() < 1e-4);
        assert_eq!(it.paper.tex_color, TexColorMode::Original);
        assert_eq!(it.paper.color_mode, PaperColorMode::XiaoP);
        let tex = it.paper.texture.as_ref().unwrap();
        assert_eq!((tex.width, tex.height), (3, 2));
        assert_eq!(tex.gray, vec![10, 40, 90, 140, 200, 250]);
        assert_eq!(it.paper.curve.master[1].output, 0.4);
        assert_eq!(it.paper.curve.per_channel[1][1].output, 0.2);
    }

    #[test]
    fn update_rename_remove_and_export_import() {
        let dir = temp("manage");
        let mut store = Store::at(dir.join("presets"));
        let mut p = sample_paper();
        let id = store.create("первый", &p).unwrap();
        p.strength = 80;
        store.update(&id, &p).unwrap();
        store.rename(&id, "второй").unwrap();
        let it = store.get(&id).unwrap().clone();
        assert_eq!(it.name, "второй");
        assert_eq!(it.paper.strength, 80);

        let out = dir.join("share.gscanvas");
        store.export(&it, &out).unwrap();
        let mut other = Store::at(dir.join("other"));
        let id2 = other.import_any(&out).unwrap();
        assert_eq!(id2.len(), 1);
        let got = other.get(&id2[0]).unwrap();
        assert_eq!(got.name, "второй");
        assert_eq!(got.paper.strength, 80);
        assert!(got.paper.texture.is_some());

        store.remove(&id).unwrap();
        assert!(store.get(&id).is_none());
    }

    #[test]
    fn export_all_archive_imports_into_empty_store() {
        let dir = temp("archive");
        let mut store = Store::at(dir.join("presets"));
        let mut p1 = sample_paper();
        p1.name = "один".into();
        let mut p2 = sample_paper();
        p2.strength = 66;
        p2.color_mode = PaperColorMode::Sai;
        p2.texture = None;
        store.create("один", &p1).unwrap();
        store.create("два", &p2).unwrap();

        let zip = dir.join("GrazySAI-canvas-presets.zip");
        assert_eq!(store.export_all(&zip).unwrap(), 2);
        assert!(Store::is_preset_archive(&zip));
        let mut other = Store::at(dir.join("imported"));
        let ids = other.import_any(&zip).unwrap();
        assert_eq!(ids.len(), 2);
        let names: Vec<_> = other.items.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["один", "два"]);
        let two = other.items.iter().find(|x| x.name == "два").unwrap();
        assert_eq!(two.paper.strength, 66);
        assert_eq!(two.paper.color_mode, PaperColorMode::Sai);
    }

    #[test]
    fn bad_files_are_rejected() {
        let dir = temp("bad");
        let bad = dir.join("bad.gscanvas");
        std::fs::write(&bad, b"not a zip").unwrap();
        let mut store = Store::at(dir.join("presets"));
        assert!(store.import_any(&bad).is_err());
        assert!(store.items.is_empty());
    }
}