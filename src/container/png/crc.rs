//! CRC-32 (ISO 3309), as PNG computes it over each chunk's type and data.

/// CRC-32 (ISO 3309), as PNG uses it. The table is built at compile time.
// Indexing runs during const evaluation: an out-of-range index would be a
// compile error, never a runtime panic.
#[allow(clippy::indexing_slicing)]
const CRC_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut n = 0;
    while n < 256 {
        let mut c = n as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 == 1 {
                0xEDB8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        table[n] = c;
        n += 1;
    }
    table
};

/// A CRC-32 computed as bytes arrive.
pub(super) struct Crc32(u32);

impl Crc32 {
    pub(super) const fn new() -> Self {
        Self(0xFFFF_FFFF)
    }

    pub(super) fn update(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            let index = usize::from((self.0 as u8) ^ byte);
            self.0 = CRC_TABLE.get(index).copied().unwrap_or(0) ^ (self.0 >> 8);
        }
    }

    pub(super) const fn finish(&self) -> u32 {
        self.0 ^ 0xFFFF_FFFF
    }
}

/// Computes the CRC-32 of the given byte runs, as one stream.
pub(super) fn crc32(parts: &[&[u8]]) -> u32 {
    let mut crc = Crc32::new();
    for part in parts {
        crc.update(part);
    }
    crc.finish()
}
