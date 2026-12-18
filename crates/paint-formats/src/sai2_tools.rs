//! SAI2 画笔预设与分组：读取 `settings\custool\nrm` 下的
//! `.saitdat` / `.saitgrp` / `.saitlnk` / `.saitset`。
//!
//! 文件是纯文本 `key=TYPE:VALUE`：`I` 整数、`D` 浮点、`U` / `S` 字符串；
//! 单独一行 `.` 分段，`--EOF--` 收尾。所有键按原顺序保留（含未知键），
//! 这样写回时不会丢 SAI2 的配置。
//!
//! 组文件的 `数字=工具号` 就是槽位表：`row = 槽位 / 4`、`col = 槽位 % 4`。
//! 空槽位不压缩、不重排——SAI2 正是用它做视觉分组。槽位还可以指向
//! `.saitlnk`（只有 `tarcat` 与 `tarid` 两个键），一支笔挂在多个组里而不复制参数。

use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use paint_core::{mix::MixParams, BrushParams};

/// 组槽位网格固定 4 列（见 `docs` 里的实测：画具风 0/4/5/6/7 → 1 个 + 4 个）。
pub const GRID_COLS: usize = 4;

// ---------------------------------------------------------------------------
// 通用 key=TYPE:VALUE
// ---------------------------------------------------------------------------

/// 一个配置值。`Raw` 保存无法归类的原文，保证写回不丢。
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Int(i64),
    Float(f64),
    Text(String),
    Raw(String),
}

impl Value {
    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(v) => Some(*v),
            Value::Float(v) => Some(*v as i64),
            Value::Text(t) | Value::Raw(t) => t.trim().parse().ok(),
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Int(v) => Some(*v as f64),
            Value::Float(v) => Some(*v),
            Value::Text(t) | Value::Raw(t) => t.trim().parse().ok(),
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Text(t) | Value::Raw(t) => Some(t),
            _ => None,
        }
    }

    pub fn encode(&self) -> String {
        match self {
            Value::Int(v) => format!("I:{v}"),
            Value::Float(v) => format!("D:{v}"),
            Value::Text(t) => format!("U:{t}"),
            Value::Raw(t) => t.clone(),
        }
    }
}

/// 解析错误带行号，方便定位坏掉的配置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "第 {} 行：{}", self.line, self.message)
    }
}

impl std::error::Error for ParseError {}

/// 保序的键值表。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Preset {
    pub entries: Vec<(String, Value)>,
}

impl Preset {
    pub fn parse(text: &str) -> Result<Self, ParseError> {
        let text = text.strip_prefix('\u{feff}').unwrap_or(text);
        let mut entries = Vec::new();
        for (index, raw) in text.lines().enumerate() {
            let line = raw.trim_end_matches('\r').trim();
            if line.is_empty() || line == "." || line == "--EOF--" {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(ParseError { line: index + 1, message: format!("缺少 '='：{line}") });
            };
            let key = key.trim();
            if key.is_empty() {
                return Err(ParseError { line: index + 1, message: "键为空".into() });
            }
            entries.push((key.to_string(), parse_value(value)));
        }
        Ok(Self { entries })
    }

    /// 规范化文本：按原顺序、`--EOF--` 收尾。分段符 `.` 不保留。
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for (key, value) in &self.entries {
            out.push_str(key);
            out.push('=');
            out.push_str(&value.encode());
            out.push('\n');
        }
        out.push_str("--EOF--\n");
        out
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// 有则改、无则追加（保持原位置）。
    pub fn set(&mut self, key: &str, value: Value) {
        if let Some(pair) = self.entries.iter_mut().find(|(k, _)| k == key) {
            pair.1 = value;
        } else {
            self.entries.push((key.to_string(), value));
        }
    }

    pub fn int(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(Value::as_int)
    }

    pub fn float(&self, key: &str) -> Option<f64> {
        self.get(key).and_then(Value::as_f64)
    }

    pub fn text(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_str)
    }

    pub fn flag(&self, key: &str) -> Option<bool> {
        self.int(key).map(|v| v != 0)
    }

    /// 整数或浮点都当数字读。
    pub fn number(&self, key: &str) -> Option<f64> {
        self.float(key)
    }
}

