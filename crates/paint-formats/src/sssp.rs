//! `.sssp` — проект C3 (SSSP): контейнер SQLite или один файл JSON.
//!
//! Формат описан в `docs/custom/SSSP.md` C3 и повторяет `SSSPDocumentContainer.swift`:
//! контейнер — таблицы `document`, `heads`, `metadata`, `tile_payloads`/`tile_refs`,
//! `resource_payloads`/`resource_refs`, `previews`, `color_identity`; плитки 256×256,
//! RGBA16Float с предумноженной альфой, 8 байт на точку, `raw` или `lzfse`.
//! Одиночный файл — тот же JSON проекта (`formatName: "sssp"`), пиксели слоёв в
//! `imageDataBase64` (PNG).
//!
//! Слои C3 лежат сверху вниз, у нас — снизу вверх: при чтении и записи порядок обращается.
//! Стек коррекции C3 (несколько видов в одном слое) целиком сохраняется в `Layer::sssp_meta`,
//! знакомые виды переводятся в `Adjust`, незнакомые остаются как есть — это задел под полные
//! слои коррекции.

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use paint_core::adjust::{Adjust, ChromaticAberration, CmykScreen, ColorBalance, ColorBalanceZone, CurvePoint, Curves, Details, Halftone, HalftoneShape, LineArt, LineArtBlend, Stop};
use paint_core::blend::BlendMode;
use paint_core::document::Document;
use paint_core::filters::{BrightnessContrast, HueSaturation, Levels};
use paint_core::layer::Layer;
use paint_core::paper::{self, Paper, PaperColorMode, PaperTexture, TexColorMode};
use paint_core::pixel::{from_f32, from_rgba8, Px, ONE};
use paint_core::style::{Paint, Stroke, StrokePos};
use rusqlite::{params, Connection, OpenFlags};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

const APPLICATION_ID: u32 = 0x5353_5350;
const SCHEMA_VERSION: i64 = 1;
const SIGNATURE: &[u8] = b"SQLite format 3\0";
const TILE_SIZE: u32 = 256;

pub struct Loaded {
    pub document: Document,
    pub warnings: Vec<String>,
    pub dpi: f32,
}

/// Похоже ли содержимое файла на контейнер SSSP.
pub fn is_container(path: &Path) -> bool {
    std::fs::read(path).map(|b| b.starts_with(SIGNATURE)).unwrap_or(false)
}

/// Длинная сторона PNG-превью, которое сохранение кладёт в таблицу `previews`: его рисуют
/// календарь главной и большое превью, не собирая слои (как в C3 / Photocraft).
const PREVIEW_SIDE: u32 = 1024;

/// PNG-превью из таблицы `previews` контейнера SSSP, прочитанное одним запросом без
/// метаданных и плиток. Предпочитается ручное сохранение (`manual`), затем автосохранение —
/// тот же порядок, что у [`load`]. Для JSON-файла и контейнера без превью — `None`.
pub fn preview_png(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut magic = [0u8; 16];
    let mut file = std::fs::File::open(path).ok()?;
    if file.read(&mut magic).ok()? != magic.len() || &magic != SIGNATURE {
        return None;
    }
    drop(file);
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()?;
    // Ограничение на размер страницы: повреждённый/чужой файл не должен тянуть гигабайты.
    const MAX_PREVIEW_BYTES: i64 = 64 << 20;
    let mut statement = connection.prepare("SELECT data FROM previews WHERE head=? AND length(data) BETWEEN 1 AND ?").ok()?;
    for head in ["manual", "automatic"] {
        if let Ok(bytes) = statement.query_row(params![head, MAX_PREVIEW_BYTES], |row| row.get::<_, Vec<u8>>(0)) {
            return Some(bytes);
        }
    }
    None
}

/// Прочитать `.sssp`: контейнер C3 или одиночный JSON.
pub fn load(path: &Path) -> Res<Loaded> {
    // Сигнатуру определяем по первым байтам: контейнеры бывают в сотни мегабайт, и читать
    // их целиком только ради проверки `SQLite format 3` нельзя.
    use std::io::Read;
    let mut magic = [0u8; 16];
    let mut probe = std::fs::File::open(path)?;
    let n = probe.read(&mut magic)?;
    drop(probe);
    if n == magic.len() && &magic == SIGNATURE {
        let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        let id: i64 = connection.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        if u32::try_from(id).unwrap_or(0) != APPLICATION_ID {
            return Err("это не SSSP-контейнер".into());
        }
        let version: i64 = connection.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version != SCHEMA_VERSION {
            return Err(format!("версия SSSP {version} не поддерживается").into());
        }
        let head = resolve_head(&connection)?;
        let timing = std::env::var_os("PAINT_SSSP_TIMING").is_some();
        let t0 = std::time::Instant::now();
        let metadata = read_metadata(&connection, &head)?;
        let t1 = std::time::Instant::now();
        let tiles = read_tiles(&connection, &head)?;
        let t2 = std::time::Instant::now();
        let out = build(metadata, Some((&connection, &tiles)));
        if timing {
            eprintln!("sssp: metadata {:.1} мс, tiles чтение {:.1} мс, сборка {:.1} мс", (t1 - t0).as_secs_f64() * 1000.0, (t2 - t1).as_secs_f64() * 1000.0, t2.elapsed().as_secs_f64() * 1000.0);
        }
        out
    } else {
        let bytes = std::fs::read(path)?;
        let metadata: Value = serde_json::from_slice(&bytes)?;
        if metadata.get("formatName").and_then(Value::as_str) != Some("sssp") {
            return Err("в JSON нет formatName = sssp".into());
        }
        build(metadata, None)
    }
}

fn resolve_head(connection: &Connection) -> Res<String> {
    let mut statement = connection.prepare("SELECT kind FROM heads")?;
    let mut rows = statement.query([])?;
    let mut kinds = Vec::new();
    while let Some(row) = rows.next()? {
        kinds.push(row.get::<_, String>(0)?);
    }
    if kinds.iter().any(|k| k == "manual") {
        return Ok("manual".into());
    }
    if kinds.iter().any(|k| k == "automatic") {
        return Ok("automatic".into());
    }
    Err("в контейнере нет ни одного сохранения".into())
}

