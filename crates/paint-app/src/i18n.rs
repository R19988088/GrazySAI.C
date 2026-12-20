//! Языки интерфейса. Исходные подписи в коде — русские; они же ключи переводов.
//!
//! `tr("Слой")` возвращает подпись на выбранном языке, `trf("Холст {0}×{1}", &[&w, &h])` —
//! то же с подстановкой. Переводы лежат в `lang/<код>.txt` строками `ключ = перевод`
//! (`#` — комментарий, `\n` — перенос строки). Нет перевода — берётся английский, нет и его —
//! русский ключ. Тест `every_key_is_translated` проверяет, что все ключи из кода переведены
//! во всех файлах.
//!
//! Японскому, китайскому и корейскому нужен шрифт с иероглифами: встроенные шрифты egui их
//! не содержат, поэтому `install_fonts` подгружает системный (Noto CJK, Yu Gothic, Microsoft
//! YaHei, Malgun Gothic…).

use eframe::egui;
use std::collections::HashMap;
use std::fmt::Display;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

/// Код, название на самом языке, файл переводов (`None` — русский, язык ключей).
pub const LANGS: [(&str, &str, Option<&str>); 10] = [
    ("en", "English", Some(include_str!("../lang/en.txt"))),
    ("ru", "Русский", None),
    ("uk", "Українська", Some(include_str!("../lang/uk.txt"))),
    ("de", "Deutsch", Some(include_str!("../lang/de.txt"))),
    ("fr", "Français", Some(include_str!("../lang/fr.txt"))),
    ("es", "Español", Some(include_str!("../lang/es.txt"))),
    ("pt", "Português (Brasil)", Some(include_str!("../lang/pt.txt"))),
    ("ja", "日本語", Some(include_str!("../lang/ja.txt"))),
    ("zh", "简体中文", Some(include_str!("../lang/zh.txt"))),
    ("ko", "한국어", Some(include_str!("../lang/ko.txt"))),
];

const EN: usize = 0;
const RU: usize = 1;

static CURRENT: AtomicUsize = AtomicUsize::new(EN);

type Table = HashMap<&'static str, &'static str>;

fn tables() -> &'static Vec<Table> {
    static T: OnceLock<Vec<Table>> = OnceLock::new();
    T.get_or_init(|| LANGS.iter().map(|(_, _, text)| text.map(parse).unwrap_or_default()).collect())
}

/// Разобрать файл переводов. Строки с `\n` хранятся один раз на всё время работы.
fn parse(text: &'static str) -> Table {
    let mut t = Table::new();
    for line in text.lines() {
        if line.trim_start().starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once(" = ") else { continue };
        t.insert(unescape(k.trim()), unescape(v.trim()));
    }
    t
}

fn unescape(s: &'static str) -> &'static str {
    if s.contains("\\n") {
        Box::leak(s.replace("\\n", "\n").into_boxed_str())
    } else {
        s
    }
}

/// Выбранный язык (индекс в `LANGS`).
pub fn current() -> usize {
    CURRENT.load(Ordering::Relaxed)
}

pub fn code() -> &'static str {
    LANGS[current()].0
}

/// Тесты, которые переключают язык (он общий на программу), идут по очереди под этим замком:
/// иначе один тест сбивает язык другому.
#[cfg(test)]
pub(crate) static TEST_LANG: std::sync::Mutex<()> = std::sync::Mutex::new(());

pub fn set(code: &str) {
    if let Some(i) = LANGS.iter().position(|(c, _, _)| *c == code) {
        CURRENT.store(i, Ordering::Relaxed);
    }
}

/// Язык системы, если он есть среди наших; иначе английский.
pub fn system() -> &'static str {
    let tag = system_locale().unwrap_or_default().to_lowercase();
    let primary = tag.split(['-', '_', '.', '@']).next().unwrap_or("");
    // белорусский и казахский интерфейс чаще читают по-русски
    let primary = match primary {
        "be" | "kk" => "ru",
        p => p,
    };
    LANGS.iter().find(|(c, _, _)| *c == primary).map_or("en", |(c, _, _)| c)
}

