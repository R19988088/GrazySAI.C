# 混色 / 模糊 / 压力 算法完整说明（v178–v183）

本文档记录 GrazySAI 1.4.6 混色（SAI 模式 `MixMode::Sai` / 小p 模式 `MixMode::Xiaop`）、模糊笔压、
模糊（水笔 `water_blur`）与压力之间的全部公式、常量、取值范围与判定顺序。所有数值为代码实际值。

代码位置：

- `crates/paint-core/src/mix.rs`：`MixMode`、`MixParams`、`Mixer`（SAI 模式颜料）、`batch_dabs`、`water_blur_level`。
- `crates/paint-core/src/stroke.rs`：`paint_mixed`（SAI 路径）、`paint_mix_xiaop` / `xiaop_dab`（小p 路径）、`sai_dab_with`（taper）、`water_blur`。
- `crates/paint-core/src/brush.rs`：`pressure_curve`、`diameter_at`、`density_at`。
- `crates/paint-app/src/main.rs`：右侧「笔刷参数」窗口的混色分组（混色模式 `1 sai` / `2 小p`、模糊笔压 `P` + 阈值）。
- `crates/paint-brush/src/lib.rs`、`crates/paint-brush/src/sai2_tool.rs`、`crates/paint-formats/src/sai2_tools.rs`：序列化与 SAI2 预设键映射。

---

## 1. 参数与范围

混色分组（右窗「笔刷参数」，`mix`）：

| 参数 | 代码字段 | 范围（存储 / 显示） | 说明 |
|---|---|---|---|
| 混色模式 | `mix.mode` | `Sai` / `Xiaop` | 1 sai / 2 小p，默认 `Sai` |
| 混色 | `mix.blending` | 0..1 / 0–100% | SAI：画布色占比；小p：搬运强度（×10） |
| 色延伸 | `mix.dilution` | 0..1 / 0–100% | 0 特殊：不乘压力，权重恒 1 |
| 色彩延伸(持久) | `mix.persistence` | 0..1 / 0–100% | 上一批颜料延续 |
| 混色压力 `P` | `mix.blend_by_pressure` | bool | 左面板「混色」行的 P |
| 模糊笔压 `P` | `mix.blur_by_pressure` | bool | 右窗「Порог размыт.」行 P |
| 模糊笔压阈值 | `mix.blur_pressure` | 0..1 / 0–100% | 低于该压力不出笔刷色 |
| 笔压 硬⇔软-混色 | `mix.pressure_blending` | 0..2 / 0–200（100 线性） | SAI2 `blsens / 100`，clamp 0..2 |
| 模糊 | `mix.blur` | bool | 水笔（Water 引擎）为 true，普通画笔为 false |
| 仅模糊 | `mix.blur_only` | bool | 模糊工具，走独立路径 |

关键常量：

- `MIX_STRENGTH_SCALE = 10.0`（小p：滑条 100% = 强度 10，沿用 PhotoCraft `transport.rs`）。
- `NODES_PER_BATCH_DIV = 8`（SAI 批次换算）。
- 权重函数 `w(v) = approx_pow(1 − clamp(v,0,1), 1.5)`（`Mixer::new`，v 为参数）。
- `pressure_curve(p, n)`（`brush.rs`）：
  - `n = 1`：`p`
  - `n < 1`：`p^(2 − n)`（更硬）
  - `n > 1`：`p^(1/n)`（更软）
  - `p ∈ [0,1]`，`n ∈ [0,2]`，`p = 0` 恒 0，`p = 1` 恒 1。

SAI2 预设键（`sai2_tools.rs::mix_params`）：

- `blend` → `blending/100`
- `dilution` → `dilution/100`
- `persist` → `persistence/100`
- `blprsf` → `blend_by_pressure = blur_by_pressure = flag`
- `blurthres` → `blur_pressure = clamp(v/100, 0, 1)`（SAI2 里 0..100：Water 默认 50、Blur 工具 100、Brush 0）
- `blsens` → `pressure_blending = clamp(v/100, 0, 2)`

---

## 2. SAI 模式（`MixMode::Sai`）

### 2.1 批次

