//! Photoshop tool presets (`.tpl`): `8BTP` blocks; `tptp` holds tool descriptors, `tpbd` holds
//! sampled brush tip images addressed by UUID from `Brsh.sampledData`.

use super::{GrayTile, ImportedBrush, ImportedDual, MaskMode, ParsedFile};
use crate::descriptor::{self, Value};
use std::collections::HashMap;

pub fn is_tpl(bytes: &[u8]) -> bool {
    bytes.starts_with(b"8BTP")
}

struct Block<'a> {
    key: [u8; 4],
    data: &'a [u8],
}

fn blocks(bytes: &[u8]) -> Result<Vec<Block<'_>>, String> {
    if !is_tpl(bytes) || bytes.len() < 12 {
        return Err("the .tpl header is incomplete".into());
    }
    let version = u32::from_be_bytes(bytes[4..8].try_into().map_err(|_| "the .tpl version is damaged")?);
    if !matches!(version, 2 | 3) {
        return Err(format!("tool preset version {version} is not supported"));
    }
    let count = u32::from_be_bytes(bytes[8..12].try_into().map_err(|_| "the .tpl block count is damaged")?);
    if count > 256 {
        return Err("the .tpl block count is unreasonable".into());
    }
    let mut out = Vec::with_capacity(count as usize);
    let mut p = 12;
    for _ in 0..count {
        let sig = bytes.get(p..p + 4).ok_or("a .tpl block is truncated")?;
        if sig != b"8BIM" {
            return Err("a .tpl block has no 8BIM signature".into());
        }
        let key: [u8; 4] = bytes.get(p + 4..p + 8).ok_or("a .tpl block key is truncated")?.try_into().map_err(|_| "a .tpl block key is truncated")?;
        let len = u32::from_be_bytes(bytes.get(p + 8..p + 12).ok_or("a .tpl block length is truncated")?.try_into().map_err(|_| "a .tpl block length is truncated")?) as usize;
        let data = bytes.get(p + 12..p + 12 + len).ok_or("a .tpl block runs past the file")?;
        out.push(Block { key, data });
        p += 12 + len + (4 - len % 4) % 4;
    }
    Ok(out)
}

fn tools(data: &[u8]) -> Result<Vec<(String, Value)>, String> {
    if data.len() < 4 {
        return Err("the .tpl tool list is incomplete".into());
    }
    let count = u32::from_be_bytes(data[0..4].try_into().map_err(|_| "the .tpl tool count is damaged")?);
    if count > 10_000 {
        return Err("the .tpl tool count is unreasonable".into());
    }
    let mut out = Vec::with_capacity(count as usize);
    let mut p = 4usize;
    for _ in 0..count {
        let n = u32::from_be_bytes(data.get(p..p + 4).ok_or("a .tpl tool name is truncated")?.try_into().map_err(|_| "a .tpl tool name is truncated")?) as usize;
        p += 4;
        if n > 1_048_576 || p + 2 * n + 4 > data.len() {
            return Err("a .tpl tool name length is unreasonable".into());
        }
        let units: Vec<u16> = data[p..p + 2 * n].chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        let name = String::from_utf16_lossy(&units).trim_end_matches('\0').trim().to_string();
        p += 2 * n;
        let rest = data.get(p..).ok_or("a .tpl tool descriptor is truncated")?;
        let (desc, used) = descriptor::read_prefix(rest).map_err(|e| format!("a tool descriptor could not be read: {e}"))?;
        p += used;
        let name = match name.rsplit_once('=') {
            Some((_, tail)) if name.starts_with("$$$/") => tail.trim().to_string(),
            _ => name,
        };
        out.push((name, desc));
    }
    Ok(out)
}

/// Sampled tips and patterns stored in the `tpbd` block: UUID -> raw chunk (after `$uuid`).
fn sampled_blobs<'a>(blocks: &[Block<'a>]) -> HashMap<String, &'a [u8]> {
    let mut map = HashMap::new();
    for b in blocks.iter().filter(|b| &b.key == b"tpbd") {
        let d = b.data;
        let mut p = 0usize;
        while p + 41 <= d.len() && map.len() < 8192 {
            let len = u32::from_be_bytes([d[p], d[p + 1], d[p + 2], d[p + 3]]) as usize;
            let end = match p.checked_add(4).and_then(|v| v.checked_add(len)) {
                Some(e) if len >= 37 && e <= d.len() => e,
                _ => break,
            };
            let chunk = &d[p + 4..end];
            if chunk[0] == b'$' && chunk[1..37].iter().all(|c| c.is_ascii_graphic()) {
                let id = String::from_utf8_lossy(&chunk[1..37]).into_owned();
                map.insert(id, &chunk[37..]);
            }
            // Records are padded to a 4-byte boundary.
            p = (end + 3) & !3;
        }
    }
    map
}