#[cfg(windows)]
fn system_locale() -> Option<String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetUserDefaultUILanguage() -> u16;
    }
    // Язык интерфейса Windows, а не региональный формат: иначе при русском формате
    // даты/чисел и китайском интерфейсе программа открывалась по-русски.
    let langid = unsafe { GetUserDefaultUILanguage() };
    let primary = langid & 0x03ff;
    let code = match primary {
        0x04 => "zh",
        0x07 => "de",
        0x09 => "en",
        0x0a => "es",
        0x0c => "fr",
        0x11 => "ja",
        0x12 => "ko",
        0x16 => "pt",
        0x19 => "ru",
        0x22 => "uk",
        // белорусский и казахский интерфейс чаще читают по-русски
        0x23 | 0x3f => "ru",
        _ => "en",
    };
    Some(code.into())
}

#[cfg(target_os = "macos")]
fn system_locale() -> Option<String> {
    // Finder запускает приложение без LANG, поэтому язык берём у системы.
    use objc2_foundation::NSLocale;
    // SAFETY: NSLocale — обычный объект Foundation, главный поток не обязателен.
    let locale = unsafe { NSLocale::currentLocale() };
    // SAFETY: languageCode — обычный геттер.
    let code = unsafe { locale.languageCode() };
    Some(code.to_string())
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn system_locale() -> Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG", "LANGUAGE"]
        .iter()
        .filter_map(|v| std::env::var(v).ok())
        .find(|v| !v.is_empty() && v != "C" && v != "POSIX")
}

/// Подпись на выбранном языке. Пробелы в начале (отступ в панели) сохраняются.
pub fn tr(key: &'static str) -> &'static str {
    let lang = current();
    if lang == RU {
        return key;
    }
    let body = key.trim_start();
    let found = |l: usize| tables()[l].get(body).copied();
    let Some(text) = found(lang).or_else(|| found(EN)) else { return key };
    let indent = &key[..key.len() - body.len()];
    if indent.is_empty() {
        return text;
    }
    static INDENTED: OnceLock<Mutex<HashMap<(usize, &'static str), &'static str>>> = OnceLock::new();
    let mut cache = INDENTED.get_or_init(Default::default).lock().unwrap();
    cache.entry((lang, key)).or_insert_with(|| Box::leak(format!("{indent}{text}").into_boxed_str()))
}

/// Подпись для строки, полученной во время работы (например, ошибки инструмента).
/// В отличие от [`tr`], принимает `&str`, а не только `&'static str`.
pub fn tr_any(key: &str) -> String {
    let lang = current();
    if lang == RU {
        return key.to_string();
    }
    let found = |l: usize| tables()[l].get(key).copied();
    found(lang).or_else(|| found(EN)).unwrap_or(key).to_string()
}

/// Подпись с подстановкой `{0}`, `{1}`… (порядок в переводе может быть другим).
pub fn trf(key: &'static str, args: &[&dyn Display]) -> String {
    let mut s = tr(key).to_string();
    for (i, a) in args.iter().enumerate() {
        s = s.replace(&format!("{{{i}}}"), &a.to_string());
    }
    s
}

/// Подгрузить системный шрифт с иероглифами для выбранного языка (или для любого, если
/// язык не азиатский — чтобы имена слоёв из японских файлов не были квадратиками).
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    #[cfg(target_os = "macos")]
    {
        macos_fonts(&mut fonts);
    }
    #[cfg(not(target_os = "macos"))]
    {
        if let Some((data, index)) = cjk_font(code()) {
            let mut fd = egui::FontData::from_owned(data);
            fd.index = index;
            // Иероглифы крупнее и плотнее светлой латиницы интерфейса — чуть уменьшаем.
            let scale = std::env::var("PAINT_CJK_SCALE").ok().and_then(|v| v.parse().ok()).unwrap_or(CJK_SCALE);
            fd.tweak = egui::FontTweak { scale, ..Default::default() };
            fonts.font_data.insert("cjk".into(), fd);
            for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                fonts.families.entry(family).or_default().push("cjk".into());
            }
        }
    }
    // значки пунктов меню (Phosphor) — после остальных шрифтов: их знаки в своей области Юникода
    fonts.font_data.insert("phosphor".into(), egui_phosphor::Variant::Regular.font_data());
    fonts.families.entry(egui::FontFamily::Proportional).or_default().push("phosphor".into());
    ctx.set_fonts(fonts);
}

#[cfg(not(target_os = "macos"))]
const CJK_SCALE: f32 = 0.94;