/// Собрать JSON проекта из строк `metadata`; ресурсы `$ssspResource` вставляются base64.
fn read_metadata(connection: &Connection, head: &str) -> Res<Value> {
    let mut root = Map::new();
    let mut layers: BTreeMap<String, Value> = BTreeMap::new();
    let mut groups: BTreeMap<String, Value> = BTreeMap::new();
    let mut layouts: BTreeMap<String, Vec<String>> = BTreeMap::new();
    {
        let mut statement = connection.prepare("SELECT scope, entity_id, json FROM metadata WHERE head=?")?;
        let mut rows = statement.query(params![head])?;
        while let Some(row) = rows.next()? {
            let scope: String = row.get(0)?;
            let entity: String = row.get(1)?;
            let bytes: Vec<u8> = row.get(2)?;
            let value: Value = serde_json::from_slice(&bytes)?;
            match scope.as_str() {
                "root" => {
                    root.insert(entity, value);
                }
                "layer" => {
                    layers.insert(entity, value);
                }
                "group" => {
                    groups.insert(entity, value);
                }
                "layout" => {
                    let ids: Vec<String> = value
                        .as_array()
                        .ok_or("layout — не массив")?
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect();
                    layouts.insert(entity, ids);
                }
                other => return Err(format!("неизвестная область metadata: {other}").into()),
            }
        }
    }
    let mut resources: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    {
        let mut statement = connection.prepare(
            "SELECT r.resource_id, p.data FROM resource_refs r \
             JOIN resource_payloads p ON p.payload_id = r.payload_id WHERE r.head=?",
        )?;
        let mut rows = statement.query(params![head])?;
        while let Some(row) = rows.next()? {
            resources.insert(row.get(0)?, row.get(1)?);
        }
    }
    fn inline(value: &mut Value, resources: &BTreeMap<String, Vec<u8>>) -> Res<()> {
        match value {
            Value::Object(map) => {
                if let Some(id) = map.get("$ssspResource").and_then(Value::as_str) {
                    let bytes = resources.get(id).ok_or_else(|| format!("нет ресурса {id}"))?;
                    *value = Value::String(BASE64.encode(bytes));
                    return Ok(());
                }
                for v in map.values_mut() {
                    inline(v, resources)?;
                }
            }
            Value::Array(items) => {
                for v in items {
                    inline(v, resources)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    for value in root.values_mut() {
        inline(value, &resources)?;
    }
    for value in layers.values_mut() {
        inline(value, &resources)?;
    }
    for value in groups.values_mut() {
        inline(value, &resources)?;
    }
    if let Some(order) = layouts.get("layers") {
        let mut ordered = Vec::with_capacity(order.len());
        for id in order {
            ordered.push(layers.get(id).cloned().ok_or_else(|| format!("в layout нет слоя {id}"))?);
        }
        root.insert("layers".into(), Value::Array(ordered));
    }
    if let Some(order) = layouts.get("groups") {
        let mut ordered = Vec::with_capacity(order.len());
        for id in order {
            ordered.push(groups.get(id).cloned().ok_or_else(|| format!("в layout нет группы {id}"))?);
        }
        root.insert("groups".into(), Value::Array(ordered));
    }
    Ok(Value::Object(root))
}

struct TileRecord {
    layer_id: String,
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    codec: String,
    data: Vec<u8>,
}

fn read_tiles(connection: &Connection, head: &str) -> Res<Vec<TileRecord>> {
    let mut statement = connection.prepare(
        "SELECT r.layer_id, r.x, r.y, p.width, p.height, p.codec, p.data \
         FROM tile_refs r JOIN tile_payloads p ON p.version_id = r.version_id WHERE r.head=?",
    )?;
    let mut rows = statement.query(params![head])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let x: i64 = row.get(1)?;
        let y: i64 = row.get(2)?;
        let width: i64 = row.get(3)?;
        let height: i64 = row.get(4)?;
        out.push(TileRecord {
            layer_id: row.get(0)?,
            x: u32::try_from(x).unwrap_or(0),
            y: u32::try_from(y).unwrap_or(0),
            width: u32::try_from(width).unwrap_or(0),
            height: u32::try_from(height).unwrap_or(0),
            codec: row.get(5)?,
            data: row.get(6)?,
        });
    }
    Ok(out)
}

fn text<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn number(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64)
}

fn boolean(v: &Value, key: &str, fallback: bool) -> bool {
    v.get(key).and_then(Value::as_bool).unwrap_or(fallback)
}

/// Кривые из JSON C3: точки `{x, y}` в шкале 0…255 (канальные) или 0…1 (старая
/// `brightnessCurvePoints`). Всегда приводим к 4 узлам GrazySAI.
fn curve_points_from_json(v: &Value, scale: f32) -> Option<Vec<paint_core::curves::CurvePoint>> {
    let arr = v.as_array()?;
    let mut pts = Vec::new();
    for p in arr {
        let x = p.get("x")?.as_f64()? as f32 / scale;
        let y = p.get("y")?.as_f64()? as f32 / scale;
        if x.is_finite() && y.is_finite() {
            pts.push(paint_core::curves::CurvePoint::new(x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)));
        }
    }
    (pts.len() >= 2).then(|| paint_core::paper::sanitize_curve(&pts))
}

fn canvas_curve_to_json(points: &[paint_core::curves::CurvePoint], scale: f32) -> Value {
    Value::Array(
        paint_core::paper::sanitize_curve(points)
            .iter()
            .map(|p| json!({ "x": p.input * scale, "y": p.output * scale }))
            .collect(),
    )
}

fn canvas_texture_name_id(name: &str) -> String {
    let stem = name.rsplit_once('.').map(|(s, _)| s).unwrap_or(name);
    let cleaned: String = stem
        .chars()
        .map(|c| if c.is_whitespace() || c == '/' || c == '\\' { '-' } else { c })
        .collect();
    format!("grazysai-canvas-{}", if cleaned.is_empty() { "texture" } else { &cleaned })
}

/// `canvasTexture` из C3 / SSSP → холстовая текстура «小p». Формат читаем по контракту
/// `CanvasV1Settings.resolvedForOpening`: `v1.preset.settings`, встроенная `v1Texture`
/// (если её `id` совпадает с `preset.textureId`), иначе — файл из локальной `papertex`.
fn canvas_paper_from_sssp(metadata: &Value) -> Option<Paper> {
    let ct = metadata.get("canvasTexture")?;
    let v1 = ct.get("v1")?;
    let enabled = boolean(v1, "enabled", false);
    let preset = v1.get("preset")?;
    let settings = preset.get("settings")?;
    if text(preset, "textureId").is_none_or(str::is_empty) {
        return None;
    }
    let texture_id = text(preset, "textureId").unwrap_or("");
    let preset_name = text(preset, "name").unwrap_or("");
    let mut name = preset_name.to_string();
    let mut tex: Option<Arc<PaperTexture>> = None;
    if let Some(vt) = ct.get("v1Texture") {
        if text(vt, "id") == Some(texture_id) {
            if let Some(tn) = text(vt, "name").filter(|s| !s.is_empty()) {
                name = tn.to_string();
            }
            if let Some(data) = text(vt, "data") {
                if let Ok(bytes) = BASE64.decode(data) {
                    if let Ok((w, h, rgba)) = paint_core::io::decode_image(&bytes) {
                        if let Some(t) = PaperTexture::from_rgba(w as usize, h as usize, &rgba) {
                            let t = Arc::new(t);
                            paint_core::paper::remember_source_bytes(&t, bytes);
                            tex = Some(t);
                        }
                    }
                }
            }
        }
    }
    if tex.is_none() {
        for cand in [Some(texture_id), Some(preset_name)].into_iter().flatten() {
            if let Some(t) = paper::texture(cand) {
                tex = Some(t);
                name = cand.to_string();
                break;
            }
        }
    }
    if name.is_empty() {
        name = "canvas".into();
    }
    let scale = number(settings, "scale").unwrap_or(100.0).clamp(10.0, 500.0).round() as u16;
    let mut p = Paper::new(&name, 15, scale, 1);
    p.enabled = enabled;
    p.color_mode = PaperColorMode::XiaoP;
    p.texture = tex;
    // В шейдере C3 поворот берётся с другим знаком, чем в нашем R(-θ): храним одинаковую
    // картинку при обмене файлами, поэтому при чтении/записи меняем знак.
    let rot = -(number(settings, "rotation").unwrap_or(0.0) as f32);
    p.rotation = if rot.is_finite() { rot.clamp(-180.0, 180.0) } else { 0.0 };
    p.tex_color = if text(settings, "textureColorMode") == Some("original") { TexColorMode::Original } else { TexColorMode::Mono };
    let channels = settings.get("colorModeCurvePointsByChannel");
    let master = channels.and_then(|c| c.get("rgb")).and_then(|v| curve_points_from_json(v, 255.0));
    if let Some(pts) = master {
        p.curve.master = pts;
    } else if let Some(pts) = settings.get("brightnessCurvePoints").and_then(|v| curve_points_from_json(v, 1.0)) {
        p.curve.master = pts;
    }
    for (i, key) in ["r", "g", "b"].iter().enumerate() {
        if let Some(pts) = channels.and_then(|c| c.get(*key)).and_then(|v| curve_points_from_json(v, 255.0)) {
            p.curve.per_channel[i] = pts;
        }
    }
    Some(p)
}

/// Собрать `canvasTexture` для записи в SSSP: обновляем поля, которыми управляет GrazySAI,
/// сохраняя чужие поля/формат/имя пресета из уже открытого файла C3.
fn canvas_texture_to_json(existing: Option<&Value>, paper: Option<&Paper>) -> Value {
    let mut ct = existing.and_then(Value::as_object).cloned().unwrap_or_default();
    let Some(paper) = paper.filter(|p| p.color_mode == PaperColorMode::XiaoP) else {
        if let Some(v1) = ct.get_mut("v1").and_then(Value::as_object_mut) {
            v1.insert("enabled".into(), json!(false));
        }
        if ct.is_empty() {
            return json!({ "presetID": "blank", "textureID": Value::Null, "opacity": 1.0, "blendMode": "normal" });
        }
        return Value::Object(ct);
    };
    let old_v1 = ct.get("v1").and_then(Value::as_object).cloned().unwrap_or_default();
    let old_preset = old_v1.get("preset").and_then(Value::as_object).cloned().unwrap_or_default();
    let old_settings = old_preset.get("settings").and_then(Value::as_object).cloned().unwrap_or_default();
    let old_tex = ct.get("v1Texture").and_then(Value::as_object).cloned();
    let reuse_tex = old_tex
        .as_ref()
        .and_then(|t| t.get("name"))
        .and_then(Value::as_str)
        .is_some_and(|n| n == paper.name)
        && old_tex.as_ref().and_then(|t| t.get("data")).is_some_and(Value::is_string);
    let preset_id = ct
        .get("presetID")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| old_preset.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()))
        .map(str::to_owned)
        .unwrap_or_else(|| canvas_texture_name_id(&paper.name));
    let texture_id = old_preset
        .get("textureId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            if reuse_tex {
                old_tex.as_ref().and_then(|t| t.get("id")).and_then(Value::as_str).map(str::to_owned)
            } else {
                None
            }
        })
        .unwrap_or_else(|| canvas_texture_name_id(&paper.name));

    let mut settings = old_settings;
    let mut put_num = |key: &str, val: f64| {
        settings.insert(key.into(), json!(val));
    };
    put_num("scale", paper.scale as f64);
    put_num("rotation", -(paper.rotation as f64));
    put_num("opacity", 100.0);
    for (key, def) in [
        ("heightStrength", 100.0),
        ("displacementStrength", 120.0),
        ("pigmentHeightGain", 100.0),
        ("brightness", 0.0),
        ("contrast", 0.0),
        ("roundness", 70.0),
        ("selfShadow", 55.0),
        ("lightAngleDegrees", -54.0),
        ("lightDistance", 0.62),
    ] {
        settings.entry(key.to_string()).or_insert_with(|| json!(def));
    }
    settings.insert("blendMode".into(), json!("linearBurn"));
    settings.entry("invertHeight").or_insert_with(|| json!(false));
    settings.entry("debugHeightMap").or_insert_with(|| json!(false));
    settings.insert(
        "brightnessCurvePoints".into(),
        canvas_curve_to_json(&paper.curve.master, 1.0),
    );
    settings.insert(
        "textureColorMode".into(),
        json!(if paper.tex_color == TexColorMode::Original { "original" } else { "monochrome" }),
    );
    settings.insert(
        "colorModeCurvePointsByChannel".into(),
        json!({
            "rgb": canvas_curve_to_json(&paper.curve.master, 255.0),
            "r": canvas_curve_to_json(&paper.curve.per_channel[0], 255.0),
            "g": canvas_curve_to_json(&paper.curve.per_channel[1], 255.0),
            "b": canvas_curve_to_json(&paper.curve.per_channel[2], 255.0),
        }),
    );

    let mut preset = old_preset;
    preset.insert("id".into(), json!(preset_id));
    let preset_name = if reuse_tex {
        preset.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or(&paper.name).to_string()
    } else {
        paper.name.clone()
    };
    preset.insert("name".into(), json!(preset_name));
    preset.insert("textureId".into(), json!(texture_id));
    preset.insert("settings".into(), Value::Object(settings));

    let mut v1 = old_v1;
    v1.insert("enabled".into(), json!(paper.enabled));
    v1.insert("algorithmRevision".into(), json!(1));
    v1.insert("preset".into(), Value::Object(preset));

    ct.insert("presetID".into(), json!(preset_id));
    ct.insert("textureID".into(), json!(texture_id));
    ct.insert("opacity".into(), json!(1.0));
    ct.insert("blendMode".into(), json!("linearBurn"));
    ct.insert("v1".into(), Value::Object(v1));
    let tex = if reuse_tex {
        old_tex.map(Value::Object)
    } else if let Some(t) = &paper.texture {
        // Не перекодируем полноразмерную RGBA-картинку: берём исходные байты текстуры
        // (файл papertex / встроенная C3), и только в крайнем случае кодируем PNG.
        let encoded = paint_core::paper::source_bytes(t).or_else(|| {
            let rgba = t.to_rgba();
            paint_core::io::encode_png(t.width as u32, t.height as u32, &rgba).ok()
        });
        encoded.map(|bytes| json!({ "id": texture_id, "name": paper.name, "data": BASE64.encode(bytes) }))
    } else {
        None
    };
    if let Some(tex) = tex {
        ct.insert("v1Texture".into(), tex);
    }
    Value::Object(ct)
}

