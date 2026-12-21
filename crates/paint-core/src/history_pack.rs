//! Упаковка плиток истории: дельта по соседним пикселям + LZ4, чтобы
//! в памяти отмены помещалось заметно больше шагов и больших кистей. Пиксели хранятся
//! без потерь: распаковка возвращает те же `u16`-каналы, что были до штриха.
//!
//! Каждая плитка сжимается отдельным блоком и параллельно: на толстой кисти в шаге
//! тысячи плиток, и один общий буфер на десятки мегабайт в момент поднятия пера
//! переполнял рабочий набор (страничный файл/рычание диска) и подвешивал кадр.

use crate::pixel::Px;
use crate::tile::{Key, Tile, TILE_LEN};

/// Сжатые плитки одного шага. `keys` говорит, какие плитки были в backup (`None` — плитки
/// не было), `blocks` — по блоку на плитку: первый байт тега
/// (`0` — сырая дельта, `1` — LZ4, `2` — все нули), дальше данные.
#[derive(Default)]
pub struct PackedTiles {
    pub keys: Vec<(Key, bool)>,
    blocks: Vec<Vec<u8>>,
}

#[inline]
fn pack_one(tile: &Tile<Px>) -> Vec<u8> {
    let mut raw = vec![0u8; TILE_LEN * 8];
    let mut prev = [0u16; 4];
    let mut at = 0usize;
    let mut nonzero = false;
    for px in tile.0.iter() {
        for c in 0..4 {
            let d = px[c].wrapping_sub(prev[c]);
            if d != 0 {
                nonzero = true;
            }
            prev[c] = px[c];
            raw[at] = d as u8;
            raw[at + 1] = (d >> 8) as u8;
            at += 2;
        }
    }
    if !nonzero {
        return vec![2u8];
    }
    let compressed = lz4_flex::compress_prepend_size(&raw);
    if compressed.len() < raw.len() {
        let mut out = Vec::with_capacity(compressed.len() + 1);
        out.push(1);
        out.extend_from_slice(&compressed);
        out
    } else {
        let mut out = Vec::with_capacity(raw.len() + 1);
        out.push(0);
        out.extend_from_slice(&raw);
        out
    }
}

#[inline]
fn unpack_one(key: Key, present: bool, block: &[u8]) -> Option<(Key, Option<Tile<Px>>)> {
    if !present {
        return Some((key, None));
    }
    let (&tag, rest) = block.split_first()?;
    let mut tile = Tile::filled([0u16; 4]);
    if tag == 2 {
        return Some((key, Some(tile)));
    }
    let raw_owned;
    let raw: &[u8] = if tag == 1 {
        raw_owned = lz4_flex::decompress_size_prepended(rest).ok()?;
        &raw_owned
    } else {
        rest
    };
    if raw.len() != TILE_LEN * 8 {
        return None;
    }
    let mut prev = [0u16; 4];
    let mut at = 0usize;
    for px in tile.0.iter_mut() {
        for c in 0..4 {
            let d = u16::from_le_bytes([raw[at], raw[at + 1]]);
            at += 2;
            prev[c] = prev[c].wrapping_add(d);
            px[c] = prev[c];
        }
    }
    Some((key, Some(tile)))
}

impl PackedTiles {
    pub fn pack(tiles: &[(Key, Option<Tile<Px>>)]) -> Self {
        let keys: Vec<(Key, bool)> = tiles.iter().map(|(k, t)| (*k, t.is_some())).collect();
        let blocks: Vec<Vec<u8>> = crate::par::collect(tiles.len(), |i| match &tiles[i].1 {
            Some(t) => pack_one(t),
            None => Vec::new(),
        });
        Self { keys, blocks }
    }

    pub fn unpack(&self) -> Option<Vec<(Key, Option<Tile<Px>>)>> {
        if self.blocks.len() != self.keys.len() {
            return None;
        }
        let out: Vec<Option<(Key, Option<Tile<Px>>)>> = crate::par::collect(self.keys.len(), |i| {
            let (key, present) = self.keys[i];
            unpack_one(key, present, &self.blocks[i])
        });
        out.into_iter().collect()
    }

    /// Сколько памяти занимает упакованный шаг (для бюджета истории).
    pub fn bytes(&self) -> usize {
        self.blocks.iter().map(|b| b.len()).sum::<usize>() + self.keys.len() * 12 + 16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Упаковка без потерь: пустые плитки, нулевые плитки и произвольные пиксели
    /// возвращаются теми же `u16`-каналами.
    #[test]
    fn pack_unpack_roundtrip() {
        let mut t0 = Tile::filled([0u16; 4]);
        for (i, px) in t0.0.iter_mut().enumerate() {
            px[0] = (i * 97 % 65536) as u16;
            px[1] = (i * 13) as u16;
            px[2] = 40000u16.wrapping_sub(i as u16 * 3);
            px[3] = 65535 - (i as u16 % 7);
        }
        let t1 = Tile::filled([0u16; 4]);
        let src: Vec<(Key, Option<Tile<Px>>)> = vec![((1, 2), Some(t0.clone())), ((3, 4), None), ((5, 6), Some(t1))];
        let packed = PackedTiles::pack(&src);
        assert!(packed.bytes() > 0);
        let out = packed.unpack().expect("распаковка");
        assert_eq!(out.len(), src.len());
        assert_eq!(out[0].0, (1, 2));
        assert_eq!(out[0].1.as_ref().unwrap().0, t0.0);
        assert!(out[1].1.is_none());
        assert!(out[2].1.as_ref().unwrap().0.iter().all(|p| *p == [0u16; 4]));
    }
}