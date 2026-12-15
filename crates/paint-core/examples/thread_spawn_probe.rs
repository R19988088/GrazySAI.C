use std::time::Instant;
fn main() {
    for &n in &[2usize, 12] {
        let t = Instant::now();
        for _ in 0..100 {
            std::thread::scope(|s| {
                let hs: Vec<_> = (0..n).map(|i| s.spawn(move || i * 2)).collect();
                for h in hs { let _ = h.join(); }
            });
        }
        println!("scope {n} threads x100: {:.2} ms", t.elapsed().as_secs_f64() * 1000.0);
    }
    // с реальной работой ~50 µs на поток
    for &n in &[2usize, 12] {
        let t = Instant::now();
        for _ in 0..100 {
            std::thread::scope(|s| {
                let hs: Vec<_> = (0..n).map(|_| s.spawn(|| { let mut x = 0u64; for i in 0..20000u64 { x = x.wrapping_add(i ^ (x >> 3)); } x })).collect();
                for h in hs { let _ = h.join(); }
            });
        }
        println!("scope {n} threads work x100: {:.2} ms", t.elapsed().as_secs_f64() * 1000.0);
    }
}