fn build(metadata: Value, container: Option<(&Connection, &[TileRecord])>) -> Res<Loaded> {
    let width = metadata.get("canvasWidth").and_then(Value::as_u64).unwrap_or(3508) as u32;
    let height = metadata.get("canvasHeight").and_then(Value::as_u64).unwrap_or(2480) as u32;
    if width == 0 || height == 0 {
        return Err("пустой холст".into());
    }
    let dpi = metadata.get("canvasDPI").and_then(Value::as_f64).unwrap_or(72.0) as f32;
    let mut doc = Document::new(width, height);
    doc.layers.clear();
    doc.background = None;
    doc.bg_code = 0x00;
    doc.resolution = (dpi as f64 / 2.54 * 65536.0).round() as u32;
    doc.sssp_root = {
        let mut root = metadata.clone();
        if let Some(obj) = root.as_object_mut() {
            obj.remove("layers");
            obj.remove("groups");
            obj.remove("layerOrder");
        }
        Some(serde_json::to_string(&root)?)
    };
    doc.canvas_paper = canvas_paper_from_sssp(&metadata);
    if let Some(p) = doc.canvas_paper.as_ref() {
        if p.texture.is_none() {
            // Текстуры нет ни во встроенном v1Texture, ни в локальной papertex.
            doc.canvas_paper = None;
        }
    }

    let mut warnings = Vec::new();
    if metadata.get("groups").and_then(Value::as_array).is_some_and(|g| !g.is_empty()) {
        warnings.push("группы C3 пока раскладываются плоско, без вложенности".into());
    }

    let arrays = metadata.get("layers").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut by_id: BTreeMap<String, Value> = BTreeMap::new();
    for layer in &arrays {
        if let Some(id) = text(layer, "id") {
            by_id.insert(id.to_string(), layer.clone());
        }
    }
    let order: Vec<String> = metadata
        .get("layerOrder")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
        .unwrap_or_else(|| by_id.keys().cloned().collect());
    // C3: сверху вниз. У нас слои снизу вверх.
    let mut ids: Vec<String> = order.into_iter().filter(|id| by_id.contains_key(id)).collect();
    for id in by_id.keys() {
        if !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    ids.reverse();

    let container_by_layer = container.map(|(_, tiles)| {
        let mut map: BTreeMap<&str, Vec<(usize, &TileRecord)>> = BTreeMap::new();
        for (i, tile) in tiles.iter().enumerate() {
            map.entry(tile.layer_id.as_str()).or_default().push((i, tile));
        }
        map
    });
    let timing = std::env::var_os("PAINT_SSSP_TIMING").is_some();
    let tw0 = std::time::Instant::now();
    let td0 = std::cell::Cell::new(std::time::Duration::ZERO);

    for id in ids {
        let meta = by_id.get(&id).cloned().unwrap_or(Value::Null);
        let mut layer = Layer::new(text(&meta, "name").unwrap_or("Слой"));
        layer.visible = boolean(&meta, "visible", true);
        layer.opacity = number(&meta, "opacity").unwrap_or(1.0) as f32;
        layer.mode = blend_from_c3(text(&meta, "blendMode").unwrap_or("normal"), &mut warnings);
        layer.clipping = boolean(&meta, "clipsToLayerBelow", false);
        layer.lock_all = boolean(&meta, "locked", false);
        layer.lock_paint = layer.lock_all;
        layer.lock_move = layer.lock_all;
        if let Some(stroke) = meta.get("style").and_then(|s| s.get("stroke")) {
            if boolean(stroke, "enabled", false) {
                let size = number(stroke, "size").unwrap_or(25.0).clamp(1.0, 128.0) as u16;
                let position = match text(stroke, "position").unwrap_or("outside") {
                    "inside" => StrokePos::Inside,
                    "center" => StrokePos::Center,
                    _ => StrokePos::Outside,
                };
                let color = text(stroke, "color").and_then(hex_color).unwrap_or([0x78, 0x80, 0x00]);
                let opacity = number(stroke, "opacity").unwrap_or(1.0).clamp(0.0, 1.0);
                layer.styles.get_or_insert_with(Default::default).stroke = Some(Stroke {
                    size,
                    position,
                    paint: Paint { color, opacity: (opacity * 100.0).round().clamp(0.0, 100.0) as u8 },
                });
            }
        }
        let kind = text(&meta, "type").unwrap_or("raster");
        if kind == "adjustment" {
            let adjustment = meta.get("adjustment").cloned().unwrap_or(Value::Null);
            let (adj, recorded_kind) = adjust_from_c3(&adjustment, &mut warnings);
            if let Some(label) = recorded_kind {
                warnings.push(format!("{}: коррекция C3 «{label}» сохранена как есть, без расчёта", layer.name));
            }
            layer.adjust = Some(adj);
        }
        // Пиксели: из плиток контейнера или из PNG в JSON.
        if kind != "adjustment" {
            if let Some((connection, _)) = container {
                let _ = connection;
                if let Some(tiles) = container_by_layer.as_ref().and_then(|m| m.get(id.as_str())) {
                    // Разбор плиток (lzfse + f16 → Px) — самая долгая часть открытия
                    // контейнера: режем по 32 плитки и разбираем залпом пула потоков
                    // (пик временной памяти ~16 МБ независимо от размера холста).
                    for part in tiles.chunks(48) {
                        let t = std::time::Instant::now();
                        let dec: Vec<TilePixels> = paint_core::par::collect(part.len(), |i| {
                            decode_tile_pixels(part[i].1, width, height)
                        });
                        td0.set(td0.get() + t.elapsed());
                        for (&(_, tile), d) in part.iter().zip(dec.iter()) {
                            if let Some(err) = &d.err {
                                warnings.push(format!("{}: {err}", layer.name));
                                continue;
                            }
                            if d.w == 0 || d.h == 0 {
                                continue;
                            }
                            if let Some(px) = &d.px {
                                layer.pixels.write_rect((tile.x * TILE_SIZE) as i32, (tile.y * TILE_SIZE) as i32, d.w as usize, d.h as usize, px);
                            }
                        }
                    }
                }
            } else if let Some(base64) = text(&meta, "imageDataBase64").filter(|s| !s.is_empty()) {
                if let Err(e) = fill_png(&mut layer, base64) {
                    warnings.push(format!("{}: PNG не прочитан ({e})", layer.name));
                }
            }
        }
        layer.sssp_meta = {
            let mut clean = meta.clone();
            if let Some(obj) = clean.as_object_mut() {
                obj.remove("imageDataBase64");
            }
            Some(serde_json::to_string(&clean)?)
        };
        doc.layers.push(layer);
    }
    // Свой контейнер не хранит ICC: пространство файла помечаем полем корня. Пиксели,
    // записанные в Display P3, при открытии переводим обратно в рабочий sRGB.
    if metadata.get("grazysaiColorSpace").and_then(Value::as_str) == Some(paint_core::color::ColorSpace::DisplayP3.key()) {
        let icc = paint_core::color::ColorSpace::DisplayP3.icc();
        if let Err(e) = paint_core::color::apply_to_document(&mut doc, &paint_core::color::Source::Icc(icc)) {
            warnings.push(format!("цветовой профиль Display P3 не применён: {e}"));
        }
    }
    if timing {
        eprintln!(
            "sssp build: декод плиток {:.1} мс, слои/запись {:.1} мс",
            td0.get().as_secs_f64() * 1000.0,
            tw0.elapsed().as_secs_f64() * 1000.0
        );
    }
    Ok(Loaded { document: doc, warnings, dpi })
}

struct TilePixels {
    w: u32,
    h: u32,
    /// `None` — плитка целиком прозрачная (нечего вносить в слой).
    px: Option<Vec<Px>>,
    err: Option<String>,
}

fn decode_tile_pixels(tile: &TileRecord, canvas_w: u32, canvas_h: u32) -> TilePixels {
    let w = tile.width.min(canvas_w.saturating_sub(tile.x * TILE_SIZE));
    let h = tile.height.min(canvas_h.saturating_sub(tile.y * TILE_SIZE));
    if w == 0 || h == 0 {
        return TilePixels { w: 0, h: 0, px: None, err: None };
    }
    let expected = w as usize * h as usize * 8;
    let raw = match tile.codec.as_str() {
        "raw" => tile.data.clone(),
        "lzfse" => {
            let mut raw = Vec::with_capacity(expected);
            if let Err(e) = lzfse_rust::decode_bytes(&tile.data, &mut raw) {
                return TilePixels { w, h, px: None, err: Some(format!("lzfse не распакован ({e})")) };
            }
            raw
        }
        other => {
            return TilePixels { w, h, px: None, err: Some(format!("неизвестное сжатие плитки {other}")) };
        }
    };
    if raw.len() != expected {
        return TilePixels {
            w,
            h,
            px: None,
            err: Some(format!("плитка {}×{} неполная ({} из {} байт)", w, h, raw.len(), expected)),
        };
    }
    let n = w as usize * h as usize;
    let mut px: Vec<Px> = Vec::with_capacity(n);
    let mut any = false;
    for c in raw.chunks_exact(8) {
        let f = [
            f16_to_f32(u16::from_le_bytes([c[0], c[1]])),
            f16_to_f32(u16::from_le_bytes([c[2], c[3]])),
            f16_to_f32(u16::from_le_bytes([c[4], c[5]])),
            f16_to_f32(u16::from_le_bytes([c[6], c[7]])),
        ];
        let p = from_f32(f);
        any |= p[3] != 0;
        px.push(p);
    }
    TilePixels { w, h, px: if any { Some(px) } else { None }, err: None }
}

fn fill_png(layer: &mut Layer, encoded: &str) -> Res<()> {
    let text = encoded.trim();
    let text = text.strip_prefix("data:image/png;base64,").unwrap_or(text);
    let bytes = BASE64.decode(text)?;
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND);
    let mut reader = decoder.read_info()?;
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf)?;
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf[..info.buffer_size()].to_vec(),
        png::ColorType::Rgb => buf[..info.buffer_size()]
            .chunks(3)
            .flat_map(|c| [c[0], c[1], c[2], 255])
            .collect(),
        png::ColorType::Grayscale => buf[..info.buffer_size()]
            .iter()
            .flat_map(|g| [*g, *g, *g, 255])
            .collect(),
        png::ColorType::GrayscaleAlpha => buf[..info.buffer_size()]
            .chunks(2)
            .flat_map(|c| [c[0], c[0], c[0], c[1]])
            .collect(),
        png::ColorType::Indexed => return Err("PNG с палитрой не поддержан".into()),
    };
    let w = info.width as usize;
    let h = info.height as usize;
    for y in 0..h {
        let row = &rgba[y * w * 4..(y + 1) * w * 4];
        let px: Vec<Px> = row.chunks(4).map(|c| from_rgba8([c[0], c[1], c[2], c[3]])).collect();
        layer.pixels.write_rect(0, y as i32, w, 1, &px);
    }
    Ok(())
}

fn blend_from_c3(name: &str, warnings: &mut Vec<String>) -> BlendMode {
    match name {
        "normal" => BlendMode::Normal,
        "multiply" => BlendMode::Multiply,
        "screen" => BlendMode::Screen,
        "overlay" => BlendMode::Overlay,
        "darken" => BlendMode::Darken,
        "lighten" => BlendMode::Lighten,
        "colorDodge" => BlendMode::ColorDodge,
        "colorBurn" => BlendMode::ColorBurn,
        "linearDodge" | "add" => BlendMode::LinearDodge,
        "linearBurn" => BlendMode::LinearBurn,
        "hardLight" => BlendMode::HardLight,
        "softLight" => BlendMode::SoftLight,
        "difference" => BlendMode::Difference,
        "exclusion" => BlendMode::Exclusion,
        "subtract" => BlendMode::Subtract,
        "divide" => BlendMode::Divide,
        "darkerColor" => BlendMode::DarkerColor,
        "lighterColor" => BlendMode::LighterColor,
        "vividLight" => BlendMode::VividLight,
        "linearLight" => BlendMode::LinearLight,
        "pinLight" => BlendMode::PinLight,
        "hardMix" => BlendMode::HardMix,
        "passThrough" => BlendMode::Normal,
        other => {
            warnings.push(format!("режим наложения C3 «{other}» заменён на normal"));
            BlendMode::Normal
        }
    }
}

