//! Photoshop PSD (версия 1, RGB, 8 бит на канал): запись и чтение слоёв.
//!
//! Пишутся: слои с именами (`luni` — юникод), непрозрачность, видимость, прикрепление, режимы
//! наложения, папки (`lsct`), сведённая картинка. Каналы сжаты PackBits построчно.
//! Читаются те же сведения, а ещё 16 и 32 бита (32 приводятся к 16), оттенки серого, сжатие ZIP
//! и маски слоя; если слоёв нет — сведённая картинка становится одним слоем.

use paint_core::blend::BlendMode;
use paint_core::pixel::to_rgba8;
use paint_core::tile::ColorMap;
use paint_core::{Document, Layer};
use std::path::Path;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

fn psd_key(mode: BlendMode) -> &'static [u8; 4] {
    use BlendMode::*;
    match mode {
        Normal => b"norm",
        Multiply => b"mul ",
        Screen => b"scrn",
        Overlay => b"over",
        Darken => b"dark",
        Lighten => b"lite",
        ColorDodge | Dodge => b"div ",
        ColorBurn | Burn => b"idiv",
        LinearDodge | Shine => b"lddg",
        LinearBurn | Shade => b"lbrn",
        HardLight => b"hLit",
        SoftLight => b"sLit",
        Difference => b"diff",
        Exclusion => b"smud",
        Subtract => b"fsub",
        Divide => b"fdiv",
        DarkerColor => b"dkCl",
        LighterColor => b"lgCl",
        VividLight | BurnDodge => b"vLit",
        LinearLight | ShadeShine => b"lLit",
        PinLight => b"pLit",
        HardMix => b"hMix",
    }
}

fn mode_of(key: &[u8]) -> BlendMode {
    use BlendMode::*;
    match key {
        b"mul " => Multiply,
        b"scrn" => Screen,
        b"over" => Overlay,
        b"dark" => Darken,
        b"lite" => Lighten,
        b"div " => ColorDodge,
        b"idiv" => ColorBurn,
        b"lddg" => LinearDodge,
        b"lbrn" => LinearBurn,
        b"hLit" => HardLight,
        b"sLit" => SoftLight,
        b"diff" => Difference,
        b"smud" => Exclusion,
        b"fsub" => Subtract,
        b"fdiv" => Divide,
        b"dkCl" => DarkerColor,
        b"lgCl" => LighterColor,
        b"vLit" => VividLight,
        b"lLit" => LinearLight,
        b"pLit" => PinLight,
        b"hMix" => HardMix,
        _ => Normal,
    }
}

/// PackBits одной строки.
fn packbits(row: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < row.len() {
        // повтор
        let mut run = 1;
        while i + run < row.len() && run < 128 && row[i + run] == row[i] {
            run += 1;
        }
        if run >= 2 {
            out.push((1i32 - run as i32) as i8 as u8);
            out.push(row[i]);
            i += run;
            continue;
        }
        // буквально, пока не начнётся повтор
        let start = i;
        while i < row.len() && i - start < 128 {
            if i + 1 < row.len() && row[i] == row[i + 1] && (i + 2 >= row.len() || row[i + 1] == row[i + 2]) {
                break;
            }
            i += 1;
        }
        out.push((i - start - 1) as u8);
        out.extend_from_slice(&row[start..i]);
    }
    out
}

pub(crate) fn unpackbits(data: &[u8], len: usize) -> Res<Vec<u8>> {
    let mut out = Vec::with_capacity(len);
    let mut i = 0;
    while out.len() < len && i < data.len() {
        let n = data[i] as i8;
        i += 1;
        if n >= 0 {
            let k = n as usize + 1;
            out.extend_from_slice(data.get(i..i + k).ok_or("PSD: обрыв PackBits")?);
            i += k;
        } else if n != -128 {
            let k = (1 - n as i32) as usize;
            let v = *data.get(i).ok_or("PSD: обрыв PackBits")?;
            out.extend(std::iter::repeat_n(v, k));
            i += 1;
        }
    }
    out.resize(len, 0);
    Ok(out)
}

/// Каналы прямоугольника (RGBA по 8 бит) в виде плоскостей, сжатые PackBits: [A, R, G, B].
/// `big` — PSB: длины строк по 4 байта (у PSD — по 2).
fn encode_planes(rgba: &[u8], w: usize, h: usize, order: &[usize], big: bool) -> Vec<Vec<u8>> {
    order.iter().map(|&c| encode_plane(w, h, |x, y| rgba[(y * w + x) * 4 + c], big)).collect()
}

/// Один канал `w`×`h`, сжатый PackBits построчно: сжатие, длины строк, строки.
fn encode_plane(w: usize, h: usize, at: impl Fn(usize, usize) -> u8, big: bool) -> Vec<u8> {
    let rows: Vec<Vec<u8>> = (0..h).map(|y| packbits(&(0..w).map(|x| at(x, y)).collect::<Vec<_>>())).collect();
    let mut out = Vec::new();
    out.extend(1u16.to_be_bytes());
    for r in &rows {
        if big {
            out.extend((r.len() as u32).to_be_bytes());
        } else {
            out.extend((r.len() as u16).to_be_bytes());
        }
    }
    for r in rows {
        out.extend(r);
    }
    out
}

/// Один канал по 16 бит: сжатие 3 (ZIP с предсказанием, как пишет Photoshop) — в каждой строке
/// разности соседних отсчётов, затем zlib на весь канал.
fn encode_plane16(w: usize, h: usize, at: impl Fn(usize, usize) -> u16) -> Vec<u8> {
    let mut raw = Vec::with_capacity(w * h * 2);
    for y in 0..h {
        let mut prev = 0u16;
        for x in 0..w {
            let v = at(x, y);
            raw.extend(v.wrapping_sub(prev).to_be_bytes());
            prev = v;
        }
    }
    let mut out = 3u16.to_be_bytes().to_vec();
    out.extend(miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6));
    out
}

/// Пиксели слоя в рамке содержимого по 16 бит: (лево, верх, ширина, высота, RGBA прямой).
fn layer_rgba16(px: &ColorMap) -> (i32, i32, usize, usize, Vec<u16>) {
    let Some((x0, y0, x1, y1)) = paint_core::selection::content_bounds(px) else { return (0, 0, 0, 0, Vec::new()) };
    let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let mut out = vec![0u16; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            out[(y * w + x) * 4..][..4].copy_from_slice(&paint_core::pixel::to_rgba16(px.get(x0 + x as i32, y0 + y as i32)));
        }
    }
    (x0, y0, w, h, out)
}

/// Пиксели слоя в рамке содержимого: (лево, верх, ширина, высота, RGBA прямой).
pub(crate) fn layer_rgba(px: &ColorMap) -> (i32, i32, usize, usize, Vec<u8>) {
    let Some((x0, y0, x1, y1)) = paint_core::selection::content_bounds(px) else { return (0, 0, 0, 0, Vec::new()) };
    let (w, h) = ((x1 - x0) as usize, (y1 - y0) as usize);
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            out[(y * w + x) * 4..][..4].copy_from_slice(&to_rgba8(px.get(x0 + x as i32, y0 + y as i32)));
        }
    }
    (x0, y0, w, h, out)
}

