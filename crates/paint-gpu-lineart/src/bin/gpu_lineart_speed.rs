//! Standalone timing for the GPU line-art field kernel.
//!
//! Run without the app or the test harness:
//! `cargo run --release -p paint-gpu-lineart --bin gpu_lineart_speed`

use paint_core::document::LineArtFieldGpu;
use paint_gpu_lineart::Gpu;
use std::sync::Arc;
use std::time::Instant;

fn padded(n: usize) -> Vec<[f32; 4]> {
    let mut px = vec![[0.0f32; 4]; n * n];
    for y in 0..n {
        for x in 0..n {
            let v = ((x * 7 + y * 13) % 200) as f32 / 255.0;
            let a = if (x / 9 + y / 11) % 5 == 0 { 0.0 } else { 1.0 };
            px[y * n + x] = [v * a, (1.0 - v) * a, v * 0.5 * a, a];
        }
    }
    px
}

fn main() {
    let backends = wgpu::util::backend_bits_from_env().unwrap_or(wgpu::Backends::PRIMARY);
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        ..Default::default()
    });
    let mut adapters = instance.enumerate_adapters(backends);
    adapters.sort_by_key(|a| match a.get_info().device_type {
        wgpu::DeviceType::DiscreteGpu => 0,
        wgpu::DeviceType::IntegratedGpu => 1,
        wgpu::DeviceType::VirtualGpu => 2,
        wgpu::DeviceType::Cpu => 3,
        _ => 4,
    });
    let Some(adapter) = adapters.into_iter().next() else {
        eprintln!("no wgpu adapter");
        std::process::exit(2);
    };
    let info = adapter.get_info();
    eprintln!("device: {} ({:?})", info.name, info.backend);

    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default(), None))
        .expect("request device");
    let gpu = Gpu::new(Arc::new(device), Arc::new(queue)).expect("line-art pipeline");

    let n = 84usize;
    let px = padded(n);
    for pass in 0..12 {
        let t = Instant::now();
        std::hint::black_box(
            gpu.field(&px, n, n, 10, 10, 64, 64, 13.0)
                .expect("gpu field"),
        );
        println!("gpu pass {pass}: {:?}", t.elapsed());
    }

    let t = Instant::now();
    std::hint::black_box(paint_core::adjust::line_art_field(
        &px, n, n, 10, 10, 64, 64, 13.0,
    ));
    println!("cpu: {:?}", t.elapsed());
}
