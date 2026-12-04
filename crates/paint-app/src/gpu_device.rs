//! Запасное вычислительное устройство wgpu, когда окно рисуется через OpenGL (glow).
//!
//! Окно в режиме glow не даёт `Frame::wgpu_render_state()`, поэтому фильтры, мокрый край,
//! пластика и листок не получили бы видеокарту. Здесь создаётся отдельное устройство wgpu
//! без окна: сначала DiscreteGpu, затем остальные. Оно же используется, если wgpu-окно
//! почему-то не отдало RenderState.
//!
//! Устройство создаётся один раз и кэшируется; при неудаче `None` тоже кэшируется, чтобы
//! не перебирать адаптеры каждый кадр.

use eframe::wgpu;
use std::sync::{Arc, OnceLock};

type DevicePair = (Arc<wgpu::Device>, Arc<wgpu::Queue>);

static DEVICE: OnceLock<Option<DevicePair>> = OnceLock::new();

/// Устройство и очередь для вычислений. `None` — подходящего адаптера нет.
pub fn device() -> Option<DevicePair> {
    DEVICE.get_or_init(create).clone()
}

fn create() -> Option<DevicePair> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        // В запасном режиме нужен и GLES: на старых машинах другого wgpu-бэкенда может не быть.
        backends: wgpu::Backends::all(),
        ..Default::default()
    });
    let mut adapters = instance.enumerate_adapters(wgpu::Backends::all());
    // Сначала дискретная карта, затем встроенная, виртуальная и программная.
    adapters.sort_by_key(|a| match a.get_info().device_type {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Cpu => 3,
        _ => 4,
    });
    for adapter in adapters {
        let info = adapter.get_info();
        let mut desc = wgpu::DeviceDescriptor {
            label: Some("GrazySAI compute fallback"),
            required_features: wgpu::Features::empty(),
            required_limits: adapter.limits(),
            ..Default::default()
        };
        // Некоторые GLES-адаптеры не дают все лимиты по умолчанию; берём лимиты адаптера.
        desc.memory_hints = wgpu::MemoryHints::default();
        if let Ok((device, queue)) = pollster::block_on(adapter.request_device(&desc, None)) {
            if let Ok(path) = std::env::var("PAINT_GPU_LOG") {
                let _ = std::fs::write(path, format!("{:?}|{}|{:?}", info.backend, info.name, info.device_type));
            }
            return Some((Arc::new(device), Arc::new(queue)));
        }
    }
    None
}