struct Record {
    rect: [i32; 4],
    channels: Vec<(i16, Vec<u8>)>,
    key: [u8; 4],
    opacity: u8,
    clipping: bool,
    visible: bool,
    name: String,
    /// `lsct`: 0 — обычный слой, 1 — открытая папка, 2 — закрытая, 3 — граница папки.
    section: u32,
    /// Маска слоя на весь холст (её канал — −2 в `channels`).
    mask: Option<[i32; 4]>,
    /// Свои блоки GrazySAI: стили слоя и слой коррекции (текст, как в SAI2).
    styles: Option<String>,
    adjust: Option<String>,
    /// Родной блок Photoshop `blnc` для «Цветового баланса».
    balance: Option<Vec<u8>>,
}

fn records(layers: &[Layer], out: &mut Vec<Record>, big: bool, deep: bool, canvas: (usize, usize)) {
    for l in layers {
        let base = |rect, channels, section| Record {
            rect,
            channels,
            key: *psd_key(l.mode),
            opacity: (l.opacity.clamp(0.0, 1.0) * 255.0).round() as u8,
            clipping: l.clipping,
            visible: l.visible,
            name: l.name.clone(),
            section,
            mask: None,
            styles: l.styles.as_deref().filter(|s| !s.is_empty()).map(|s| s.to_text()),
            adjust: l.adjust.as_ref().filter(|a| !a.sssp_only()).map(|a| a.to_text()),
            balance: match &l.adjust {
                Some(paint_core::adjust::Adjust::ColorBalance(cb)) => {
                    let mut data = Vec::with_capacity(19);
                    for z in [cb.shadows, cb.midtones, cb.highlights] {
                        for v in [z.cyan_red, z.magenta_green, z.yellow_blue] {
                            data.extend((v.clamp(-100, 100) as i16).to_be_bytes());
                        }
                    }
                    data.push(cb.preserve_luminosity as u8);
                    Some(data)
                }
                _ => None,
            },
        };
        let empty = || [-1i16, 0, 1, 2].iter().map(|&id| (id, 0u16.to_be_bytes().to_vec())).collect::<Vec<_>>();
        match &l.children {
            Some(ch) => {
                out.push(Record { name: "</Layer group>".into(), key: *b"norm", opacity: 255, clipping: false, visible: true, ..base([0; 4], empty(), 3) });
                records(ch, out, big, deep, canvas);
                let mut folder = base([0; 4], empty(), 1);
                if l.pass_through {
                    folder.key = *b"pass";
                }
                out.push(folder);
            }
            None => {
                let (x, y, w, h, planes) = if deep {
                    let (x, y, w, h, c) = layer_rgba16(&l.pixels);
                    (x, y, w, h, [3, 0, 1, 2].map(|k| encode_plane16(w, h, |px, py| c[(py * w + px) * 4 + k])).to_vec())
                } else {
                    let (x, y, w, h, rgba) = layer_rgba(&l.pixels);
                    (x, y, w, h, encode_planes(&rgba, w, h, &[3, 0, 1, 2], big))
                };
                let mut channels: Vec<(i16, Vec<u8>)> = [-1i16, 0, 1, 2].into_iter().zip(planes).collect();
                let mut rec = base([y, x, y + h as i32, x + w as i32], Vec::new(), 0);
                if let Some(m) = &l.mask {
                    // маска GrazySAI: 0x4000 — скрыто; в PSD 255 — видно
                    let (cw, ch) = canvas;
                    let seen = |x: usize, y: usize| 0x4000 - m.hide.get(x as i32, y as i32).min(0x4000) as u32;
                    let plane = if deep {
                        encode_plane16(cw, ch, |x, y| (seen(x, y) * 65535 / 0x4000) as u16)
                    } else {
                        encode_plane(cw, ch, |x, y| (seen(x, y) * 255 / 0x4000) as u8, big)
                    };
                    channels.push((-2, plane));
                    rec.mask = Some([0, 0, ch as i32, cw as i32]);
                }
                rec.channels = channels;
                out.push(rec);
            }
        }
    }
}

fn pascal(name: &str) -> Vec<u8> {
    let bytes: Vec<u8> = name.chars().map(|c| if c.is_ascii() { c as u8 } else { b'?' }).take(255).collect();
    let mut out = vec![bytes.len() as u8];
    out.extend(bytes);
    while out.len() % 4 != 0 {
        out.push(0);
    }
    out
}

fn block(key: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = b"8BIM".to_vec();
    out.extend(key);
    let mut d = data.to_vec();
    if !d.len().is_multiple_of(2) {
        d.push(0);
    }
    out.extend((d.len() as u32).to_be_bytes());
    out.extend(d);
    out
}

/// Как сохранять PSD.
#[derive(Clone, Copy, Debug, Default)]
pub struct SaveOptions {
    /// PSB (большой документ) вместо PSD.
    pub big: bool,
    /// 16 бит на канал вместо 8.
    pub deep: bool,
    /// «Сохранить вид точно»: слои с режимами SAI, которых нет в PSD, пишутся обычными слоями
    /// с готовым результатом (см. [`baked_layers`]).
    pub exact: bool,
    /// Цветовое пространство файла (по умолчанию sRGB).
    pub color: paint_core::color::ColorSpace,
}

/// Сохранить документ в PSD.
pub fn save(doc: &Document, path: &Path) -> Res<()> {
    save_with(doc, path, SaveOptions::default())
}

/// Сохранить в PSD или PSB с настройками.
pub fn save_with(doc: &Document, path: &Path, o: SaveOptions) -> Res<()> {
    let mut layers = layers_for_save(doc, o);
    if o.color != paint_core::color::ColorSpace::Srgb {
        if let Some(t) = paint_core::color::plan_space16(o.color)? {
            paint_core::color::convert_layers(layers.to_mut(), &t)?;
        }
    }
    save_as(doc, layers.as_ref(), path, o.big, o.deep, o.color)
}

/// Слои, которые попадут в файл: при `exact` — со «Сохранить вид точно»
/// (см. [`baked_layers`]), иначе как есть. Так же собирает слои запись TIFF.
pub fn layers_for_save<'a>(doc: &'a Document, o: SaveOptions) -> std::borrow::Cow<'a, [Layer]> {
    if o.exact {
        std::borrow::Cow::Owned(baked_layers(doc))
    } else {
        std::borrow::Cow::Borrowed(&doc.layers)
    }
}

