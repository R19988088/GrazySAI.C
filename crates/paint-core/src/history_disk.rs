//! История отмены на диске: старый путь для очень больших холстов (формат временных файлов).
//! Текущий интерактивный путь — [`crate::history_pack`]: история живёт в памяти, сжимается
//! LZ4 и при переполнении отпускает самые старые шаги; на диск она больше не пишется.

use crate::pixel::Px;
use crate::tile::{Key, Tile, TILE_LEN};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// Сколько памяти держит история. Верхний предел задаёт настройка, но при нехватке
/// свободной физической памяти бюджет автоматически снижается: иначе Windows начнёт
/// выгружать историю в pagefile, и мы вернёмся к тем же дисковым рывкам.
pub fn ram_budget() -> usize {
    if let Some(v) = std::env::var("PAINT_HISTORY_RAM").ok().and_then(|v| v.parse().ok()) {
        return v;
    }
    let configured = RAM_BUDGET.load(Ordering::Relaxed);
    #[cfg(windows)]
    if let Some((total, avail_phys, avail_commit)) = system_memory() {
        return adaptive_from(configured, total, avail_phys, avail_commit);
    }
    configured
}

static RAM_BUDGET: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1 << 30);

/// Разумный бюджет истории: не больше заданного пользователем, не больше половины
/// свободной памяти после резерва на приложение. `avail_commit` (физическая + pagefile)
/// только ограничивает сверху: расширять историю за счёт pagefile нельзя — это снова диск.
fn adaptive_from(configured: usize, total_phys: usize, avail_phys: usize, avail_commit: usize) -> usize {
    if configured == 0 {
        return 0;
    }
    if total_phys == 0 {
        return configured;
    }
    // Восьмую часть физической памяти (не меньше 1 ГБ) оставляем приложению, кэшам и системе.
    let reserve = (total_phys / 8).max(1 << 30);
    let commit = if avail_commit == 0 { avail_phys } else { avail_commit.min(avail_phys) };
    let room = commit.saturating_sub(reserve);
    configured.min((room / 2).max(64 << 20))
}

/// Свободная физическая память и доступный commit-лимит Windows.
#[cfg(windows)]
fn system_memory() -> Option<(usize, usize, usize)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut status: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    status.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
    if unsafe { GlobalMemoryStatusEx(&mut status) } == 0 {
        return None;
    }
    Some((
        usize::try_from(status.ullTotalPhys).ok()?,
        usize::try_from(status.ullAvailPhys).ok()?,
        usize::try_from(status.ullAvailPageFile).ok()?,
    ))
}

/// Верхний предел памяти истории из окна «Настройки» (может быть снижен по свободной RAM).
pub fn set_ram_budget(bytes: usize) {
    RAM_BUDGET.store(bytes.max(64 << 20), Ordering::Relaxed);
}

/// Предел истории на диске.
pub const DISK_BYTES: u64 = 16 << 30;

static DISK_USED: AtomicU64 = AtomicU64::new(0);

/// Плитки шага в файле; файл удаляется вместе со значением.
pub struct Spill {
    file: PathBuf,
    /// Номер плитки и была ли она (пустые плитки в файл не пишутся).
    pub keys: Vec<(Key, bool)>,
    bytes: u64,
}

impl Drop for Spill {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.file);
        DISK_USED.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

fn dir() -> std::io::Result<PathBuf> {
    let root = std::env::temp_dir().join("GrazySAI-history");
    let d = root.join(std::process::id().to_string());
    if !d.exists() {
        // папки прошлых запусков (программа могла закрыться аварийно)
        if let Ok(rd) = std::fs::read_dir(&root) {
            for e in rd.flatten() {
                let old = e.metadata().and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
                if old.is_some_and(|age| age.as_secs() > 24 * 3600) {
                    let _ = std::fs::remove_dir_all(e.path());
                }
            }
        }
        std::fs::create_dir_all(&d)?;
    }
    Ok(d)
}

/// Записать плитки в файл. `None` — места или права нет (шаг останется в памяти или отбросится).
pub fn spill(tiles: &[(Key, Option<Tile<Px>>)]) -> Option<Spill> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let bytes = (tiles.iter().filter(|(_, t)| t.is_some()).count() * TILE_LEN * 8) as u64;
    if DISK_USED.load(Ordering::Relaxed) + bytes > DISK_BYTES {
        return None;
    }
    let file = dir().ok()?.join(format!("{}.tiles", NEXT.fetch_add(1, Ordering::Relaxed)));
    let mut out = std::io::BufWriter::new(std::fs::File::create(&file).ok()?);
    let mut buf = Vec::with_capacity(TILE_LEN * 8);
    for (_, t) in tiles {
        if let Some(t) = t {
            buf.clear();
            for px in t.0.iter() {
                for c in px {
                    buf.extend_from_slice(&c.to_le_bytes());
                }
            }
            if out.write_all(&buf).is_err() {
                let _ = std::fs::remove_file(&file);
                return None;
            }
        }
    }
    if out.flush().is_err() {
        let _ = std::fs::remove_file(&file);
        return None;
    }
    DISK_USED.fetch_add(bytes, Ordering::Relaxed);
    Some(Spill { file, keys: tiles.iter().map(|(k, t)| (*k, t.is_some())).collect(), bytes })
}

/// Прочитать плитки обратно.
pub fn load(s: &Spill) -> Option<Vec<(Key, Option<Tile<Px>>)>> {
    let mut f = std::io::BufReader::new(std::fs::File::open(&s.file).ok()?);
    let mut buf = vec![0u8; TILE_LEN * 8];
    let mut out = Vec::with_capacity(s.keys.len());
    for (k, present) in &s.keys {
        if !present {
            out.push((*k, None));
            continue;
        }
        f.read_exact(&mut buf).ok()?;
        let mut t = Tile::filled([0u16; 4]);
        for (i, px) in t.0.iter_mut().enumerate() {
            for (c, v) in px.iter_mut().enumerate() {
                let o = (i * 4 + c) * 2;
                *v = u16::from_le_bytes([buf[o], buf[o + 1]]);
            }
        }
        out.push((*k, Some(t)));
    }
    Some(out)
}

/// Убрать папку истории этого запуска (при выходе из программы).
pub fn cleanup() {
    let _ = std::fs::remove_dir_all(std::env::temp_dir().join("GrazySAI-history").join(std::process::id().to_string()));
}

#[cfg(test)]
mod tests {
    use super::adaptive_from;

    #[test]
    fn adaptive_history_budget_leaves_room_for_the_app() {
        let total = 32usize << 30;
        let configured = 4usize << 30;
        // 12 ГБ свободно, 4 ГБ резерва: истории достаётся половина остатка.
        assert_eq!(adaptive_from(configured, total, 12 << 30, 40 << 30), 4 << 30);
        // Мало свободной памяти: бюджет падает до минимума, а не лезет в pagefile.
        assert_eq!(adaptive_from(configured, total, 1 << 30, 40 << 30), 64 << 20);
        // Пользовательский предел всегда сверху.
        assert_eq!(adaptive_from(1 << 30, total, 12 << 30, 40 << 30), 1 << 30);
        assert_eq!(adaptive_from(0, total, 12 << 30, 40 << 30), 0);
    }
}
