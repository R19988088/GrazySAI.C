# GrazySAI — 构建与发布备忘

## 工程位置
- 源码：`source/GrazySAI-src`（Rust workspace：paint-core / paint-app / paint-brush / paint-formats / paint-3d）
- 发布包：`dist/`，当前 `GrazySAI-1.4.6-win64-v121-portable.zip`

## 湿边（湿边 1.2）
- 实现：ProCraft `pooled_over` 密度池化 + 空间识别边带（`d = round(3 + 2 × 宽度)`）
- 面板：宽度、力度、Затемнение（变暗）、Насыщенность:（饱和度）
- 颜色：C3 `weFilterColor` —— 只在边缘环做 HSL 变暗/加饱和，内部不变；透明层取笔刷色
- 默认：宽度 100%、力度 100%、变暗 40%、饱和 35%
- 代码：`paint-core/src/wetedge.rs`（公式）、`paint-app/src/gpu_wet.rs`（WGSL 镜像，必须同步改）、`paint-app/src/main.rs`（面板）
- 验收：`cargo test -p paint-core --test wet_edge`（10 项）；GPU/CPU 逐像素差 `worst=1`

## 体积
release 必须保持精简配置（根 `Cargo.toml`）：

```toml
[profile.release]
strip = "symbols"   # 去掉符号表：58 MiB → 41 MiB
lto = "thin"        # 合并重复模板
codegen-units = 1
panic = "abort"     # 去掉展开表
```

最终 exe 约 **25 MiB**（26,264,576 字节），zip 约 14 MB。
若去掉 `panic = "abort"` 会回到 30 MiB 左右，但崩溃日志能保留函数名。

## 构建
```powershell
cd "E:\000 app\GrazySAI\source\GrazySAI-src"
cargo build --release -p paint-app
```
约 6–10 分钟（LTO）。

## 验证
```powershell
# 自检（全部通过；路径带空格要用引号整体传参）
GrazySAI.exe --self-test "报告.txt"

# GPU/CPU 湿边一致性（worst=1 为合格）
$env:PAINT_SETTINGS="off"
$env:PAINT_WET_CHECK="wet-check.txt"
$env:PAINT_EXIT_AFTER="6"
GrazySAI.exe
```

## 本次修复（2026-12-08，v117）
- 光标延迟根因：圆形光标此前优先跟 `GetCursorPos`（系统光标）。Windows 上系统光标是**鼠标兼容层**，笔的原始位置在 `WM_POINTER` 里；`GetCursorPos` 被平滑/滞后，不能代表笔尖。不再把系统光标当作笔的位置。
- 原生笔位置：`fresh_cursor` 优先用 `GetPointerInfo(last_touch_id)`（`WM_POINTER` 的 pointer id，动态 `GetProcAddress`，Win7 不会因缺少导出而启动失败），其次 egui `Touch` 的原始位置，再其次 WinTab 包的 `PK_X/PK_Y`（X 按 `lcInOrg/lcInExt → lcSysOrg/lcSysExt` 缩放，Y 因为 WinTab 原点在左下、屏幕向下，显式取 `1 - (pkY - inOrgY)/inExtY` 后再映射）。只有这些都没有时才走鼠标的 `pointer`/`GetCursorPos` 旧逻辑。
- 笔画算法保持原样：`drain_points` 恢复 25ms、`render_pending` 恢复 12ms，去掉上一版每 4ms 强制重绘和 4ms 预算；v116 的“棱角变多”来自这两个预算，不是输入路径。
- Alt 吸色：`draw_eyedropper` 在 Picker/Alt 时画吸管，尖端就是取样点；取样坐标也改用同一个 `cursor`。
- 液化 Alt 吸色：`liquify_tick(ctx)` 检测到 Alt 时先 `liquify_commit()`（当前液化立即进历史、不重建 GPU 会话），画布里的液化分支排除 Alt，落到后面的吸管分支取样。实测 Picker 与液化 Alt 悬停均显示吸管图标。
- 液化历史：`gpu_liquify::LayerCache` 的 `baseline` 随每次提交前移；`liquify_end` 每次抬笔调用 `commit_tiles_many`，每笔液化在历史里单独一步，撤销/重做按笔生效。
- 验证：`cargo test -p paint-app --bin GrazySAI gpu_liquify`（2 项分步历史测试）；虚拟笔 `PAINT_TEST_KIND=liquify PAINT_VIRTUAL_PEN=...` 可跑多笔液化并导出。