/// Раздел слоёв PSD без длины раздела: число записей, записи и данные каналов.
/// `big` — PSB (длины строк по 4 байта, длины каналов по 8), `deep` — 16 бит.
/// `tiff` — для тега TIFF: Photoshop там помечает каждый слой битом 3 признаков.
pub(crate) fn layer_info(layers: &[Layer], big: bool, deep: bool, canvas: (usize, usize), tiff: bool) -> Vec<u8> {
    let mut recs = Vec::new();
    records(layers, &mut recs, big, deep, canvas);
    let mut info = Vec::new();
    info.extend((recs.len() as i16).to_be_bytes());
    for r in &recs {
        for v in r.rect {
            info.extend(v.to_be_bytes());
        }
        info.extend((r.channels.len() as u16).to_be_bytes());
        for (id, data) in &r.channels {
            info.extend(id.to_be_bytes());
            put_len(&mut info, data.len(), big);
        }
        info.extend(b"8BIM");
        info.extend(r.key);
        info.push(r.opacity);
        info.push(r.clipping as u8);
        // видимость — бит 1; в TIFF Photoshop ещё ставит бит 3 у каждой записи
        info.push((if r.visible { 0 } else { 2 }) | if tiff { 0x08 } else { 0 });
        info.push(0);
        let mut extra = Vec::new();
        match r.mask {
            // прямоугольник, цвет за ним (видно), признаки, два байта выравнивания
            Some(rect) => {
                extra.extend(20u32.to_be_bytes());
                for v in rect {
                    extra.extend(v.to_be_bytes());
                }
                extra.extend([255, 0, 0, 0]);
            }
            None => extra.extend(0u32.to_be_bytes()),
        }
        extra.extend(0u32.to_be_bytes()); // диапазоны наложения
        extra.extend(pascal(&r.name));
        let units: Vec<u16> = r.name.encode_utf16().collect();
        let mut luni = (units.len() as u32).to_be_bytes().to_vec();
        for u in units {
            luni.extend(u.to_be_bytes());
        }
        // Photoshop выравнивает `luni` до 4 байт, а не до 2, как прочие блоки.
        while luni.len() % 4 != 0 {
            luni.push(0);
        }
        extra.extend(block(b"luni", &luni));
        if r.section != 0 {
            let mut lsct = r.section.to_be_bytes().to_vec();
            if r.section != 3 {
                lsct.extend(b"8BIM");
                lsct.extend(r.key);
            }
            extra.extend(block(b"lsct", &lsct));
        }
        if let Some(data) = &r.balance {
            extra.extend(block(b"blnc", data));
        }
        if let Some(text) = &r.styles {
            extra.extend(block(b"gsst", text.as_bytes()));
        }
        if let Some(text) = &r.adjust {
            extra.extend(block(b"gsad", text.as_bytes()));
        }
        info.extend((extra.len() as u32).to_be_bytes());
        info.extend(extra);
    }
    for r in &recs {
        for (_, data) in &r.channels {
            info.extend(data);
        }
    }
    info
}

/// Режимы SAI без пары в PSD: при обычном сохранении они подменяются ближайшими («Сияние» —
/// «Линейный осветлитель» и т. д.), и вид немного меняется.
fn sai_only(m: BlendMode) -> bool {
    use BlendMode::*;
    matches!(m, Shine | Shade | ShadeShine | Burn | Dodge | BurnDodge)
}

/// Слои для «Сохранить вид точно». Видимый слой с режимом SAI заменяется обычным слоем, в котором
/// там, где у него были пиксели, лежит готовое сведение всего, что под ним, вместе с ним самим, —
/// поверх нижних слоёв это даёт ровно тот же вид. Режим при этом не редактируется. Так делается
/// только для слоёв верхнего уровня и внутри видимых «сквозных» папок с полной непрозрачностью
/// (в других папках результат папки зависит от её собственного режима); остальные — как обычно.
fn baked_layers(doc: &Document) -> Vec<Layer> {
    fn collect(layers: &[Layer], prefix: &[usize], open: bool, out: &mut Vec<Vec<usize>>) {
        for (i, l) in layers.iter().enumerate() {
            let path = [prefix, &[i]].concat();
            match &l.children {
                Some(ch) => collect(ch, &path, open && l.visible && l.pass_through && l.opacity >= 1.0, out),
                None if open && l.visible && sai_only(l.mode) => out.push(path),
                None => {}
            }
        }
    }
    fn hide_above(layers: &mut [Layer], path: &[usize]) {
        for l in layers.iter_mut().skip(path[0] + 1) {
            l.visible = false;
        }
        if let (Some(ch), true) = (layers[path[0]].children.as_mut(), path.len() > 1) {
            hide_above(ch, &path[1..]);
        }
    }
    fn at<'a>(layers: &'a mut [Layer], path: &[usize]) -> &'a mut Layer {
        let l = &mut layers[path[0]];
        if path.len() == 1 {
            l
        } else {
            at(l.children.as_mut().expect("путь ведёт в папку"), &path[1..])
        }
    }
    let mut paths = Vec::new();
    collect(&doc.layers, &[], true, &mut paths);
    let mut out = doc.layers.clone();
    let w = doc.width as usize;
    for path in paths {
        let mut probe = Document::new(doc.width, doc.height);
        probe.effect_color = doc.effect_color;
        probe.layers = doc.layers.clone();
        hide_above(&mut probe.layers, &path);
        let flat = probe.flatten_clear16();
        let src = at(&mut probe.layers, &path);
        let mut px = ColorMap::new();
        if let Some((x0, y0, x1, y1)) = paint_core::selection::content_bounds(&src.pixels) {
            for y in y0.max(0)..y1.min(doc.height as i32) {
                for x in x0.max(0)..x1.min(doc.width as i32) {
                    let hidden = src.mask.as_ref().is_some_and(|m| m.hide.get(x, y) >= 0x4000);
                    if src.pixels.get(x, y)[3] == 0 || hidden {
                        continue;
                    }
                    let i = (y as usize * w + x as usize) * 4;
                    px.set(x, y, from_rgba16([flat[i], flat[i + 1], flat[i + 2], flat[i + 3]]));
                }
            }
        }
        let dst = at(&mut out, &path);
        dst.pixels = px;
        dst.mode = BlendMode::Normal;
        dst.opacity = 1.0;
        dst.clipping = false;
        dst.mask = None;
        dst.paper = None;
        dst.effect = None;
    }
    out
}

/// Сохранить документ в PSB (большой документ Photoshop): то же, что PSD, но версия 2, стороны до
/// 300 000 px, длины разделов и каналов по 8 байт, длины строк PackBits по 4.
pub fn save_psb(doc: &Document, path: &Path) -> Res<()> {
    save_with(doc, path, SaveOptions { big: true, ..Default::default() })
}

/// Длина раздела: 4 байта у PSD, 8 у PSB.
fn put_len(out: &mut Vec<u8>, n: usize, big: bool) {
    if big {
        out.extend((n as u64).to_be_bytes());
    } else {
        out.extend((n as u32).to_be_bytes());
    }
}