- 软度 `s = 1 − hardness.clamp(0,1)`。
- `batch_limit(s) = ( (1−s)^2 · 16 + 4 )`（节点数，4..20）。
- `batch_dabs(s) = max(batch_limit(s) / 8, 1)`（实际 dab 上限，1..2）。
- 批次增长（`Mixer::next_batch`）：`batch = min(batch_dabs(s), batch + 2).max(1)`，从 1 起每批最多 +2。
- 每批取「本批全部 dab 覆盖的像素」的平均色（预乘），算一次 `paint`，整批用同一个颜料色；`mix.blur` 时同一次遍历顺便算模糊权重。

### 2.2 压力因子 `f = Mixer::pressure_factor(p)`

按开关组合（`p = clamp(pressure, 0, 1)`，`t = clamp(blur_pressure, 0, 1)`）：

- 两个 P 都关：`f = 1`
- 只开混色 P（`blend_by_pressure`）：
  - `p ≤ 1e-6`：`f = 0`
  - 否则 `f = pressure_curve(p, sens) / p`（sens = 1 时恒 1）
  - 若 `w(persistence) < 0.05`：`f *= w(persistence) · 20`
- 只开模糊笔压 P（`blur_by_pressure`）：
  - `f = (p ≥ t 且 t < 1) ? (p − t) / (1 − t) : 0`
- 两个都开：
  - `f = ramp(p, t) × ( pressure_curve(p, sens) / p )`（`p ≤ 1e-6` 时 `f = 0`）
  - 若 `w(persistence) < 0.05`：再 `f *= w(persistence) · 20`
- 阈值 `t = 1`（100%）：`ramp ≡ 0` → `f ≡ 0`（永远不出笔刷色）。
- 阈值 `t = 0`：`ramp = p`，sens = 1 时 `f = p`。

### 2.3 颜料颜色 `Mixer::paint(canvas, n, p)`

1. `blend0 = w(blending) × f`；`dil0 = (dilution > 0) ? w(dilution) × f : 1`。
2. 批次增强 `boost(w, n) = w + (1 − w)·w·(n/20)·0.8`：
   - `blend = boost(blend0, n)`
   - `dilution = boost(dil0, n)`
   - `keep = boost(w(persistence), n)`
3. 画布平均色（预乘 `premul`，alpha = premul[3]，`count` = 本批覆盖像素数）：
   - `count == 0` 或 `alpha < 1/128`：`straight = brush`（笔刷色 0..1）
   - 否则 `straight = premul / alpha`
4. 稀释：
   - `a = alpha + (1 − alpha) · dilution`
   - `c_i = premul_i + (straight_i − premul_i) · dilution`
5. 混色：
   - `out_i = c_i + (a · brush_i − c_i) · blend`（i = R,G,B）
   - `out[3] = a`
6. 马克笔（`mix.marker`）：`q = 1 − exp(−4.2·p^1.2)`，`target = min(p²/q, 1)`，`out *= min(target / out[3], 1)`。
7. 持久（`last = 上一批 out`）：`out = last + (out − last) · keep`；保存 `last = out`。

### 2.4 叠放

- `paint` 在模糊之前用模糊前画布平均色算出。
- `water_blur`（仅 `mix.blur`，水笔）先执行（见第 4 节）。
- 跳过叠放条件：
  `only_blur = mix.blur_only || (mix.blur && mix.blur_by_pressure && batch[0].pressure <= blur_pressure + 1e-6)`
  → `only_blur` 为真时本批完全不叠颜料（水笔低于阈值只有模糊）。
- 否则 `lay_keys` 把 `paint` 按每个 dab 的覆盖率/形状叠到画布（`out = old + (paint − old)·a`）。
- 普通画笔（`mix.blur = false`）低于阈值时仍叠放，但 `f = 0 → blend = dilution = 0` → 只铺画布平均色，表现为只拖抹、不出笔刷色。

### 2.5 水笔 dab 锥度（`sai_dab_with`）

`mix.blur && mix.blur_by_pressure && mix.blur_pressure > 0`：
`taper = max(0, 1 − pressure / blur_pressure)`，传入 `DabInput::taper`（低于阈值的 dab 形状收缩）。
阈值 0 时 `taper = 0`（不生效）。

---

## 3. 小p 模式（`MixMode::Xiaop`，PhotoCraft 混合 v1）

### 3.1 入口与模糊

`paint_mixed` 在 smudge 之后：`mix.mode == Xiaop && !mix.blur_only` → `paint_mix_xiaop`。
（Xiaop 不走显卡常驻路径：`vram_can_start` 对 Xiaop 返回 false，纯 CPU 逐 dab。）

