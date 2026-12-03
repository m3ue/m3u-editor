//! Hashes the editor's stored ids are built from.

/// PHP's `crc32()` (source ids for media server series and episodes, shuffle seeds).
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_php_crc32() {
        assert_eq!(crc32(b"5-202649"), 1_880_954_619);
        assert_eq!(crc32(b"12-reset-1764800000"), 47_270_270);
    }
}