fn save_as(doc: &Document, layers: &[Layer], path: &Path, big: bool, deep: bool, color: paint_core::color::ColorSpace) -> Res<()> {
    let (w, h) = (doc.width as usize, doc.height as usize);
    // запись слоёв: раздел в PSD дополняется до чётной длины
    let mut info = layer_info(layers, big, deep, (w, h), false);
    if info.len() % 2 != 0 {
        info.push(0);
    }
    let mut out = Vec::new();
    out.extend(b"8BPS");
    out.extend((if big { 2u16 } else { 1u16 }).to_be_bytes());
    out.extend([0u8; 6]);
    out.extend(4u16.to_be_bytes()); // R, G, B, альфа
    out.extend((h as u32).to_be_bytes());
    out.extend((w as u32).to_be_bytes());
    out.extend((if deep { 16u16 } else { 8 }).to_be_bytes());
    out.extend(3u16.to_be_bytes()); // RGB
    out.extend(0u32.to_be_bytes()); // цветовой режим
    // ресурс 1039 — профиль ICC (sRGB или Display P3): чтобы Photoshop и другие не гадали о пространстве
    {
        let icc = color.icc();
        let mut res = b"8BIM".to_vec();
        res.extend(1039u16.to_be_bytes());
        res.extend([0, 0]); // имя: байт длины 0 и байт выравнивания
        res.extend((icc.len() as u32).to_be_bytes());
        res.extend(&icc);
        if !res.len().is_multiple_of(2) {
            res.push(0);
        }
        out.extend((res.len() as u32).to_be_bytes());
        out.extend(res);
    }
    let mut lm = Vec::new();
    put_len(&mut lm, info.len(), big);
    lm.extend(info);
    lm.extend(0u32.to_be_bytes()); // общая маска
    put_len(&mut out, lm.len(), big);
    out.extend(lm);
    // сведённая картинка: R, G, B, A — заголовок со всеми длинами строк, затем строки; у 16 бит
    // PackBits сжимает байты строки (по 2 на отсчёт, старший первым)
    let planes = if deep {
        let mut flat = doc.flatten16();
        paint_core::color::convert_rgba16_flat(&mut flat, color)?;
        (0..4)
            .map(|k| {
                let bytes: Vec<u8> = flat.as_chunks::<4>().0.iter().flat_map(|p| p[k].to_be_bytes()).collect();
                encode_plane(w * 2, h, |x, y| bytes[y * w * 2 + x], big)
            })
            .collect::<Vec<_>>()
    } else {
        let mut flat = doc.flatten();
        if color != paint_core::color::ColorSpace::Srgb {
            paint_core::color::convert_rgba8(&mut flat, color)?;
        }
        encode_planes(&flat, w, h, &[0, 1, 2, 3], big)
    };
    out.extend(1u16.to_be_bytes());
    let cb = if big { 4 } else { 2 };
    let mut counts = Vec::new();
    let mut rows = Vec::new();
    for p in &planes {
        counts.extend_from_slice(&p[2..2 + cb * h]);
        rows.extend_from_slice(&p[2 + cb * h..]);
    }
    out.extend(counts);
    out.extend(rows);
    paint_core::io::write_atomic(path, &out)?;
    Ok(())
}

struct Reader<'a> {
    d: &'a [u8],
    p: usize,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Res<&[u8]> {
        let s = self.d.get(self.p..self.p + n).ok_or("PSD: файл обрывается")?;
        self.p += n;
        Ok(s)
    }
    fn u8(&mut self) -> Res<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Res<u16> {
        Ok(u16::from_be_bytes(self.take(2)?.try_into()?))
    }
    fn u32(&mut self) -> Res<u32> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into()?))
    }
    fn i32(&mut self) -> Res<i32> {
        Ok(i32::from_be_bytes(self.take(4)?.try_into()?))
    }
    /// Длина раздела: 4 байта у PSD, 8 у PSB.
    fn len(&mut self, big: bool) -> Res<usize> {
        if big {
            Ok(usize::try_from(u64::from_be_bytes(self.take(8)?.try_into()?)).map_err(|_| "PSB: слишком большой раздел")?)
        } else {
            Ok(self.u32()? as usize)
        }
    }
}

/// Блоки слоя, у которых в PSB длина 8 байт (спецификация Adobe).
const BIG_KEYS: [&[u8; 4]; 13] = [b"LMsk", b"Lr16", b"Lr32", b"Layr", b"Mt16", b"Mt32", b"Mtrn", b"Alph", b"FMsk", b"lnk2", b"FEid", b"FXid", b"PxSD"];

/// Канал: сжатие и данные → `n` байт на строку × `h` строк.
/// Распаковать `rows` строк по `row_bytes` байт: 0 — без сжатия, 1 — PackBits (счётчики строк
/// лежат в `counts`), 2 — ZIP, 3 — ZIP с предсказанием (разность соседних отсчётов в строке).
fn unpack(comp: u16, body: &[u8], counts: &[usize], rows: usize, row_bytes: usize, depth: u16) -> Res<Vec<u8>> {
    let need = rows * row_bytes;
    // данные не могут развернуться больше, чем позволяет сжатие (Deflate — до ~1032:1, PackBits —
    // до 64:1): иначе файл испорчен, а память под заявленный размер — гигабайты
    if need > body.len().saturating_mul(EXPAND_MAX).saturating_add(1 << 16) {
        return Err("PSD: размер канала не сходится с данными".into());
    }
    let mut out = match comp {
        0 => body.get(..need).ok_or("PSD: короткий канал")?.to_vec(),
        1 => {
            let mut pos = 0;
            let mut out = Vec::with_capacity(need);
            for &c in counts {
                out.extend(unpackbits(body.get(pos..pos + c).ok_or("PSD: короткий канал")?, row_bytes)?);
                pos += c;
            }
            out
        }
        2 | 3 => miniz_oxide::inflate::decompress_to_vec_zlib(body).map_err(|e| format!("PSD: ZIP: {e:?}"))?,
        _ => return Err(format!("PSD: неизвестное сжатие {comp}").into()),
    };
    out.resize(need, 0);
    if comp == 3 {
        for row in out.chunks_mut(row_bytes.max(1)) {
            if depth == 32 {
                unpredict32(row);
            } else if depth == 16 {
                let mut prev = 0u16;
                for c in row.as_chunks_mut::<2>().0 {
                    prev = prev.wrapping_add(u16::from_be_bytes(*c));
                    *c = prev.to_be_bytes();
                }
            } else {
                for i in 1..row.len() {
                    row[i] = row[i].wrapping_add(row[i - 1]);
                }
            }
        }
    }
    Ok(out)
}

/// Отсчёты канала, приведённые к 16 битам (0..=65535).
fn samples(raw: &[u8], depth: u16) -> Vec<u16> {
    match depth {
        16 => raw.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect(),
        32 => raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| {
                let v = f32::from_be_bytes(*c);
                if v.is_nan() || v <= 0.0 {
                    0
                } else if v >= 1.0 {
                    65535
                } else {
                    (v * 65535.0).round() as u16
                }
            })
            .collect(),
        _ => raw.iter().map(|&v| v as u16 * 257).collect(),
    }
}

/// Обратное предсказание 32-битного канала: строка хранится четырьмя байтовыми
/// плоскостями (старший байт отсчёта первый), разность считается по всей строке.
fn unpredict32(row: &mut [u8]) {
    let w = row.len() / 4;
    if w == 0 {
        return;
    }
    let src = row.to_vec();
    let p0 = &src[..w];
    let p1 = &src[w..2 * w];
    let p2 = &src[2 * w..3 * w];
    let p3 = &src[3 * w..];
    let sum = |p: &[u8]| p.iter().fold(0u8, |a, &b| a.wrapping_add(b));
    let b1 = sum(p0);
    let b2 = b1.wrapping_add(sum(p1));
    let b3 = b2.wrapping_add(sum(p2));
    let mut acc = [0u8, b1, b2, b3];
    for i in 0..w {
        acc[0] = acc[0].wrapping_add(p0[i]);
        acc[1] = acc[1].wrapping_add(p1[i]);
        acc[2] = acc[2].wrapping_add(p2[i]);
        acc[3] = acc[3].wrapping_add(p3[i]);
        row[i * 4..i * 4 + 4].copy_from_slice(&acc);
    }
}

