//! Формат PaintTool SAI Ver.1 (`.sai`): контейнер из страниц по 4096 байт, внутренняя
//! «файловая система» и растровые слои в плитках 32×32.
//!
//! Файл зашифрован постранично. Каждая 512-я страница — таблица с контрольными суммами и
//! номером следующей страницы, остальные — данные. После расшифровки внутри лежит FAT:
//! корень в странице 2, записи по 64 байта, папки и файлы. Слой — отдельный «файл» с
//! заголовком, строковыми блоками (`name`, `pfid`, …), картой плиток и потоками RLE.

use paint_core::pixel::Px;
use paint_core::tile::{ColorMap, TILE};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::Path;

pub const PAGE: usize = 4096;
pub const ROOT_PAGE: u32 = 2;

const USER_KEY: [u32; 256] = [
    0x9913D29E, 0x83F58D3D, 0xD0BE1526, 0x86442EB7, 0x7EC69BFB, 0x89D75F64,
    0xFB51B239, 0xFF097C56, 0xA206EF1E, 0x973D668D, 0xC383770D, 0x1CB4CCEB,
    0x36F7108B, 0x40336BCD, 0x84D123BD, 0xAFEF5DF3, 0x90326747, 0xCBFFA8DD,
    0x25B94703, 0xD7C5A4BA, 0xE40A17A0, 0xEADAE6F2, 0x6B738250, 0x76ECF24A,
    0x6F2746CC, 0x9BF95E24, 0x1ECA68C5, 0xE71C5929, 0x7817E56C, 0x2F99C471,
    0x395A32B9, 0x61438343, 0x5E3E4F88, 0x80A9332C, 0x1879C69F, 0x7A03D354,
    0x12E89720, 0xF980448E, 0x03643576, 0x963C1D7B, 0xBBED01D6, 0xC512A6B1,
    0x51CB492B, 0x44BADEC9, 0xB2D54BC1, 0x4E7C2893, 0x1531C9A3, 0x43A32CA5,
    0x55B25A87, 0x70D9FA79, 0xEF5B4AE3, 0x8AE7F495, 0x923A8505, 0x1D92650C,
    0xC94A9A5C, 0x27D4BB14, 0x1372A9F7, 0x0C19A7FE, 0x64FA1A53, 0xF1A2EB6D,
    0x9FEB910F, 0x4CE10C4E, 0x20825601, 0x7DFC98C4, 0xA046C808, 0x8E90E7BE,
    0x601DE357, 0xF360F37C, 0x00CD6F77, 0xCC6AB9D4, 0x24CC4E78, 0xAB1E0BFC,
    0x6A8BC585, 0xFD70ABF0, 0xD4A75261, 0x1ABF5834, 0x45DCFE17, 0x5F67E136,
    0x948FD915, 0x65AD9EF5, 0x81AB20E9, 0xD36EAF42, 0x0F7F45C7, 0x1BAE72D9,
    0xBE116AC6, 0xDF58B4D5, 0x3F0B960E, 0xC2613F98, 0xB065F8B0, 0x6259F975,
    0xC49AEE84, 0x29718963, 0x0B6D991D, 0x09CF7A37, 0x692A6DF8, 0x67B68B02,
    0x2E10DBC2, 0x6C34E93C, 0xA84B50A1, 0xAC6FC0BB, 0x5CA6184C, 0x34E46183,
    0x42B379A9, 0x79883AB6, 0x08750921, 0x35AF2B19, 0xF7AA886A, 0x49F281D3,
    0xA1768059, 0x14568CFD, 0x8B3625F6, 0x3E1B2D9D, 0xF60E14CE, 0x1157270A,
    0xDB5C7EB3, 0x738A0AFA, 0x19C248E5, 0x590CBD62, 0x7B37C312, 0xFC00B148,
    0xD808CF07, 0xD6BD1C82, 0xBD50F1D8, 0x91DEA3B8, 0xFA86B340, 0xF5DF2A80,
    0x9A7BEA6E, 0x1720B8F1, 0xED94A56B, 0xBF02BE28, 0x0D419FA8, 0x073B4DBC,
    0x829E3144, 0x029F43E1, 0x71E6D51F, 0xA9381F09, 0x583075E0, 0xE398D789,
    0xF0E31106, 0x75073EB5, 0x5704863E, 0x6EF1043B, 0xBC407F33, 0x8DBCFB25,
    0x886C8F22, 0x5AF4DD7A, 0x2CEACA35, 0x8FC969DC, 0x9DB8D6B4, 0xC65EDC2F,
    0xE60F9316, 0x0A84519A, 0x3A294011, 0xDCF3063F, 0x41621623, 0x228CB75B,
    0x28E9D166, 0xAE631B7F, 0x06D8C267, 0xDA693C94, 0x54A5E860, 0x7C2170F4,
    0xF2E294CB, 0x5B77A0F9, 0xB91522A6, 0xEC549500, 0x10DD78A7, 0x3823E458,
    0x77D3635A, 0x018E3069, 0xE039D055, 0xD5C341BF, 0x9C2400EA, 0x85C0A1D1,
    0x66059C86, 0x0416FF1A, 0xE27E05C8, 0xB19C4C2D, 0xFE4DF58F, 0xD2F0CE2A,
    0x32E013C0, 0xEED637D7, 0xE9FEC1E8, 0xA4890DCA, 0xF4180313, 0x7291738C,
    0xE1B053A2, 0x9801267E, 0x2DA15BDB, 0xADC4DA4F, 0xCF95D474, 0xC0265781,
    0x1F226CED, 0xA7472952, 0x3C5F0273, 0xC152BA68, 0xDD66F09B, 0x93C7EDCF,
    0x4F147404, 0x3193425D, 0x26B5768A, 0x0E683B2E, 0x952FDF30, 0x2A6BAE46,
    0xA3559270, 0xB781D897, 0xEB4ECB51, 0xDE49394D, 0x483F629C, 0x2153845E,
    0xB40D64E2, 0x47DB0ED0, 0x302D8E4B, 0x4BF8125F, 0x2BD2B0AC, 0x3DC836EC,
    0xC7871965, 0xB64C5CDE, 0x9EA8BC27, 0xD1853490, 0x3B42EC6F, 0x63A4FD91,
    0xAA289D18, 0x4D2B1E49, 0xB8A060AD, 0xB5F6C799, 0x6D1F7D1C, 0xBA8DAAE6,
    0xE51A0FC3, 0xD94890E7, 0x167DF6D2, 0x879BCD41, 0x5096AC1B, 0x05ACB5DA,
    0x375D24EE, 0x7F2EB6AA, 0xA535F738, 0xCAD0AD10, 0xF8456E3A, 0x23FD5492,
    0xB3745532, 0x53C1A272, 0x469DFCDF, 0xE897BF7D, 0xA6BBE2AE, 0x68CE38AF,
    0x5D783D0B, 0x524F21E4, 0x4A257B31, 0xCE7A07B2, 0x562CE045, 0x33B708A4,
    0x8CEE8AEF, 0xC8FB71FF, 0x74E52FAB, 0xCDB18796,
];

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