/// Decode a sampled tip image: 8 bytes of u16 bounds followed by the Photoshop ABR image
/// (four i32 bounds, u16 depth, u8 PackBits/raw compression, row counts and pixels).
fn sampled_tile(blob: &[u8]) -> Option<GrayTile> {
    let d = blob.get(10..)?;
    if d.len() < 25 {
        return None;
    }
    let i32be = |o: usize| i32::from_be_bytes([d[o], d[o + 1], d[o + 2], d[o + 3]]);
    let (top, left, bottom, right) = (i32be(0), i32be(4), i32be(8), i32be(12));
    let depth = u16::from_be_bytes([d[16], d[17]]);
    let comp = d[18];
    let w = i64::from(right) - i64::from(left);
    let h = i64::from(bottom) - i64::from(top);
    if !(1..=8192).contains(&w) || !(1..=8192).contains(&h) || !(depth == 8 || depth == 16) {
        return None;
    }
    let (w, h, bpp) = (w as usize, h as usize, depth as usize / 8);
    let row = w * bpp;
    let mut p = 19usize;
    let raw = if comp == 0 {
        let end = p.checked_add(row.checked_mul(h)?)?;
        d.get(p..end)?.to_vec()
    } else {
        let count_end = p.checked_add(h * 2)?;
        let counts = d.get(p..count_end)?;
        p = count_end;
        if row.checked_mul(h)? > counts.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]]) as usize).sum::<usize>().saturating_mul(128) {
            return None;
        }
        let mut out = Vec::with_capacity(row * h);
        for c in counts.chunks_exact(2) {
            let n = u16::from_be_bytes([c[0], c[1]]) as usize;
            let end = p.checked_add(n)?;
            let packed = d.get(p..end)?;
            out.extend(crate::psd::unpackbits(packed, row).ok()?);
            p = end;
        }
        out
    };
    let alpha = if bpp == 1 { raw } else { raw.as_chunks::<2>().0.iter().map(|c| c[0]).collect() };
    let data: Vec<u16> = alpha.iter().map(|&a| u16::from(a) * 257).collect();
    Some(super::fit_tile(GrayTile { width: w as u32, height: h as u32, data: data.into() }, super::MAX_TIP_EDGE))
}

const BRUSH_KEYS: [&str; 6] = ["Dmtr", "Hrdn", "Spcn", "Angl", "Rndn", "Cntc"];

/// Inner brush descriptor (`Brsh`) of a tool preset. Returns the descriptor and whether the
/// dynamics live on the outer tool descriptor (normal Photoshop layout).
fn brush_of<'a>(tool: &'a Value) -> Option<(&'a Value, bool)> {
    if let Some(d) = tool.get("Brsh") {
        match d {
            Value::Object(_, _) => return Some((d, true)),
            Value::List(values) => {
                if let Some(d) = values.iter().find(|v| matches!(v, Value::Object(_, _))) {
                    return Some((d, true));
                }
            }
            _ => {}
        }
    }
    if tool.class() == Some("Brsh") || BRUSH_KEYS.iter().any(|k| tool.get(k).is_some()) {
        return Some((tool, false));
    }
    None
}

fn var_control(tool: &Value, key: &str) -> (i32, f32) {
    let Some(v) = tool.get(key) else { return (0, 0.0) };
    let ctrl = v.get("bVTy").and_then(Value::num).unwrap_or(0.0) as i32;
    let jitter = (v.get("jitter").and_then(Value::num).unwrap_or(0.0) / 100.0).clamp(0.0, 1.0) as f32;
    (ctrl, jitter)
}

fn min_pct(tool: &Value, key: &str, default: f32) -> f32 {
    (tool.get(key).and_then(|v| v.get("Mnm ")).and_then(Value::num).unwrap_or(default as f64) / 100.0).clamp(0.0, 1.0) as f32
}