fn parse_value(raw: &str) -> Value {
    let bytes = raw.as_bytes();
    let (kind, body) = if bytes.len() >= 2 && bytes[1] == b':' { (bytes[0], &raw[2..]) } else { (b'S', raw) };
    match kind {
        b'I' => body.trim().parse::<i64>().map_or_else(|_| Value::Raw(raw.to_string()), Value::Int),
        b'D' => body.trim().parse::<f64>().map_or_else(|_| Value::Raw(raw.to_string()), Value::Float),
        b'U' | b'S' => Value::Text(body.to_string()),
        _ => Value::Raw(raw.to_string()),
    }
}

// ---------------------------------------------------------------------------
// 画笔引擎
// ---------------------------------------------------------------------------

/// `tidstr` 里的引擎。命名沿用 SAI2 的字符串，未知值落到 `Unknown`。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    Pencil,
    Airbrush,
    Brush,
    Water,
    Marker,
    Eraser,
    SelPen,
    SelErs,
    Bucket,
    Gradation,
    Blur,
    EffPen,
    Scatter,
    Smudge,
    BinPen,
    DotPen,
    BinErs,
    BSelPen,
    BSelErs,
    Unknown,
}

impl Engine {
    pub fn from_tid(tid: &str) -> Self {
        match tid.trim() {
            "pencil" => Self::Pencil,
            "airbrush" => Self::Airbrush,
            "brush" => Self::Brush,
            "water" => Self::Water,
            "marker" => Self::Marker,
            "eraser" => Self::Eraser,
            "selpen" => Self::SelPen,
            "selers" => Self::SelErs,
            "bucket" => Self::Bucket,
            "gradation" => Self::Gradation,
            "blur" => Self::Blur,
            "effpen" => Self::EffPen,
            "scatter" => Self::Scatter,
            "smudge" => Self::Smudge,
            "binpen" => Self::BinPen,
            "dotpen" => Self::DotPen,
            "biners" => Self::BinErs,
            "bselpen" => Self::BSelPen,
            "bselers" => Self::BSelErs,
            _ => Self::Unknown,
        }
    }

    /// 是否落笔作画。油漆桶、渐变、选区笔不是笔刷，不能转 `BrushParams`。
    pub fn paints(self) -> bool {
        !matches!(self, Self::Bucket | Self::Gradation | Self::SelPen | Self::SelErs | Self::BSelPen | Self::BSelErs)
    }

    pub fn erases(self) -> bool {
        matches!(self, Self::Eraser | Self::BinErs)
    }
}

// ---------------------------------------------------------------------------
// 一支笔
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct Tool {
    pub id: u32,
    pub preset: Preset,
}

impl Tool {
    pub fn name(&self) -> &str {
        self.preset.text("name").unwrap_or("")
    }

    /// `addt`：名字下面的小字，例如线条的「平滑」「抖~！」「质感」。
    pub fn subtitle(&self) -> &str {
        self.preset.text("addt").unwrap_or("")
    }

    pub fn engine(&self) -> Engine {
        Engine::from_tid(self.preset.text("tidstr").unwrap_or(""))
    }

    /// `xidstr`：画具风 `art*`、Ver.1 `v1*`，只影响图标与分组，不参与笔迹计算。
    pub fn subtype(&self) -> &str {
        self.preset.text("xidstr").unwrap_or("")
    }

    /// `curszscl=0` 表示界面按 ×0.1 显示（铅笔 70 → 7.0）。
    pub fn size_unit(&self) -> f32 {
        if self.preset.int("curszscl").unwrap_or(1) == 0 {
            0.1
        } else {
            1.0
        }
    }

    pub fn size_px(&self) -> f32 {
        self.preset.number("cursize").map(|v| v as f32 * self.size_unit()).unwrap_or(0.0)
    }

    /// 0..100 的键转 0..1；缺省用 `default`。
    pub fn ratio(&self, key: &str, default: f32) -> f32 {
        self.preset.number(key).map_or(default, |v| (v as f32 / 100.0).clamp(0.0, 1.0))
    }