/// macOS: the interface uses the system fonts instead of egui's bundled Ubuntu Light / Hack:
/// San Francisco (`SFNS.ttf`, with Helvetica as a fallback) for Latin, Hiragino Sans GB (or
/// Hiragino Kaku Gothic / Apple SD Gothic Neo by language) for hieroglyphs, SF Mono for code.
#[cfg(target_os = "macos")]
fn macos_fonts(fonts: &mut egui::FontDefinitions) {
    let mut proportional: Vec<String> = Vec::new();
    if let Some((data, index)) = mac_font(&[("SFNS.ttf", 0), ("Helvetica.ttc", 0), ("HelveticaNeue.ttc", 0)]) {
        fonts.font_data.insert("system".into(), mac_font_data(data, index, 1.0));
        proportional.push("system".into());
    }
    if let Some((data, index)) = cjk_font(code()) {
        fonts.font_data.insert("cjk".into(), mac_font_data(data, index, 0.96));
        proportional.push("cjk".into());
    }
    if !proportional.is_empty() {
        if let Some(cjk) = proportional.iter().find(|n| *n == "cjk").cloned() {
            // A family with only the CJK font: menu titles use it so that the Latin shortcut
            // hint "文件(F)" comes from the same font with the same height as the hieroglyphs.
            fonts.families.insert(egui::FontFamily::Name("cjk".into()), vec![cjk]);
        }
        fonts.families.insert(egui::FontFamily::Proportional, proportional);
    }
    let mut monospace: Vec<String> = Vec::new();
    if let Some((data, index)) = mac_font(&[("SFNSMono.ttf", 0), ("Menlo.ttc", 0), ("Courier.ttc", 0)]) {
        fonts.font_data.insert("mono".into(), mac_font_data(data, index, 1.0));
        monospace.push("mono".into());
    }
    if fonts.font_data.contains_key("cjk") {
        monospace.push("cjk".into());
    }
    if !monospace.is_empty() {
        fonts.families.insert(egui::FontFamily::Monospace, monospace);
    }
}


/// Zero the `lineGap` field of the font's `hhea` table (offset 8 of the table). Handles both
/// single fonts and collections (`.ttc`), where `index` selects the face.
#[cfg(target_os = "macos")]
fn reset_line_gap(data: &mut [u8], index: u32) {
    let Some(sfnt) = sfnt_offset(data, index) else { return };
    let Some(num_tables) = read_u16(data, sfnt + 4) else { return };
    for i in 0..num_tables as usize {
        let rec = sfnt + 12 + i * 16;
        if data.get(rec..rec + 4) != Some(b"hhea") {
            continue;
        }
        let Some(offset) = read_u32(data, rec + 8) else { return };
        let at = offset as usize + 8; // version(4) + ascender(2) + descender(2)
        if at + 2 <= data.len() {
            data[at] = 0;
            data[at + 1] = 0;
        }
        return;
    }
}

#[cfg(target_os = "macos")]
fn sfnt_offset(data: &[u8], index: u32) -> Option<usize> {
    if data.starts_with(b"ttcf") {
        let count = read_u32(data, 8)? as usize;
        let i = index as usize;
        if i >= count {
            return None;
        }
        Some(read_u32(data, 12 + i * 4)? as usize)
    } else {
        Some(0)
    }
}

#[cfg(target_os = "macos")]
fn read_u16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*data.get(at)?, *data.get(at + 1)?]))
}

#[cfg(target_os = "macos")]
fn read_u32(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes([*data.get(at)?, *data.get(at + 1)?, *data.get(at + 2)?, *data.get(at + 3)?]))
}

#[cfg(target_os = "macos")]
fn mac_font_data(mut data: Vec<u8>, index: u32, scale: f32) -> egui::FontData {
    // Hiragino (and the other Asian system fonts) carry hhea lineGap = 500/1000. egui adds the
    // line gap to every line box, so a 13 pt label occupies 19.5 pt and, once the button centres
    // that box, the ink sits at the top of the button. The gap is a hinting aid, not part of the
    // glyph: clear it so the line box matches the font's ascent + descent.
    reset_line_gap(&mut data, index);
    let mut fd = egui::FontData::from_owned(data);
    fd.index = index;
    fd.tweak = egui::FontTweak { scale, ..Default::default() };
    fd
}

