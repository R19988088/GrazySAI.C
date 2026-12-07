//! Упаковка плиток истории: дельта по соседним пикселям + LZ4 по целым шагам, чтобы
//! в памяти отмены помещалось заметно больше шагов и больших кистей. Пиксели хранятся
//! без потерь: распаковка возвращает те же `u16`-каналы, что были до штриха.

use crate::pixel::Px;
use crate::tile::{Key, Tile, TILE_LEN};

/// Сжатые плитки одного шага. `keys` говорит, какие плитки были в backup (`None` — плитки
/// не было), `data` — либо LZ4-блок, либо несжатая дельта-последовательность.
pub struct PackedTiles {
    pub keys: Vec<(Key, bool)>,
    pub data: Vec<u8>,
    /// `true` — `data` сжат LZ4; `false` — несжатая дельта (когда LZ4 не дал выигрыша).
    lz4: bool,
}

impl PackedTiles {
    pub fn pack(tiles: &[(Key, Option<Tile<Px>>)]) -> Self {
        let mut raw = Vec::new();
        for (_, tile) in tiles {
            let Some(tile) = tile else { continue };
            // Разность с предыдущим пикселем: у плавных градиентов и почти пустых плиток
            // она состоит из нулей/малых значений и сжимается в разы лучше сырых u16.
            let mut prev = [0u16; 4];
            raw.reserve(TILE_LEN * 8);
            for px in tile.0.iter() {
                for c in 0..4 {
                    raw.extend_from_slice(&px[c].wrapping_sub(prev[c]).to_le_bytes());
                    prev[c] = px[c];
                }
            }
        }
        let compressed = lz4_flex::compress_prepend_size(&raw);
        let (data, lz4) = if compressed.len() < raw.len() { (compressed, true) } else { (raw, false) };
        Self { keys: tiles.iter().map(|(k, t)| (*k, t.is_some())).collect(), data, lz4 }
    }

    pub fn unpack(&self) -> Option<Vec<(Key, Option<Tile<Px>>)>> {
        let raw = if self.lz4 { lz4_flex::decompress_size_prepended(&self.data).ok()? } else { self.data.clone() };
        let present = self.keys.iter().filter(|(_, p)| *p).count();
        if raw.len() != present * TILE_LEN * 8 {
            return None;
        }
        let mut out = Vec::with_capacity(self.keys.len());
        let mut at = 0usize;
        for (key, present) in &self.keys {
            if !*present {
                out.push((*key, None));
                continue;
            }
            let mut tile = Tile::filled([0u16; 4]);
            let mut prev = [0u16; 4];
            for px in tile.0.iter_mut() {
                for c in 0..4 {
                    let d = u16::from_le_bytes([raw[at], raw[at + 1]]);
                    at += 2;
                    prev[c] = prev[c].wrapping_add(d);
                    px[c] = prev[c];
                }
            }
            out.push((*key, Some(tile)));
        }
        Some(out)
    }

    /// Сколько памяти занимает упакованный шаг (для бюджета истории).
    pub fn bytes(&self) -> usize {
        self.data.len() + self.keys.len() * 12 + 16
    }
}