fn u16_at(d: &[u8], o: usize) -> io::Result<u16> {
    let s = d.get(o..o + 2).ok_or_else(|| bad("данные SAI оборваны"))?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn u32_at(d: &[u8], o: usize) -> io::Result<u32> {
    let s = d.get(o..o + 4).ok_or_else(|| bad("данные SAI оборваны"))?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// Расшифровывает все страницы файла на месте.
fn decrypt_volume(mut data: Vec<u8>) -> io::Result<Vec<u8>> {
    if data.is_empty() || !data.len().is_multiple_of(PAGE) {
        return Err(bad("размер файла SAI не кратен странице 4096"));
    }
    let pages = data.len() / PAGE;
    for p in 0..pages {
        let off = p * PAGE;
        if p % 512 == 0 {
            decrypt_table(p as u32, &mut data[off..off + PAGE]);
        } else {
            let table = p & !511;
            let checksum = {
                let e = table * PAGE + (p % 512) * 8;
                u32::from_le_bytes(data[e..e + 4].try_into().unwrap())
            };
            decrypt_data(checksum, &mut data[off..off + PAGE]);
        }
    }
    Ok(data)
}

fn decrypt_table(index: u32, block: &mut [u8]) {
    let mut prev = index & !511;
    for chunk in block.as_chunks_mut::<4>().0 {
        let cur = u32::from_le_bytes(*chunk);
        let key = USER_KEY[(prev >> 24) as usize & 255]
            .wrapping_add(USER_KEY[(prev >> 16) as usize & 255])
            .wrapping_add(USER_KEY[(prev >> 8) as usize & 255])
            .wrapping_add(USER_KEY[prev as usize & 255]);
        let x = prev ^ cur ^ key;
        prev = cur;
        chunk.copy_from_slice(&x.rotate_left(16).to_le_bytes());
    }
}

fn decrypt_data(vector: u32, block: &mut [u8]) {
    let mut prev = vector;
    for chunk in block.as_chunks_mut::<4>().0 {
        let cur = u32::from_le_bytes(*chunk);
        let key = USER_KEY[prev as usize & 255]
            .wrapping_add(USER_KEY[(prev >> 8) as usize & 255])
            .wrapping_add(USER_KEY[(prev >> 16) as usize & 255])
            .wrapping_add(USER_KEY[(prev >> 24) as usize & 255]);
        let val = cur.wrapping_sub(prev ^ key);
        chunk.copy_from_slice(&val.to_le_bytes());
        prev = cur;
    }
}

/// Запись FAT внутри файла SAI.
#[derive(Clone, Debug)]
pub struct VfsFile {
    pub name: String,
    pub block: u32,
    pub size: u32,
    pub folder: bool,
}

pub struct Volume {
    data: Vec<u8>,
    pages: usize,
}

impl Volume {
    pub fn open(path: &Path) -> io::Result<Self> {
        let data = decrypt_volume(fs::read(path)?)?;
        let pages = data.len() / PAGE;
        Ok(Self { data, pages })
    }

    fn page(&self, index: u32) -> io::Result<&[u8]> {
        let i = index as usize;
        if i >= self.pages {
            return Err(bad("страница SAI за пределами файла"));
        }
        Ok(&self.data[i * PAGE..(i + 1) * PAGE])
    }

    fn next(&self, index: u32) -> io::Result<u32> {
        let table = (index & !511) as usize;
        let entry = (index as usize & 511) * 8 + 4;
        u32_at(&self.data[table * PAGE..], entry)
    }

    /// Записи папки: блок FAT и продолжение по `NextBlock`.
    pub fn entries(&self, start: u32) -> io::Result<Vec<VfsFile>> {
        let mut out = Vec::new();
        let mut index = start;
        let mut guard = 0usize;
        while index != 0 {
            if guard > self.pages {
                return Err(bad("цикл в файловой системе SAI"));
            }
            guard += 1;
            let page = self.page(index)?;
            for e in page.as_chunks::<64>().0 {
                let flags = u32::from_le_bytes(e[0..4].try_into().unwrap());
                if flags == 0 {
                    return Ok(out);
                }
                let raw = &e[4..36];
                let len = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
                let name = decode_ansi(&raw[..len]);
                let folder = e[38] == 0x10;
                out.push(VfsFile {
                    name,
                    block: u32::from_le_bytes(e[40..44].try_into().unwrap()),
                    size: u32::from_le_bytes(e[44..48].try_into().unwrap()),
                    folder,
                });
            }
            index = self.next(index)?;
        }
        Ok(out)
    }

    /// Найти файл по пути внутри VFS (`/layers/00000002`).
    pub fn find(&self, path: &str) -> io::Result<Option<VfsFile>> {
        let mut current = ROOT_PAGE;
        let mut last = None;
        for part in path.split('/').filter(|p| !p.is_empty()) {
            let hit = self.entries(current)?.into_iter().find(|e| e.name == part);
            let Some(file) = hit else { return Ok(None) };
            last = Some(file.clone());
            if file.folder {
                current = file.block;
            } else {
                current = 0;
            }
        }
        Ok(last)
    }

    /// Прочитать файл цепочкой страниц, пропуская страницы таблиц.
    pub fn read_file(&self, file: &VfsFile) -> io::Result<Vec<u8>> {
        self.read_range(file.block, file.size)
    }

    pub fn read_range(&self, start: u32, size: u32) -> io::Result<Vec<u8>> {
        // Размер объявлен самим файлом. Он не может быть больше всего контейнера,
        // иначе повреждённая запись FAT могла бы запросить гигантское выделение памяти.
        if size as usize > self.data.len() {
            return Err(bad("размер файла внутри SAI больше контейнера"));
        }
        let mut out = Vec::with_capacity(size as usize);
        let mut index = start;
        let mut guard = 0usize;
        while out.len() < size as usize {
            if index == 0 {
                return Err(bad("файл SAI короче своего размера"));
            }
            if guard > self.pages {
                return Err(bad("цикл в цепочке страниц SAI"));
            }
            guard += 1;
            let page = self.page(index)?;
            let n = (size as usize - out.len()).min(PAGE);
            out.extend_from_slice(&page[..n]);
            if out.len() >= size as usize {
                break;
            }
            index = self.next(index)?;
        }
        Ok(out)
    }
}

/// ANSI-имя слоя. На Windows переводим через кодовую страницу системы,
/// иначе оставляем UTF-8/латиницу.
#[cfg(windows)]
fn decode_ansi(raw: &[u8]) -> String {
    if raw.is_empty() {
        return String::new();
    }
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_string();
    }
    use windows_sys::Win32::Globalization::{GetACP, MultiByteToWideChar};
    let mut wide = vec![0u16; raw.len() * 2 + 4];
    // SAFETY: оба буфера живы во время вызова; длины соответствуют их размерам.
    let n = unsafe { MultiByteToWideChar(GetACP(), 0, raw.as_ptr(), raw.len() as i32, wide.as_mut_ptr(), wide.len() as i32) };
    if n > 0 {
        return String::from_utf16_lossy(&wide[..n as usize]);
    }
    String::from_utf8_lossy(raw).into_owned()
}

#[cfg(not(windows))]
fn decode_ansi(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).into_owned()
}