`paint_mix_xiaop` 每批：

1. `batch = take(self.pending)`：处理调用时 `pending` 中已累积的全部 dab（由 `add_point` 产生；不是 SAI 的 `Mixer` 批次大小）；
2. 若 `mix.blur`：
   - `k = 1.0`（非 `blur_only`；`blur_only` 不会进入小p）
   - `size = params.diameter_at(batch[0].pressure) × k`
   - `water_blur(pixels, &batch, &hard_mask, size, sel, originals, &mut local, &mut level_cache, None)`，同 SAI 同一函数同一尺寸；
   - 清除已改动 tile 的 0..=3 级模糊缓存。
3. 仅模糊门控（v183 起，与 SAI 一致）：
   `only_blur = mix.blur && mix.blur_by_pressure && batch[0].pressure <= mix.blur_pressure + 1e-6`
   → 为真时本批跳过 `xiaop_dab`（不搬运、不上色）。
4. 否则对 batch 中每个 dab 调 `xiaop_dab`。
5. `mix.wet` 活跃时按 SAI 同路径写 `pigment` 并做湿边预览；`finish` 时 `wet_finish`。

注意：小p 的 batch 就是 `self.pending` 现有的全部 dab（由 `add_point` 累积后在一次 `paint_mixed` 调用中处理），
不是 SAI 的 `Mixer` 批次大小。

### 3.2 压力因子 `f`（v182 起，和 SAI 一样区分「阈值给大小、曲线给形状」）

`pressured = blend_by_pressure || blur_by_pressure`；`p = clamp(d.pressure,0,1)`，`t = clamp(blur_pressure,0,1)`：

- 若 `pressured == false`：`f = 1.0`
- 若 `blur_by_pressure == true`：
  - `ramp = (t < 1 && p >= t) ? (p − t)/(1 − t) : 0`
  - `g = ramp`
  - 若同时 `blend_by_pressure`：`g *= (p > 1e-6) ? pressure_curve(p, sens) / p : 0`
  - `f = clamp(g, 0, 1)`
- 否则（只开 `blend_by_pressure`）：
  - `f = clamp(pressure_curve(p, sens), 0, 1)`

对比：

| 开关 | SAI 模式 `f` | 小p 模式 `f` |
|---|---|---|
| 都关 | 1 | 1 |
| 只混色 P | `curve(p)/p`（sens=1 → 1） | `curve(p)`（sens=1 → p） |
| 只模糊 P | `ramp(p,t)` | `ramp(p,t)` |
| 都开 | `ramp × curve(p)/p` | `ramp × curve(p)/p` |
| t=100% | 0 | 0 |
| t=0，都开，sens=1 | p | p |

### 3.3 强度与颜色权重

- 搬运强度：`strength = max(blending × 10 × (pressured ? (1 − f) : 1), 0)`
- 颜色输出权重：`colour = pressured ? f : 1.0`

即：

- 轻压（f→0）：`strength → blending×10`（最大搬运），`colour → 0`（不出笔刷色）。
- 满压（f=1）：`strength = 0`（搬运停止），`colour = 1`（笔刷色满权重压过搬运/混合）。
- 混色 0%（blending=0）：`strength=0`，任何压力都纯笔刷色（colour 仍按 f；两个 P 都关时 colour=1）。
- 压力中间值：搬运与颜色线性交接。

「水边 1」实测参数（blending=0.72、sens=1.0、混色 P 开）：

| p | f（模糊 P 关 / t=0） | strength = 7.2(1−f) | colour = f | f（模糊 P 开、t=50%） | strength | colour |
|---|---|---|---|---|---|---|
| 0.10 | 0.10 | 6.48 | 0.10 | 0 | 7.20 | 0 |
| 0.25 | 0.25 | 5.40 | 0.25 | 0 | 7.20 | 0 |
| 0.50 | 0.50 | 3.60 | 0.50 | 0 | 7.20 | 0 |
| 0.75 | 0.75 | 1.80 | 0.75 | 0.50 | 3.60 | 0.50 |
| 0.90 | 0.90 | 0.72 | 0.90 | 0.80 | 1.44 | 0.80 |
| 1.00 | 1.00 | 0 | 1.00 | 1.00 | 0 | 1.00 |