fn hex_color(text: &str) -> Option<[u8; 3]> {
    let hex = text.trim().trim_start_matches('#');
    if hex.len() != 6 {
        return None;
    }
    let mut out = [0; 3];
    for (i, channel) in out.iter_mut().enumerate() {
        *channel = u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

/// Знакомая коррекция C3 → наш `Adjust`; иначе `Unsupported` (вид вернётся в предупреждении).
fn adjust_from_c3(adjustment: &Value, warnings: &mut Vec<String>) -> (Adjust, Option<String>) {
    let kind = text(adjustment, "kind").unwrap_or("");
    let enabled: Vec<&str> = adjustment
        .get("enabledKinds")
        .and_then(Value::as_array)
        .map(|v| v.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let order: Vec<&str> = adjustment
        .get("processingOrder")
        .and_then(Value::as_array)
        .map(|v| v.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut candidates: Vec<&str> = Vec::new();
    for k in std::iter::once(kind).chain(order.iter().copied()).chain(enabled.iter().copied()) {
        if !k.is_empty() && !candidates.contains(&k) {
            candidates.push(k);
        }
    }
    for candidate in &candidates {
        let mapped = match *candidate {
            "levels" => levels_from_c3(adjustment),
            "psHueSaturation" => hue_from_c3(adjustment),
            "colorAdjust" | "toneAdjust" => bright_from_c3(adjustment),
            "posterize" => posterize_from_c3(adjustment),
            "gradientMap" => gradient_from_c3(adjustment),
            "cmykScreenPrint" => cmyk_from_c3(adjustment),
            "curves" => curves_from_c3(adjustment),
            "lineArt" => lineart_from_c3(adjustment),
            "halftone" => halftone_from_c3(adjustment),
            "chromaticAberration" => chromatic_from_c3(adjustment),
            "details" => details_from_c3(adjustment),
            "psColorBalance" => balance_from_c3(adjustment),
            _ => None,
        };
        if let Some(adjust) = mapped {
            if enabled.len() > 1 {
                warnings.push(format!(
                    "C3 объединил {} коррекций в одном слое; показываем «{candidate}», остальные сохранены в стеке",
                    enabled.len()
                ));
            }
            if *candidate == "gradientMap" {
                let intensity = adjustment.get("payload").and_then(|p| p.get("gradientMap")).and_then(|g| number(g, "intensity"));
                if intensity.is_some_and(|v| (v - 65.0).abs() > 0.5) {
                    warnings.push("у карты градиента C3 сила не применяется — узлы перенесены как есть".into());
                }
            }
            return (adjust, None);
        }
    }
    let label = if kind.is_empty() { "unknown" } else { kind };
    (Adjust::Unsupported(label.to_string()), Some(label.to_string()))
}

fn levels_from_c3(adjustment: &Value) -> Option<Adjust> {
    let p = adjustment.get("payload")?.get("levels")?;
    let in_black = number(p, "inputBlack").unwrap_or(0.0).clamp(0.0, 254.0) as u8;
    let in_white = number(p, "inputWhite").unwrap_or(255.0).clamp(1.0, 255.0) as u8;
    let in_white = in_white.max(in_black + 1);
    Some(Adjust::Levels(Levels {
        in_black,
        in_white,
        gamma: number(p, "inputGamma").unwrap_or(1.0).clamp(0.1, 10.0),
        out_black: number(p, "outputBlack").unwrap_or(0.0).clamp(0.0, 255.0) as u8,
        out_white: number(p, "outputWhite").unwrap_or(255.0).clamp(0.0, 255.0) as u8,
    }))
}

fn hue_from_c3(adjustment: &Value) -> Option<Adjust> {
    let p = adjustment.get("payload")?.get("psHueSaturation")?;
    Some(Adjust::HueSaturation(HueSaturation {
        hue: number(p, "hue").unwrap_or(0.0).clamp(-180.0, 180.0) as i32,
        saturation: number(p, "saturation").unwrap_or(0.0).clamp(-100.0, 100.0) as i32,
        luminance: number(p, "lightness").unwrap_or(0.0).clamp(-100.0, 100.0) as i32,
        colorize: boolean(p, "colorize", false),
    }))
}

fn bright_from_c3(adjustment: &Value) -> Option<Adjust> {
    let p = adjustment.get("payload")?.get("colorAdjust")?.get("global")?;
    Some(Adjust::BrightnessContrast(BrightnessContrast {
        brightness: number(p, "brightness").unwrap_or(0.0).clamp(-100.0, 100.0) as i32,
        contrast: number(p, "contrast").unwrap_or(0.0).clamp(-100.0, 100.0) as i32,
        depth: 0,
    }))
}

fn posterize_from_c3(adjustment: &Value) -> Option<Adjust> {
    let p = adjustment.get("payload")?.get("posterize")?;
    Some(Adjust::Posterize(number(p, "levels").unwrap_or(4.0).clamp(2.0, 64.0) as u8))
}

fn gradient_from_c3(adjustment: &Value) -> Option<Adjust> {
    let p = adjustment.get("payload")?.get("gradientMap")?;
    let stops = p.get("stops")?.as_array()?;
    let mut map: Vec<Stop> = stops
        .iter()
        .filter_map(|s| {
            let at = number(s, "position")? as f32;
            let color = hex_color(text(s, "color")?)?;
            Some(Stop { at: at.clamp(0.0, 1.0), color })
        })
        .collect();
    if map.len() < 2 {
        return None;
    }
    map.sort_by(|a, b| a.at.total_cmp(&b.at));
    Some(Adjust::GradientMap(map))
}

fn curves_from_c3(adjustment: &Value) -> Option<Adjust> {
    // C3/PhotoCraft: payload.curves.controlPoints = { rgb, r, g, b }, узлы в шкале 0…255.
    let p = adjustment.get("payload")?.get("curves")?;
    let cp = p.get("controlPoints")?;
    let read = |key: &str| -> Vec<CurvePoint> {
        let pts: Vec<CurvePoint> = cp
            .get(key)
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|pt| {
                        let x = number(pt, "x")? as f32 / 255.0;
                        let y = number(pt, "y")? as f32 / 255.0;
                        Some(CurvePoint::new(x, y))
                    })
                    .collect()
            })
            .unwrap_or_default();
        paint_core::curves::sanitize(&pts)
    };
    Some(Adjust::Curves(Curves {
        master: read("rgb"),
        per_channel: [read("r"), read("g"), read("b")],
    }))
}

fn cmyk_from_c3(adjustment: &Value) -> Option<Adjust> {
    // C3 keeps CMYK settings flat in `payload` (not under a `cmykScreenPrint` object).
    let p = adjustment.get("payload")?;
    Some(Adjust::CmykScreenPrint(CmykScreen {
        dot_size: number(p, "cmykDotSize").unwrap_or(82.0).clamp(2.0, 96.0) as f32,
        angle: number(p, "cmykAngle").unwrap_or(15.0) as f32,
        cyan: number(p, "cmykCyan").unwrap_or(0.0).clamp(-100.0, 100.0) as f32,
        magenta: number(p, "cmykMagenta").unwrap_or(0.0).clamp(-100.0, 100.0) as f32,
        yellow: number(p, "cmykYellow").unwrap_or(0.0).clamp(-100.0, 100.0) as f32,
        black: number(p, "cmykBlack").unwrap_or(0.0).clamp(-100.0, 100.0) as f32,
    }))
}

fn lineart_from_c3(adjustment: &Value) -> Option<Adjust> {
    let p = adjustment.get("payload")?.get("lineArt")?;
    Some(Adjust::LineArt(LineArt {
        intensity: number(p, "intensity").unwrap_or(100.0).clamp(0.0, 300.0) as f32,
        sharpness: number(p, "sharpness").unwrap_or(100.0).clamp(0.0, 100.0) as f32,
        thickness: number(p, "thickness").unwrap_or(13.0).clamp(0.1, 30.0) as f32,
        shadows: number(p, "shadowsOpacity").unwrap_or(24.0).clamp(0.0, 100.0) as f32,
        midtones: number(p, "midtonesOpacity").unwrap_or(32.0).clamp(0.0, 100.0) as f32,
        highlights: number(p, "highlightsOpacity").unwrap_or(90.0).clamp(0.0, 100.0) as f32,
        color: text(p, "color").and_then(hex_color).unwrap_or([0, 0, 0]),
        blend: LineArtBlend::from_c3(text(p, "blendMode").unwrap_or("normal")),
    }))
}

fn halftone_from_c3(adjustment: &Value) -> Option<Adjust> {
    let p = adjustment.get("payload")?.get("halftone")?;
    let frequency = number(p, "frequency").unwrap_or(32.0) as f32;
    // C3's shader: cellSize = max(2, 180 / frequency).
    let size = (180.0 / frequency.max(1.0)).max(2.0);
    Some(Adjust::Halftone(Halftone {
        size,
        angle: number(p, "angle").unwrap_or(45.0) as f32,
        density: number(p, "density").unwrap_or(50.0).clamp(0.0, 100.0) as f32,
        contrast: number(p, "contrast").unwrap_or(0.0).clamp(-100.0, 100.0) as f32,
        brightness: number(p, "brightness").unwrap_or(0.0).clamp(-100.0, 100.0) as f32,
        jitter: number(p, "jitter").unwrap_or(0.0).clamp(0.0, 100.0) as f32,
        shape: HalftoneShape::from_c3(text(p, "shape").unwrap_or("round")),
        color: match text(p, "colorMode") {
            Some("color") => true,
            Some(_) => false,
            None => boolean(p, "color", false),
        },
        preserve_white: boolean(p, "preserveWhite", true),
        white: number(p, "white").unwrap_or(0.0).clamp(0.0, 100.0) as f32,
        black: number(p, "black").unwrap_or(0.0).clamp(0.0, 100.0) as f32,
    }))
}

fn chromatic_from_c3(adjustment: &Value) -> Option<Adjust> {
    let p = adjustment.get("payload")?.get("chromaticAberration")?;
    Some(Adjust::ChromaticAberration(ChromaticAberration {
        strength: number(p, "strength").unwrap_or(0.0).clamp(0.0, 100.0) as f32,
        edge_sharpen: number(p, "edgeSharpen").unwrap_or(0.0).clamp(0.0, 100.0) as f32,
        angle: number(p, "angle").unwrap_or(0.0).clamp(-180.0, 180.0) as f32,
        corner_boost: number(p, "cornerBoost").unwrap_or(0.0).clamp(0.0, 500.0) as f32,
        dynamic_blur: number(p, "dynamicBlur").unwrap_or(0.0).clamp(0.0, 100.0) as f32,
    }))
}

fn details_from_c3(adjustment: &Value) -> Option<Adjust> {
    let Some(payload) = adjustment.get("payload").and_then(Value::as_object) else {
        return Some(Adjust::Details(Details::default()));
    };
    let Some(details_val) = payload.get("details") else {
        return Some(Adjust::Details(Details { sharpness: 0.0, clarity: 0.0, dehaze: 0.0, structure: 0.0, center: 0.0, emboss: 0.0 }));
    };
    if details_val.as_object().is_none() {
        return Some(Adjust::Details(Details { sharpness: 0.0, clarity: 0.0, dehaze: 0.0, structure: 0.0, center: 0.0, emboss: 0.0 }));
    }
    let v = |key: &str| number(details_val, key).unwrap_or(0.0).clamp(-100.0, 100.0) as f32;
    Some(Adjust::Details(Details {
        sharpness: v("sharpness"),
        clarity: v("clarity"),
        dehaze: v("dehaze"),
        structure: v("structure"),
        center: v("center"),
        emboss: v("emboss"),
    }))
}

fn balance_from_c3(adjustment: &Value) -> Option<Adjust> {
    let p = adjustment.get("payload")?.get("psColorBalance")?;
    let zone = |key: &str| -> Option<ColorBalanceZone> {
        let z = p.get(key)?;
        Some(ColorBalanceZone {
            cyan_red: number(z, "cyanRed").unwrap_or(0.0).round().clamp(-100.0, 100.0) as i32,
            magenta_green: number(z, "magentaGreen").unwrap_or(0.0).round().clamp(-100.0, 100.0) as i32,
            yellow_blue: number(z, "yellowBlue").unwrap_or(0.0).round().clamp(-100.0, 100.0) as i32,
        })
    };
    Some(Adjust::ColorBalance(ColorBalance {
        shadows: zone("shadows")?,
        midtones: zone("midtones")?,
        highlights: zone("highlights")?,
        preserve_luminosity: boolean(p, "preserveLuminosity", true),
        tolerance: number(p, "tolerance").unwrap_or(0.0).clamp(0.0, 100.0) as u8,
    }))
}

fn blend_to_c3(mode: BlendMode) -> &'static str {
    match mode {
        BlendMode::Normal => "normal",
        BlendMode::Multiply => "multiply",
        BlendMode::Screen => "screen",
        BlendMode::Overlay => "overlay",
        BlendMode::Darken => "darken",
        BlendMode::Lighten => "lighten",
        BlendMode::ColorDodge => "colorDodge",
        BlendMode::ColorBurn => "colorBurn",
        BlendMode::LinearDodge | BlendMode::Shine => "linearDodge",
        BlendMode::LinearBurn => "linearBurn",
        BlendMode::HardLight => "hardLight",
        BlendMode::SoftLight => "softLight",
        BlendMode::Difference => "difference",
        BlendMode::Exclusion => "exclusion",
        BlendMode::Subtract | BlendMode::Shade => "subtract",
        BlendMode::Divide => "divide",
        BlendMode::DarkerColor => "darkerColor",
        BlendMode::LighterColor => "lighterColor",
        BlendMode::ShadeShine => "linearLight",
        BlendMode::Burn => "colorBurn",
        BlendMode::Dodge => "colorDodge",
        BlendMode::BurnDodge => "vividLight",
        BlendMode::VividLight => "vividLight",
        BlendMode::LinearLight => "linearLight",
        BlendMode::PinLight => "pinLight",
        BlendMode::HardMix => "hardMix",
    }
}

fn hex_of(color: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", color[0], color[1], color[2])
}