#[derive(Clone, Debug)]
pub struct Sai1Layer {
    pub id: u32,
    /// 3 — растровый слой, 5 — контур, 6 — маска, 8 — папка.
    pub kind: u16,
    /// Лево, верх, ширина, высота в точках; ширина и высота кратны 32.
    pub bounds: [i32; 4],
    pub opacity: u8,
    pub visible: bool,
    pub preserve: bool,
    pub clipping: bool,
    /// `norm`, `mult`, `scrn`, `pass`, …
    pub blend: String,
    pub name: String,
    pub parent: Option<u32>,
    pub folder_open: bool,
    /// Файл слоя внутри VFS.
    pub file: VfsFile,
}

#[derive(Clone, Debug)]
pub struct Sai1Info {
    pub width: u32,
    pub height: u32,
    /// Разрешение из блока `canvas`, если найдено (точек на дюйм).
    pub dpi: Option<f64>,
    pub layers: Vec<Sai1Layer>,
}

fn parse_canvas(data: &[u8]) -> io::Result<(u32, u32, Option<f64>)> {
    if data.len() < 12 {
        return Err(bad("заголовок холста SAI короче 12 байт"));
    }
    let width = u32_at(data, 4)?;
    let height = u32_at(data, 8)?;
    if !(1..=100_000).contains(&width) || !(1..=100_000).contains(&height) {
        return Err(bad("неверный размер холста SAI"));
    }
    // Дальше идут строковые блоки с обратным порядком байт (`oser` = `reso`).
    let mut dpi = None;
    let mut o = 12usize;
    while o + 4 <= data.len() {
        let tag = u32_at(data, o)?;
        o += 4;
        if tag == 0 {
            break;
        }
        let len = u32_at(data, o)? as usize;
        o += 4;
        let body = data.get(o..o + len).ok_or_else(|| bad("блок холста SAI оборван"))?;
        if tag.to_be_bytes() == *b"reso" && body.len() >= 8 {
            // В файле SAI 1 разрешение записано парой 16-битных значений; берём первое
            // ненулевое как точки на дюйм.
            let x = u16::from_le_bytes([body[0], body[1]]) as f64;
            let y = u16::from_le_bytes([body[2], body[3]]) as f64;
            let n = if x > 0.0 { x } else { y };
            if (24.0..=1200.0).contains(&n) {
                dpi = Some(n);
            }
        }
        o += len;
    }
    Ok((width, height, dpi))
}

