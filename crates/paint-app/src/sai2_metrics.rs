//! SAI2 面板常量（96dpi 逻辑像素）。
//!
//! 数据来源：`.appskin` 里的皮肤位图（精确）与 200% 截图的像素剖面（±1px）。
//! SAI2 在 125%/150%/200% 下是**整张位图重采样**，不是矢量重绘，所以这里
//! 统一走 [`scaled`]：先乘缩放再取整，避免出现半像素发丝线。
//!
//! 已接入：图层行高、缩略图/眼睛/锁按钮尺寸；其余常量在面板重排时逐项替换。

#![allow(dead_code, reason = "面板重排尚未逐项接入，先作为唯一数据源")]

pub const BASE_DPI: f32 = 96.0;

/// 96dpi 逻辑像素 → 当前界面的像素，四舍五入（SAI2 的位图贴图落在整数点）。
pub fn scaled(value: f32, ui_scale: f32) -> f32 {
    (value * ui_scale).round()
}

/// 网格列宽：`(内容宽 − 间隙×（列数−1）) / 列数`，向下取整。
/// 格宽按可用宽度拉伸，不保持皮肤原始宽高比。
pub fn grid_cell_w(content_w: f32, cols: usize, gap: f32) -> f32 {
    if cols == 0 {
        return 0.0;
    }
    ((content_w - gap * cols.saturating_sub(1) as f32) / cols as f32).floor()
}

/// 画笔大小的显示值：`curszscl=0` 时 ×0.1（配置 70 → 界面 7.0）。
pub fn size_display(cursize: f32, unit: f32) -> f32 {
    cursize * unit
}

/// 图层面板（截图 1）。
pub mod layer {
    /// 分组标题行，含折叠三角。
    pub const TITLE_ROW_H: f32 = 20.0;
    /// 标签列宽，右对齐。
    pub const LABEL_W: f32 = 56.0;
    /// 下拉框高度：SAI2 的 `19×19` 小按钮决定这个节奏，20 会累积偏移。
    pub const COMBO_H: f32 = 19.0;
    /// 下拉框右侧箭头区。
    pub const COMBO_ARROW_W: f32 = 19.0;
    /// 滑条轨道高度与滑块尺寸（皮肤 `9x15`）。
    pub const SLIDER_TRACK_H: f32 = 17.0;
    pub const SLIDER_THUMB_W: f32 = 9.0;
    pub const SLIDER_THUMB_H: f32 = 15.0;
    pub const CHECKBOX: f32 = 13.0;
    pub const RADIO: f32 = 13.0;
    pub const LOCK_BTN: f32 = 19.0;
    pub const LOCK_GAP: f32 = 4.0;
    /// 图层工具栏按钮：皮肤 `44x42`，24 张 = 8 按钮 × 3 态。
    pub const TOOLBAR_BTN_W: f32 = 44.0;
    pub const TOOLBAR_BTN_H: f32 = 42.0;
    pub const TOOLBAR_COLS: usize = 4;
    pub const TOOLBAR_ROWS: usize = 2;
    pub const TOOLBAR_GAP: f32 = 1.0;
    /// 图层项高度（截图实测 88px @200%）。
    pub const ITEM_H: f32 = 44.0;
    pub const THUMB: f32 = 32.0;
    pub const EYE: f32 = 19.0;
    /// 图层名文字的左边距。
    pub const TEXT_LEFT: f32 = 68.0;
    /// 剪贴蒙版时缩略图的缩进。
    pub const CLIP_INDENT: f32 = 12.0;
    pub const SCROLLBAR_W: f32 = 12.0;
    pub const SCROLL_ARROW: f32 = 12.0;
    pub const ROW_PARAM: f32 = 22.0;
    pub const ROW_BLEND: f32 = 24.0;
    pub const ROW_LOCK: f32 = 26.0;
    pub const ROW_CLIP: f32 = 26.0;
}