    /// 映射到本项目的画笔参数。SAI2 有、这里没有对应键的项（散布、渗化纹理、
    /// 笔刷形状）不猜测，保持默认——宁可少，也不编造数值。
    pub fn paint_params(&self) -> Option<BrushParams> {
        let engine = self.engine();
        if !engine.paints() {
            return None;
        }
        let mut params = BrushParams {
            size: self.size_px(),
            min_size: self.ratio("minsize", 0.0),
            density: self.ratio("curdens", 1.0),
            min_density: self.ratio("mindens", 0.0),
            hardness: self.ratio("hardness", 1.0),
            size_by_pressure: self.preset.flag("szprsf").unwrap_or(true),
            density_by_pressure: self.preset.flag("dnprsf").unwrap_or(false),
            erase: engine.erases(),
            binary: matches!(engine, Engine::BinPen | Engine::DotPen | Engine::BinErs),
            ver1_density: self.preset.flag("v1dnprsf").unwrap_or(false),
            ..Default::default()
        };
        params.mix = self.mix_params(engine);
        Some(params)
    }

    fn mix_params(&self, engine: Engine) -> Option<MixParams> {
        let present = ["blend", "dilution", "persist"].iter().any(|k| self.preset.get(k).is_some());
        present.then(|| MixParams {
            on: true,
            blending: self.ratio("blend", 0.0),
            dilution: self.ratio("dilution", 0.0),
            persistence: self.ratio("persist", 0.0),
            blend_by_pressure: self.preset.flag("blprsf").unwrap_or(false),
            blur_by_pressure: self.preset.flag("blprsf").unwrap_or(false),
            blur_pressure: self.ratio("blurthres", 0.5),
            mode: paint_core::mix::MixMode::Sai,
            pressure_blending: self.preset.number("blsens").map_or(1.0, |v| (v as f32 / 100.0).clamp(0.0, 2.0)),
            blur: engine == Engine::Water,
            marker: engine == Engine::Marker,
            blur_only: engine == Engine::Blur,
            blur_width: 0.5,
            smudge: engine == Engine::Smudge,
            smudge_color: 0.0,
            smudge_uncolor: 0.0,
        })
    }
}

// ---------------------------------------------------------------------------
// 组
// ---------------------------------------------------------------------------

/// 一个页签对应的组。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Group {
    pub id: u32,
    pub name: String,
    /// `vsbpos`：组在「组下拉」里的位置。
    pub position: i64,
    pub cursors: [Option<i64>; 4],
    pub preview_cursors: [Option<i64>; 4],
    /// 槽位号 → 工具文件号；缺的槽位就是空格子。
    pub slots: BTreeMap<usize, u32>,
}

impl Group {
    pub fn from_preset(id: u32, preset: &Preset) -> Self {
        Self {
            id,
            name: preset.text("name").unwrap_or("").to_string(),
            position: preset.int("vsbpos").unwrap_or(0),
            cursors: std::array::from_fn(|i| preset.int(&format!("csrbid{i}"))),
            preview_cursors: std::array::from_fn(|i| preset.int(&format!("prvbid{i}"))),
            slots: preset
                .entries
                .iter()
                .filter_map(|(k, v)| {
                    let slot = k.parse::<usize>().ok()?;
                    let tool = v.as_int()?;
                    (tool > 0).then_some((slot, tool as u32))
                })
                .collect(),
        }
    }

    /// 行主序取槽位号。
    pub fn slot(row: usize, col: usize) -> usize {
        row * GRID_COLS + col
    }

    pub fn cell(&self, row: usize, col: usize) -> Option<u32> {
        self.slots.get(&Self::slot(row, col)).copied()
    }

    /// 占用的槽位个数（不是格子总数）。
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// 网格行数，含尾部空行以下的最高槽位。
    pub fn rows(&self) -> usize {
        self.slots.keys().next_back().map_or(0, |max| max / GRID_COLS + 1)
    }
}

/// 槽位链接：`tarcat` 目标类别（1 = 普通笔目录），`tarid` 目标工具号。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Link {
    pub category: i64,
    pub target: u32,
}

// ---------------------------------------------------------------------------
// 整个设置目录
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct Library {
    /// `_0.saitset`：当前组、页签映射。
    pub selection: Preset,
    pub groups: Vec<Group>,
    pub tools: BTreeMap<u32, Tool>,
    pub links: BTreeMap<u32, Link>,
}