fn parse_layer_meta(data: &[u8], file: &VfsFile, folder: bool) -> io::Result<Sai1Layer> {
    if data.len() < 37 {
        return Err(bad("заголовок слоя SAI короче 37 байт"));
    }
    let kind = u32_at(data, 0)? as u16;
    let id = u32_at(data, 4)?;
    let x = u32_at(data, 8)? as i32;
    let y = u32_at(data, 12)? as i32;
    let w = u32_at(data, 16)? as i32;
    let h = u32_at(data, 20)? as i32;
    if w < 0 || h < 0 || w > 100_000 || h > 100_000 {
        return Err(bad("неправдоподобные границы слоя SAI"));
    }
    let opacity = data[28];
    let visible = data[29] != 0;
    let preserve = data[30] != 0;
    let clipping = data[31] != 0;
    let blend = u32_at(data, 33)?.to_be_bytes();
    let blend = String::from_utf8_lossy(&blend).trim_end_matches('\0').to_string();
    let mut name = String::new();
    let mut parent = None;
    let mut folder_open = false;
    let mut o = 37usize;
    while o + 4 <= data.len() {
        let tag = u32_at(data, o)?;
        o += 4;
        if tag == 0 {
            break;
        }
        let len = u32_at(data, o)? as usize;
        o += 4;
        let body = data.get(o..o + len).ok_or_else(|| bad("строковый блок слоя SAI оборван"))?;
        match &tag.to_be_bytes() {
            b"name" => {
                let end = body.iter().position(|&b| b == 0).unwrap_or(body.len());
                name = decode_ansi(&body[..end]);
            }
            b"pfid" if body.len() >= 4 => parent = Some(u32_at(body, 0)?),
            b"fopn" => folder_open = body.first().is_some_and(|&b| b != 0),
            _ => {}
        }
        o += len;
    }
    Ok(Sai1Layer {
        id,
        kind: if folder { 8 } else { kind },
        bounds: [x, y, w, h],
        opacity,
        visible,
        preserve,
        clipping,
        blend,
        name,
        parent,
        folder_open,
        file: file.clone(),
    })
}