/// Обновить стек C3 по текущей коррекции слоя; чужие виды и порядок сохраняются.
fn stack_for(layer: &Layer, mut stack: Value) -> Value {
    let Some(adjust) = &layer.adjust else {
        return stack;
    };
    if !stack.is_object() {
        stack = json!({});
    }
    let obj = stack.as_object_mut().expect("object");
    let payload = obj.entry("payload").or_insert_with(|| json!({}));
    if !payload.is_object() {
        *payload = json!({});
    }
    let payload = payload.as_object_mut().expect("object");
    let kind = match adjust {
        Adjust::Levels(l) => {
            payload.insert(
                "levels".into(),
                json!({
                    "channel": "rgb",
                    "inputBlack": l.in_black,
                    "inputWhite": l.in_white,
                    "inputGamma": l.gamma,
                    "outputBlack": l.out_black,
                    "outputWhite": l.out_white,
                }),
            );
            Some("levels")
        }
        Adjust::HueSaturation(h) => {
            payload.insert(
                "psHueSaturation".into(),
                json!({
                    "range": "master",
                    "hue": h.hue,
                    "saturation": h.saturation,
                    "lightness": h.luminance,
                    "colorize": h.colorize,
                }),
            );
            Some("psHueSaturation")
        }
        Adjust::BrightnessContrast(b) => {
            let global = payload
                .entry("colorAdjust")
                .or_insert_with(|| json!({}))
                .as_object_mut()
                .map(|m| m.entry("global").or_insert_with(|| json!({})));
            if let Some(g) = global.and_then(Value::as_object_mut) {
                g.insert("brightness".into(), json!(b.brightness));
                g.insert("contrast".into(), json!(b.contrast));
            }
            Some("colorAdjust")
        }
        Adjust::Posterize(n) => {
            payload.insert("posterize".into(), json!({ "levels": n }));
            Some("posterize")
        }
        Adjust::GradientMap(stops) => {
            let map = payload.entry("gradientMap").or_insert_with(|| json!({}));
            if let Some(map) = map.as_object_mut() {
                map.insert(
                    "stops".into(),
                    Value::Array(
                        stops
                            .iter()
                            .map(|s| json!({ "position": s.at, "color": hex_of(s.color) }))
                            .collect(),
                    ),
                );
            }
            Some("gradientMap")
        }
        Adjust::Curves(c) => {
            let pts = |points: &[CurvePoint]| -> Value {
                Value::Array(
                    points
                        .iter()
                        .map(|pt| json!({ "x": (pt.input * 255.0).round() as i32, "y": (pt.output * 255.0).round() as i32 }))
                        .collect(),
                )
            };
            payload.insert(
                "curves".into(),
                json!({
                    "controlPoints": {
                        "rgb": pts(&c.master),
                        "r": pts(&c.per_channel[0]),
                        "g": pts(&c.per_channel[1]),
                        "b": pts(&c.per_channel[2]),
                    }
                }),
            );
            Some("curves")
        }
        Adjust::CmykScreenPrint(c) => {
            payload.insert("cmykDotSize".into(), json!(c.dot_size));
            payload.insert("cmykAngle".into(), json!(c.angle));
            payload.insert("cmykCyan".into(), json!(c.cyan));
            payload.insert("cmykMagenta".into(), json!(c.magenta));
            payload.insert("cmykYellow".into(), json!(c.yellow));
            payload.insert("cmykBlack".into(), json!(c.black));
            payload.insert("cmykMode".into(), json!(true));
            Some("cmykScreenPrint")
        }
        Adjust::LineArt(l) => {
            let entry = payload.entry("lineArt").or_insert_with(|| json!({}));
            if let Some(map) = entry.as_object_mut() {
                map.insert("intensity".into(), json!(l.intensity));
                map.insert("sharpness".into(), json!(l.sharpness));
                map.insert("thickness".into(), json!(l.thickness));
                map.insert("shadowsOpacity".into(), json!(l.shadows));
                map.insert("midtonesOpacity".into(), json!(l.midtones));
                map.insert("highlightsOpacity".into(), json!(l.highlights));
                map.insert("color".into(), json!(hex_of(l.color)));
                map.insert("blendMode".into(), json!(l.blend.c3_name()));
            }
            Some("lineArt")
        }
        Adjust::Halftone(h) => {
            let entry = payload.entry("halftone").or_insert_with(|| json!({}));
            if let Some(map) = entry.as_object_mut() {
                // C3 measures the screen in lines/inch; its shader uses cells of 180 / frequency px.
                map.insert("frequency".into(), json!((180.0 / h.size.max(0.5)).clamp(1.0, 96.0)));
                map.insert("angle".into(), json!(h.angle));
                map.insert("density".into(), json!(h.density));
                map.insert("contrast".into(), json!(h.contrast));
                map.insert("brightness".into(), json!(h.brightness));
                map.insert("jitter".into(), json!(h.jitter));
                map.insert("shape".into(), json!(h.shape.c3_name()));
                map.insert("colorMode".into(), json!(if h.color { "color" } else { "mono" }));
                map.insert("preserveWhite".into(), json!(h.preserve_white));
                map.insert("white".into(), json!(h.white));
                map.insert("black".into(), json!(h.black));
            }
            Some("halftone")
        }
        Adjust::ChromaticAberration(c) => {
            payload.insert(
                "chromaticAberration".into(),
                json!({
                    "strength": c.strength,
                    "edgeSharpen": c.edge_sharpen,
                    "angle": c.angle,
                    "cornerBoost": c.corner_boost,
                    "dynamicBlur": c.dynamic_blur,
                }),
            );
            Some("chromaticAberration")
        }
        Adjust::Details(d) => {
            payload.insert("mode".into(), json!("details"));
            payload.insert(
                "details".into(),
                json!({
                    "sharpness": d.sharpness,
                    "clarity": d.clarity,
                    "dehaze": d.dehaze,
                    "structure": d.structure,
                    "center": d.center,
                    "emboss": d.emboss,
                }),
            );
            Some("details")
        }
        Adjust::ColorBalance(c) => {
            payload.insert(
                "psColorBalance".into(),
                json!({
                    "tone": "midtones",
                    "preserveLuminosity": c.preserve_luminosity,
                    "tolerance": c.tolerance,
                    "shadows": { "cyanRed": c.shadows.cyan_red, "magentaGreen": c.shadows.magenta_green, "yellowBlue": c.shadows.yellow_blue },
                    "midtones": { "cyanRed": c.midtones.cyan_red, "magentaGreen": c.midtones.magenta_green, "yellowBlue": c.midtones.yellow_blue },
                    "highlights": { "cyanRed": c.highlights.cyan_red, "magentaGreen": c.highlights.magenta_green, "yellowBlue": c.highlights.yellow_blue },
                }),
            );
            Some("psColorBalance")
        }
        Adjust::Unsupported(_) => return stack,
        Adjust::Invert | Adjust::Threshold(_) => None,
    };
    if let Some(kind) = kind {
        obj.insert("kind".into(), json!(kind));
        let enabled = obj.entry("enabledKinds").or_insert_with(|| json!([]));
        if !enabled.is_array() {
            *enabled = json!([]);
        }
        let list = enabled.as_array_mut().expect("array");
        if !list.iter().any(|v| v.as_str() == Some(kind)) {
            list.push(json!(kind));
        }
        let strengths = obj.entry("strengths").or_insert_with(|| json!({}));
        if let Some(map) = strengths.as_object_mut() {
            map.entry(kind).or_insert_with(|| json!(1.0));
        }
        let order = obj.entry("processingOrder").or_insert_with(|| json!([]));
        if !order.is_array() {
            *order = json!([]);
        }
        let list = order.as_array_mut().expect("array");
        if !list.iter().any(|v| v.as_str() == Some(kind)) {
            list.push(json!(kind));
        }
    }
    stack
}

/// Данные слоя для записи: JSON из `sssp_meta` или новый, с обновлёнными полями.
fn layer_json(layer: &Layer, id: &str, warnings: &mut Vec<String>) -> Value {
    let mut meta: Value = layer
        .sssp_meta
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .filter(|v: &Value| v.is_object())
        .unwrap_or_else(|| json!({}));
    let obj = meta.as_object_mut().expect("object");
    obj.insert("id".into(), json!(id));
    obj.insert("name".into(), json!(layer.name));
    obj.insert("visible".into(), json!(layer.visible));
    obj.insert("locked".into(), json!(layer.lock_all));
    obj.insert("opacity".into(), json!(layer.opacity));
    obj.insert("blendMode".into(), json!(blend_to_c3(layer.mode)));
    obj.insert("clipsToLayerBelow".into(), json!(layer.clipping));
    obj.entry("isSolidBackground").or_insert_with(|| json!(false));
    obj.entry("colorHex").or_insert_with(|| json!("#FFFFFF"));
    obj.entry("style").or_insert_with(|| json!({}));
    if let Some(style) = obj.get_mut("style").and_then(Value::as_object_mut) {
        let stroke = match layer.styles.as_deref().and_then(|s| s.stroke) {
            Some(s) => json!({
                "enabled": true,
                "color": hex_of(s.paint.color),
                "size": s.size,
                "position": match s.position {
                    StrokePos::Inside => "inside",
                    StrokePos::Center => "center",
                    StrokePos::Outside => "outside",
                },
                "blendMode": "normal",
                "opacity": s.paint.opacity as f64 / 100.0,
            }),
            None => json!({
                "enabled": false,
                "color": "#788000",
                "size": 25,
                "position": "outside",
                "blendMode": "normal",
                "opacity": 1.0,
            }),
        };
        style.insert("stroke".into(), stroke);
    }
    if layer.adjust.is_some() {
        let stack = obj.get("adjustment").cloned().unwrap_or_else(|| {
            json!({ "kind": "colorAdjust", "payload": {}, "enabledKinds": [], "strengths": {}, "processingOrder": [] })
        });
        let stack = stack_for(layer, stack);
        if stack.get("kind").and_then(Value::as_str).is_none() {
            warnings.push(format!("{}: коррекция не выражается в SSSP и пропущена", layer.name));
            obj.remove("adjustment");
        } else {
            obj.insert("adjustment".into(), stack);
        }
        obj.insert("type".into(), json!("adjustment"));
        obj.insert("imageDataBase64".into(), json!(""));
    } else {
        obj.insert("type".into(), json!("raster"));
        obj.insert("imageDataBase64".into(), json!(""));
    }
    meta
}

/// Записать документ как контейнер SSSP в sRGB. Возвращает замечания (что упрощено).
pub fn save(doc: &Document, path: &Path) -> Res<Vec<String>> {
    save_with_color(doc, path, paint_core::color::ColorSpace::Srgb)
}

/// Записать документ как контейнер SSSP в выбранном цветовом пространстве.
/// Для Display P3 пиксели слоёв переводятся в P3, а в корне ставится отметка
/// `grazysaiColorSpace` (при чтении GrazySAI вернёт их в sRGB).
pub fn save_with_color(doc: &Document, path: &Path, color: paint_core::color::ColorSpace) -> Res<Vec<String>> {
    let transform = paint_core::color::plan_space16(color)?;
    let mut warnings = Vec::new();
    // У нас снизу вверх; C3 — сверху вниз.
    let mut list: Vec<(&Layer, Vec<usize>)> = Vec::new();
    fn collect<'a>(layers: &'a [Layer], prefix: &[usize], out: &mut Vec<(&'a Layer, Vec<usize>)>, warnings: &mut Vec<String>) {
        for (i, layer) in layers.iter().enumerate() {
            let mut path = prefix.to_vec();
            path.push(i);
            if let Some(children) = &layer.children {
                warnings.push(format!("{}: папка в SSSP раскладывается плоско", layer.name));
                collect(children, &path, out, warnings);
            } else {
                out.push((layer, path));
            }
        }
    }
    collect(&doc.layers, &[], &mut list, &mut warnings);
    if doc.width > 32768 || doc.height > 32768 {
        return Err("холст больше 32768 — SSSP хранит плитки, но такой размер не поддержан".into());
    }

    let temporary = path.with_extension("sssp-writing");
    let _ = std::fs::remove_file(&temporary);
    let result = write_container(doc, &temporary, &mut list, &mut warnings, color, transform.as_ref());
    match result {
        Ok(()) => {
            std::fs::rename(&temporary, path)?;
            Ok(warnings)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&temporary);
            Err(e)
        }
    }
}

