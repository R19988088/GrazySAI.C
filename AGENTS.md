# AGENTS.md — GrazySAI 强制规则

本文件是本项目的硬性约束，任何自动化代理、协作者和后续改动都必须遵守。与本文冲突的实现一律视为缺陷，不得以“优化”“近似”“先出画面”为由绕过。

## 1. 实时性是第一优先级（不可协商）

GrazySAI 是绘图软件，画面必须永远是“当前状态”的精确结果：

1. 笔画、橡皮、填充、选区、变换、滤镜预览、调整图层预览，**每一帧都必须按当前数据重新计算**。
2. 调整图层（CMYK 屏、线条强化 LineArt、网点 Halftone 等）在笔画进行中必须逐帧跟随，**不允许“抬笔后再补”“下一帧再刷新”“先给旧画面再替换”**。
3. 禁止用上一帧的场、上一帧的瓦片、旧的合成结果冒充当前画面；禁止任何形式的“快速预览近似”。一帧以上的滞后即视为缺陷。
4. 性能预算（RTX 3080 Ti / Ryzen 5 3600 基准，3 个调整层全开）：
   - 单个 64×64 瓦片 ≤ 4 ms；
   - 一次笔刷步进（该步涉及的全部瓦片，按应用层并行后）≤ 16.7 ms（60 fps 一帧）；
   - 无调整层时单瓦片 ≤ 1 ms。
   超出预算必须继续优化，不得用降低正确性换取速度。
5. 优化顺序：GPU compute → 多线程 CPU → 按“内容哈希”缓存。任何缓存都必须可证明不会返回陈旧结果（键必须覆盖参与计算的全部像素与参数）。
6. 调整层参数、图层显隐、图层顺序、笔刷参数变化时，相关缓存必须立即失效。

## 2. 调整图层的画面语义

- 打开 CMYK / LineArt / Halftone 后，画布空白区域必须显示**白纸**（有画布背景色时用背景色），**禁止显示透明棋盘格**。
- 透明画布（无背景）叠加上述调整层时同样按白纸显示与计算，线条场不得把棋盘格当作画面内容。
- 隐藏的调整层不参与合成，也不改变空白区表现。
- “线条强化”的场必须取 10 px 邻接范围，瓦片边界处线条不得断裂或重复加深。

## 3. 质量与验收

- 追求代码级复刻、像素级验收；禁止视觉模拟。
- 同一算法的 CPU 与 GPU 实现必须逐像素一致（允许 1e-6 级浮点误差），例如 `gpu_lineart::field_matches_cpu`。
- 修改 paint-core 后必须通过：`cargo test --release -p paint-core --lib`（当前 82 项全绿）。
- 出包前必须通过：`GrazySAI.exe --self-test <报告路径>` 全部 OK。
- 任何性能改动必须附前后实测数据，并提供可重复运行的探针（`paint-core/tests/adjust_probe.rs` 等）。

## 4. 构建与产物

- 编译器栈：`RUST_MIN_STACK=67108864`（大文件 + LTO 必需）。
- 内存紧张时可临时用 `CARGO_PROFILE_RELEASE_CODEGEN_UNITS=4` 构建；正式包仍以仓库 `[profile.release]` 为准。
- 便携包命名：`dist/GrazySAI-1.4.6-win64-vNNN-portable.zip`，内容为 `GrazySAI.exe` + `blotmap/bristle/brushtex/papertex/scatter`。
- 不得删除或覆盖用户已有的历史包（vNNN 递增）。

## 5. 明确禁止

- 以“性能”为由关闭调整层、降低场精度、缩小邻接范围或只画可见区域。
- 用“上一帧结果 + 本帧新笔画”拼画面。
- 任何非经用户确认的功能删减、交互改动。
- 把未完成的近似实现当作交付。

## 6. 当前性能基线（2026-12-09，RTX 3080 Ti / Ryzen 5 3600，供回归对照）

测量入口：`paint-app` 测试 `gpu_lineart::tests::stroke_with_gpu_line_art_speed`（预热后 40 步，按窗口的 10px 邻接规则并行渲染）。

- 仅 LineArt：单步笔画 中位 7.1 ms，90% 8.4 ms，最坏 10.5 ms。
- CMYK + Halftone + LineArt 三开：单步 中位 11.3 ms，90% 13.9 ms，最坏 21.1 ms。
- GPU 场单次约 0.32–0.44 ms；CPU 单次约 7.8 ms（仅作回落）。
- 邻接合成按内容哈希缓存；场按“带边距填充的哈希”缓存；`render_tile_with` 三条缓存均不得返回陈旧结果。
- 已知的最坏点：笔画首次进入新瓦片（缓存冷）时最坏 ~21 ms，允许一帧抖动；不得长期超过 16.7 ms。

改动若使上述任一数值明显回退，必须先修复再交付。

## 7. macOS 构建与打包（特殊规则）

- **同一套代码**：macOS 版必须从 Windows 主线同一分支（`windows-wet-edge-v1`）编译，不得使用 `/Users/ddd/Documents/GrazySAI-mac` 的 `main` 另做独立实现。该 `main` 与本主线无共同祖先，属于历史遗留的第二套实现。
- 编译：`cd <主线 checkout>; RUST_MIN_STACK=67108864 cargo build --release -p paint-app`。产物为 `target/release/GrazySAI`（Mach-O arm64）。
- 出包前必须通过：`./target/release/GrazySAI --self-test <报告路径>` 全部 OK。
- app 包结构：可执行文件放在 `GrazySAI.app/Contents/MacOS/GrazySAI`；`blotmap`、`bristle`、`brushtex`、`papertex`、`scatter` 五个素材目录也必须放在 `Contents/MacOS/` 下（程序只按可执行文件所在目录查找素材）。放在 `.app` 同级目录或 `Contents/Resources` 均不会被当前代码读取。
- **先放素材，再签名**。顺序：组装 `.app` → 放入素材 → `codesign --force --deep --sign - <app>` → `codesign --verify --deep --strict <app>`。签名后再改包内文件会使签名失效。
- 命名：`dist/GrazySAI-1.4.6-macOS-arm64-vNNN.app` 及同名 `.zip`，`vNNN` 递增，不得删除或覆盖历史包。
- macOS 专属功能（原生菜单栏、触控板平移/旋转手势、系统字体等）必须保留；旋转手势依赖 `crates/paint-app/src/mac_gesture.rs`，不得删除。
- macOS 上必须调用 `mouse_track::start()`（非 Windows 启动分支）。否则「Листок」只能拿到每帧一个指针事件，快速笔画会退化成折线。
- macOS 的 Delete 键实际发送 Backspace；`keys.rs` 的「Очистить слой」必须同时接受 `Key::Delete` 和 `Key::Backspace`，否则 Mac 键盘删不掉图层内容。
- 用户数据目录为 `~/.config/GrazySAI/`（设置、`brushtex`、`tips` 等），与 app 包内只读素材分开；不要往 app 包里写用户数据。