fn read_laytbl(data: &[u8]) -> io::Result<Vec<(u32, u16)>> {
    if data.len() < 4 {
        return Err(bad("таблица слоёв SAI пуста"));
    }
    let count = u32_at(data, 0)? as usize;
    if count > 100_000 || 4 + count * 8 > data.len() {
        return Err(bad("таблица слоёв SAI повреждена"));
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let o = 4 + i * 8;
        out.push((u32_at(data, o)?, u16_at(data, o + 4)?));
    }
    Ok(out)
}

/// Открыть `.sai` и прочитать оглавление и описания слоёв.
pub fn read_info(path: &Path) -> io::Result<(Volume, Sai1Info)> {
    let volume = Volume::open(path)?;
    let canvas = volume.find("/canvas")?.ok_or_else(|| bad("в файле SAI нет блока canvas"))?;
    let canvas_data = volume.read_file(&canvas)?;
    let (width, height, dpi) = parse_canvas(&canvas_data)?;
    let laytbl = volume.find("/laytbl")?.ok_or_else(|| bad("в файле SAI нет таблицы слоёв"))?;
    let laytbl_data = volume.read_file(&laytbl)?;
    let table = read_laytbl(&laytbl_data)?;
    let mut layers = Vec::with_capacity(table.len());
    for (id, kind) in table {
        let path = format!("/layers/{id:08x}");
        let Some(file) = volume.find(&path)? else {
            return Err(bad(format!("слой {id:08x} отсутствует в файле SAI")));
        };
        let head = volume.read_range(file.block, file.size.min(8192))?;
        layers.push(parse_layer_meta(&head, &file, kind == 8)?);
        // Имя и `pfid` могут лежать за первой страницей у очень больших имён — крайне редко;
        // тогда дочитываем весь файл описания, если он небольшой.
        if layers.last().is_some_and(|l| l.name.is_empty()) && file.size <= 1 << 20 {
            let all = volume.read_file(&file)?;
            if all.len() > head.len() {
                let last = layers.len() - 1;
                layers[last] = parse_layer_meta(&all, &file, kind == 8)?;
            }
        }
    }
    Ok((volume, Sai1Info { width, height, dpi, layers }))
}