### 3.4 单个 dab：`xiaop_dab`

常量与窗口：

- `r = ceil(max(size,1) × 0.5) + 2`，`side = 2r + 1`。
- `carry` 缓冲：预乘浮点 RGBA（0..1），`side × side`。
- 初始化（`fresh`）：`self.xiaop` 为空或 `r` 变化时，`read_rect(cx − r, cy − r, side, side)` 写入 `carry`
  （笔触起点处画布的预乘快照，即「搬运图案」；笔触进行中 `r` 不变则不重新采样）。
- `op = Stamp 用 d.opacity；否则 d.shape.opacity()`（由密度/密度压力/Ver1 等决定）。
- `cov(x,y) = 形状覆盖率 × 选区遮罩 × op`（float 0..1；`sel_all` 时遮罩为 1）。

**步骤 1：搬运（仅当 `strength > 0.0001`）**

对 dab 像素范围 `dx0..dx1` 与窗口 `wx0..wx0+side` 的交集内每点（`win` 为当前画布像素，`carry` 为相对 dab 窗口同位置）：

1. `k = clamp(cov × strength, 0, 1)`
2. 预乘浮点：`px = win/ONE`（ONE = 32768）
3. 若 `k > 0`：`px[ch] += (carry[ch] − px[ch]) × k`（ch = R,G,B,A）
4. 量化回 u16：`out = round(clamp(px) × ONE)`；`out[3] = max(out[3], out[0], out[1], out[2])`
   （预乘 alpha 至少等于最大通道）
5. 若 `preserve_opacity`：`oa = 原像素 alpha`，`na = max(out[3],1)`，`out_i = round(out_i × oa / na)`（i=R,G,B），`out[3] = oa`
6. 与旧像素不同则写回画布并标记
7. `keep = clamp(strength, 0, 1)`；若 `keep < 1`：
   `carry[ch] = carry[ch] × keep + px[ch] × (1 − keep)`
   （`keep = 1`（强度 ≥ 1）时 carry 永不刷新，固定搬运起点图案；`strength < 1` 时 carry 逐渐从当前像素重新取样）

**步骤 2：叠笔刷色（over，与 SAI 叠放同公式）**

对 dab 覆盖内每个 `cov > 0` 的点：

- `a = clamp(cov × sel × op × colour, 0, 1)`（`colour` 来自 3.3）
- `out = lay(old, paint, a, preserve_opacity)`：
  - `out_i = old_i + (paint_i − old_i) × a`（i=R,G,B,A，`paint = [R,G,B,1]` 为笔刷本色）
  - `preserve_opacity`：`out_i *= 旧 alpha / out[3]`，`out[3] = 旧 alpha`
  - 量化回 u16

顺序：先搬运（步骤 1）再叠色（步骤 2），所以：轻压 carry 搬运可见、颜色系数 0 不出色；
重压 carry 系数 0、颜色满权重覆盖搬运/模糊结果。重压压过混合与模糊，与 SAI 方向一致；
区别是 SAI 的满压笔刷色权重上限是 `w(blending)`，小p 的满压 `colour = 1`（完全盖住）。

---

## 4. 模糊（`water_blur`，水笔 / 模糊工具）

尺寸与等级（`mix.rs::water_blur_level(size)`）：

- `d = max(floor(size), 1)`
- `level = clamp(floor(log2(d)) − 4, 0, 3)`（0..3）
- `n = max(((level + d) >> (level + 1)), 1)`
- 两次盒式模糊半径：`r1 = n/2`，`r2 = n − n/2`（在 2^level 缩小副本上的点单位）

尺寸来源：

- 普通/水笔：`size = params.diameter_at(batch[0].pressure) × k`，`k = 1`
- 仅模糊工具（`blur_only`）：`k = clamp(blur_width / 0.5, 0.02, 2.0) × 0.88`，且 `diameter_at` 内先 ×0.93

实现步骤：

1. 在 `level` 缩小副本（每 `2^level × 2^level` 像素取均值，缓存于 `level_cache`）上复制带边距区域。
2. 依次对 r1、r2 做横向、纵向滑动平均（`box_blur`，边缘 clamp 重复）。
3. 返回原分辨率：level 0 直接取副本点；level>0 双线性插值（中心对齐）。
4. 每像素按本批 dab 覆盖率合成权重 `a = weight(x,y) × 选区`（覆盖率为本批 dab 以 `1−(1−prev)(1−cov·op)` 累积的系数；未覆盖点跳过），
   `pixel = old + (blurred − old) × a`（`lay(old, blurred, a, false)`，不保透明度）。
