//! Чтение блочного потока CLIP_STUDIO_3D_DATA2.
//! Таблицы содержат только константы алгоритма, извлечённые из локальной копии CLIPStudio.exe;
//! входные файлы и исполняемый файл при конвертации не запускаются.

use std::error::Error;

type Res<T> = Result<T, Box<dyn Error>>;
const CONSTANTS: &[u8; 4216] = include_bytes!("clip_3d_constants.bin");
const MAX_INFLATED: usize = 256 << 20;

struct Cipher {
    p: [u32; 18],
    s: [u32; 1024],
}

impl Cipher {
    fn new() -> Self {
        let key = &CONSTANTS[..48];
        let tables = &CONSTANTS[48..];
        let mut p = [0u32; 18];
        let mut s = [0u32; 1024];
        for (i, dst) in p.iter_mut().enumerate() {
            *dst = u32::from_le_bytes(tables[i * 4..i * 4 + 4].try_into().unwrap());
            let k = [
                key[i * 4 % 48],
                key[(i * 4 + 1) % 48],
                key[(i * 4 + 2) % 48],
                key[(i * 4 + 3) % 48],
            ];
            *dst ^= u32::from_be_bytes(k);
        }
        for (i, dst) in s.iter_mut().enumerate() {
            let at = 72 + i * 4;
            *dst = u32::from_le_bytes(tables[at..at + 4].try_into().unwrap());
        }
        let mut cipher = Self { p, s };
        let (mut l, mut r) = (0, 0);
        for i in (0..18).step_by(2) {
            (l, r) = cipher.encrypt(l, r);
            cipher.p[i] = l;
            cipher.p[i + 1] = r;
        }
        for i in (0..1024).step_by(2) {
            (l, r) = cipher.encrypt(l, r);
            cipher.s[i] = l;
            cipher.s[i + 1] = r;
        }
        cipher
    }

    #[inline]
    fn f(&self, x: u32) -> u32 {
        let a = (x >> 24) as usize;
        let b = ((x >> 16) & 255) as usize;
        let c = ((x >> 8) & 255) as usize;
        let d = (x & 255) as usize;
        (self.s[a].wrapping_add(self.s[256 + b]) ^ self.s[512 + c]).wrapping_add(self.s[768 + d])
    }

    fn encrypt(&self, mut l: u32, mut r: u32) -> (u32, u32) {
        for i in 0..16 {
            l ^= self.p[i];
            r ^= self.f(l);
            (l, r) = (r, l);
        }
        (l, r) = (r, l);
        (l ^ self.p[17], r ^ self.p[16])
    }

    fn decrypt(&self, mut l: u32, mut r: u32) -> (u32, u32) {
        for i in (2..=17).rev() {
            l ^= self.p[i];
            r ^= self.f(l);
            (l, r) = (r, l);
        }
        (l, r) = (r, l);
        (l ^ self.p[0], r ^ self.p[1])
    }
}

/// Расшифровать главный поток модели и распаковать таблицы геометрии.
pub(crate) fn inflate(payload: &[u8], declared_len: u32) -> Res<Vec<u8>> {
    let n = usize::try_from(declared_len)?;
    if n == 0 || !n.is_multiple_of(8) || n.checked_add(8) != Some(payload.len()) {
        return Err("недопустимая длина зашифрованной 3D-модели CLIP".into());
    }
    let cipher = Cipher::new();
    let mut xored = vec![0u8; n];
    let (mut sum_l, mut sum_r) = (0u32, 0u32);
    for (input, output) in payload[..n]
        .as_chunks::<8>()
        .0
        .iter()
        .zip(xored.as_chunks_mut::<8>().0.iter_mut())
    {
        let (l, r) = cipher.decrypt(
            u32::from_be_bytes(input[..4].try_into()?),
            u32::from_be_bytes(input[4..].try_into()?),
        );
        sum_l = sum_l.wrapping_add(l);
        sum_r = sum_r.wrapping_add(r);
        output[..4].copy_from_slice(&l.to_be_bytes());
        output[4..].copy_from_slice(&r.to_be_bytes());
    }
    let (end_l, end_r) = cipher.decrypt(
        u32::from_be_bytes(payload[n..n + 4].try_into()?),
        u32::from_be_bytes(payload[n + 4..n + 8].try_into()?),
    );
    let (mut previous_l, mut previous_r) = (end_l.wrapping_sub(sum_l), end_r.wrapping_sub(sum_r));
    for block in xored.as_chunks_mut::<8>().0 {
        let l = u32::from_be_bytes(block[..4].try_into()?);
        let r = u32::from_be_bytes(block[4..].try_into()?);
        let plain_l = l ^ previous_l;
        let plain_r = r ^ previous_r;
        block[..4].copy_from_slice(&plain_l.to_be_bytes());
        block[4..].copy_from_slice(&plain_r.to_be_bytes());
        previous_l = plain_l;
        previous_r = plain_r;
    }
    if xored.len() < 12 {
        return Err("неполный поток 3D-модели CLIP".into());
    }
    let inflated_len = u32::from_le_bytes(xored[..4].try_into()?) as usize;
    let wrapped_len = u32::from_le_bytes(xored[4..8].try_into()?) as usize;
    let zlib_len = u32::from_be_bytes(xored[8..12].try_into()?) as usize;
    if inflated_len > MAX_INFLATED
        || wrapped_len != zlib_len.saturating_add(4)
        || 12usize.checked_add(zlib_len).is_none_or(|end| end > n)
    {
        return Err("недопустимый сжатый поток 3D-модели CLIP".into());
    }
    let inflated = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(
        &xored[12..12 + zlib_len],
        MAX_INFLATED,
    )
    .map_err(|e| format!("3D-модель CLIP: zlib: {e:?}"))?;
    if inflated.len() != inflated_len {
        return Err("длина распакованной 3D-модели CLIP не совпадает с заголовком".into());
    }
    Ok(inflated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_cipher_roundtrip() {
        let cipher = Cipher::new();
        for (l, r) in [(0, 0), (0x1234_5678, 0x90ab_cdef), (u32::MAX, u32::MAX)] {
            assert_eq!(cipher.decrypt_tuple(cipher.encrypt(l, r)), (l, r));
        }
    }

    impl Cipher {
        fn decrypt_tuple(&self, pair: (u32, u32)) -> (u32, u32) {
            self.decrypt(pair.0, pair.1)
        }
    }
}