/// Распаковать поток PackBits в ровно 1024 байта (переполнение обрезаем, недостачу — нулями).
fn rle(src: &[u8]) -> Vec<u8> {
    const N: usize = 1024;
    let mut out = vec![0u8; N];
    let mut w = 0usize;
    let mut i = 0usize;
    while w < N && i < src.len() {
        let len = src[i] as usize;
        i += 1;
        if len == 128 {
            continue;
        }
        if len < 128 {
            let n = len + 1;
            let take = n.min(N - w);
            let available = src.len().saturating_sub(i).min(take);
            out[w..w + available].copy_from_slice(&src[i..i + available]);
            i = (i + n).min(src.len());
            w += take;
        } else {
            let n = (len ^ 0xff) + 2;
            if i >= src.len() {
                break;
            }
            let v = src[i];
            i += 1;
            let take = n.min(N - w);
            out[w..w + take].fill(v);
            w += take;
        }
    }
    out
}

/// Предумноженный BGRA 8 бит → предумноженный RGBA 15 бит ядра.
fn px8(b: u8, g: u8, r: u8, a: u8) -> Px {
    if a == 0 {
        return [0; 4];
    }
    let scale = |v: u8| -> u16 { ((v as u32 * 32768 + 127) / 255) as u16 };
    let a15 = scale(a);
    [scale(r).min(a15), scale(g).min(a15), scale(b).min(a15), a15]
}

/// Положить плитку 32×32 в карту цвета; каждая такая плитка целиком лежит в одной плитке
/// ядра 64×64 (смещение 0 или 32).
fn put_block(map: &mut ColorMap, x0: i32, y0: i32, pixels: &[Px]) {
    // Границы слоя в SAI 1 могут быть не кратны 32 (слой сдвинут за холст), поэтому плитка
    // 32×32 может пересекать границы плиток ядра 64×64. Режем её по строкам на куски.
    for y in 0..32usize {
        let gy = y0 + y as i32;
        let ky = gy.div_euclid(TILE);
        let oy = gy.rem_euclid(TILE) as usize;
        let mut x = 0usize;
        while x < 32 {
            let gx = x0 + x as i32;
            let kx = gx.div_euclid(TILE);
            let ox = gx.rem_euclid(TILE) as usize;
            let n = (32 - x).min(TILE as usize - ox);
            let tile = map.tile_mut((kx, ky));
            let dst = oy * TILE as usize + ox;
            tile.0[dst..dst + n].copy_from_slice(&pixels[y * 32 + x..y * 32 + x + n]);
            x += n;
        }
    }
}