/// 左侧画笔面板（截图 2）。
pub mod left {
    pub const PANEL_W: f32 = 215.0;
    pub const CONTENT_W: f32 = 210.0;
    pub const PAD: f32 = 6.0;
    pub const TOP_BAR_H: f32 = 20.0;
    pub const TOP_BTN: f32 = 19.0;
    /// 色轮外环内径 / 边长，内方块 / 边长（实测比例）。
    pub const WHEEL_RING_INNER: f32 = 0.79;
    pub const WHEEL_INNER_SQUARE: f32 = 0.52;
    pub const WHEEL_MARKER: f32 = 6.0;
    /// 色轮下方细滑条。
    pub const FINE_SLIDER_H: f32 = 12.0;
    pub const TAB_H: f32 = 20.0;
    pub const TAB_COUNT: usize = 4;

    /// 工具格：4 列 × 2 行，皮肤 `42x40` 正好 8 张。
    pub const TOOL_COLS: usize = 4;
    pub const TOOL_ROWS: usize = 2;
    pub const TOOL_CELL_W: f32 = 42.0;
    pub const TOOL_CELL_H: f32 = 40.0;
    /// 网格相邻格间隙。
    pub const GRID_GAP: f32 = 1.0;
    /// 右侧色块列宽，和工具格同宽，所以视觉上像"第 5 列"。
    pub const SWATCH_COL_W: f32 = 42.0;
    pub const SWATCH_MAIN: f32 = 40.0;
    pub const SWATCH_SECONDARY: f32 = 24.0;

    /// 预设格：4 列，皮肤 `44x53`（16 张 = 4 态 × 4 行）。
    pub const PRESET_COLS: usize = 4;
    pub const PRESET_W: f32 = 44.0;
    pub const PRESET_H: f32 = 53.0;
    pub const PRESET_MAX_ROWS: usize = 4;

    /// 笔刷尺寸格：5 列。
    pub const SIZE_COLS: usize = 5;
    pub const SIZE_CELL_W: f32 = 37.0;
    pub const SIZE_CELL_H: f32 = 35.0;

    pub const PREVIEW_H: f32 = 50.0;
    /// 预览棋盘格：8×8。
    pub const CHECKER: f32 = 8.0;
    pub const BLEND_ROW_H: f32 = 20.0;
    pub const SHAPE_BTN: f32 = 19.0;
    pub const PARAM_ROW_H: f32 = 22.0;
    pub const COLLAPSIBLE_ROW_H: f32 = 20.0;
    pub const VALUE_BOX_W: f32 = 60.0;
    pub const UNIT_COMBO_W: f32 = 40.0;
    pub const SCROLLBAR_W: f32 = 12.0;
}

/// 配色（实测取色，`[r, g, b]`）。
pub mod palette {
    pub const PANEL: [u8; 3] = [248, 248, 248];
    pub const CONTROL: [u8; 3] = [255, 255, 255];
    pub const BORDER: [u8; 3] = [177, 177, 177];
    pub const SEPARATOR: [u8; 3] = [208, 208, 208];
    pub const LIST_BG: [u8; 3] = [176, 176, 176];
    pub const DISABLED: [u8; 3] = [176, 176, 176];
    pub const SECONDARY_TEXT: [u8; 3] = [75, 75, 75];
    pub const PRIMARY_TEXT: [u8; 3] = [0, 0, 0];
    pub const SELECTED: [u8; 3] = [219, 219, 255];
    pub const SELECTED_EDGE: [u8; 3] = [128, 128, 255];
    pub const SLIDER_TRACK: [u8; 3] = [192, 192, 192];
    pub const SCROLL_TRACK: [u8; 3] = [150, 150, 150];
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_divides_available_width() {
        assert_eq!(grid_cell_w(210.0, 4, 1.0), 51.0);
        assert_eq!(grid_cell_w(176.0, 4, 1.0), 43.0);
        assert_eq!(grid_cell_w(0.0, 0, 1.0), 0.0);
    }

    #[test]
    fn size_uses_half_open_unit() {
        assert_eq!(size_display(70.0, 0.1), 7.0);
        assert_eq!(size_display(500.0, 1.0), 500.0);
    }

    #[test]
    fn scaling_stays_on_whole_pixels() {
        assert_eq!(scaled(19.0, 1.25), 24.0);
        assert_eq!(scaled(19.0, 2.0), 38.0);
    }
}