fn sample_tip(brush: &Value, blobs: &HashMap<String, &[u8]>, cache: &mut HashMap<String, Option<GrayTile>>) -> Option<GrayTile> {
    if brush.class() != Some("sampledBrush") && brush.get("sampledData").is_none() {
        return None;
    }
    let id = brush.get("sampledData").and_then(Value::text)?.trim();
    if id.is_empty() {
        return None;
    }
    if !cache.contains_key(id) {
        let decoded = blobs.get(id).and_then(|b| sampled_tile(b));
        cache.insert(id.to_string(), decoded);
    }
    cache.get(id).cloned().flatten()
}

fn dual_mode(v: &Value) -> MaskMode {
    // Полный набор режимов Photoshop/PhotoCraft `BlnM` (см. `mask_mode` в abr_map.rs).
    let name = match v.get("BlnM") {
        Some(Value::Enum(_, b)) => b.as_str(),
        _ => "",
    };
    match name {
        "Nrml" | "Normal" => MaskMode::Normal,
        "Mltp" | "MltN" | "MltD" | "MltL" => MaskMode::Multiply,
        "Sbtr" => MaskMode::LinearBurn,
        "Drkn" => MaskMode::Darken,
        "Ovrl" => MaskMode::Overlay,
        "CDdg" => MaskMode::ColorDodge,
        "CBrn" => MaskMode::ColorBurn,
        "linearBurn" | "Lbrn" => MaskMode::LinearBurn,
        "hardMix" => MaskMode::HardMix,
        "linearHeight" => MaskMode::LinearHeight,
        "height" | "Hght" => MaskMode::LinearHeight,
        _ => MaskMode::Multiply,
    }
}