/// SAI 1 хранит рабочий запас 8 пикселей сверху и слева от видимого прямоугольника
/// слоя: `Bounds.X/Y` указывают внутрь растра, а не на его первый пиксель. Проверено
/// по трём документам и собственным выгрузкам SAI (TIFF/PNG): все совпадают при
/// `Bounds - (8, 8)`.
const LAYER_MARGIN: i32 = 8;

/// Пиксели растрового слоя SAI 1.
pub fn read_layer(volume: &Volume, layer: &Sai1Layer) -> io::Result<ColorMap> {
    let mut map = ColorMap::new();
    if layer.kind != 3 {
        return Ok(map);
    }
    let [x, y, w, h] = layer.bounds;
    if w <= 0 || h <= 0 {
        return Ok(map);
    }
    if w % 32 != 0 || h % 32 != 0 {
        return Err(bad(format!("размер слоя SAI {}×{} не кратен 32", w, h)));
    }
    if w > 100_000 || h > 100_000 {
        return Err(bad("слой SAI слишком велик"));
    }
    let data = volume.read_file(&layer.file)?;
    if data.len() < 37 {
        return Err(bad("файл слоя SAI короче заголовка"));
    }
    let mut o = 37usize;
    while o + 4 <= data.len() {
        let tag = u32_at(&data, o)?;
        o += 4;
        if tag == 0 {
            break;
        }
        let len = u32_at(&data, o)? as usize;
        o += 4;
        o = o.checked_add(len).ok_or_else(|| bad("блок слоя SAI выходит за файл"))?;
        if o > data.len() {
            return Err(bad("строковый блок слоя SAI выходит за файл"));
        }
    }
    let tx = (w / 32) as usize;
    let ty = (h / 32) as usize;
    let tiles = tx.checked_mul(ty).ok_or_else(|| bad("карта плиток слоя SAI переполнена"))?;
    let blockmap = data.get(o..o + tiles).ok_or_else(|| bad("карта плиток слоя SAI оборвана"))?;
    o += tiles;
    for by in 0..ty {
        for bx in 0..tx {
            if blockmap[by * tx + bx] == 0 {
                continue;
            }
            let mut channels: [Option<Vec<u8>>; 4] = [None, None, None, None];
            for c in 0..8usize {
                let len = u16_at(&data, o)? as usize;
                o += 2;
                if len == 0 {
                    break;
                }
                let body = data.get(o..o + len).ok_or_else(|| bad("поток RLE слоя SAI оборван"))?;
                o += len;
                if let Some(channel) = channels.get_mut(c) {
                    *channel = Some(rle(body));
                }
            }
            let (Some(b), Some(g), Some(r), Some(a)) = (&channels[0], &channels[1], &channels[2], &channels[3]) else {
                continue;
            };
            let mut pixels = vec![[0u16; 4]; 1024];
            for i in 0..1024 {
                pixels[i] = px8(b[i], g[i], r[i], a[i]);
            }
            put_block(
                &mut map,
                x - LAYER_MARGIN + bx as i32 * 32,
                y - LAYER_MARGIN + by as i32 * 32,
                &pixels,
            );
        }
    }
    Ok(map)
}

/// Дерево слоёв: `laytbl` идёт снизу вверх, `pfid` задаёт папку.
pub fn layer_children(layers: &[Sai1Layer]) -> HashMap<u32, Vec<usize>> {
    let ids: HashSet<u32> = layers.iter().map(|l| l.id).collect();
    let mut out: HashMap<u32, Vec<usize>> = HashMap::new();
    for (i, l) in layers.iter().enumerate() {
        if let Some(p) = l.parent.filter(|p| ids.contains(p)) {
            out.entry(p).or_default().push(i);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Volume, PAGE};

    #[test]
    fn declared_file_size_cannot_exceed_container() {
        let volume = Volume { data: vec![0; PAGE], pages: 1 };
        assert!(volume.read_range(0, u32::MAX).is_err());
    }
}