/// Канал слоя: два байта сжатия и данные.
fn read_channel(data: &[u8], w: usize, h: usize, depth: u16, big: bool) -> Res<Vec<u16>> {
    if data.len() < 2 {
        return Ok(vec![0; w * h]);
    }
    let comp = u16::from_be_bytes([data[0], data[1]]);
    let mut body = &data[2..];
    let row_bytes = w * depth as usize / 8;
    let mut counts = Vec::new();
    if comp == 1 {
        let cb = if big { 4 } else { 2 };
        counts = (0..h)
            .map(|y| body.get(cb * y..cb * y + cb).map(|c| if big { u32::from_be_bytes([c[0], c[1], c[2], c[3]]) as usize } else { u16::from_be_bytes([c[0], c[1]]) as usize }))
            .collect::<Option<_>>()
            .ok_or("PSD: короткий канал")?;
        body = body.get(cb * h..).ok_or("PSD: короткий канал")?;
    }
    Ok(samples(&unpack(comp, body, &counts, h, row_bytes, depth)?, depth))
}

/// Встроенный профиль цвета (ресурс 1039): байты ICC из раздела ресурсов.
fn resource_icc(res: &[u8]) -> Option<&[u8]> {
    let be32 = |d: &[u8], o: usize| d.get(o..o + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let mut p = 0;
    while p + 12 <= res.len() && &res[p..p + 4] == b"8BIM" {
        let id = u16::from_be_bytes([res[p + 4], res[p + 5]]);
        let nl = res[p + 6] as usize;
        let q = p + 6 + (nl + 2) / 2 * 2; // имя: байт длины и текст, до чётного
        let Some(size) = be32(res, q) else { return None };
        let data = res.get(q + 4..q + 4 + size)?;
        if id == 1039 {
            return Some(data);
        }
        p = q + 4 + size.div_ceil(2) * 2;
    }
    None
}

/// Профиль из ресурса 1039 линейный — гамма 1 (так Krita по умолчанию пишет 16 бит:
/// «sRGB-elle-V2-g10»). Запасной путь, если ICC не разобрал moxcms.
fn linear_profile(res: &[u8]) -> bool {
    let be32 = |d: &[u8], o: usize| d.get(o..o + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let Some(data) = resource_icc(res) else { return false };
    let Some(count) = be32(data, 128) else { return false };
    for t in 0..count.min(64) {
        let e = 132 + t * 12;
        if data.get(e..e + 4) != Some(b"rTRC") {
            continue;
        }
        let Some(off) = be32(data, e + 4) else { return false };
        let tag = data.get(off..).unwrap_or(&[]);
        return match tag.get(..4) {
            Some(b"curv") => match be32(tag, 8) {
                Some(0) => true,
                Some(1) => tag.get(12..14) == Some(&[1, 0]),
                _ => false,
            },
            Some(b"para") => be32(tag, 12).is_some_and(|g| (g as i64 - 0x10000).abs() < 0x100) && tag.get(8..10) == Some(&[0, 0]),
            _ => false,
        };
    }
    false
}

/// Цвета из линейных в sRGB (альфа как есть).
fn encode(c: [u16; 4], linear: bool) -> [u16; 4] {
    if !linear {
        return c;
    }
    let f = |v: u16| -> u16 {
        let l = v as f64 / 65535.0;
        let s = if l <= 0.003_130_8 { l * 12.92 } else { 1.055 * l.powf(1.0 / 2.4) - 0.055 };
        (s * 65535.0).round() as u16
    };
    [f(c[0]), f(c[1]), f(c[2]), c[3]]
}

/// Пиксель из 16-битных RGBA без предумножения.
fn from_rgba16(c: [u16; 4]) -> paint_core::pixel::Px {
    let one = paint_core::pixel::ONE as u64;
    let a = (c[3] as u64 * one + 32767) / 65535;
    let f = |v: u16| -> u16 { (((v as u64 * one + 32767) / 65535 * a + one / 2) / one) as u16 };
    [f(c[0]), f(c[1]), f(c[2]), a as u16]
}

/// Наибольшая сторона документа и слоя: PSD — 30 000, PSB — 300 000 (спецификация Adobe).
const MAX_SIDE: usize = 30_000;
const MAX_SIDE_PSB: usize = 300_000;
/// Во сколько раз данные канала могут развернуться при распаковке (Deflate — до ~1032:1).
const EXPAND_MAX: usize = 1100;

/// Открыть PSD или PSB: RGB или оттенки серого, 8/16/32 бита; слои, папки, маски слоя.
/// 32-битные отсчёты приводятся к 16 битам (GrazySAI хранит документы 8 и 16 бит).
pub fn load(path: &Path) -> Res<Document> {
    load_ex(path).map(|(d, _)| d)
}

/// Открыть PSD/PSB и вернуть замечания (например, о переведённом цветовом профиле).
pub fn load_ex(path: &Path) -> Res<(Document, Vec<String>)> {
    let d = std::fs::read(path)?;
    load_bytes_ex(&d)
}

/// Разобрать PSD или PSB из байтов. Так же читаются слои из TIFF: из его тега
/// `ImageSourceData` собирается PSD без сведённой картинки (см. `tiff_layers`).
pub fn load_bytes(d: &[u8]) -> Res<Document> {
    load_bytes_ex(d).map(|(d, _)| d)
}

/// То же, что `load_bytes`, плюс замечания о цветовом профиле.
pub fn load_bytes_ex(d: &[u8]) -> Res<(Document, Vec<String>)> {
    let mut r = Reader { d, p: 0 };
    if r.take(4)? != b"8BPS" {
        return Err("не PSD".into());
    }
    let big = match r.u16()? {
        1 => false,
        2 => true,
        v => return Err(format!("PSD: неизвестная версия {v}").into()),
    };
    let max_side = if big { MAX_SIDE_PSB } else { MAX_SIDE };
    r.take(6)?;
    let channels = r.u16()? as usize;
    let h = r.u32()? as usize;
    let w = r.u32()? as usize;
    let depth = r.u16()?;
    let mode = r.u16()?;
    // по спецификации PSD стороны — 1…30000; больше — испорченный файл (иначе гигабайты памяти)
    if !(1..=max_side).contains(&w) || !(1..=max_side).contains(&h) {
        return Err(format!("PSD: неверный размер {w}×{h}").into());
    }
    if !matches!(depth, 8 | 16 | 32) || !matches!(mode, 1 | 3) {
        return Err(format!("PSD: поддерживаются RGB и оттенки серого по 8, 16 и 32 бита (глубина {depth}, режим {mode})").into());
    }
    let gray = mode == 1;
    // номера каналов цвета: у серого один канал на все три
    let color_ids: [i16; 3] = if gray { [0, 0, 0] } else { [0, 1, 2] };
    let n = r.u32()? as usize;
    r.take(n)?;
    let n = r.u32()? as usize;
    // 32 бита Photoshop хранит в линейном sRGB: приводим к sRGB для 16-битных слоёв.
    let resources = r.take(n)?;
    let mut notes: Vec<String> = Vec::new();
    let mut linear = depth == 32;
    // Цветовой профиль из ресурса 1039: любой нелинейный (Adobe RGB, Display P3, ProPhoto…)
    // переводим в sRGB один раз здесь, до записи пикселей в документ.
    let mut color_tr: Option<paint_core::color::Transform16> = None;
    if depth != 32 {
        if let Some(icc) = resource_icc(resources).filter(|v| v.len() >= 128) {
            match paint_core::color::plan16(&paint_core::color::Source::Icc(icc.to_vec())) {
                Ok(Some(t)) => {
                    notes.push(format!("Цветовой профиль «{}» переведён в sRGB", t.name()));
                    color_tr = Some(t);
                }
                Ok(None) => {}
                Err(e) => {
                    // moxcms не осилил профиль — остаётся старая эвристика «линейный или как есть»
                    linear = linear_profile(resources);
                    notes.push(format!("Цветовой профиль не применён ({e}); картинка считается sRGB"));
                }
            }
        } else {
            linear = linear_profile(resources);
        }
    }
    let lm_len = r.len(big)?;
    let lm_end = r.p + lm_len;
    let mut doc = Document::new(w as u32, h as u32);
    doc.layers.clear();
    // стопка открытых папок: (слои внутри), снизу вверх
    let mut stack: Vec<Vec<Layer>> = vec![Vec::new()];
    if lm_len > 0 {
        let info_len = r.len(big)?;
        if info_len > 0 {
            let count = (r.u16()? as i16).unsigned_abs() as usize;
            struct Rec {
                rect: [i32; 4],
                chans: Vec<(i16, usize)>,
                key: [u8; 4],
                opacity: u8,
                clipping: bool,
                visible: bool,
                name: String,
                section: u32,
                /// Маска слоя: прямоугольник, цвет за ним, выключена ли.
                mask: Option<([i32; 4], u8, bool)>,
                /// Свои блоки GrazySAI (стили слоя, слой коррекции).
                styles: Option<String>,
                adjust: Option<String>,
            }
            let mut recs = Vec::new();
            for _ in 0..count {
                let rect = [r.i32()?, r.i32()?, r.i32()?, r.i32()?];
                let nc = r.u16()? as usize;
                let mut chans = Vec::new();
                for _ in 0..nc {
                    chans.push((r.u16()? as i16, r.len(big)?));
                }
                r.take(4)?;
                let key: [u8; 4] = r.take(4)?.try_into()?;
                let opacity = r.u8()?;
                let clipping = r.u8()? != 0;
                let flags = r.u8()?;
                r.u8()?;
                let extra = r.u32()? as usize;
                let end = r.p + extra;
                let ml = r.u32()? as usize;
                let md = r.take(ml)?;
                let mask = (ml >= 18).then(|| {
                    let i = |o: usize| i32::from_be_bytes([md[o], md[o + 1], md[o + 2], md[o + 3]]);
                    ([i(0), i(4), i(8), i(12)], md[16], md[17] & 2 != 0)
                });
                let bl = r.u32()? as usize;
                r.take(bl)?;
                let nl = r.u8()? as usize;
                let mut name = String::from_utf8_lossy(r.take(nl)?).into_owned();
                let pad = (4 - (nl + 1) % 4) % 4;
                r.take(pad)?;
                let mut section = 0;
                let mut styles = None;
                let mut adjust = None;
                while r.p + 12 <= end {
                    let sig = r.take(4)?.to_vec();
                    if sig != b"8BIM" && sig != b"8B64" {
                        break;
                    }
                    let k: [u8; 4] = r.take(4)?.try_into()?;
                    let len = if big && BIG_KEYS.contains(&&k) { r.len(true)? } else { r.u32()? as usize };
                    let data = r.take(len)?.to_vec();
                    if &k == b"luni" && data.len() >= 4 {
                        let n = u32::from_be_bytes(data[..4].try_into()?) as usize;
                        let units: Vec<u16> = data[4..].chunks(2).take(n).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect();
                        // Krita считает в длине и завершающий нуль
                        name = String::from_utf16_lossy(&units).trim_end_matches('\0').to_string();
                    }
                    if (&k == b"lsct" || &k == b"lsdk") && data.len() >= 4 {
                        section = u32::from_be_bytes(data[..4].try_into()?);
                    }
                    if &k == b"gsst" {
                        styles = Some(String::from_utf8_lossy(&data).into_owned());
                    }
                    if &k == b"gsad" {
                        adjust = Some(String::from_utf8_lossy(&data).into_owned());
                    }
                    if &k == b"blnc" && data.len() >= 19 && adjust.is_none() {
                        let mut vals = [0i32; 9];
                        for (i, v) in vals.iter_mut().enumerate() {
                            *v = i16::from_be_bytes([data[i * 2], data[i * 2 + 1]]) as i32;
                        }
                        let zone = |i: usize| paint_core::adjust::ColorBalanceZone {
                            cyan_red: vals[i].clamp(-100, 100),
                            magenta_green: vals[i + 1].clamp(-100, 100),
                            yellow_blue: vals[i + 2].clamp(-100, 100),
                        };
                        let cb = paint_core::adjust::ColorBalance {
                            shadows: zone(0),
                            midtones: zone(3),
                            highlights: zone(6),
                            preserve_luminosity: data[18] != 0,
                            tolerance: 0,
                        };
                        adjust = Some(paint_core::adjust::Adjust::ColorBalance(cb).to_text());
                    }
                }
                r.p = end;
                recs.push(Rec { rect, chans, key, opacity, clipping, visible: flags & 2 == 0, name, section, mask, styles, adjust });
            }
            for rec in recs {
                let [top, left, bottom, right] = rec.rect;
                let (lw, lh) = ((right as i64 - left as i64).max(0) as usize, (bottom as i64 - top as i64).max(0) as usize);
                if lw > max_side || lh > max_side {
                    return Err(format!("PSD: неверный размер слоя {lw}×{lh}").into());
                }
                // каналы слоя (не маски) должны быть способны дать столько точек
                let bytes = lw * lh * depth as usize / 8;
                if rec.chans.iter().any(|&(id, len)| id >= -1 && bytes > len.saturating_mul(EXPAND_MAX).saturating_add(1 << 16)) {
                    return Err("PSD: размер слоя не сходится с данными".into());
                }
                let mut alpha = vec![65535u16; lw * lh];
                let mut color = [vec![0u16; lw * lh], vec![0u16; lw * lh], vec![0u16; lw * lh]];
                let mut user_mask = None;
                for (id, len) in &rec.chans {
                    let data = r.take(*len)?.to_vec();
                    match id {
                        -1 => alpha = read_channel(&data, lw, lh, depth, big)?,
                        -2 => {
                            if let Some((mr, _, _)) = rec.mask {
                                let (mw, mh) = ((mr[3] - mr[1]).max(0) as usize, (mr[2] - mr[0]).max(0) as usize);
                                user_mask = Some(read_channel(&data, mw, mh, depth, big)?);
                            }
                        }
                        &c if c >= 0 => {
                            let plane = read_channel(&data, lw, lh, depth, big)?;
                            for (i, &cid) in color_ids.iter().enumerate() {
                                if cid == c {
                                    color[i] = plane.clone();
                                }
                            }
                        }
                        _ => {}
                    }
                }
                let mut layer = Layer::new(&rec.name);
                layer.opacity = rec.opacity as f32 / 255.0;
                layer.visible = rec.visible;
                layer.clipping = rec.clipping;
                layer.mode = mode_of(&rec.key);
                if let Some(text) = &rec.styles {
                    let styles = paint_core::style::Styles::from_text(text);
                    layer.styles = (!styles.is_empty()).then(|| Box::new(styles));
                }
                if let Some(text) = &rec.adjust {
                    layer.adjust = paint_core::adjust::Adjust::from_text(text);
                }
                if let (Some((mr, default, disabled)), Some(m)) = (rec.mask, &user_mask) {
                    if !disabled {
                        layer.mask = Some(paint_core::layer::LayerMask { hide: mask_hide(m, mr, default, w, h), flags: [1, 1, 1, 0] });
                    }
                }
                match rec.section {
                    3 => {
                        stack.push(Vec::new());
                        continue;
                    }
                    1 | 2 => {
                        let children = stack.pop().unwrap_or_default();
                        layer.children = Some(children);
                        layer.pass_through = &rec.key == b"pass";
                        if layer.pass_through {
                            layer.mode = BlendMode::Normal;
                        }
                    }
                    _ => {
                        let cnt = lw * lh;
                        if alpha.len() < cnt || color.iter().any(|c| c.len() < cnt) {
                            return Err("PSD: у слоя неполные каналы".into());
                        }
                        let mut buf: Vec<[u16; 4]> = (0..cnt).map(|i| [color[0][i], color[1][i], color[2][i], alpha[i]]).collect();
                        if let Some(t) = &color_tr {
                            t.apply_rgba(&mut buf).map_err(|e| format!("PSD: {e}"))?;
                        }
                        for y in 0..lh {
                            for x in 0..lw {
                                let i = y * lw + x;
                                let c = buf[i];
                                if c[3] > 0 {
                                    let px = if linear { encode(c, true) } else { c };
                                    layer.pixels.set(left + x as i32, top + y as i32, from_rgba16(px));
                                }
                            }
                        }
                    }
                }
                // лишний конец папки в испорченном файле — слои на верхний уровень
                if stack.is_empty() {
                    stack.push(Vec::new());
                }
                let depth = stack.len() - 1;
                stack[depth].push(layer);
            }
        }
    }
    let mut layers = stack.into_iter().next().unwrap_or_default();
    if layers.is_empty() {
        // слоёв нет — сведённая картинка
        r.p = lm_end;
        let comp = r.u16()?;
        let row_bytes = w * depth as usize / 8;
        let mut counts = Vec::new();
        if comp == 1 {
            counts = (0..channels * h).map(|_| if big { r.u32().map(|v| v as usize) } else { r.u16().map(|v| v as usize) }).collect::<Res<_>>()?;
        }
        let body = &d[r.p..];
        let planes: Vec<Vec<u16>> = if comp == 1 {
            let mut pos = 0;
            let mut planes = Vec::new();
            for c in 0..channels.min(4) {
                let cs = &counts[c * h..(c + 1) * h];
                let len: usize = cs.iter().sum();
                planes.push(samples(&unpack(1, body.get(pos..pos + len).ok_or("PSD: короткий канал")?, cs, h, row_bytes, depth)?, depth));
                pos += len;
            }
            planes
        } else {
            let all = samples(&unpack(comp, body, &[], channels * h, row_bytes, depth)?, depth);
            all.chunks(w * h).take(channels.min(4)).map(|c| c.to_vec()).collect()
        };
        let (ci, ai) = if gray { ([0, 0, 0], 1) } else { ([0, 1, 2], 3) };
        // все каналы цвета на месте и полные — иначе файл испорчен
        if planes.len() <= ci[2] || planes.iter().any(|p| p.len() < w * h) {
            return Err("PSD: в сведённой картинке не хватает каналов".into());
        }
        let mut layer = Layer::new("Слой 1");
        let cnt = w * h;
        let mut buf: Vec<[u16; 4]> = (0..cnt)
            .map(|i| {
                let a = planes.get(ai).map_or(65535, |p| p[i]);
                [planes[ci[0]][i], planes[ci[1]][i], planes[ci[2]][i], a]
            })
            .collect();
        if let Some(t) = &color_tr {
            t.apply_rgba(&mut buf).map_err(|e| format!("PSD: {e}"))?;
        }
        for (i, c) in buf.iter().enumerate() {
            if c[3] > 0 {
                let px = if linear { encode(*c, true) } else { *c };
                layer.pixels.set((i % w) as i32, (i / w) as i32, from_rgba16(px));
            }
        }
        layers.push(layer);
    }
    doc.layers = layers;
    Ok((doc, notes))
}

/// Маска слоя PSD (255 — видно) в маску GrazySAI (0x4000 — скрыто); за прямоугольником маски —
/// цвет `default` по всему холсту `w`×`h`.
fn mask_hide(m: &[u16], rect: [i32; 4], default: u8, w: usize, h: usize) -> paint_core::tile::MaskMap {
    let [top, left, bottom, right] = rect;
    let hide = |v: u16| ((65535 - v as u32) * 0x4000 / 65535) as u16;
    let mut out = paint_core::tile::MaskMap::new();
    let mw = (right - left).max(0) as usize;
    let outside = hide(default as u16 * 257);
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let inside = x >= left && x < right && y >= top && y < bottom;
            let v = if inside { hide(m[(y - top) as usize * mw + (x - left) as usize]) } else { outside };
            if v > 0 {
                out.set(x, y, v);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zip_with_prediction_16_bit() {
        // как пишет Photoshop: в строке разности соседних отсчётов, затем zlib
        let rows: Vec<Vec<u16>> = (0..3).map(|y| (0..5).map(|x| (x * 9000 + y * 77) as u16).collect()).collect();
        let mut packed = Vec::new();
        for row in &rows {
            let mut prev = 0u16;
            for &v in row {
                packed.extend(v.wrapping_sub(prev).to_be_bytes());
                prev = v;
            }
        }
        let z = miniz_oxide::deflate::compress_to_vec_zlib(&packed, 6);
        let got = samples(&unpack(3, &z, &[], 3, 10, 16).unwrap(), 16);
        assert_eq!(got, rows.concat());
    }

    #[test]
    fn zip_with_prediction_32_bit() {
        // 32 бита: строка — четыре байтовые плоскости (старший байт первым), разность по всей строке.
        fn predict32(original: &[u8]) -> Vec<u8> {
            let n = original.len() / 4;
            let mut out = vec![0u8; original.len()];
            let mut prev = [0u8; 4];
            if let Some(l) = original.as_chunks::<4>().0.last() {
                prev = [0, l[0], l[1], l[2]];
            }
            for i in 0..n {
                let s = [original[i * 4], original[i * 4 + 1], original[i * 4 + 2], original[i * 4 + 3]];
                out[i] = s[0].wrapping_sub(prev[0]);
                out[n + i] = s[1].wrapping_sub(prev[1]);
                out[2 * n + i] = s[2].wrapping_sub(prev[2]);
                out[3 * n + i] = s[3].wrapping_sub(prev[3]);
                prev = s;
            }
            out
        }
        let rows = [[0.1f32, 0.5, 0.9], [0.25, 0.75, 1.0]];
        let original: Vec<u8> = rows.iter().flat_map(|row| row.iter().flat_map(|v| v.to_be_bytes())).collect();
        let packed: Vec<u8> = rows.iter().flat_map(|row| {
            let bytes: Vec<u8> = row.iter().flat_map(|v| v.to_be_bytes()).collect();
            predict32(&bytes)
        }).collect();
        let z = miniz_oxide::deflate::compress_to_vec_zlib(&packed, 6);
        let got = samples(&unpack(3, &z, &[], 2, 12, 32).unwrap(), 32);
        assert_eq!(got, samples(&original, 32));
    }

    #[test]
    fn packbits_round_trip() {
        let row: Vec<u8> = (0..300).map(|i| if i < 100 { 7 } else { (i * 13 % 251) as u8 }).collect();
        assert_eq!(unpackbits(&packbits(&row), row.len()).unwrap(), row);
    }

    #[test]
    fn color_balance_and_stroke_survive_psd() {
        let dir = std::env::temp_dir().join(format!("gs-psd-fx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("fx.psd");
        let mut doc = Document::new(48, 40);
        doc.layers.clear();
        let mut base = Layer::new("base");
        base.pixels.write_rect(0, 0, 48, 40, &[paint_core::pixel::from_rgba8([90, 110, 130, 255]); 48 * 40]);
        let mut bal = Layer::new("CB");
        bal.adjust = Some(paint_core::adjust::Adjust::ColorBalance(paint_core::adjust::ColorBalance {
            shadows: paint_core::adjust::ColorBalanceZone { cyan_red: 11, magenta_green: -5, yellow_blue: 2 },
            midtones: paint_core::adjust::ColorBalanceZone { cyan_red: -3, magenta_green: 8, yellow_blue: 1 },
            highlights: paint_core::adjust::ColorBalanceZone { cyan_red: 4, magenta_green: -1, yellow_blue: -7 },
            preserve_luminosity: false,
            tolerance: 9,
        }));
        let mut stroke = Layer::new("stroke-test");
        stroke.styles = Some(Box::new(paint_core::style::Styles {
            stroke: Some(paint_core::style::Stroke {
                size: 6,
                position: paint_core::style::StrokePos::Inside,
                paint: paint_core::style::Paint { color: [12, 200, 80], opacity: 70 },
            }),
            ..Default::default()
        }));
        doc.layers.push(base);
        doc.layers.push(bal);
        doc.layers.push(stroke);
        save(&doc, &path).expect("PSD saved");
        let loaded = load(&path).expect("PSD loaded");
        assert_eq!(loaded.layers.len(), 3);
        assert!(matches!(loaded.layers[1].adjust, Some(paint_core::adjust::Adjust::ColorBalance(_))));
        let got = loaded.layers[2].styles.as_deref().and_then(|s| s.stroke).expect("描边");
        assert_eq!(got.size, 6);
        assert_eq!(got.position, paint_core::style::StrokePos::Inside);
        assert_eq!(got.paint.color, [12, 200, 80]);
        std::fs::remove_dir_all(dir).ok();
    }

    // ---- цветовой профиль ----

    fn icc_resource(icc: &[u8]) -> Vec<u8> {
        let mut res = b"8BIM".to_vec();
        res.extend(1039u16.to_be_bytes());
        res.extend([0, 0]);
        res.extend((icc.len() as u32).to_be_bytes());
        res.extend(icc);
        if !res.len().is_multiple_of(2) {
            res.push(0);
        }
        res
    }

    /// Заменить раздел ресурсов PSD (после заголовка 26 байт и данных цветового режима).
    fn swap_resources(d: &[u8], new_res: &[u8]) -> Vec<u8> {
        let mut p = 26;
        let cm = u32::from_be_bytes(d[p..p + 4].try_into().unwrap()) as usize;
        p += 4 + cm;
        let old = u32::from_be_bytes(d[p..p + 4].try_into().unwrap()) as usize;
        let mut out = d[..p].to_vec();
        out.extend((new_res.len() as u32).to_be_bytes());
        out.extend(new_res);
        out.extend(&d[p + 4 + old..]);
        out
    }

    #[test]
    fn psd_8bit_gets_srgb_and_foreign_profile_is_converted() {
        let dir = std::env::temp_dir().join(format!("gs-psd-color-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("c.psd");
        let mut doc = Document::new(2, 1);
        doc.layers.clear();
        let mut l = Layer::new("p");
        l.pixels.set(0, 0, from_rgba16([200 * 257, 150 * 257, 130 * 257, 65535]));
        l.pixels.set(1, 0, from_rgba16([128 * 257, 128 * 257, 128 * 257, 65535]));
        doc.layers.push(l);
        save(&doc, &path).expect("PSD saved");
        let bytes = std::fs::read(&path).unwrap();
        // 8-битный PSD теперь несёт ресурс 1039 (sRGB ICC)
        assert!(bytes.windows(6).any(|w| w == [b'8', b'B', b'I', b'M', 0x04, 0x0F]), "в 8-битном PSD нет ресурса 1039");
        // свой sRGB-профиль: обратное чтение ничего не меняет
        let back = load(&path).expect("PSD loaded");
        let got = paint_core::pixel::to_rgba8(back.layers[0].pixels.get(0, 0));
        assert!((got[0] as i32 - 200).abs() <= 1 && (got[1] as i32 - 150).abs() <= 1 && (got[2] as i32 - 130).abs() <= 1, "sRGB PSD поплыл: {got:?}");
        // подменяем профиль на Display P3 — цвета должны переехать в sRGB, серый остаться серым
        let p3 = moxcms::ColorProfile::new_display_p3().encode().unwrap();
        let swapped = swap_resources(&bytes, &icc_resource(&p3));
        let (d, notes) = load_bytes_ex(&swapped).expect("P3 PSD loaded");
        assert!(notes.iter().any(|n| n.contains("P3") || n.contains("sRGB")), "нет замечания о профиле: {notes:?}");
        let c0 = paint_core::pixel::to_rgba8(d.layers[0].pixels.get(0, 0));
        let c1 = paint_core::pixel::to_rgba8(d.layers[0].pixels.get(1, 0));
        assert_ne!(&c0[..3], &[200u8, 150, 130][..], "P3-цвета должны измениться");
        assert!((c1[0] as i32 - 128).abs() <= 2 && (c1[0] as i32 - c1[1] as i32).abs() <= 2, "серый поплыл: {c1:?}");
        std::fs::remove_dir_all(dir).ok();
    }
}