fn map_tool(name: &str, tool: &Value, blobs: &HashMap<String, &[u8]>, cache: &mut HashMap<String, Option<GrayTile>>) -> Option<ImportedBrush> {
    let (brush, nested) = brush_of(tool)?;
    let dynv = if nested { tool } else { brush };
    let num = |v: &Value, k: &str| v.get(k).and_then(Value::num);
    let on = |v: &Value, k: &str| v.get(k).and_then(Value::bool).unwrap_or(false);
    let size = num(brush, "Dmtr").or_else(|| num(dynv, "Dmtr")).unwrap_or(40.0).clamp(1.0, 5000.0) as f32;
    let mut b = ImportedBrush::new(name, size);
    // Hardness: computed round tip; sampled tips carry their own alpha.
    b.hardness = if brush.class() == Some("computedBrush") || brush.get("Hrdn").is_some() {
        (num(brush, "Hrdn").unwrap_or(100.0) / 100.0).clamp(0.0, 1.0) as f32
    } else {
        1.0
    };
    if let Some(tip) = sample_tip(brush, blobs, cache) {
        b.tip = Some(tip);
    }
    let spacing = num(brush, "Spcn").or_else(|| num(dynv, "Spcn")).unwrap_or(25.0);
    b.spacing = (spacing / 100.0).clamp(0.01, 10.0) as f32;
    b.angle = num(brush, "Angl").unwrap_or(0.0) as f32;
    b.roundness = (num(brush, "Rndn").unwrap_or(100.0) / 100.0).clamp(0.01, 1.0) as f32;

    let opacity = (num(dynv, "Opct").or_else(|| tool.get("toolOptions").and_then(|o| num(o, "Opct"))).unwrap_or(100.0) / 100.0).clamp(0.01, 1.0) as f32;
    let flow = (num(dynv, "flow").or_else(|| tool.get("toolOptions").and_then(|o| num(o, "flow"))).unwrap_or(100.0) / 100.0).clamp(0.0, 1.0) as f32;
    b.opacity = opacity;
    b.flow = flow;
    let wet = on(dynv, "Wtdg")
        || on(tool, "Wtdg")
        || on(brush, "Wtdg")
        || tool.get("toolOptions").is_some_and(|o| on(o, "Wtdg"));
    b.wet_edges = if wet { 0.5 } else { 0.0 };

    let (sz_ctrl, sz_jitter) = var_control(dynv, "szVr");
    let (_, ang_jitter) = var_control(dynv, "angleDynamics");
    let (_, rnd_jitter) = var_control(dynv, "roundnessDynamics");
    let tip_dyn = dynv.get("useTipDynamics").and_then(Value::bool).unwrap_or(true);
    let size_pressure = (sz_ctrl == 2 || on(dynv, "usePressureOverridesSize")) && tip_dyn;
    if size_pressure {
        let min = (num(dynv, "minimumDiameter").unwrap_or(0.0) / 100.0).clamp(0.0, 1.0) as f32;
        b.pressure_size = true;
        b.min_size = if min >= 0.999 { 0.0 } else { min };
    }
    if on(dynv, "useTipDynamics") {
        let min_ratio = (num(dynv, "minimumRoundness").unwrap_or(0.0) / 100.0).clamp(0.0, 1.0) as f32;
        b.size_jitter = sz_jitter;
        b.angle_jitter = ang_jitter;
        b.roundness_jitter = rnd_jitter * (1.0 - min_ratio);
    }
    let (op_ctrl, _) = var_control(dynv, "opVr");
    let (pr_ctrl, _) = var_control(dynv, "prVr");
    let paint_dyn = dynv.get("usePaintDynamics").and_then(Value::bool).unwrap_or(true);
    if (op_ctrl == 2 || pr_ctrl == 2 || on(dynv, "usePressureOverridesOpacity")) && paint_dyn {
        b.pressure_opacity = true;
        b.min_opacity = if op_ctrl == 2 { min_pct(dynv, "opVr", 0.0) } else { min_pct(dynv, "prVr", 0.0) };
    }
    if on(dynv, "useScatter") {
        let sd = dynv.get("scatterDynamics");
        let amount = sd.and_then(|v| num(v, "jitter")).or_else(|| num(dynv, "Scat")).unwrap_or(0.0);
        b.scatter = (amount / 100.0).clamp(0.0, 10.0) as f32;
        b.scatter_both_axes = on(dynv, "bothAxes");
        b.scatter_count = num(dynv, "Cnt ").or_else(|| num(dynv, "countDynamics")).unwrap_or(1.0).round().clamp(1.0, 16.0) as u32;
    }
    if let Some(col) = dynv.get("clVr").and_then(|v| num(v, "jitter")) {
        b.fg_bg_jitter = (col / 100.0).clamp(0.0, 1.0) as f32;
    }
    if let Some(db) = dynv.get("dualBrush") {
        if on(db, "useDualBrush") {
            if let Some(inner) = db.get("Brsh") {
                let dsize = num(inner, "Dmtr").unwrap_or(40.0).clamp(1.0, 5000.0) as f32;
                let dspacing = num(inner, "Spcn").or_else(|| num(db, "Spcn")).unwrap_or(25.0) as f32 / 100.0;
                // PhotoCraft для dualBrush всегда берёт scatterDynamics.jitter (не gating useScatter).
                let dscatter = (db.get("scatterDynamics").and_then(|v| num(v, "jitter")).unwrap_or(0.0) / 100.0).clamp(0.0, 2.0) as f32;
                b.dual = Some(ImportedDual {
                    tip: sample_tip(inner, blobs, cache),
                    size: dsize,
                    spacing: dspacing.clamp(0.01, 10.0),
                    opacity: 1.0,
                    flow: 1.0,
                    hardness: if inner.get("Hrdn").is_some() { (num(inner, "Hrdn").unwrap_or(100.0) / 100.0).clamp(0.0, 1.0) as f32 } else { 1.0 },
                    roundness: (num(inner, "Rndn").unwrap_or(100.0) / 100.0).clamp(0.01, 1.0) as f32,
                    angle: num(inner, "Angl").unwrap_or(0.0) as f32,
                    mode: dual_mode(db),
                    scatter: dscatter,
                    both_axes: on(db, "bothAxes"),
                    count: num(db, "Cnt ").unwrap_or(1.0).round().clamp(1.0, 16.0) as u32,
                    flip: on(db, "Flip"),
                });
            }
        }
    }
    Some(b)
}

pub fn parse(bytes: &[u8], file_name: &str) -> Result<ParsedFile, String> {
    let blocks = blocks(bytes)?;
    let blobs = sampled_blobs(&blocks);
    let mut cache: HashMap<String, Option<GrayTile>> = HashMap::new();
    let mut warnings = Vec::new();
    let mut brushes = Vec::new();
    let mut skipped = 0;
    for b in blocks.iter().filter(|b| &b.key == b"tptp") {
        for (name, tool) in tools(b.data)? {
            let fallback = super::stem_of(file_name);
            let tool_name = if name.trim().is_empty() { fallback.as_str() } else { name.trim() };
            let Some(brush) = map_tool(tool_name, &tool, &blobs, &mut cache) else {
                skipped += 1;
                continue;
            };
            brushes.push(brush);
        }
    }
    if skipped > 0 {
        warnings.push(format!("{skipped} tool presets that are not brushes were skipped"));
    }
    if brushes.is_empty() {
        return Err("the .tpl holds no brush tool presets".into());
    }
    Ok(ParsedFile { brushes, warnings })
}