impl Library {
    /// 读一个 `custool\nrm` 目录。缺文件不算错，坏行会带文件名与行号返回。
    pub fn load(dir: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        if !dir.is_dir() {
            return Err(io::Error::new(io::ErrorKind::NotFound, format!("没有目录：{}", dir.display())).into());
        }
        let mut library = Self::default();
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            if !path.is_file() {
                continue;
            }
            let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
                continue;
            };
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let text = fs::read_to_string(&path).map_err(|e| format!("{}：{e}", path.display()))?;
            let preset = Preset::parse(&text).map_err(|e| format!("{}：{e}", path.display()))?;
            match ext {
                "saitdat" => {
                    if let Ok(id) = stem.parse::<u32>() {
                        library.tools.insert(id, Tool { id, preset });
                    }
                }
                "saitgrp" => {
                    if let Some(id) = stem.strip_prefix('_').and_then(|s| s.parse::<u32>().ok()) {
                        library.groups.push(Group::from_preset(id, &preset));
                    }
                }
                "saitlnk" => {
                    if let Ok(id) = stem.parse::<u32>() {
                        library.links.insert(
                            id,
                            Link {
                                category: preset.int("tarcat").unwrap_or(0),
                                target: preset.int("tarid").unwrap_or(0).max(0) as u32,
                            },
                        );
                    }
                }
                "saitset" => library.selection = preset,
                _ => {}
            }
        }
        library.groups.sort_by_key(|g| g.id);
        Ok(library)
    }

    /// 跟随 `.saitlnk`（最多 8 跳，防环）。
    pub fn resolve(&self, id: u32) -> Option<&Tool> {
        let mut current = id;
        for _ in 0..8 {
            if let Some(tool) = self.tools.get(&current) {
                return Some(tool);
            }
            current = self.links.get(&current)?.target;
        }
        None
    }

    pub fn group(&self, id: u32) -> Option<&Group> {
        self.groups.iter().find(|g| g.id == id)
    }

    pub fn slot_tool(&self, group_id: u32, slot: usize) -> Option<&Tool> {
        self.resolve(*self.group(group_id)?.slots.get(&slot)?)
    }

    pub fn cell_tool(&self, group_id: u32, row: usize, col: usize) -> Option<&Tool> {
        self.slot_tool(group_id, Group::slot(row, col))
    }

    /// `_0.saitset` 里的页签顺序：键 0、1、2、3 对应的组 id。
    pub fn tab_groups(&self) -> Vec<u32> {
        let mut tabs: Vec<(usize, u32)> = self
            .selection
            .entries
            .iter()
            .filter_map(|(k, v)| Some((k.parse::<usize>().ok()?, v.as_int()? as u32)))
            .collect();
        tabs.sort_by_key(|(index, _)| *index);
        tabs.into_iter().map(|(_, id)| id).collect()
    }

    pub fn current_group_id(&self) -> Option<u32> {
        self.selection.int("curgid").map(|v| v as u32)
    }

    pub fn current_tab(&self) -> Option<u32> {
        self.selection.int("tabno").map(|v| v.max(0) as u32)
    }
}