/// A system font file by name from the macOS font directories; only a file that parses as a
/// TrueType/OpenType face with that collection index is accepted.
#[cfg(target_os = "macos")]
fn mac_font(names: &[(&str, u32)]) -> Option<(Vec<u8>, u32)> {
    let mut dirs: Vec<std::path::PathBuf> = vec![
        "/System/Library/Fonts".into(),
        "/System/Library/Fonts/Supplemental".into(),
        "/Library/Fonts".into(),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(std::path::PathBuf::from(home).join("Library/Fonts"));
    }
    for (name, index) in names {
        for dir in &dirs {
            let path = dir.join(*name);
            let Ok(data) = std::fs::read(&path) else { continue };
            if ttf_parser::Face::parse(&data, *index).is_ok() {
                return Some((data, *index));
            }
        }
    }
    None
}

/// macOS CJK font by interface language. Hiragino Sans GB covers simplified Chinese, Hiragino
/// Kaku Gothic covers Japanese, Apple SD Gothic Neo covers Korean; Arial Unicode is the last
/// resort and ships with every macOS.
#[cfg(target_os = "macos")]
fn cjk_font(lang: &str) -> Option<(Vec<u8>, u32)> {
    match lang {
        "zh" => mac_font(&[("Hiragino Sans GB.ttc", 0), ("STHeiti Light.ttc", 1), ("Arial Unicode.ttf", 0)]),
        "ko" => mac_font(&[("AppleSDGothicNeo.ttc", 0), ("Arial Unicode.ttf", 0)]),
        "ja" => mac_font(&[("ヒラギノ角ゴシック W3.ttc", 0), ("ヒラギノ丸ゴ ProN W4.ttc", 0), ("Hiragino Sans GB.ttc", 0), ("Arial Unicode.ttf", 0)]),
        _ => mac_font(&[("Hiragino Sans GB.ttc", 0), ("STHeiti Light.ttc", 0), ("Arial Unicode.ttf", 0)]),
    }
}

