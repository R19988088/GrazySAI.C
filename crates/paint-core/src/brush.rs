//! Параметры кисти и форма одного отпечатка.

#[derive(Clone, Copy, Debug)]
pub struct BrushParams {
    /// Диаметр в пикселях при полном давлении.
    pub size: f32,
    /// Доля диаметра при нулевом давлении (0..=1).
    pub min_size: f32,
    /// Плотность краски при полном давлении (0..=1).
    pub density: f32,
    /// Доля плотности при нулевом давлении (0..=1).
    pub min_density: f32,
    /// Жёсткость края: 1 — резкий край, 0 — самый мягкий. Ступени образца — [`HARDNESS_STEPS`].
    pub hardness: f32,
    /// Шаг между отпечатками в долях диаметра; 0 — по правилу образца (зависит от жёсткости).
    pub spacing: f32,
    pub size_by_pressure: bool,
    pub density_by_pressure: bool,
    /// Ластик: штрих не красит, а стирает.
    pub erase: bool,
    /// Штрих слоя контура: отпечатки строго с шагом образца, без поправки «не реже 0,85 px», и без
    /// отдельной ветки самой жёсткой ступени — её образец включает только у обычных инструментов
    /// (проверено по `пинг5.sai2`: на концах толстых штрихов видны отдельные отпечатки).
    pub linework: bool,
    /// Sharpness из раздела Miscellaneous, 0..=1 (у карандаша по умолчанию 0): от неё зависит
    /// ширина края тонкой кисти.
    pub sharpness: f32,
    /// «Ver1 Prs Spec.»: нажим на плотность по правилу версии 1 (`DabInput::ver1`).
    pub ver1_density: bool,
    /// «Amplify Density», 0..=1 (`DabInput::amplify`).
    pub amplify: f32,
    /// «禁用浓度调节修正» (SAI 2 «Other»): не поправлять плотность при слабом нажиме.
    pub density_fix_off: bool,
    /// «减少扁平画笔的波纹» (SAI 2: `flattenf`).
    pub flat_ripple: bool,
    /// «笔压 硬⇔软 — 画笔大小», 0..=2 (SAI 2: `szsens`; 100 → 1 — линейно).
    pub pressure_size: f32,
    /// «笔压 硬⇔软 — 画笔浓度», 0..=2 (SAI 2: `dnsens`; 100 → 1, бывает 160).
    pub pressure_density: f32,
    /// Смешивание с холстом (Кисть, Акварель, Маркер); `None` — краска не смешивается.
    pub mix: Option<crate::mix::MixParams>,
    /// Двоичное перо: отпечатки без сглаживания, плотность ровная (как Binary Pen в SAI;
    /// точное правило линий SAI не повторено, docs/31-gradient-selection.md).
    pub binary: bool,
    /// Кисть-разброс (SAI 2 2018+): несколько форм на шаг со случайностями.
    pub scatter: Option<crate::scatter::ScatterParams>,
    /// Перо эффектов (SAI 2 2019+): мазок ложится режимом наложения, а не обычной краской.
    pub effect: Option<crate::blend::BlendMode>,
    /// «Влажный край» (湿边) V1 из C3: усиление, затемнение и насыщение края мазка.
    pub wet: Option<crate::wetedge::WetEdge>,
}

impl Default for BrushParams {
    fn default() -> Self {
        Self {
            size: 12.0,
            min_size: 0.0,
            density: 1.0,
            min_density: 0.0,
            hardness: 1.0,
            spacing: 0.0,
            size_by_pressure: true,
            density_by_pressure: false,
            erase: false,
            linework: false,
            sharpness: 0.0,
            ver1_density: false,
            amplify: 0.0,
            density_fix_off: false,
            flat_ripple: true,
            pressure_size: 1.0,
            pressure_density: 1.0,
            mix: None,
            binary: false,
            scatter: None,
            effect: None,
            wet: None,
        }
    }
}

impl BrushParams {
    pub fn diameter_at(&self, pressure: f32) -> f32 {
        // «Размытие» — инструмент SAI 2020+, отпечатки там на ~7 % меньше (сверено с живой SAI
        // 2026, paint-brush/tests/blur_tool_live.rs); остальные виды — как в SAI 2017
        let size = if self.mix.is_some_and(|m| m.blur_only) { self.size * 0.93 } else { self.size };
        if !self.size_by_pressure {
            return size;
        }
        let p = self.pressure_curve(pressure, self.pressure_size);
        size * (self.min_size + (1.0 - self.min_size) * p)
    }

    pub fn density_at(&self, pressure: f32) -> f32 {
        if !self.density_by_pressure {
            return self.density;
        }
        let p = self.pressure_curve(pressure, self.pressure_density);
        self.density * (self.min_density + (1.0 - self.min_density) * p)
    }

    /// «笔压 硬⇔软»: 100 — линейно, меньше — жёстче, больше — мягче (0..=200).
    fn pressure_curve(&self, pressure: f32, amount: f32) -> f32 {
        pressure_curve(pressure, amount)
    }
}

/// Кривая «笔压 硬⇔软» SAI 2: `amount` 1 — линейно, <1 — жёстче, >1 — мягче (до 2).
pub fn pressure_curve(pressure: f32, amount: f32) -> f32 {
    let p = pressure.clamp(0.0, 1.0);
    let n = amount.clamp(0.0, 2.0);
    if (n - 1.0).abs() < 1e-6 {
        p
    } else if n < 1.0 {
        p.powf(2.0 - n)
    } else {
        p.powf(1.0 / n)
    }
}

/// Пять ступеней жёсткости образца, от самой мягкой к самой жёсткой: значения `hardness`.
pub const HARDNESS_STEPS: [f32; 5] = [0.0, 0.5, 0.75, 0.9, 1.0];