/// 本机 SAI2 的设置目录；找不到返回 `None`。环境变量可覆盖（`SAI2_TOOL_DIR`）。
pub fn default_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("SAI2_TOOL_DIR") {
        let path = PathBuf::from(dir);
        return path.is_dir().then_some(path);
    }
    let home = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))?;
    // переносимый набор рядом с программой: `sai2-tools` (копия `custool/nrm`)
    if let Some(exe) = std::env::current_exe().ok().and_then(|e| e.parent().map(PathBuf::from)) {
        let bundled = exe.join("sai2-tools");
        if bundled.is_dir() {
            return Some(bundled);
        }
    }
    let path = PathBuf::from(home)
        .join("Documents")
        .join("SYSTEMAX Software Development")
        .join("SAIv2")
        .join("settings")
        .join("custool")
        .join("nrm");
    path.is_dir().then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_value_types_and_segments() {
        let text = "name=U:基本\ncursize=I:70\ndvsbpos=D:0\nxidstr=S:\n.\n0=47\n1=49\n--EOF--\n";
        let preset = Preset::parse(text).unwrap();
        assert_eq!(preset.text("name"), Some("基本"));
        assert_eq!(preset.int("cursize"), Some(70));
        assert_eq!(preset.float("dvsbpos"), Some(0.0));
        assert_eq!(preset.text("xidstr"), Some(""));
        assert_eq!(preset.int("0"), Some(47));
        assert!(preset.get(".").is_none());
    }

    #[test]
    fn roundtrip_keeps_values() {
        let text = "a=I:-1879048140\nb=D:2.5\nc=U:画具风\nd=S:线条\n--EOF--\n";
        let preset = Preset::parse(text).unwrap();
        let again = Preset::parse(&preset.to_text()).unwrap();
        assert_eq!(preset, again);
    }

    #[test]
    fn bucket_is_not_a_paint_tool() {
        let tool = Tool {
            id: 29,
            preset: Preset::parse("name=U:油漆桶\ntidstr=bucket\n--EOF--\n").unwrap(),
        };
        assert_eq!(tool.engine(), Engine::Bucket);
        assert!(tool.paint_params().is_none());
    }

    #[test]
    fn artistic_pencil_maps_to_ui_numbers() {
        let tool = Tool {
            id: 35,
            preset: Preset::parse(
                "name=U:铅笔\nxidstr=artpencil\ntidstr=pencil\ncursize=I:70\ncurszscl=I:0\n\
                 minsize=I:100\ncurdens=I:100\nmindens=I:100\nhardness=I:50\nszprsf=I:1\ndnprsf=I:1\n\
                 --EOF--\n",
            )
            .unwrap(),
        };
        assert_eq!(tool.size_px(), 7.0);
        assert_eq!(tool.engine(), Engine::Pencil);
        let params = tool.paint_params().unwrap();
        assert_eq!(params.size, 7.0);
        assert_eq!(params.min_size, 1.0);
        assert_eq!(params.min_density, 1.0);
        assert_eq!(params.hardness, 0.5);
        assert!(params.size_by_pressure);
        assert!(params.mix.is_none());
    }

    #[test]
    fn slots_are_row_major_with_gaps_kept() {
        let group = Group::from_preset(
            4,
            &Preset::parse("name=U:画具风\nvsbpos=I:0\ncsrbid0=I:-1\n.\n0=35\n4=36\n5=37\n6=38\n7=39\n--EOF--\n")
                .unwrap(),
        );
        assert_eq!(group.cell(0, 0), Some(35));
        assert_eq!(group.cell(1, 0), Some(36));
        assert_eq!(group.cell(1, 3), Some(39));
        assert_eq!(group.cell(0, 1), None);
        assert_eq!(group.rows(), 2);
        assert_eq!(group.len(), 5);
    }

    #[test]
    fn links_resolve_to_the_target_tool() {
        let mut library = Library::default();
        library.tools.insert(
            41,
            Tool {
                id: 41,
                preset: Preset::parse("name=U:线条\naddt=U:平滑\n--EOF--\n").unwrap(),
            },
        );
        library.links.insert(42, Link { category: 1, target: 41 });
        assert_eq!(library.resolve(42).map(Tool::name), Some("线条"));
        assert_eq!(library.resolve(41).map(Tool::subtitle), Some("平滑"));
    }

    /// «模糊笔压» (混色压力阈值) должна читаться из `blurthres` пресета SAI2, а не подменяться 50 %.
    #[test]
    fn blur_threshold_comes_from_blurthres() {
        let tool = Tool {
            id: 50,
            preset: Preset::parse(
                "name=U:Кисть\ntidstr=brush\ncursize=I:500\nblend=I:30\ndilution=I:30\npersist=I:50\n\
                 blprsf=I:1\nblurthres=I:80\n--EOF--\n",
            )
            .unwrap(),
        };
        let mix = tool.paint_params().unwrap().mix.unwrap();
        assert!((mix.blur_pressure - 0.8).abs() < 1e-6, "blur_pressure = {}", mix.blur_pressure);
        assert!(mix.blend_by_pressure && mix.blur_by_pressure);
    }

    /// 本机装了 SAI2 才有意义；没装就跳过。
    #[test]
    fn reads_installed_sai2_when_present() {
        let Some(dir) = default_dir() else {
            return;
        };
        let library = Library::load(&dir).unwrap();
        assert_eq!(library.groups.len(), 4, "四个页签：基本/二值/Ver.1/画具风");
        let artistic = library.groups.iter().find(|g| g.name == "画具风").expect("画具风组");
        assert_eq!(artistic.len(), 5);
        assert_eq!(library.cell_tool(artistic.id, 0, 0).map(Tool::name), Some("铅笔"));
        assert_eq!(library.cell_tool(artistic.id, 1, 0).map(Tool::name), Some("水彩"));
        let ver1 = library.groups.iter().find(|g| g.name == "Ver.1").expect("Ver.1 组");
        assert_eq!(ver1.len(), 19);
        // 槽位 0 是 42.saitlnk → 41.saitdat。
        assert_eq!(library.cell_tool(ver1.id, 0, 0).map(Tool::name), Some("线条"));
    }
}