/// Файл шрифта и номер начертания в коллекции `.ttc`. Берём светлые начертания: шрифт
/// интерфейса (Ubuntu Light) тонкий, обычные иероглифы рядом с ним выглядят жирно.
#[cfg(not(target_os = "macos"))]
fn cjk_font(lang: &str) -> Option<(Vec<u8>, u32)> {
    // В NotoSansCJK.ttc начертания идут JP, KR, SC, TC, HK — порядок важен для вида иероглифов.
    let noto = match lang {
        "ko" => 1,
        "zh" => 2,
        _ => 0,
    };
    let mut candidates: Vec<(String, u32)> = Vec::new();
    if cfg!(windows) {
        let dir = std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into()) + "\\Fonts\\";
        let names: &[&str] = match lang {
            "zh" => &["msyhl.ttc", "msyh.ttc", "simsun.ttc", "YuGothR.ttc", "malgun.ttf"],
            "ko" => &["malgunsl.ttf", "malgun.ttf", "gulim.ttc", "msyh.ttc", "YuGothR.ttc"],
            _ => &["YuGothL.ttc", "YuGothR.ttc", "YuGothM.ttc", "meiryo.ttc", "msgothic.ttc", "msyh.ttc", "malgun.ttf"],
        };
        candidates.extend(names.iter().map(|n| (format!("{dir}{n}"), 0)));
    } else {
        let weight = std::env::var("PAINT_CJK_WEIGHT").unwrap_or_else(|_| "Light".into());
        for w in [weight.as_str(), "Light", "DemiLight", "Regular"] {
            for d in ["/usr/share/fonts/opentype/noto", "/usr/share/fonts/noto-cjk", "/usr/share/fonts/google-noto-cjk", "/usr/share/fonts/noto"] {
                candidates.push((format!("{d}/NotoSansCJK-{w}.ttc"), noto));
            }
        }
        candidates.push(("/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf".into(), 0));
        // что подскажет fontconfig
        let pattern = match lang {
            "zh" => ":lang=zh-cn",
            "ko" => ":lang=ko",
            _ => ":lang=ja",
        };
        if let Ok(out) = std::process::Command::new("fc-match").args(["-f", "%{file}\n%{index}", pattern]).output() {
            let text = String::from_utf8_lossy(&out.stdout).to_string();
            let mut it = text.lines();
            if let (Some(f), i) = (it.next(), it.next().and_then(|i| i.parse().ok()).unwrap_or(0)) {
                candidates.push((f.to_string(), i));
            }
        }
    }
    candidates.into_iter().find_map(|(p, i)| std::fs::read(p).ok().map(|d| (d, i)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Все строки с кириллицей в коде приложения — это ключи (кроме комментариев, тестов и
    /// вывода в терминал). Так тест ловит и подписи, которые переводятся при показе: режимы,
    /// кисти, действия клавиш.
    fn keys_in_code() -> Vec<String> {
        // рисовалка, мастерская и общая библиотека кистей: переводы у них одни (модуль тот же)
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/..");
        let dirs = ["paint-app/src", "paint-studio/src", "paint-brush/src", "paint-convert/src"].map(|d| format!("{root}/{d}"));
        let mut keys = Vec::new();
        for e in dirs.iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten() {
            let path = e.unwrap().path();
            // подпапки (например, src/bin с отдельной утилитой) — не исходники этого модуля
            if !path.is_file() {
                continue;
            }
            // отчёт самопроверки — для разработчика, по-русски и по-английски сразу, без перевода
            if path.ends_with("i18n.rs") || path.ends_with("self_test.rs") {
                continue;
            }
            // служебные файлы распакованного архива macOS (`._имя.rs`) — не исходники
            if path.file_name().is_some_and(|n| n.to_string_lossy().starts_with("._")) {
                continue;
            }
            let src = std::fs::read_to_string(path).unwrap();
            let src = src.split("#[cfg(test)]").next().unwrap();
            for line in src.lines() {
                let code = line.trim_start();
                if code.starts_with("//") || code.starts_with("#[") || code.starts_with("eprintln!") || code.contains("eprintln!(\"") || line.ends_with("// не перевод") {
                    continue;
                }
                let mut rest = line;
                while let Some(a) = rest.find('"') {
                    if rest[..a].contains("//") {
                        break;
                    }
                    let body = &rest[a + 1..];
                    let Some(b) = body.find('"') else { break };
                    let lit = &body[..b];
                    if lit.chars().any(|c| ('а'..='я').contains(&c.to_lowercase().next().unwrap()) || c == 'ё') {
                        keys.push(lit.trim_start().to_string());
                    }
                    rest = &body[b + 1..];
                }
            }
        }
        keys.sort();
        keys.dedup();
        keys
    }

    fn placeholders(s: &str) -> Vec<String> {
        let mut v: Vec<String> = (0..10).map(|i| format!("{{{i}}}")).filter(|p| s.contains(p.as_str())).collect();
        v.sort();
        v
    }

    #[test]
    fn every_key_is_translated() {
        let keys = keys_in_code();
        assert!(keys.len() > 200, "ключей мало: {}", keys.len());
        let mut problems = Vec::new();
        for (l, (code, _, text)) in LANGS.iter().enumerate() {
            if text.is_none() {
                continue;
            }
            let t = &tables()[l];
            for k in &keys {
                let k = unescape(Box::leak(k.clone().into_boxed_str()));
                match t.get(k) {
                    None => problems.push(format!("{code}: нет перевода «{k}»")),
                    Some(v) if placeholders(v) != placeholders(k) => {
                        problems.push(format!("{code}: подстановки не совпадают «{k}» → «{v}»"))
                    }
                    _ => {}
                }
            }
            for k in t.keys() {
                if !keys.iter().any(|x| unescape(Box::leak(x.clone().into_boxed_str())) == *k) {
                    problems.push(format!("{code}: лишний ключ «{k}»"));
                }
            }
        }
        assert!(problems.is_empty(), "{} проблем:\n{}", problems.len(), problems.join("\n"));
    }

    #[test]
    fn indent_and_substitution() {
        let _lang = TEST_LANG.lock().unwrap_or_else(|e| e.into_inner());
        set("en");
        assert_eq!(tr("Кисть"), "Brush");
        assert_eq!(tr("   Ширина"), "   Width");
        assert_eq!(trf("Сохранено: {0}; упрощено: {1}", &[&10, &20]), "Saved: 10; simplified: 20");
        set("ru");
        assert_eq!(trf("Сохранено: {0}; упрощено: {1}", &[&10, &20]), "Сохранено: 10; упрощено: 20");
        set("en");
    }
}