5. 是否只模糊：
   - SAI：`only_blur = mix.blur && mix.blur_by_pressure && batch[0].pressure <= mix.blur_pressure + 1e-6`
   - 小p：同一条件（v183），为真时跳过搬运/叠色，只保留 `water_blur`

模糊与压力的关系汇总：

- `water_blur` 本身强度不乘压力因子 f、不乘阈值斜坡；压力只通过：
  1. `diameter_at(p)`（若开「笔压→大小」）改变模糊尺寸与 `water_blur_level`；
  2. 水笔 dab 锥度 `taper = max(0, 1 − p/blur_pressure)`（`sai_dab_with` 构造 dab，两种模式共用，阈值>0 时低于阈值 dab 收缩）；
  3. 阈值门控 `only_blur`（两种模式一致，v183 起小p 也生效）；
  4. 模糊后再叠的颜料/笔刷色权重（SAI：`blend=w(混色)·f`；小p：`colour=f`）随压力上升，从而重压「盖住」模糊。
- 模糊笔压阈值 100%（`t=1`）：`ramp ≡ 0 → f ≡ 0`，两种模式都不出笔刷色；水笔 `only_blur` 恒真，只剩模糊。

---

## 5. 两模式差异一览

| 项目 | SAI 模式 | 小p 模式 |
|---|---|---|
| 颜料数学 | `Mixer::paint`：按批取画布平均色，`w=(1−v)^1.5`，批次 boost，持久 | 逐 dab 搬运 carry + 叠笔刷色（PhotoCraft v1） |
| 压力因子 f | 见 2.2 | 见 3.2（只混色 P 时用 `curve(p)`，其余同 SAI） |
| f 的作用 | 乘 `blend`、`dilution`（权重） | 搬运 `strength = blending·10·(1−f)`；颜色权重 `colour = f` |
| 满压颜色权重 | `boost(w(blending))`（混色 50% ≈ 0.35，混色 0 = 1） | `colour = 1`（完全盖住搬运与模糊） |
| 低于阈值 | 水笔 `only_blur` 只模糊；画笔 blend=0 只拖抹画布色 | 水笔 `only_blur` 只模糊（v183）；画笔 carry 满强、colour=0 只搬运 |
| 批次 | `batch_dabs(s) = max(( (1−s)^2·16+4 )/8, 1)`，从 1 每批 +2 | `pending` 中已有全部 dab |
| 显卡路径 | 无 blur/marker/Xiaop 时可走显存 | 恒 CPU |

---

## 6. 版本记录

- **v178**：新增混色分组（混色模式 sai/小p、模糊笔压 P）、`MixMode::Xiaop` 与 PhotoCraft v1 搬运；`blur_by_pressure` 从 `blend_by_pressure` 拆出。
- **v179**：混色分组移入右侧「笔刷参数」窗口。
- **v180**：SAI2 `blurthres` 读入 `blur_pressure`；新增 SAI 重压测试。
- **v181**：小p 压力方向修正：`strength = blending·10·(1−f)`、`colour = f`（轻压搬运、重压出颜色）。
- **v182**：小p 模糊笔压与混合统一：阈值给大小（`ramp`），曲线给形状（`curve(p)/p`），不再 p×p；阈值 0 时与只开混色 P 逐像素一致。
- **v183**：小p 补上 SAI 的 `only_blur` 门控：水笔 `mix.blur` 且 `blur_by_pressure` 且压力 ≤ 阈值时只模糊，不搬运不上色；阈值 100% 行为与 SAI 一致。

测试：`crates/paint-core/tests/mixing.rs`（12 项，含 `xiaop_heavy_pressure_colour_overrides_mixing`、
`xiaop_blur_pressure_zero_threshold_matches_mixing_pressure`、`xiaop_blur_pressure_threshold_keeps_sai_falloff`、
`xiaop_water_blur_only_below_threshold_and_colour_above`、`sai_heavy_pressure_colour_overrides_mixing`），
`cargo test --release -p paint-core --lib` 96 项全绿；`GrazySAI.exe --self-test` 全 OK。