fn write_container(doc: &Document, path: &Path, layers: &mut [(&Layer, Vec<usize>)], warnings: &mut Vec<String>, color: paint_core::color::ColorSpace, transform: Option<&paint_core::color::Transform16>) -> Res<()> {
    let _ = std::fs::remove_file(path);
    let connection = Connection::open(path)?;
    // Файл пишется во временный путь и переименовывается после успешной записи, поэтому
    // журнал на диске не нужен: MEMORY-журнал убирает отдельные fsync на каждом шаге.
    connection.execute_batch(&format!(
        "PRAGMA application_id={APPLICATION_ID};\n\
         PRAGMA user_version={SCHEMA_VERSION};\n\
         PRAGMA journal_mode=MEMORY;\n\
         PRAGMA synchronous=OFF;"
    ))?;
    // Одна транзакция на весь файл: иначе каждый INSERT — отдельный fsync (на новом
    // документе с холстовой текстурой это давало несколько секунд ожидания).
    connection.execute_batch("BEGIN IMMEDIATE;")?;
    connection.execute_batch(
        "CREATE TABLE document(id INTEGER PRIMARY KEY CHECK(id=1),document_id TEXT NOT NULL);\n\
         CREATE TABLE heads(kind TEXT PRIMARY KEY CHECK(kind IN ('manual','automatic')),generation TEXT NOT NULL,saved_at REAL NOT NULL);\n\
         CREATE TABLE metadata(head TEXT NOT NULL REFERENCES heads(kind) ON DELETE CASCADE,scope TEXT NOT NULL,entity_id TEXT NOT NULL,json BLOB NOT NULL,PRIMARY KEY(head,scope,entity_id)) WITHOUT ROWID;\n\
         CREATE TABLE tile_payloads(version_id TEXT PRIMARY KEY,width INTEGER NOT NULL,height INTEGER NOT NULL,tile_size INTEGER NOT NULL,codec TEXT NOT NULL,data BLOB NOT NULL);\n\
         CREATE TABLE tile_refs(head TEXT NOT NULL REFERENCES heads(kind) ON DELETE CASCADE, layer_id TEXT NOT NULL, x INTEGER NOT NULL, y INTEGER NOT NULL, version_id TEXT NOT NULL REFERENCES tile_payloads(version_id), PRIMARY KEY(head,layer_id,x,y)) WITHOUT ROWID;\n\
         CREATE INDEX tile_refs_payload ON tile_refs(version_id);\n\
         CREATE TABLE resource_payloads(payload_id TEXT PRIMARY KEY,data BLOB NOT NULL);\n\
         CREATE TABLE resource_refs(head TEXT NOT NULL REFERENCES heads(kind) ON DELETE CASCADE,resource_id TEXT NOT NULL,payload_id TEXT NOT NULL REFERENCES resource_payloads(payload_id),PRIMARY KEY(head,resource_id)) WITHOUT ROWID;\n\
         CREATE INDEX resource_refs_payload ON resource_refs(payload_id);\n\
         CREATE TABLE previews(head TEXT PRIMARY KEY REFERENCES heads(kind) ON DELETE CASCADE,generation TEXT NOT NULL,data BLOB NOT NULL);\n\
         CREATE TABLE color_identity(head TEXT NOT NULL, layer_id TEXT NOT NULL, x INTEGER NOT NULL, y INTEGER NOT NULL, width INTEGER NOT NULL, height INTEGER NOT NULL, data BLOB NOT NULL, PRIMARY KEY(head,layer_id,x,y)) WITHOUT ROWID;"
    )?;
    let head = "manual";
    let document_id = doc
        .sssp_root
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.get("documentID").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(new_document_id);
    connection.execute("INSERT INTO document(id, document_id) VALUES(1, ?)", params![document_id.clone()])?;
    let saved_at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0);
    let generation = generation_now();
    connection.execute(
        "INSERT INTO heads(kind, generation, saved_at) VALUES(?, ?, ?)",
        params![head, &generation, saved_at],
    )?;

    // Корень: всё из прошлого JSON, кроме списков, которые пишем заново.
    let mut root: Map<String, Value> = doc
        .sssp_root
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default();
    root.remove("layers");
    root.remove("groups");
    root.remove("layerOrder");
    root.insert("formatName".into(), json!("sssp"));
    root.insert("formatVersion".into(), json!(1));
    root.insert("savedAt".into(), json!(iso_now()));
    root.entry("createdAt").or_insert_with(|| json!(iso_now()));
    root.entry("documentID").or_insert_with(|| json!(document_id.clone()));
    root.insert("canvasWidth".into(), json!(doc.width));
    root.insert("canvasHeight".into(), json!(doc.height));
    root.insert("canvasDPI".into(), json!((doc.resolution as f64 / 65536.0 * 2.54).round() as u32));
    if color == paint_core::color::ColorSpace::Srgb {
        root.remove("grazysaiColorSpace");
    } else {
        root.insert("grazysaiColorSpace".into(), json!(color.key()));
    }
    let existing_ct = root.get("canvasTexture");
    let ct = canvas_texture_to_json(existing_ct, doc.canvas_paper.as_ref());
    root.insert("canvasTexture".into(), ct);
    // Как C3: данные встроенной текстуры (`v1Texture.data`) выносим в resource-таблицу,
    // а в metadata оставляем ссылку `$ssspResource`.
    let mut canvas_resource: Option<(String, Vec<u8>)> = None;
    if let Some(v1tex) = root.get_mut("canvasTexture").and_then(|v| v.get_mut("v1Texture")).and_then(Value::as_object_mut) {
        if let Some(data) = v1tex.get("data").and_then(Value::as_str) {
            if let Ok(bytes) = BASE64.decode(data) {
                let rid = "canvasTexture/v1Texture/data".to_string();
                v1tex.insert("data".into(), json!({ "$ssspResource": rid }));
                canvas_resource = Some((rid, bytes));
            }
        }
    }

    let mut layer_values: Vec<Value> = Vec::new();
    let mut tile_rows: Vec<(String, u32, u32, Vec<u8>, u32, u32)> = Vec::new();
    let mut ids: Vec<String> = Vec::new();
    // C3: сверху вниз.
    for (index, (layer, _path)) in layers.iter().enumerate().rev() {
        let id = layer
            .sssp_meta
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|v| v.get("id").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| format!("g{:x}-{index}", layer.uid));
        let json = layer_json(layer, &id, warnings);
        if json.get("type").and_then(Value::as_str) == Some("adjustment") {
            if layer.adjust.as_ref().is_some_and(|a| matches!(a, Adjust::Invert | Adjust::Threshold(_))) {
                warnings.push(format!("{}: инверсия/порог не выражаются в SSSP и остаются только в .sai2", layer.name));
            }
        } else {
            write_tiles(doc, layer, &id, &mut tile_rows, warnings, transform)?;
        }
        ids.push(id);
        layer_values.push(json);
    }
    root.insert("layerOrder".into(), json!(ids));
    root.insert("activeLayerID".into(), json!(ids.first().cloned().unwrap_or_default()));

    let root_value = Value::Object(root);
    let mut entities: Vec<(&'static str, String, Value)> = Vec::new();
    for (key, value) in root_value.as_object().expect("object") {
        entities.push(("root", key.clone(), value.clone()));
    }
    for layer in layer_values {
        let id = layer.get("id").and_then(Value::as_str).unwrap_or("").to_string();
        entities.push(("layer", id, layer));
    }
    entities.push(("layout", "layers".into(), root_value.get("layerOrder").cloned().unwrap_or_else(|| json!([]))));
    entities.push(("layout", "groups".into(), json!([])));
    for (scope, entity, value) in entities {
        connection.execute(
            "INSERT INTO metadata(head, scope, entity_id, json) VALUES(?, ?, ?, ?)",
            params![head, scope, entity, serde_json::to_vec(&value)?],
        )?;
    }
    if let Some((rid, bytes)) = canvas_resource {
        let pid = format!("{rid}-payload");
        connection.execute(
            "INSERT INTO resource_payloads(payload_id, data) VALUES(?, ?)",
            params![&pid, &bytes],
        )?;
        connection.execute(
            "INSERT INTO resource_refs(head, resource_id, payload_id) VALUES(?, ?, ?)",
            params![head, &rid, &pid],
        )?;
    }
    for (index, (layer_id, x, y, bytes, w, h)) in tile_rows.iter().enumerate() {
        let version = format!("{layer_id}-{x}-{y}-{index}");
        let (payload, codec) = encode_tile(bytes);
        connection.execute(
            "INSERT INTO tile_payloads(version_id, width, height, tile_size, codec, data) VALUES(?, ?, ?, ?, ?, ?)",
            params![version, *w as i64, *h as i64, TILE_SIZE as i64, codec, payload],
        )?;
        connection.execute(
            "INSERT INTO tile_refs(head, layer_id, x, y, version_id) VALUES(?, ?, ?, ?, ?)",
            params![head, layer_id, *x as i64, *y as i64, version],
        )?;
    }
    // Миниатюра для обозревателя C3 и календаря главной: без неё файл в списке выглядит
    // пустым, а главной пришлось бы собирать слои. Сводим только холсты, которым хватает
    // памяти на один плоский кадр; огромные проекты остаются без превью.
    if doc.fits_flat() {
        let (w, h, rgba) = crate::preview::shrink((doc.width, doc.height, doc.flatten()), PREVIEW_SIDE);
        let png = paint_core::io::encode_png(w, h, &rgba)?;
        connection.execute(
            "INSERT INTO previews(head, generation, data) VALUES(?, ?, ?)",
            params![head, &generation, png],
        )?;
    }
    connection.execute_batch("COMMIT;")?;
    Ok(())
}

fn write_tiles(doc: &Document, layer: &Layer, layer_id: &str, out: &mut Vec<(String, u32, u32, Vec<u8>, u32, u32)>, warnings: &mut Vec<String>, transform: Option<&paint_core::color::Transform16>) -> Res<()> {
    if layer.children.is_some() {
        warnings.push(format!("{}: папка записана как пустой слой — вложенные слои не выгружены", layer.name));
    }
    let mut count = 0;
    let mut ty = 0;
    while ty * TILE_SIZE < doc.height {
        let mut tx = 0;
        while tx * TILE_SIZE < doc.width {
            let x = tx * TILE_SIZE;
            let y = ty * TILE_SIZE;
            let w = TILE_SIZE.min(doc.width - x);
            let h = TILE_SIZE.min(doc.height - y);
            let mut px = layer.pixels.read_rect(x as i32, y as i32, w as usize, h as usize);
            if let Some(t) = transform {
                paint_core::color::transform_px(&mut px, t)?;
            }
            if px.iter().any(|p| p[3] != 0) {
                let mut raw = Vec::with_capacity(w as usize * h as usize * 8);
                for p in &px {
                    let f = [
                        p[0] as f32 / ONE as f32,
                        p[1] as f32 / ONE as f32,
                        p[2] as f32 / ONE as f32,
                        p[3] as f32 / ONE as f32,
                    ];
                    for v in f {
                        raw.extend_from_slice(&f32_to_f16(v).to_le_bytes());
                    }
                }
                out.push((layer_id.to_string(), tx, ty, raw, w, h));
                count += 1;
            }
            tx += 1;
        }
        ty += 1;
    }
    if count == 0 {
        warnings.push(format!("{}: пустой слой без пикселей", layer.name));
    }
    Ok(())
}

fn encode_tile(raw: &[u8]) -> (Vec<u8>, &'static str) {
    let mut compressed = Vec::new();
    if let Ok(n) = lzfse_rust::encode_bytes(raw, &mut compressed) {
        if n > 0 && compressed.len() < raw.len() {
            return (compressed, "lzfse");
        }
    }
    (raw.to_vec(), "raw")
}

fn new_document_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{nanos:016x}-sssp-{:08x}", std::process::id())
}