## 本次修复（2026-12-08，v121：SAI1 图层 8 像素偏移）
- 用 SAI 自己导出的 TIFF 做对照（`2014061801.tif`、`20140618012.tif` 与 `2014062601.png`）：图层位图与导出图相差 **`Bounds - (8, 8)`**，三份都一致。SAI1 的层位图上方和左侧自带 8px 工作边，`Bounds.X/Y` 指向位图内部而不是第一个像素。
- `read_layer` 拼块坐标改为 `x - 8, y - 8`（`LAYER_MARGIN = 8`）。修复后 `2014062102.sai` 和 `2014061801.sai` 的画布首行/首列 alpha 都铺满，白边消失。
- 验证：`2014061801` 与 TIFF 的对齐误差：平均 17.6→16.3，最大 255→55（两张是不同绘画阶段，颜色本身有差异）；`2014062102` 特征对齐从原来的 `-24,-1` 变为 `-32,-9`，与 8px 规则吻合。

## 本次修复（2026-12-08，v120：SAI Ver.1 `.sai`）
- 容器：`.sai` 不是 SAI2 的明文 chunk 容器，而是 4096 字节一页的加密 VFS。每 512 页一张表（512 条记录：校验和 + 下一页），其余为数据页；`Table`/`Data` 分别用 `XOR` 链和减法链解密。根 FAT 在页 2，64 字节一条，文件夹 `0x10`、文件 `0x80`。`canvas` 前 12 字节为对齐、宽、高；`laytbl` 为层表；`/layers/{id:08x}` 为层文件。
- 层文件：37 字节头（Type/ID/Bounds/Unknown/Opacity/Visible/Preserve/Clipping/Unknown1C/Blending），随后是反字节序标签串（`grol`=`lorg`、`eman`=`name`、`nxet`=`texn`、`pxet`=`texp`、`ffep`=`peff`、`krmv`=`vmrk`），再后是 32×32 的 BlockMap。每个活跃瓦片固定 8 条 RLE 流：前 4 条为 B/G/R/A（预乘 alpha），后 4 条跳过。RLE 为 PackBits，解出 1024 字节/通道。
- 层边界可以不按 32 对齐（附件为 `-24,-1,5920×3584`，画布 4960×3507），写入 64×64 核心瓦片时按行切块，不能假设整块落在同一瓦片。
- 新增 `paint-formats/src/sai1.rs`（解密、VFS、`canvas`/`laytbl`、层头、RLE）、`sai1_doc.rs`（文档/层树）。`paint-app` 的 `.sai` 打开、文件筛选和预览缩略图（`thumbnail` 为 12 字节头 + BMP）已接入；`paint-cli sai1 <file.sai> <out.png>` 可直接验证。
- 名称：SAI1 的 `name` 是本地 ANSI 字节；Windows 下通过 `MultiByteToWideChar`（936/932/1252）解码，附件层名读出“图层 1”。
- 验证：附件 `E:\作品\2014\2014062102.sai`（67,805,184 字节，2014-06-20）用 Rust 解码为 4960×3507、1 层；与 Python 逐像素参考图对比 `bbox=None`（完全一致）。release 打开标题为 `2014062102.sai 4960×3507`，左侧显示“图层 1”，画布显示原图。
- 限制：SAI1 的线稿层（type 5）与蒙版（type 6）尚未转成像素；目前按空层/提示处理，主要是早期单层或普通图层文件。

## 本次修复（2026-12-08，v119）
- SAI2 旧文件兼容：2016–2017 年 SAI2 的 `lpix`/`intg`/`mpix` 块用 `0x8D` 作行块标记（新文件和 GrazySAI 写的是 `0xFF`）。`sai2_pixels.rs` 的 `marker_prefix` 同时接受两者，标记低四位仍是块号、高四位仍是记录类型。用附件 `2017052602.sai2` 实测：2480×3508、5 个可见图层、每层 1884–2145 个 64×64 瓦片，`sai2_doc::load` 无警告。
- 图层多选：`PaintApp` 增加 `layer_sel` / `layer_anchor` / `layer_order_last`。普通点击只选一层；Shift 按上一帧可见行顺序选连续范围；Ctrl（macOS Command）切换单行，当前画笔层始终保留在选中集合。多选行只高亮背景，不抢当前层的属性条。
- 描边实时显示：湿润/混合笔的未完成笔画用 `LiveOver` 替换瓦片显示，`layer_source`/`layer_content` 现在把 `over` 传进图层合成；带图层样式或效果的层在抬笔前也走这套预览，不再只显示原始颜料。
- 验证：`cargo check -p paint-app` 通过；`sai2_doc::load` 附件通过。

## 打包
复制上一版 `dist/_packNNN/...` 的资源目录 + 新 `GrazySAI.exe`，再 `Compress-Archive` 成 zip。

## 注意
- `gpu_wet.rs` 的 WGSL 改动后必须跑一次 `PAINT_WET_CHECK`，naga 校验失败会直接闪退。
- 改了公式要同时改 `wetedge.rs`（CPU）和 `gpu_wet.rs`（GPU）。
- git 备份标签：`v1.4.6-v112`（功能确认）、`v1.4.6-v113`（体积精简）、`wet-edge-1.2`。
