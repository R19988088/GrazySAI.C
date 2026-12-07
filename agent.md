# GrazySAI — 构建与发布备忘

## 工程位置
- 源码：`source/GrazySAI-src`（Rust workspace：paint-core / paint-app / paint-brush / paint-formats / paint-3d）
- 发布包：`dist/`，当前 `GrazySAI-1.4.6-win64-v113-portable.zip`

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

## 打包
复制上一版 `dist/_packNNN/...` 的资源目录 + 新 `GrazySAI.exe`，再 `Compress-Archive` 成 zip。

## 注意
- `gpu_wet.rs` 的 WGSL 改动后必须跑一次 `PAINT_WET_CHECK`，naga 校验失败会直接闪退。
- 改了公式要同时改 `wetedge.rs`（CPU）和 `gpu_wet.rs`（GPU）。
- git 备份标签：`v1.4.6-v112`（功能确认）、`v1.4.6-v113`（体积精简）、`wet-edge-1.2`。