/// ISO8601 UTC без внешних крейтов: «2026-12-04T12:34:56Z».
fn iso_now() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = seconds.div_euclid(86_400);
    let secs = seconds.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", secs / 3600, (secs / 60) % 60, secs % 60)
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
    let mant = bits & 0x7F_FFFF;
    if exp <= 0 {
        if exp < -10 {
            return sign;
        }
        let mant = (mant | 0x80_0000) >> (1 - exp);
        return sign | (mant >> 13) as u16;
    }
    if exp >= 31 {
        return sign | 0x7C00;
    }
    sign | ((exp as u32) << 10) as u16 | (mant >> 13) as u16
}

fn f16_to_f32(bits: u16) -> f32 {
    static TABLE: std::sync::OnceLock<Vec<f32>> = std::sync::OnceLock::new();
    let table = TABLE.get_or_init(|| (0..=u16::MAX).map(f16_to_f32_bits).collect());
    table[bits as usize]
}

fn f16_to_f32_bits(bits: u16) -> f32 {
    let sign = ((bits & 0x8000) as u32) << 16;
    let exp = (bits >> 10) & 0x1F;
    let mant = (bits & 0x3FF) as u32;
    let out = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let mut e = 127 - 15 + 1;
            let mut m = mant;
            while m & 0x400 == 0 {
                m <<= 1;
                e -= 1;
            }
            sign | ((e as u32) << 23) | ((m & 0x3FF) << 13)
        }
    } else if exp == 31 {
        sign | 0x7F80_0000 | (mant << 13)
    } else {
        sign | (((exp as u32) + 127 - 15) << 23) | (mant << 13)
    };
    f32::from_bits(out)
}

fn generation_now() -> String {
    // Поколение — номер сохранения; у нас его нет, берём время в микросекундах.
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_micros().to_string())
        .unwrap_or_else(|_| "1".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use paint_core::filters::HueSaturation;

    #[test]
    fn container_round_trip() {
        let dir = std::env::temp_dir().join(format!("gs-sssp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.sssp");
        let mut doc = Document::new(200, 120);
        doc.layers.clear();
        let mut raster = Layer::new("низ");
        let px = [from_rgba8([220, 40, 30, 255]); 16];
        raster.pixels.write_rect(10, 10, 4, 4, &px);
        let mut adjust = Layer::new("цвет");
        adjust.adjust = Some(Adjust::HueSaturation(HueSaturation { hue: 30, saturation: 20, luminance: 0, colorize: false }));
        doc.layers.push(raster);
        doc.layers.push(adjust);
        let notes = save(&doc, &path).expect("запись SSSP");
        assert!(notes.is_empty() || notes.iter().all(|n| !n.contains("не")));
        let loaded = load(&path).expect("чтение SSSP");
        assert_eq!(loaded.document.layers.len(), 2);
        assert_eq!(loaded.document.width, 200);
        assert!(matches!(loaded.document.layers[1].adjust, Some(Adjust::HueSaturation(_))));
        let mut copied = vec![[0u16; 4]; 16];
        let got = loaded.document.layers[0].pixels.read_rect(10, 10, 4, 4);
        copied.copy_from_slice(&got);
        assert_eq!(copied[0][3], 32768);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn c3_screen_adjustments_round_trip() {
        let mut cmyk = Layer::new("CMYK");
        cmyk.adjust = Some(Adjust::CmykScreenPrint(CmykScreen { dot_size: 12.0, angle: 15.0, cyan: 20.0, magenta: -10.0, yellow: 5.0, black: 30.0 }));
        let mut line = Layer::new("Line Art");
        line.adjust = Some(Adjust::LineArt(LineArt { intensity: 140.0, sharpness: 75.0, thickness: 9.0, shadows: 30.0, midtones: 40.0, highlights: 80.0, color: [17, 34, 51], blend: LineArtBlend::Screen }));
        let mut dots = Layer::new("Halftone");
        dots.adjust = Some(Adjust::Halftone(Halftone { size: 7.0, angle: 30.0, density: 62.0, contrast: 8.0, brightness: -3.0, jitter: 12.0, shape: HalftoneShape::Diamond, color: true, preserve_white: false, white: 4.0, black: 9.0 }));
        for layer in [&cmyk, &line, &dots] {
            let stack = stack_for(layer, json!({ "kind": "colorAdjust", "payload": {}, "enabledKinds": [], "strengths": {}, "processingOrder": [] }));
            let mut warnings = Vec::new();
            let (read, _) = adjust_from_c3(&stack, &mut warnings);
            match (layer.adjust.as_ref().unwrap(), read) {
                (Adjust::CmykScreenPrint(want), Adjust::CmykScreenPrint(got)) => assert_eq!(*want, got),
                (Adjust::LineArt(want), Adjust::LineArt(got)) => assert_eq!(*want, got),
                (Adjust::Halftone(want), Adjust::Halftone(got)) => assert_eq!(*want, got),
                _ => panic!("тип не совпал: {}", layer.name),
            }
        }
    }

    #[test]
    fn c3_screen_adjustments_file_round_trip() {
        let dir = std::env::temp_dir().join(format!("gs-sssp-fx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("fx.sssp");
        let mut doc = Document::new(64, 64);
        doc.layers.clear();
        let mut base = Layer::new("base");
        base.pixels.write_rect(0, 0, 64, 64, &[from_rgba8([128, 128, 128, 255]); 4096]);
        let mut cmyk = Layer::new("CMYK");
        cmyk.adjust = Some(Adjust::CmykScreenPrint(CmykScreen { dot_size: 12.0, angle: 15.0, cyan: 20.0, magenta: -10.0, yellow: 5.0, black: 30.0 }));
        let mut line = Layer::new("Line Art");
        line.adjust = Some(Adjust::LineArt(LineArt { intensity: 140.0, sharpness: 75.0, thickness: 9.0, shadows: 30.0, midtones: 40.0, highlights: 80.0, color: [17, 34, 51], blend: LineArtBlend::Screen }));
        let mut dots = Layer::new("Halftone");
        dots.adjust = Some(Adjust::Halftone(Halftone { size: 7.0, angle: 30.0, density: 62.0, contrast: 8.0, brightness: -3.0, jitter: 12.0, shape: HalftoneShape::Diamond, color: true, preserve_white: false, white: 4.0, black: 9.0 }));
        doc.layers.push(base);
        doc.layers.push(cmyk);
        doc.layers.push(line);
        doc.layers.push(dots);
        save(&doc, &path).expect("SSSP saved");
        let loaded = load(&path).expect("SSSP loaded");
        assert_eq!(loaded.document.layers.len(), 4);
        assert!(matches!(loaded.document.layers[1].adjust, Some(Adjust::CmykScreenPrint(_))));
        assert!(matches!(loaded.document.layers[2].adjust, Some(Adjust::LineArt(_))));
        assert!(matches!(loaded.document.layers[3].adjust, Some(Adjust::Halftone(_))));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn c3_chromatic_and_balance_round_trip() {
        let mut ca = Layer::new("CA");
        ca.adjust = Some(Adjust::ChromaticAberration(ChromaticAberration { strength: 42.0, edge_sharpen: 61.0, angle: -33.0, corner_boost: 77.0, dynamic_blur: 18.0 }));
        let mut cb = Layer::new("CB");
        cb.adjust = Some(Adjust::ColorBalance(ColorBalance {
            shadows: ColorBalanceZone { cyan_red: 12, magenta_green: -7, yellow_blue: 3 },
            midtones: ColorBalanceZone { cyan_red: -4, magenta_green: 9, yellow_blue: -2 },
            highlights: ColorBalanceZone { cyan_red: 5, magenta_green: 1, yellow_blue: -8 },
            preserve_luminosity: false,
            tolerance: 17,
        }));
        for layer in [&ca, &cb] {
            let stack = stack_for(layer, json!({ "kind": "colorAdjust", "payload": {}, "enabledKinds": [], "strengths": {}, "processingOrder": [] }));
            let mut warnings = Vec::new();
            let (read, _) = adjust_from_c3(&stack, &mut warnings);
            match (layer.adjust.as_ref().unwrap(), read) {
                (Adjust::ChromaticAberration(want), Adjust::ChromaticAberration(got)) => assert_eq!(*want, got),
                (Adjust::ColorBalance(want), Adjust::ColorBalance(got)) => assert_eq!(*want, got),
                _ => panic!("тип не совпал: {}", layer.name),
            }
        }
    }

    #[test]
    fn c3_details_round_trip_and_defaults() {
        let mut layer = Layer::new("Details");
        let want = Details { sharpness: 31.0, clarity: -22.0, dehaze: 12.0, structure: 48.0, center: -17.0, emboss: 63.0 };
        layer.adjust = Some(Adjust::Details(want));
        let stack = stack_for(&layer, json!({ "kind": "colorAdjust", "payload": {}, "enabledKinds": [], "strengths": {}, "processingOrder": [] }));
        assert_eq!(stack["kind"], "details");
        assert_eq!(stack["payload"]["mode"], "details");
        assert_eq!(stack["payload"]["details"]["sharpness"], 31.0);
        let mut warnings = Vec::new();
        match adjust_from_c3(&stack, &mut warnings).0 {
            Adjust::Details(got) => assert_eq!(got, want),
            other => panic!("тип не совпал: {other:?}"),
        }
        // payload без details — значения по нулям; файл без payload — значения по умолчанию C3.
        let zero = json!({ "kind": "details", "payload": { "mode": "details" } });
        match adjust_from_c3(&zero, &mut warnings).0 {
            Adjust::Details(got) => assert_eq!(got, Details { sharpness: 0.0, clarity: 0.0, dehaze: 0.0, structure: 0.0, center: 0.0, emboss: 0.0 }),
            other => panic!("тип не совпал: {other:?}"),
        }
        let bare = json!({ "kind": "details" });
        match adjust_from_c3(&bare, &mut warnings).0 {
            Adjust::Details(got) => assert_eq!(got, Details::default()),
            other => panic!("тип не совпал: {other:?}"),
        }
        // Недостающие/выходящие за диапазон поля.
        let partial = json!({ "kind": "details", "payload": { "details": { "clarity": 250.0 } } });
        match adjust_from_c3(&partial, &mut warnings).0 {
            Adjust::Details(got) => assert_eq!(got, Details { sharpness: 0.0, clarity: 100.0, dehaze: 0.0, structure: 0.0, center: 0.0, emboss: 0.0 }),
            other => panic!("тип не совпал: {other:?}"),
        }
    }

    #[test]
    fn c3_curves_round_trip() {
        let mut layer = Layer::new("Curves");
        let master = vec![CurvePoint::new(0.0, 0.0), CurvePoint::new(128.0 / 255.0, 178.0 / 255.0), CurvePoint::new(1.0, 1.0)];
        let r = vec![CurvePoint::new(0.0, 25.0 / 255.0), CurvePoint::new(1.0, 230.0 / 255.0)];
        let g = paint_core::curves::identity_points();
        let b = vec![CurvePoint::new(0.0, 1.0), CurvePoint::new(128.0 / 255.0, 128.0 / 255.0), CurvePoint::new(1.0, 0.0)];
        layer.adjust = Some(Adjust::Curves(Curves { master: master.clone(), per_channel: [r.clone(), g.clone(), b.clone()] }));
        let stack = stack_for(&layer, json!({ "kind": "colorAdjust", "payload": {}, "enabledKinds": [], "strengths": {}, "processingOrder": [] }));
        assert_eq!(stack["kind"], "curves");
        let cp = &stack["payload"]["curves"]["controlPoints"];
        assert_eq!(cp["rgb"].as_array().unwrap().len(), 3);
        assert_eq!(cp["r"].as_array().unwrap().len(), 2);
        assert_eq!(cp["g"].as_array().unwrap().len(), 2);
        assert_eq!(cp["b"].as_array().unwrap().len(), 3);
        let mut warnings = Vec::new();
        let (read, _) = adjust_from_c3(&stack, &mut warnings);
        match read {
            Adjust::Curves(got) => {
                assert_eq!(got.master, master);
                assert_eq!(got.per_channel[0], r);
                assert_eq!(got.per_channel[1], g);
                assert_eq!(got.per_channel[2], b);
            }
            other => panic!("тип не совпал: {other:?}"),
        }
        // Файл C3 без части каналов: недостающие — тождественные, узлы в шкале 0…255.
        let raw = json!({
            "kind": "curves",
            "payload": { "curves": { "controlPoints": {
                "rgb": [{ "x": 0, "y": 0 }, { "x": 128, "y": 180 }, { "x": 255, "y": 255 }],
                "r": [{ "x": 0, "y": 0 }, { "x": 255, "y": 255 }]
            } } },
            "enabledKinds": ["curves"], "strengths": { "curves": 1.0 }, "processingOrder": ["curves"]
        });
        let mut warnings = Vec::new();
        match adjust_from_c3(&raw, &mut warnings).0 {
            Adjust::Curves(c) => {
                assert_eq!(c.master.len(), 3);
                assert!((c.master[1].input - 128.0 / 255.0).abs() < 1e-6);
                assert!((c.master[1].output - 180.0 / 255.0).abs() < 1e-6);
                assert_eq!(c.per_channel[1], paint_core::curves::identity_points());
            }
            other => panic!("тип не совпал: {other:?}"),
        }
    }

    #[test]
    fn sssp_stroke_style_is_written() {
        let mut layer = Layer::new("stroke-test");
        layer.styles = Some(Box::new(paint_core::style::Styles {
            stroke: Some(Stroke { size: 9, position: StrokePos::Center, paint: Paint { color: [20, 140, 220], opacity: 64 } }),
            ..Default::default()
        }));
        let mut warnings = Vec::new();
        let v = layer_json(&layer, "7", &mut warnings);
        assert_eq!(v["style"]["stroke"]["enabled"], true);
        assert_eq!(v["style"]["stroke"]["size"], 9);
        assert_eq!(v["style"]["stroke"]["position"], "center");
        assert_eq!(v["style"]["stroke"]["color"], "#148CDC");
        assert!(warnings.is_empty());
    }

    #[test]
    #[ignore = "нужен настоящий файл: SSSP_SAMPLE=путь"]
    fn reads_real_sample() {
        let path = std::env::var("SSSP_SAMPLE").expect("SSSP_SAMPLE");
        let loaded = load(Path::new(&path)).expect("файл прочитан");
        assert!(loaded.document.width > 0);
        println!("слоёв: {}, замечаний: {}", loaded.document.layers.len(), loaded.warnings.len());
        for layer in &loaded.document.layers {
            println!("  {} adjust={:?} плиток={}", layer.name, layer.adjust.as_ref().map(|a| format!("{a:?}")), layer.pixels.tiles.len());
        }
        for warning in &loaded.warnings {
            println!("  ! {warning}");
        }
        let out = std::env::temp_dir().join(format!("gs-sssp-sample-{}.sssp", std::process::id()));
        save(&loaded.document, &out).expect("перезапись SSSP");
        let again = load(&out).expect("перечтение SSSP");
        assert_eq!(again.document.layers.len(), 2);
        assert!(again.document.layers[1].adjust.is_some());
        println!("перезаписано: {} байт", std::fs::metadata(&out).unwrap().len());
        std::fs::remove_file(out).ok();
    }
}

#[cfg(test)]
mod canvas_paper_format_tests {
    use super::*;
    use paint_core::curves::CurvePoint as P;
    use paint_core::paper::{default_curve, PaperColorMode, TexColorMode};
    use std::sync::Arc;

    fn sample_paper() -> Paper {
        let w = 4usize;
        let h = 4usize;
        let mut rgba = Vec::with_capacity(w * h * 4);
        for y in 0..h {
            for x in 0..w {
                rgba.extend_from_slice(&[(x * 60) as u8, (y * 60) as u8, ((x + y) * 30) as u8, 255]);
            }
        }
        let mut p = Paper::new("dgb01", 15, 140, 1);
        p.texture = Some(Arc::new(PaperTexture::from_rgba(w, h, &rgba).unwrap()));
        p.color_mode = PaperColorMode::XiaoP;
        p.rotation = 30.0;
        p.tex_color = TexColorMode::Original;
        p.curve = default_curve();
        p.curve.master = vec![P::new(0.0, 0.0), P::new(1.0 / 3.0, 0.25), P::new(2.0 / 3.0, 0.75), P::new(1.0, 1.0)];
        p.curve.per_channel[0] = vec![P::new(0.0, 0.1), P::new(0.33, 0.4), P::new(0.66, 0.7), P::new(1.0, 0.9)];
        p
    }

    #[test]
    fn c3_canvas_texture_roundtrip_and_resource_storage() {
        let p = sample_paper();
        let ct = canvas_texture_to_json(None, Some(&p));
        assert_eq!(ct["v1"]["enabled"], true);
        assert_eq!(ct["v1"]["preset"]["settings"]["scale"], 140.0);
        assert_eq!(ct["v1"]["preset"]["settings"]["rotation"], -30.0);
        assert_eq!(ct["v1"]["preset"]["settings"]["textureColorMode"], "original");
        assert_eq!(ct["v1"]["preset"]["settings"]["colorModeCurvePointsByChannel"]["rgb"].as_array().unwrap().len(), 4);
        let wrapped = json!({ "canvasTexture": ct });
        let back = canvas_paper_from_sssp(&wrapped).expect("разобран");
        assert_eq!(back.name, "dgb01");
        assert_eq!(back.scale, 140);
        assert!((back.rotation - 30.0).abs() < 1e-5);
        assert_eq!(back.tex_color, TexColorMode::Original);
        assert_eq!(back.color_mode, PaperColorMode::XiaoP);
        assert_eq!(back.curve.master.len(), 4);
        assert!((back.curve.master[1].output - 0.25).abs() < 0.02);
        assert_eq!(back.texture.as_ref().unwrap().to_rgba(), p.texture.as_ref().unwrap().to_rgba());

        let dir = std::env::temp_dir();
        let out = dir.join(format!("gs-canvas-paper-{}.sssp", std::process::id()));
        let mut doc = Document::new(64, 64);
        doc.canvas_paper = Some(p.clone());
        save(&doc, &out).expect("sssp сохранён");
        let loaded = load(&out).expect("sssp прочитан");
        let got = loaded.document.canvas_paper.as_ref().expect("холстовая текстура");
        assert_eq!(got.name, "dgb01");
        assert_eq!(got.scale, 140);
        assert!((got.rotation - 30.0).abs() < 1e-5);
        assert_eq!(got.texture.as_ref().unwrap().to_rgba(), p.texture.as_ref().unwrap().to_rgba());
        assert!(got.enabled);

        // Выключенная тумблером «Холст» текстура сохраняет параметры и состояние.
        let mut off = p.clone();
        off.enabled = false;
        let mut doc_off = Document::new(64, 64);
        doc_off.canvas_paper = Some(off);
        let out_off = dir.join(format!("gs-canvas-paper-off-{}.sssp", std::process::id()));
        save(&doc_off, &out_off).expect("sssp off сохранён");
        let loaded_off = load(&out_off).expect("sssp off прочитан");
        let got_off = loaded_off.document.canvas_paper.as_ref().expect("выключенная текстура");
        assert!(!got_off.enabled);
        assert_eq!(got_off.scale, 140);
        assert_eq!(got_off.texture.as_ref().unwrap().to_rgba(), p.texture.as_ref().unwrap().to_rgba());
        std::fs::remove_file(out_off).ok();

        // В контейнере данные текстуры лежат в resource-таблице, как пишет C3.
        let conn = Connection::open(&out).unwrap();
        let raw: Vec<u8> = conn
            .query_row("SELECT json FROM metadata WHERE scope='root' AND entity_id='canvasTexture'", [], |r| r.get(0))
            .unwrap();
        let v: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(v["v1Texture"]["data"]["$ssspResource"], "canvasTexture/v1Texture/data");
        let payload1: Vec<u8> = conn
            .query_row("SELECT data FROM resource_payloads WHERE payload_id='canvasTexture/v1Texture/data-payload'", [], |r| r.get(0))
            .unwrap();
        drop(conn);

        // Повторное сохранение после смены только параметров переиспользует v1Texture.
        let mut doc2 = loaded.document;
        if let Some(pp) = doc2.canvas_paper.as_mut() {
            pp.scale = 220;
        }
        let out2 = dir.join(format!("gs-canvas-paper-2-{}.sssp", std::process::id()));
        save(&doc2, &out2).expect("sssp#2 сохранён");
        let loaded2 = load(&out2).expect("sssp#2 прочитан");
        let got2 = loaded2.document.canvas_paper.as_ref().unwrap();
        assert_eq!(got2.scale, 220);
        assert_eq!(got2.texture.as_ref().unwrap().to_rgba(), p.texture.as_ref().unwrap().to_rgba());
        let conn2 = Connection::open(&out2).unwrap();
        let payload2: Vec<u8> = conn2
            .query_row("SELECT data FROM resource_payloads WHERE payload_id='canvasTexture/v1Texture/data-payload'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(payload1, payload2, "встроенная текстура должна переиспользоваться без перекодирования");
        drop(conn2);
        std::fs::remove_file(out).ok();
        std::fs::remove_file(out2).ok();
    }

    #[test]
    fn sssp_embeds_original_texture_bytes_without_reencode() {
        // Исходный PNG текстуры должен попасть в resource как есть: сохранение не строит
        // полноразмерную RGBA-картинку и не перекодирует её.
        let mut rgba = Vec::with_capacity(4 * 4 * 4);
        for y in 0..4u32 {
            for x in 0..4u32 {
                rgba.extend_from_slice(&[(x * 60) as u8, (y * 60) as u8, ((x + y) * 30) as u8, 255]);
            }
        }
        let png = paint_core::io::encode_png(4, 4, &rgba).unwrap();
        let mut p = Paper::new("dgb01", 15, 100, 0);
        let tex = Arc::new(PaperTexture::from_rgba(4, 4, &rgba).unwrap());
        paint_core::paper::remember_source_bytes(&tex, png.clone());
        p.texture = Some(tex);
        p.color_mode = PaperColorMode::XiaoP;
        let mut doc = Document::new(64, 64);
        doc.canvas_paper = Some(p);
        let out = std::env::temp_dir().join(format!("gs-canvas-paper-src-{}.sssp", std::process::id()));
        save(&doc, &out).expect("sssp сохранён");
        let conn = Connection::open(&out).unwrap();
        let payload: Vec<u8> = conn
            .query_row("SELECT data FROM resource_payloads WHERE payload_id='canvasTexture/v1Texture/data-payload'", [], |r| r.get(0))
            .unwrap();
        drop(conn);
        assert_eq!(payload, png, "исходные байты текстуры не должны перекодироваться");
        std::fs::remove_file(out).ok();
    }

    #[test]
    fn sai2_gscp_keeps_canvas_paper_and_embedded_texture() {
        let p = sample_paper();
        let mut doc = Document::new(64, 64);
        doc.canvas_paper = Some(p.clone());
        doc.layers = vec![Layer::new("Слой 1")];
        let out = std::env::temp_dir().join(format!("gs-canvas-paper-{}.sai2", std::process::id()));
        crate::sai2_write::save(&doc, &out).expect("sai2 сохранён");
        let loaded = crate::sai2_doc::load(&out).expect("sai2 прочитан");
        let got = loaded.document.canvas_paper.as_ref().expect("gscp прочитан");
        assert_eq!(got.name, "dgb01");
        assert_eq!(got.scale, 140);
        assert!((got.rotation - 30.0).abs() < 1e-5);
        assert_eq!(got.tex_color, TexColorMode::Original);
        assert_eq!(got.texture.as_ref().unwrap().to_rgba(), p.texture.as_ref().unwrap().to_rgba());
        std::fs::remove_file(out).ok();
    }
}
